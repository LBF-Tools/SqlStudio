//! Scripts for one object or for many, in an order in which they can run.

use crate::catalog::{Catalog, Kind, Object};
use crate::details::Graph;
use crate::rows::{Table as Rows, quote, text_literal};
use crate::script::{How, Script, WithData, module, property};
use crate::server::{Lease, Server};
use crate::types::type_name;
use results::{Area, Job, Storage, View};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use tds::{Cancel, Error, Event};

/// What to put into a script for many objects.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Generate {
    /// Drop each object first, if it is there.
    pub drop: bool,
    /// The rows of the tables as INSERT statements.
    pub data: bool,
}

/// Lets another thread follow and stop a long script.
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    pub stop: AtomicBool,
}

/// How to write an object that the other database has already.
pub(crate) enum Instead {
    /// It keeps its text, so it is altered.
    Alter,
    /// What to do in its place, and with its foreign keys at the end.
    Table { now: String, keys: String },
}

impl Server {
    /// One object as CREATE, ALTER or CREATE OR ALTER. Only objects with a
    /// stored text can be altered; others are always created.
    pub async fn script(&self, database: &str, o: &Object, how: How) -> Result<String, Error> {
        let mut out = Script::default();
        out.batch(&format!("USE {}", quote(database)));
        for c in self.collections(database, &HashSet::from([o.id])).await? {
            out.not_scripted(&format!("XML schema collection {}.{}, which the database must have", quote(&c.schema), quote(&c.name)));
        }
        for (name, _) in self.encryption_keys(database, &HashSet::from([o.id])).await?.1 {
            out.not_scripted(&format!("column encryption key {}, which the database must have", quote(&name)));
        }
        self.whole_to(database, o, how, &mut out).await?;
        Ok(out.0)
    }

    /// The same for one of many: without the database, and without the XML schemas
    /// that it needs, because finding those takes a look at every column there is.
    pub(crate) async fn script_alone(&self, database: &str, o: &Object) -> Result<String, Error> {
        let mut out = Script::default();
        self.whole_to(database, o, How::Create, &mut out).await?;
        Ok(out.0)
    }

    /// An object with everything that belongs to it.
    async fn whole_to(&self, database: &str, o: &Object, how: How, out: &mut Script) -> Result<(), Error> {
        if let Some(d) = self.object_to(database, o, how, out).await? {
            d.foreign_keys_to(out);
            for t in &d.triggers {
                let trigger = Object { id: t.id, name: t.name.as_str().into(), kind: Kind::Trigger, parent: o.id, ..o.clone() };
                self.object_to(database, &trigger, How::Create, out).await?;
            }
        }
        Ok(())
    }

    /// Without foreign keys and triggers for a table, because those come last.
    /// Returns what it read about a table.
    async fn object_to(&self, database: &str, o: &Object, how: How, out: &mut Script) -> Result<Option<crate::Details>, Error> {
        let table = self.text_to(database, o, how, out).await?;
        // Tables and views bring theirs with their columns.
        if !matches!(o.kind, Kind::Table | Kind::View | Kind::Clr) {
            self.belongings_to(database, o, how, out).await?;
        }
        Ok(table)
    }

    /// Descriptions, the order of triggers, and a note about permissions.
    async fn belongings_to(&self, database: &str, o: &Object, how: How, out: &mut Script) -> Result<(), Error> {
        let (mine, allowed) = match o.kind {
            Kind::Type => ("p.class = 6 AND p.major_id = @id", "class = 6 AND major_id = @id"),
            Kind::TableType => (
                "p.class = 6 AND p.major_id = (SELECT user_type_id FROM sys.table_types WHERE type_table_object_id = @id)",
                "class = 6 AND major_id = (SELECT user_type_id FROM sys.table_types WHERE type_table_object_id = @id)",
            ),
            _ => ("p.class IN (1, 2) AND p.major_id = @id", "class = 1 AND major_id = @id"),
        };
        let mut lease = self.lease(database).await?;
        let t = lease.query_object(&BELONGINGS.replace("$mine", mine).replace("$allowed", allowed), o.id).await?;
        drop(lease);
        let [properties, permissions, events, parents] = t.as_slice() else { return Ok(()) };
        let trigger = matches!(o.kind, Kind::Trigger | Kind::DatabaseTrigger);
        // ALTER keeps everything but the order.
        for r in events.rows().filter(|_| trigger) {
            let order = if r.flag("is_first") { "First" } else { "Last" };
            let (name, whole) = match o.kind {
                Kind::DatabaseTrigger => (quote(&o.name), ", @namespace = 'DATABASE'"),
                _ => (o.quoted(), ""),
            };
            out.batch(&format!(
                "EXEC sys.sp_settriggerorder @triggername = {}, @order = '{order}', @stmttype = {}{whole};",
                text_literal(&name),
                text_literal(&r.text("event"))
            ));
        }
        if how != How::Create {
            return Ok(());
        }
        let kind = match o.kind {
            Kind::Procedure => "PROCEDURE",
            Kind::ScalarFunction | Kind::TableFunction => "FUNCTION",
            Kind::Sequence => "SEQUENCE",
            Kind::Synonym => "SYNONYM",
            Kind::Trigger | Kind::DatabaseTrigger => "TRIGGER",
            _ => "TYPE",
        };
        let parent = parents.first().map(|r| (if r.flag("is_view") { "VIEW" } else { "TABLE" }, r.text("name")));
        for r in properties.rows() {
            let (name, part) = (r.text("name"), r.text("part"));
            let Some(value) = r.maybe("value").filter(|_| r.flag("is_text")) else {
                out.not_scripted(&format!("property {name} ({})", o.title()));
                continue;
            };
            let mut levels = if o.kind == Kind::DatabaseTrigger { vec![] } else { vec![("SCHEMA", &*o.schema)] };
            levels.extend(parent.as_ref().filter(|_| o.kind == Kind::Trigger).map(|(k, n)| (*k, n.as_str())));
            levels.push((kind, &*o.name));
            if !part.is_empty() {
                levels.push(("PARAMETER", &part));
            }
            out.batch(&property(&name, &value, &levels));
        }
        if permissions.first().is_some() {
            out.not_scripted(&format!("permissions ({})", o.title()));
        }
        Ok(())
    }

    async fn text_to(&self, database: &str, o: &Object, how: How, out: &mut Script) -> Result<Option<crate::Details>, Error> {
        match o.kind {
            Kind::Table => {
                let d = self.details(database, o.id).await?;
                d.table_to(out);
                d.properties_to("TABLE", out);
                d.notes_to(out);
                return Ok(Some(d));
            }
            Kind::TableType => {
                let d = self.details(database, o.id).await?;
                out.batch(&d.create_type());
                d.notes_to(out);
            }
            Kind::Clr => out.not_scripted(&format!(".NET object {}", o.title())),
            k if k.is_module() => {
                let mut lease = self.lease(database).await?;
                let t = lease.query_object(MODULE, o.id).await?;
                drop(lease);
                let row = t.first().and_then(Rows::first).map(|r| {
                    (
                        r.maybe("definition"),
                        r.flag("ansi_nulls"),
                        r.flag("quoted"),
                        r.flag("encrypted"),
                        r.flag("disabled"),
                        r.text("parent"),
                    )
                });
                let Some((text, ansi_nulls, quoted, encrypted, disabled, parent)) = row else {
                    return Err(Error::Connection(format!("{} is not there any more, or you may not see it.", o.title())));
                };
                let Some(sql) = text.as_ref().and_then(|t| module(t, o, how)) else {
                    let why = if encrypted { "is encrypted" } else { "cannot be read, or you may not see it" };
                    out.not_scripted(&format!("{} {} {why}", o.kind.name(), o.title()));
                    return Ok(None);
                };
                // Both settings are stored with the object.
                let setting = |on: bool| if on { "ON" } else { "OFF" };
                out.batch(&format!("SET ANSI_NULLS {}", setting(ansi_nulls)));
                out.batch(&format!("SET QUOTED_IDENTIFIER {}", setting(quoted)));
                out.batch(&sql);
                if !quoted || !ansi_nulls {
                    out.batch("SET ANSI_NULLS ON\nSET QUOTED_IDENTIFIER ON");
                }
                if disabled {
                    out.batch(&format!("DISABLE TRIGGER {} ON {parent};", o.quoted()));
                }
                if o.kind == Kind::View && how == How::Create {
                    let d = self.details(database, o.id).await?;
                    d.indexes_to(out);
                    d.properties_to("VIEW", out);
                    d.notes_to(out);
                }
            }
            _ => {
                let sql = match o.kind {
                    Kind::Type => TYPE,
                    Kind::Sequence => SEQUENCE,
                    _ => SYNONYM,
                };
                let mut lease = self.lease(database).await?;
                let t = lease.query_object(sql, o.id).await?;
                let Some(r) = t.first().and_then(Rows::first) else {
                    return Err(Error::Connection(format!("{} is not there any more, or you may not see it.", o.title())));
                };
                match o.kind {
                    Kind::Type if r.flag("is_assembly_type") => out.not_scripted(&format!(".NET type {}", o.title())),
                    Kind::Type => {
                        let base = type_name(&r.text("base"), r.number("max_length"), r.number("precision"), r.number("scale"));
                        let null = if r.flag("is_nullable") { "NULL" } else { "NOT NULL" };
                        out.batch(&format!("CREATE TYPE {} FROM {base} {null};", o.quoted()));
                        if r.flag("bound") {
                            out.not_scripted(&format!("rule or default bound to type {}", o.title()));
                        }
                    }
                    Kind::Sequence => {
                        let base = type_name(&r.text("base"), 0, r.number("precision"), 0);
                        let cycle = if r.flag("is_cycling") { "CYCLE" } else { "NO CYCLE" };
                        let cache = match (r.flag("is_cached"), r.number("cache_size")) {
                            (false, _) => "NO CACHE".into(),
                            (true, 0) => "CACHE".into(),
                            (true, n) => format!("CACHE {n}"),
                        };
                        out.batch(&format!(
                            "CREATE SEQUENCE {} AS {base}\n    START WITH {}\n    INCREMENT BY {}\n    MINVALUE {}\n    MAXVALUE {}\n    {cycle}\n    {cache};",
                            o.quoted(),
                            r.text("start"),
                            r.text("step"),
                            r.text("low"),
                            r.text("high")
                        ));
                        if out.1 == WithData(true)
                            && let Some(next) = r.maybe("next_value")
                        {
                            out.batch(&format!("ALTER SEQUENCE {} RESTART WITH {next};", o.quoted()));
                        }
                    }
                    _ => out.batch(&format!("CREATE SYNONYM {} FOR {};", o.quoted(), r.text("target"))),
                }
            }
        }
        Ok(None)
    }

    /// `EXEC` with every parameter. Values are comments until filled in.
    pub async fn execute(&self, database: &str, o: &Object) -> Result<String, Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query_object(PARAMETERS, o.id).await?;
        let (mut declare, mut list) = (String::new(), vec![]);
        for r in t.iter().flat_map(Rows::rows) {
            let (name, base) =
                (r.text("name"), type_name(&r.text("type_name"), r.number("max_length"), r.number("precision"), r.number("scale")));
            let ty =
                if r.flag("is_user_defined") { format!("{}.{}", quote(&r.text("type_schema")), quote(&r.text("type_name"))) } else { base };
            if r.flag("is_output") {
                declare.push_str(&format!("DECLARE {name} {ty};\n"));
                list.push((name.clone(), format!("{name} OUTPUT")));
            } else {
                list.push((name, format!("/* {ty} */")));
            }
        }
        if o.kind == Kind::ScalarFunction || o.kind == Kind::TableFunction {
            let values: Vec<String> = list.into_iter().map(|(n, v)| v.replace("/* ", &format!("/* {n} "))).collect();
            let from = if o.kind == Kind::TableFunction { "SELECT * FROM " } else { "SELECT " };
            return Ok(format!("{from}{}({});", o.quoted(), values.join(", ")));
        }
        let list: Vec<String> = list.into_iter().map(|(n, v)| format!("\n    {n} = {v}")).collect();
        Ok(format!("{declare}EXEC {}{};", o.quoted(), list.join(",")))
    }

    pub fn drop_object(o: &Object) -> String {
        let what = match o.kind {
            Kind::Table => "TABLE",
            Kind::View => "VIEW",
            Kind::Procedure => "PROCEDURE",
            Kind::ScalarFunction | Kind::TableFunction => "FUNCTION",
            Kind::Trigger => "TRIGGER",
            Kind::DatabaseTrigger => return format!("DROP TRIGGER {} ON DATABASE;", quote(&o.name)),
            Kind::TableType | Kind::Type => "TYPE",
            Kind::Sequence => "SEQUENCE",
            Kind::Synonym => "SYNONYM",
            Kind::Clr => return format!("-- not scripted: .NET object {}", o.title()),
        };
        format!("DROP {what} {};", o.quoted())
    }

    /// Writes many objects: schemas, partitions, then everything in the order
    /// in which it depends on each other, and foreign keys and triggers last.
    pub async fn generate(
        &self,
        database: &str,
        catalog: &Catalog,
        picked: &[Object],
        options: Generate,
        out: &mut (dyn Write + Send),
        progress: &Progress,
    ) -> Result<(), Error> {
        self.generate_with(database, catalog, picked, options, &HashMap::new(), out, progress).await
    }

    /// The same, with some of them written in another way, by their numbers.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn generate_with(
        &self,
        database: &str,
        catalog: &Catalog,
        picked: &[Object],
        options: Generate,
        instead: &HashMap<i32, Instead>,
        out: &mut (dyn Write + Send),
        progress: &Progress,
    ) -> Result<(), Error> {
        let instead = |o: &Object| instead.get(&o.id).filter(|_| o.kind != Kind::Type);
        let made = self.made_by_ledger(database).await?;
        let picked: Vec<Object> = picked.iter().filter(|o| !is_made(&made, o)).cloned().collect();
        let picked = &picked[..];
        progress.total.store(picked.len(), Relaxed);
        let disk = Error::Disk;
        let stopped = || if progress.stop.load(Relaxed) { Err(Error::Cancelled) } else { Ok(()) };
        let mut head = Script::default();
        head.batch(&format!("USE {}", quote(database)));
        if !catalog.complete {
            head.not_scripted("anything this login may not see (it lacks VIEW DEFINITION)");
        }
        let (order, circles, sure) = self.order(database, picked).await?;
        if !sure && order.len() > 1 {
            head.0.push_str("-- This login may not see everything that objects need. If one is missing below, its place is wrong.\n");
        }
        for name in circles {
            head.0.push_str(&format!("-- {name} is part of a circle of objects that need each other. Its place may be wrong.\n"));
        }
        if options.drop {
            for o in order.iter().rev().filter(|o| o.kind == Kind::Table) {
                // Whatever still points to the table would keep it from going.
                head.batch(&DROP_KEYS.replace("$name", &text_literal(&o.quoted())));
            }
            for o in order.iter().rev().filter(|o| o.kind != Kind::Trigger) {
                head.batch(&guarded_drop(o));
            }
        }
        let collections = self.collections(database, &order.iter().map(|o| o.id).collect()).await?;
        let mut schemas: Vec<&str> = picked.iter().map(|o| &*o.schema).chain(collections.iter().map(|c| c.schema.as_str())).collect();
        schemas.retain(|s| !matches!(*s, "" | "dbo"));
        schemas.sort_unstable();
        schemas.dedup();
        self.schemas_to(database, &schemas, &mut head).await?;
        for c in &collections {
            head.batch(&format!(
                "IF NOT EXISTS (SELECT 1 FROM sys.xml_schema_collections WHERE schema_id = SCHEMA_ID({}) AND name = {})\n    \
                 CREATE XML SCHEMA COLLECTION {}.{} AS {};",
                text_literal(&c.schema),
                text_literal(&c.name),
                quote(&c.schema),
                quote(&c.name),
                text_literal(&c.text)
            ));
        }
        let (masters, keys) = self.encryption_keys(database, &order.iter().map(|o| o.id).collect()).await?;
        for (view, list) in [("column_master_keys", masters), ("column_encryption_keys", keys)] {
            for (name, sql) in list {
                head.batch(&format!("IF NOT EXISTS (SELECT 1 FROM sys.{view} WHERE name = {})\n    {sql}", text_literal(&name)));
            }
        }
        let new: Vec<Object> = order.iter().filter(|o| instead(o).is_none()).cloned().collect();
        self.partitions_to(database, &new, &mut head).await?;
        out.write_all(head.0.as_bytes()).map_err(disk)?;

        // Each object takes a few questions. So several are read side by side, and then
        // written in their order.
        let others = if order.len() > AHEAD { vec![self.beside().await, self.beside().await, self.beside().await] } else { vec![] };
        let mut last = Script::default();
        let (triggers, rest): (Vec<&Object>, Vec<&Object>) = order.iter().partition(|o| o.kind == Kind::Trigger);
        for (i, group) in [rest, triggers].iter().enumerate() {
            if i == 1 && !last.0.is_empty() {
                out.write_all(format!("\n-- foreign keys\n{}", last.0).as_bytes()).map_err(disk)?;
            }
            for some in group.chunks(AHEAD) {
                stopped()?;
                let read = async |s: &Self, first: usize| {
                    let mut texts = vec![];
                    for (i, o) in some.iter().enumerate().skip(first).step_by(others.len() + 1) {
                        if matches!(instead(o), Some(Instead::Table { .. })) {
                            continue;
                        }
                        let (how, what) = if instead(o).is_some() { (How::Alter, ", changed") } else { (How::Create, "") };
                        let mut one = Script(format!("\n-- {} {}{what}\n", o.kind.name(), o.title()), WithData(options.data));
                        let table = Box::pin(s.object_to(database, o, how, &mut one)).await?;
                        texts.push((i, (one, table)));
                    }
                    Ok::<_, Error>(texts)
                };
                let texts = match &others[..] {
                    [a, b, c] => {
                        let all =
                            tokio::try_join!(Box::pin(read(self, 0)), Box::pin(read(a, 1)), Box::pin(read(b, 2)), Box::pin(read(c, 3)))?;
                        [all.0, all.1, all.2, all.3].into_iter().flatten().collect()
                    }
                    _ => Box::pin(read(self, 0)).await?,
                };
                let mut texts: HashMap<usize, _> = texts.into_iter().collect();
                for (i, o) in some.iter().enumerate() {
                    if let Some(Instead::Table { now, keys }) = instead(o) {
                        if !now.is_empty() {
                            out.write_all(format!("\n-- {} {}, changed\n{now}", o.kind.name(), o.title()).as_bytes()).map_err(disk)?;
                        }
                        last.0.push_str(keys);
                    }
                    let Some((one, table)) = texts.remove(&i) else { continue };
                    out.write_all(one.0.as_bytes()).map_err(disk)?;
                    if let Some(d) = table {
                        if options.data {
                            stopped()?;
                            self.data_to(database, &d, out, progress).await?;
                        }
                        d.foreign_keys_to(&mut last);
                    }
                    progress.done.fetch_add(1, Relaxed);
                }
            }
        }
        out.flush().map_err(disk)
    }

    /// Puts what others need first. Also names objects that need each other in
    /// a circle, for which no order works. `false` when it may be wrong.
    async fn order(&self, database: &str, picked: &[Object]) -> Result<(Vec<Object>, Vec<String>, bool), Error> {
        let mut lease = self.lease(database).await?;
        let (t, all) = lease.dependencies(DEPENDENCIES, None).await?;
        let at: HashMap<(i32, bool), usize> = picked.iter().enumerate().map(|(i, o)| ((o.id, o.kind == Kind::Type), i)).collect();
        let mut needs: Vec<HashSet<usize>> = vec![HashSet::new(); picked.len()];
        for r in t.iter().flat_map(Rows::rows) {
            let from = at.get(&(r.number("id") as i32, false));
            let to = at.get(&(r.number("needs") as i32, r.flag("is_type")));
            if let (Some(a), Some(b)) = (from, to)
                && a != b
            {
                needs[*a].insert(*b);
            }
        }
        let (order, circles) = sorted(picked, needs);
        Ok((order, circles, all))
    }

    /// Schemas with their descriptions. One that exists stays as it is.
    async fn schemas_to(&self, database: &str, schemas: &[&str], out: &mut Script) -> Result<(), Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query(SCHEMAS).await?;
        drop(lease);
        for s in schemas {
            let id = format!("SCHEMA_ID({})", text_literal(s));
            out.batch(&format!("IF {id} IS NULL EXEC({});", text_literal(&format!("CREATE SCHEMA {}", quote(s)))));
            for r in t.iter().flat_map(Rows::rows).filter(|r| r.text("schema_name") == *s) {
                if let Some(owner) = r.maybe("owner") {
                    out.not_scripted(&format!("owner {owner} of schema {s}"));
                } else if let Some(value) = r.maybe("value").filter(|_| r.flag("is_text")) {
                    let name = r.text("name");
                    out.batch(&format!(
                        "IF NOT EXISTS (SELECT 1 FROM sys.extended_properties WHERE class = 3 AND major_id = {id} AND name = {})\n    {}",
                        text_literal(&name),
                        property(&name, &value, &[("SCHEMA", s)])
                    ));
                } else {
                    out.not_scripted(&format!("{} of schema {s}", r.text("what")));
                }
            }
        }
        Ok(())
    }

    /// XML schema collections that columns and parameters of these objects use.
    async fn collections(&self, database: &str, of: &HashSet<i32>) -> Result<Vec<Collection>, Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query(COLLECTIONS).await?;
        let mut all: Vec<Collection> = vec![];
        for r in t.iter().flat_map(Rows::rows).filter(|r| of.contains(&(r.number("object_id") as i32))) {
            let c = Collection { schema: r.text("schema_name"), name: r.text("name"), text: r.text("text") };
            if !all.contains(&c) {
                all.push(c);
            }
        }
        Ok(all)
    }

    /// Views, histories and leftovers that the server makes for ledger tables. Nobody
    /// else can make them.
    pub(crate) async fn made_by_ledger(&self, database: &str) -> Result<HashSet<i32>, Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query(LEDGER).await?;
        Ok(t.iter().flat_map(Rows::rows).map(|r| r.number("id") as i32).collect())
    }

    /// The master keys, then the keys of encrypted columns in these tables, each with
    /// its statement. They say where a key is kept, and hold nothing that opens it.
    async fn encryption_keys(&self, database: &str, of: &HashSet<i32>) -> Result<(Named, Named), Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query(ENCRYPTION_KEYS).await?;
        drop(lease);
        let (mut masters, mut values): (Named, Vec<(String, Vec<String>)>) = (vec![], vec![]);
        let mut seen = HashSet::new();
        for r in t.iter().flat_map(Rows::rows).filter(|r| of.contains(&(r.number("object_id") as i32))) {
            let (key, master) = (r.text("name"), r.text("master"));
            if !seen.insert((key.clone(), master.clone())) {
                continue;
            }
            if !masters.iter().any(|m| m.0 == master) {
                let enclave = r.maybe("signature").map(|s| format!(", ENCLAVE_COMPUTATIONS (SIGNATURE = {s})")).unwrap_or_default();
                let sql = format!(
                    "CREATE COLUMN MASTER KEY {} WITH (KEY_STORE_PROVIDER_NAME = {}, KEY_PATH = {}{enclave});",
                    quote(&master),
                    text_literal(&r.text("provider")),
                    text_literal(&r.text("path"))
                );
                masters.push((master.clone(), sql));
            }
            let (algorithm, value) = (r.text("algorithm"), r.text("value"));
            let value = format!("(COLUMN_MASTER_KEY = {}, ALGORITHM = '{algorithm}', ENCRYPTED_VALUE = {value})", quote(&master));
            match values.iter_mut().find(|v| v.0 == key) {
                Some(v) => v.1.push(value),
                None => values.push((key, vec![value])),
            }
        }
        let keys = values.into_iter().map(|(name, v)| {
            let sql = format!("CREATE COLUMN ENCRYPTION KEY {} WITH VALUES {};", quote(&name), v.join(", "));
            (name, sql)
        });
        Ok((masters, keys.collect()))
    }

    /// Partition functions and schemes that the tables use.
    async fn partitions_to(&self, database: &str, order: &[Object], out: &mut Script) -> Result<(), Error> {
        let tables: HashSet<i32> = order.iter().map(|o| o.id).collect();
        let mut lease = self.lease(database).await?;
        let t = lease.query(PARTITIONS).await?;
        drop(lease);
        let [uses, values, groups] = t.as_slice() else { return Ok(()) };
        let mut done = HashSet::new();
        for r in uses.rows().filter(|r| tables.contains(&(r.number("object_id") as i32))) {
            let (function, scheme) = (r.number("function_id"), r.text("scheme"));
            if done.insert(format!("f{function}")) {
                let ty = type_name(&r.text("type_name"), r.number("max_length"), r.number("precision"), r.number("scale"));
                let list: Vec<String> = values.rows().filter(|v| v.number("function_id") == function).map(|v| v.text("value")).collect();
                let side = if r.flag("boundary_value_on_right") { "RIGHT" } else { "LEFT" };
                out.batch(&format!(
                    "CREATE PARTITION FUNCTION {} ({ty}) AS RANGE {side} FOR VALUES ({});",
                    quote(&r.text("function")),
                    list.join(", ")
                ));
            }
            if done.insert(format!("s{scheme}")) {
                let list: Vec<String> = groups.rows().filter(|g| g.text("scheme") == scheme).map(|g| quote(&g.text("filegroup"))).collect();
                out.batch(&format!(
                    "CREATE PARTITION SCHEME {} AS PARTITION {} TO ({});",
                    quote(&scheme),
                    quote(&r.text("function")),
                    list.join(", ")
                ));
            }
        }
        let other: Vec<String> = groups.rows().filter(|g| g.text("scheme").is_empty()).map(|g| g.text("filegroup")).collect();
        if !other.is_empty() {
            out.not_scripted(&format!("filegroups {}, which the database must have", other.join(", ")));
        }
        Ok(())
    }

    /// The rows of a table as INSERT statements of up to 1000 rows.
    async fn data_to(&self, database: &str, d: &crate::Details, out: &mut (dyn Write + Send), progress: &Progress) -> Result<(), Error> {
        if d.table.graph == Some(Graph::Edge) {
            // They point to rows by numbers that are others in another database.
            return out.write_all(format!("-- not scripted: the rows of the edges {}\n", d.quoted()).as_bytes()).map_err(Error::Disk);
        }
        if let Some(c) = d.columns.iter().find(|c| c.encrypted.is_some() && !c.nullable) {
            // The server would refuse every row without a value there.
            let name = c.name.replace(['\r', '\n'], " ");
            let note = format!("-- not scripted: the rows of {}, because {name} needs a value and is encrypted\n", d.quoted());
            return out.write_all(note.as_bytes()).map_err(Error::Disk);
        }
        for c in d.columns.iter().filter(|c| c.encrypted.is_some()) {
            let note = format!("-- not scripted: the values of {}, because they are encrypted\n", c.name.replace(['\r', '\n'], " "));
            out.write_all(note.as_bytes()).map_err(Error::Disk)?;
        }
        let columns: Vec<_> = d.columns.iter().filter(|c| (!c.automatic || c.identity.is_some()) && c.encrypted.is_none()).collect();
        if columns.is_empty() {
            return Ok(());
        }
        let list: Vec<String> = columns.iter().map(|c| quote(&c.name)).collect();
        // Everything here reads uncommitted, which these tables refuse. They have no locks anyway.
        let hint = if d.table.memory.is_some() { " WITH (SNAPSHOT)" } else { "" };
        let sql = format!("SELECT {} FROM {}{hint}", list.join(", "), d.quoted());
        let mut lease = self.lease(database).await?;
        let events = read_rows(&mut lease, &sql, progress).await?;
        drop(lease);
        for e in events {
            let Event::Results(set) = e else { continue };
            let view = View::new(set);
            let Some(all) = Area::all(&view) else { continue };
            let identity = d.columns.iter().any(|c| c.identity.is_some());
            let mut text = String::new();
            if identity {
                text = format!("SET IDENTITY_INSERT {} ON;\n", d.quoted());
            }
            if columns.iter().any(|c| c.type_name == "sql_variant") {
                text.push_str(&format!("-- not scripted: the exact types inside sql_variant columns of {}\n", d.quoted()));
            }
            out.write_all(text.as_bytes()).map_err(Error::Disk)?;
            results::write_inserts(&view, &all, &d.quoted(), out, &Job::default()).map_err(Error::Disk)?;
            if identity {
                out.write_all(format!("SET IDENTITY_INSERT {} OFF;\n", d.quoted()).as_bytes()).map_err(Error::Disk)?;
            }
            out.write_all(b"GO\n").map_err(Error::Disk)?;
        }
        Ok(())
    }
}

/// So many objects are read before they are written.
const AHEAD: usize = 64;

/// Names and statements.
type Named = Vec<(String, String)>;

pub(crate) fn is_made(made: &HashSet<i32>, o: &Object) -> bool {
    matches!(o.kind, Kind::Table | Kind::View) && made.contains(&o.id)
}

#[derive(PartialEq, Eq)]
struct Collection {
    schema: String,
    name: String,
    text: String,
}

/// Reads a table of any size: rows over the budget wait on disk.
async fn read_rows(lease: &mut Lease, sql: &str, progress: &Progress) -> Result<Vec<Event>, Error> {
    let cancel = Cancel::default();
    let c = lease.connection()?;
    let mut run = std::pin::pin!(c.run_into(sql, &cancel, Arc::new(Storage::new(64 << 20))));
    loop {
        tokio::select! {
            r = &mut run => return r,
            () = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if progress.stop.load(Relaxed) {
                    cancel.cancel();
                }
            }
        }
    }
}

/// Tables before what uses them; otherwise by kind and name.
fn sorted(picked: &[Object], mut needs: Vec<HashSet<usize>>) -> (Vec<Object>, Vec<String>) {
    let rank = |o: &Object| match o.kind {
        Kind::Type => 0,
        Kind::Sequence => 1,
        Kind::TableType => 2,
        Kind::Synonym => 3,
        Kind::Table => 4,
        Kind::ScalarFunction => 5,
        Kind::TableFunction => 6,
        Kind::View => 7,
        Kind::Procedure => 8,
        Kind::Clr => 9,
        Kind::Trigger => 10,
        Kind::DatabaseTrigger => 11,
    };
    // Procedures run even when what they mention is missing, so nothing has to
    // wait for them, and circles through them do no harm.
    for (i, o) in picked.iter().enumerate() {
        if matches!(o.kind, Kind::Procedure | Kind::Trigger) {
            needs[i].clear();
        }
    }
    let mut users: Vec<Vec<usize>> = vec![vec![]; picked.len()];
    needs.iter().enumerate().for_each(|(i, n)| n.iter().for_each(|k| users[*k].push(i)));
    let key = |i: usize| std::cmp::Reverse((rank(&picked[i]), picked[i].schema.to_lowercase(), picked[i].name.to_lowercase(), i));
    let mut left: Vec<usize> = needs.iter().map(HashSet::len).collect();
    let mut ready: std::collections::BinaryHeap<_> = (0..picked.len()).filter(|i| left[*i] == 0).map(key).collect();
    let (mut out, mut done, mut circles) = (vec![], vec![false; picked.len()], vec![]);
    while out.len() < picked.len() {
        let next = match ready.pop() {
            Some(k) => k.0.3,
            None => {
                // Only circles are left: start with the simplest of them.
                let Some(i) = (0..picked.len()).filter(|i| !done[*i]).min_by_key(|i| (left[*i], rank(&picked[*i]))) else { break };
                circles.push(picked[i].title());
                i
            }
        };
        if std::mem::replace(&mut done[next], true) {
            continue;
        }
        out.push(picked[next].clone());
        for u in &users[next] {
            left[*u] = left[*u].saturating_sub(1);
            if left[*u] == 0 && !done[*u] {
                ready.push(key(*u));
            }
        }
    }
    (out, circles)
}

fn guarded_drop(o: &Object) -> String {
    let test = match o.kind {
        Kind::Type | Kind::TableType => format!("TYPE_ID({}) IS NOT NULL", text_literal(&o.quoted())),
        Kind::DatabaseTrigger => format!("EXISTS (SELECT 1 FROM sys.triggers WHERE parent_class = 0 AND name = {})", text_literal(&o.name)),
        _ => format!("OBJECT_ID({}) IS NOT NULL", text_literal(&o.quoted())),
    };
    format!("IF {test} {}", Server::drop_object(o))
}

/// Drops the foreign keys that point to a table, and stops its history. That of a
/// ledger cannot be stopped, and need not be. Servers without ledgers find the name of
/// that column in `old`.
const DROP_KEYS: &str = "\
DECLARE @sql nvarchar(max) = N'';
SELECT @sql += N'ALTER TABLE ' + QUOTENAME(OBJECT_SCHEMA_NAME(parent_object_id)) + N'.' + QUOTENAME(OBJECT_NAME(parent_object_id)) \
    + N' DROP CONSTRAINT ' + QUOTENAME(name) + N';' FROM sys.foreign_keys WHERE referenced_object_id = OBJECT_ID($name);
IF OBJECTPROPERTY(OBJECT_ID($name), 'TableTemporalType') = 2 AND EXISTS (SELECT 1 FROM (SELECT 0 AS ledger_type) old \
    CROSS APPLY (SELECT ledger_type AS l FROM sys.tables t WHERE t.object_id = OBJECT_ID($name)) x WHERE x.l = 0) SET @sql += N'ALTER TABLE ' + $name + N' SET (SYSTEM_VERSIONING = OFF);';
EXEC(@sql);";

const MODULE: &str = "\
SELECT m.definition, m.uses_ansi_nulls AS ansi_nulls, m.uses_quoted_identifier AS quoted, \
    ISNULL(OBJECTPROPERTY(m.object_id, 'IsEncrypted'), 0) AS encrypted, ISNULL(t.is_disabled, 0) AS disabled, \
    CASE WHEN t.parent_class = 0 THEN 'DATABASE' ELSE QUOTENAME(OBJECT_SCHEMA_NAME(t.parent_id)) + '.' + QUOTENAME(OBJECT_NAME(t.parent_id)) END AS parent
FROM sys.sql_modules m LEFT JOIN sys.triggers t ON t.object_id = m.object_id WHERE m.object_id = @id;";

const TYPE: &str = "\
SELECT b.name AS base, t.max_length, t.precision, t.scale, t.is_nullable, t.is_assembly_type, \
    CASE WHEN t.rule_object_id <> 0 OR t.default_object_id <> 0 THEN 1 ELSE 0 END AS bound
FROM sys.types t LEFT JOIN sys.types b ON b.user_type_id = t.system_type_id WHERE t.user_type_id = @id AND t.is_user_defined = 1;";

const SEQUENCE: &str = "\
SELECT t.name AS base, s.precision, CONVERT(nvarchar(50), s.increment) AS step, CONVERT(nvarchar(50), s.minimum_value) AS low, \
    CONVERT(nvarchar(50), s.maximum_value) AS high, CONVERT(nvarchar(50), s.start_value) AS start, \
    CONVERT(nvarchar(50), n.value) AS next_value, s.is_cycling, s.is_cached, s.cache_size
FROM sys.sequences s JOIN sys.types t ON t.user_type_id = s.system_type_id
CROSS APPLY (SELECT CONVERT(decimal(38, 0), s.current_value) + CONVERT(decimal(38, 0), s.increment) AS next, \
    CONVERT(decimal(38, 0), s.minimum_value) AS low, CONVERT(decimal(38, 0), s.maximum_value) AS high) v
CROSS APPLY (SELECT CASE WHEN s.current_value = s.start_value THEN NULL WHEN v.next BETWEEN v.low AND v.high THEN v.next \
    WHEN s.is_cycling = 1 THEN CASE WHEN CONVERT(decimal(38, 0), s.increment) > 0 THEN v.low ELSE v.high END END AS value) n
WHERE s.object_id = @id;";

/// What belongs to an object that is no table: descriptions, permissions, and
/// for a trigger its place and what it is on.
const BELONGINGS: &str = "\
SELECT p.name, CONVERT(nvarchar(max), p.value) AS value, \
    CASE WHEN CONVERT(varchar(30), SQL_VARIANT_PROPERTY(p.value, 'BaseType')) IN ('varchar', 'nvarchar', 'char', 'nchar') THEN 1 ELSE 0 END AS is_text, \
    CASE WHEN p.class = 2 THEN (SELECT a.name FROM sys.parameters a WHERE a.object_id = p.major_id AND a.parameter_id = p.minor_id) ELSE '' END AS part
FROM sys.extended_properties p WHERE $mine ORDER BY p.class, p.minor_id, p.name;
SELECT TOP 1 1 AS found FROM sys.database_permissions WHERE $allowed;
SELECT e.type_desc AS event, e.is_first FROM sys.trigger_events e WHERE e.object_id = @id AND (e.is_first = 1 OR e.is_last = 1) ORDER BY e.type;
SELECT o.name, CASE WHEN o.type = 'V' THEN 1 ELSE 0 END AS is_view FROM sys.triggers t JOIN sys.objects o ON o.object_id = t.parent_id WHERE t.object_id = @id;";

/// Who owns a schema when it is not dbo, its descriptions, and its permissions.
const SCHEMAS: &str = "\
SELECT s.name AS schema_name, USER_NAME(s.principal_id) AS owner, '' AS name, NULL AS value, 0 AS is_text, '' AS what FROM sys.schemas s WHERE s.principal_id <> 1
UNION ALL SELECT s.name, NULL, p.name, CONVERT(nvarchar(max), p.value), \
    CASE WHEN CONVERT(varchar(30), SQL_VARIANT_PROPERTY(p.value, 'BaseType')) IN ('varchar', 'nvarchar', 'char', 'nchar') THEN 1 ELSE 0 END, 'property ' + p.name
FROM sys.extended_properties p JOIN sys.schemas s ON s.schema_id = p.major_id WHERE p.class = 3
UNION ALL SELECT DISTINCT s.name, NULL, '', NULL, 0, 'permissions' FROM sys.database_permissions p JOIN sys.schemas s ON s.schema_id = p.major_id WHERE p.class = 3
ORDER BY 1, 3;";

/// The first collection is SQL Server's own.
const COLLECTIONS: &str = "\
SELECT u.object_id, s.name AS schema_name, x.name, CONVERT(nvarchar(max), XML_SCHEMA_NAMESPACE(s.name, x.name)) AS text
FROM (SELECT object_id, xml_collection_id FROM sys.all_columns UNION SELECT object_id, xml_collection_id FROM sys.parameters) u
JOIN sys.xml_schema_collections x ON x.xml_collection_id = u.xml_collection_id JOIN sys.schemas s ON s.schema_id = x.schema_id
WHERE s.name <> 'sys' ORDER BY s.name, x.name;";

const LEDGER: &str = "\
{?database_ledger_transactions|SELECT t.object_id AS id FROM sys.tables t WHERE t.ledger_type = 1 OR t.is_dropped_ledger_table = 1 \
UNION SELECT t.ledger_view_id FROM sys.tables t WHERE t.ledger_view_id IS NOT NULL|SELECT 0 AS id WHERE 1 = 0};";

/// On older servers, names that a view does not have are found in `old`.
const ENCRYPTION_KEYS: &str = "\
{?column_encryption_keys|SELECT c.object_id, k.name, m.name AS master, v.encryption_algorithm_name AS algorithm, \
    CONVERT(varchar(max), v.encrypted_value, 1) AS value, m.key_store_provider_name AS provider, m.key_path AS path, \
    (SELECT CASE WHEN allow_enclave_computations = 1 THEN CONVERT(varchar(max), signature, 1) END \
        FROM sys.column_master_keys x WHERE x.column_master_key_id = m.column_master_key_id) AS signature
FROM sys.columns c JOIN sys.column_encryption_keys k ON k.column_encryption_key_id = c.column_encryption_key_id \
JOIN sys.column_encryption_key_values v ON v.column_encryption_key_id = k.column_encryption_key_id \
JOIN sys.column_master_keys m ON m.column_master_key_id = v.column_master_key_id \
CROSS JOIN (SELECT 0 AS allow_enclave_computations, 0x AS signature) old ORDER BY k.name, m.name, c.object_id|SELECT 0 AS object_id WHERE 1 = 0};";

const SYNONYM: &str = "SELECT base_object_name AS target FROM sys.synonyms WHERE object_id = @id;";

const PARAMETERS: &str = "\
SELECT p.name, ISNULL(t.name, ISNULL(TYPE_NAME(p.system_type_id), 'unknown')) AS type_name, t.is_user_defined, s.name AS type_schema, p.max_length, p.precision, p.scale, p.is_output
FROM sys.parameters p LEFT JOIN sys.types t ON t.user_type_id = p.user_type_id LEFT JOIN sys.schemas s ON s.schema_id = t.schema_id
WHERE p.object_id = @id AND p.parameter_id > 0 ORDER BY p.parameter_id;";

/// What needs what. A constraint counts as its table.
const DEPENDENCIES: &str = "\
SELECT CASE WHEN o.type IN ('C', 'D') THEN o.parent_object_id ELSE d.referencing_id END AS id, d.referenced_id AS needs, \
    CASE WHEN d.referenced_class = 6 THEN 1 ELSE 0 END AS is_type
FROM sys.sql_expression_dependencies d JOIN sys.objects o ON o.object_id = d.referencing_id WHERE d.referenced_id IS NOT NULL
UNION SELECT c.object_id, c.user_type_id, 1 FROM sys.columns c JOIN sys.types t ON t.user_type_id = c.user_type_id WHERE t.is_user_defined = 1
UNION SELECT p.object_id, tt.type_table_object_id, 0 FROM sys.parameters p JOIN sys.table_types tt ON tt.user_type_id = p.user_type_id
{?periods|UNION SELECT object_id, history_table_id, 0 FROM sys.tables WHERE history_table_id IS NOT NULL|};";

const PARTITIONS: &str = "\
SELECT DISTINCT i.object_id, s.name AS scheme, f.function_id, f.name AS [function], f.boundary_value_on_right, t.name AS type_name, \
    p.max_length, p.precision, p.scale
FROM sys.indexes i JOIN sys.partition_schemes s ON s.data_space_id = i.data_space_id JOIN sys.partition_functions f ON f.function_id = s.function_id
JOIN sys.partition_parameters p ON p.function_id = f.function_id AND p.parameter_id = 1 JOIN sys.types t ON t.user_type_id = p.system_type_id ORDER BY s.name;
SELECT v.function_id, CASE
    WHEN v.value IS NULL THEN 'NULL'
    WHEN CONVERT(varchar(30), SQL_VARIANT_PROPERTY(v.value, 'BaseType')) IN ('char', 'varchar', 'nchar', 'nvarchar') \
        THEN 'N''' + REPLACE(CONVERT(nvarchar(4000), v.value), '''', '''''') + ''''
    WHEN CONVERT(varchar(30), SQL_VARIANT_PROPERTY(v.value, 'BaseType')) IN ('date', 'datetime', 'smalldatetime', 'datetime2', 'datetimeoffset', 'time') \
        THEN '''' + CONVERT(varchar(50), v.value, 126) + ''''
    WHEN CONVERT(varchar(30), SQL_VARIANT_PROPERTY(v.value, 'BaseType')) = 'uniqueidentifier' THEN '''' + CONVERT(varchar(50), v.value) + ''''
    WHEN CONVERT(varchar(30), SQL_VARIANT_PROPERTY(v.value, 'BaseType')) IN ('binary', 'varbinary') THEN CONVERT(varchar(max), CONVERT(varbinary(8000), v.value), 1)
    WHEN CONVERT(varchar(30), SQL_VARIANT_PROPERTY(v.value, 'BaseType')) IN ('float', 'real') THEN CONVERT(varchar(50), CONVERT(float, v.value), 2)
    ELSE CONVERT(nvarchar(100), v.value) END AS value
FROM sys.partition_range_values v ORDER BY v.function_id, v.boundary_id;
SELECT s.name AS scheme, g.name AS filegroup FROM sys.partition_schemes s JOIN sys.destination_data_spaces d ON d.partition_scheme_id = s.data_space_id
JOIN sys.filegroups g ON g.data_space_id = d.data_space_id
UNION ALL SELECT '', name FROM sys.filegroups WHERE is_default = 0 AND type = 'FG' AND name <> 'PRIMARY';";

#[cfg(test)]
mod tests {
    use super::*;

    fn object(id: i32, kind: Kind, name: &str) -> Object {
        Object { id, schema: "dbo".into(), name: name.into(), kind, parent: 0, modified: 0 }
    }
    fn order(o: &[Object], needs: &[(usize, usize)]) -> (String, Vec<String>) {
        let mut n = vec![HashSet::new(); o.len()];
        needs.iter().for_each(|(a, b)| {
            n[*a].insert(*b);
        });
        let (sorted, circles) = sorted(o, n);
        (sorted.iter().map(|o| &*o.name).collect::<Vec<_>>().join(" "), circles)
    }

    #[test]
    fn what_is_needed_comes_first() {
        let o = [
            object(1, Kind::View, "a_view"),
            object(2, Kind::View, "b_view"),
            object(3, Kind::Table, "t"),
            object(4, Kind::ScalarFunction, "f"),
            object(5, Kind::Procedure, "p"),
            object(6, Kind::Type, "y"),
        ];
        // The first view needs the second, and the table has a check that calls f.
        assert_eq!(order(&o, &[(0, 1), (1, 2), (2, 3), (4, 0), (3, 5)]).0, "y f t b_view a_view p");
        assert_eq!(order(&o, &[]).0, "y t f a_view b_view p");
    }

    #[test]
    fn circles_are_named_and_everything_is_still_there() {
        let o = [object(1, Kind::Table, "t"), object(2, Kind::ScalarFunction, "f"), object(3, Kind::View, "v")];
        let (names, circles) = order(&o, &[(0, 1), (1, 0), (2, 0)]);
        assert_eq!((names.as_str(), circles), ("t f v", vec!["dbo.t".to_string()]));
    }
}
