//! Objects as T-SQL.
//!
//! A script ends with a note for everything that is there and is not in it, so
//! that nobody takes an incomplete script for a complete one.

use crate::catalog::Object;
use crate::details::{Check, Compression, Details, ForeignKey, Graph, InMemory, Index, IndexKind, Space};
use crate::rows::{quote, text_literal};
use std::fmt::Write as _;
use tsql::{Kind as Token, lex};

/// How to script something whose text the server keeps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum How {
    Create,
    Alter,
    /// SQL Server 2016 SP1 and later.
    CreateOrAlter,
}

/// Batches with `GO` after each.
#[derive(Default)]
pub(crate) struct Script(pub String, pub WithData);

/// Whether rows come with the script, so that numbering has to go on after them.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WithData(pub bool);

impl Script {
    pub fn batch(&mut self, sql: &str) {
        let sql = sql.trim_end();
        if !sql.is_empty() {
            self.0.push_str(sql);
            self.0.push_str("\nGO\n");
        }
    }

    pub fn not_scripted(&mut self, what: &str) {
        let _ = writeln!(self.0, "-- not scripted: {}", what.replace(['\r', '\n'], " "));
    }
}

fn names<'a>(list: impl IntoIterator<Item = &'a String>) -> String {
    list.into_iter().map(|n| quote(n)).collect::<Vec<_>>().join(", ")
}

/// `CONSTRAINT [name] `, or nothing when the server may choose a name again.
fn named(name: &str, unnamed: bool) -> String {
    if unnamed || name.is_empty() { String::new() } else { format!("CONSTRAINT {} ", quote(name)) }
}

/// ` ON [filegroup]` or ` ON [scheme]([column])`.
fn on(s: &Space) -> String {
    match &s.partitioned_by {
        Some(c) => format!(" ON {}({})", quote(&s.name), quote(c)),
        None if s.default || s.name.is_empty() => String::new(),
        None => format!(" ON {}", quote(&s.name)),
    }
}

/// The place of an index. Without one the server uses that of the table, even
/// for an index that was in the default filegroup all along.
fn index_on(i: &Index, table: &Space) -> String {
    match () {
        // The table is where its clustered index is.
        () if i.clustered => on(&i.space),
        () if i.space == *table => String::new(),
        () => on(&Space { default: false, ..i.space.clone() }),
    }
}

/// `DATA_COMPRESSION = PAGE`, for each kind that is not the usual one.
fn compression(list: &[Compression], columnstore: bool) -> Vec<String> {
    let usual = if columnstore { "COLUMNSTORE" } else { "NONE" };
    let mut kinds: Vec<&str> = list.iter().map(|c| c.kind.as_str()).filter(|k| *k != usual).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let one = |kind: &str| {
        let mine: Vec<i64> = list.iter().filter(|c| c.kind == kind).map(|c| c.partition).collect();
        if mine.len() == list.len() {
            return format!("DATA_COMPRESSION = {kind}");
        }
        // 1, 2, 3, 7 is written as 1 TO 3, 7.
        let mut runs: Vec<(i64, i64)> = vec![];
        for p in mine {
            match runs.last_mut() {
                Some(r) if r.1 + 1 == p => r.1 = p,
                _ => runs.push((p, p)),
            }
        }
        let runs: Vec<String> = runs.iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a} TO {b}") }).collect();
        format!("DATA_COMPRESSION = {kind} ON PARTITIONS ({})", runs.join(", "))
    };
    kinds.into_iter().map(one).collect()
}

fn with(options: &[String]) -> String {
    if options.is_empty() { String::new() } else { format!(" WITH ({})", options.join(", ")) }
}

fn key_list(i: &Index) -> String {
    i.keys.iter().map(|(c, down)| format!("{}{}", quote(c), if *down { " DESC" } else { "" })).collect::<Vec<_>>().join(", ")
}

fn index_options(i: &Index) -> Vec<String> {
    i.options.iter().cloned().chain(compression(&i.compression, i.columnstore)).collect()
}

/// `PRIMARY KEY CLUSTERED ([Id])` with its options, for inside a table.
fn key(i: &Index) -> String {
    let kind = if i.kind == IndexKind::PrimaryKey { "PRIMARY KEY" } else { "UNIQUE" };
    let clustered = if i.clustered { "CLUSTERED" } else { "NONCLUSTERED" };
    if i.buckets > 0 {
        return format!("{kind} {}", hash(i));
    }
    format!("{kind} {clustered} ({}){}", key_list(i), with(&index_options(i)))
}

/// `NONCLUSTERED HASH ([Id]) WITH (BUCKET_COUNT = 1024)`. Its columns have no order.
fn hash(i: &Index) -> String {
    let columns: Vec<&String> = i.keys.iter().map(|k| &k.0).collect();
    format!("NONCLUSTERED HASH ({}) WITH (BUCKET_COUNT = {})", names(columns), i.buckets)
}

/// An index that is made with its table, as a memory-optimized one wants it.
fn index_inside(i: &Index) -> String {
    let name = quote(&i.name);
    let unique = if i.unique { "UNIQUE " } else { "" };
    match () {
        () if i.buckets > 0 => format!("INDEX {name} {unique}{}", hash(i)),
        () if i.columnstore => format!("INDEX {name} CLUSTERED COLUMNSTORE{}", with(&i.options)),
        () => format!("INDEX {name} {unique}NONCLUSTERED ({})", key_list(i)),
    }
}

/// Adds a check to a table that is there. One that was switched off stays so.
pub(crate) fn add_check(table: &str, c: &Check) -> Vec<String> {
    let trust = if c.state.not_trusted { "NOCHECK" } else { "CHECK" };
    // A switched off constraint has to be named to switch it off.
    let mut all = vec![format!("ALTER TABLE {table} WITH {trust} ADD {}{};", named(&c.name, c.unnamed && !c.state.disabled), check(c))];
    if c.state.disabled {
        all.push(format!("ALTER TABLE {table} NOCHECK CONSTRAINT {};", quote(&c.name)));
    }
    all
}

fn check(c: &Check) -> String {
    format!("CHECK {}{}", if c.state.not_for_replication { "NOT FOR REPLICATION " } else { "" }, c.text)
}

/// A description or another extended property. The levels say what it is about,
/// from the outside in: a schema, a table in it, a column of that.
pub(crate) fn property(name: &str, value: &str, levels: &[(&str, &str)]) -> String {
    let mut sql = format!("EXEC sys.sp_addextendedproperty @name = {}, @value = {}", text_literal(name), text_literal(value));
    for (i, (kind, name)) in levels.iter().enumerate() {
        let _ = write!(sql, ", @level{i}type = N'{kind}', @level{i}name = {}", text_literal(name));
    }
    sql.push(';');
    sql
}

impl Details {
    pub fn quoted(&self) -> String {
        format!("{}.{}", quote(&self.schema), quote(&self.name))
    }

    pub(crate) fn column_lines(&self, in_type: bool) -> Vec<String> {
        let one = |c: &crate::details::Column| {
            let mut l = quote(&c.name);
            if let Some(formula) = &c.computed {
                let _ = write!(l, " AS {formula}");
                if c.persisted {
                    l.push_str(if c.nullable { " PERSISTED" } else { " PERSISTED NOT NULL" });
                }
                return l;
            }
            let _ = write!(l, " {}", c.type_name);
            if let Some(name) = &c.collation {
                let _ = write!(l, " COLLATE {name}");
            }
            if let Some(e) = &c.encrypted {
                let kind = if e.deterministic { "DETERMINISTIC" } else { "RANDOMIZED" };
                let (key, algorithm) = (quote(&e.key), &e.algorithm);
                let _ = write!(l, " ENCRYPTED WITH (COLUMN_ENCRYPTION_KEY = {key}, ENCRYPTION_TYPE = {kind}, ALGORITHM = '{algorithm}')");
            }
            if c.column_set {
                l.push_str(" COLUMN_SET FOR ALL_SPARSE_COLUMNS");
            }
            if c.sparse {
                l.push_str(" SPARSE");
            }
            if let Some(f) = &c.mask {
                // The server keeps it as it was written, with its quotes doubled.
                let _ = write!(l, " MASKED WITH (FUNCTION = '{f}')");
            }
            if let Some((seed, step)) = &c.identity {
                let _ = write!(l, " IDENTITY({seed}, {step})");
                if c.identity_not_for_replication {
                    l.push_str(" NOT FOR REPLICATION");
                }
            }
            if let Some(row) = c.generated {
                let _ = write!(l, " GENERATED ALWAYS AS {row}{}", if c.hidden { " HIDDEN" } else { "" });
            }
            if c.rowguid {
                l.push_str(" ROWGUIDCOL");
            }
            if !c.column_set {
                l.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
            }
            if let Some(d) = &c.default {
                let _ = write!(l, " {}DEFAULT {}", named(&d.name, in_type), d.text);
            }
            l
        };
        self.columns.iter().map(one).collect()
    }

    /// CREATE TABLE with its keys, and nothing that needs other tables.
    fn create_table(&self) -> String {
        let mut lines = self.column_lines(false);
        if let Some(t) = &self.table.temporal {
            lines.push(format!("PERIOD FOR SYSTEM_TIME ({}, {})", quote(&t.from), quote(&t.to)));
        }
        let (keys, indexes): (Vec<&Index>, Vec<&Index>) = self.indexes.iter().partition(|i| i.kind != IndexKind::Index);
        let place = |i: &Index| if self.table.memory.is_some() { String::new() } else { index_on(i, &self.table.space) };
        lines.extend(keys.iter().map(|i| format!("{}{}{}", named(&i.name, i.unnamed && !i.disabled), key(i), place(i))));
        if self.table.memory.is_some() {
            lines.extend(indexes.iter().map(|i| index_inside(i)));
        }
        let graph = match self.table.graph {
            Some(Graph::Node) => " AS NODE",
            Some(Graph::Edge) => " AS EDGE",
            None => "",
        };
        // An edge can do without columns of its own.
        let lines = if lines.is_empty() { String::new() } else { format!(" (\n    {}\n)", lines.join(",\n    ")) };
        let mut sql = format!("CREATE TABLE {}{lines}{graph}", self.quoted());
        let mut options = vec![];
        if let Some(m) = self.table.memory {
            let keeps = if m == InMemory::Durable { "SCHEMA_AND_DATA" } else { "SCHEMA_ONLY" };
            options.extend(["MEMORY_OPTIMIZED = ON".to_string(), format!("DURABILITY = {keeps}")]);
        } else {
            sql += &on(&self.table.space);
            if let Some(g) = &self.table.large_values {
                let _ = write!(sql, " TEXTIMAGE_ON {}", quote(g));
            }
            options = compression(&self.table.heap_compression, false);
        }
        if let Some(t) = self.table.temporal.as_ref().filter(|t| !t.history.is_empty()) {
            let keep = t.retention.as_ref().map(|r| format!(", HISTORY_RETENTION_PERIOD = {r}")).unwrap_or_default();
            options.push(format!("SYSTEM_VERSIONING = ON (HISTORY_TABLE = {}{keep})", t.history));
        }
        if let Some(l) = &self.table.ledger {
            if !l.append_only && self.table.temporal.is_none() {
                let history = if l.history.is_empty() { String::new() } else { format!(" (HISTORY_TABLE = {})", l.history) };
                options.push(format!("SYSTEM_VERSIONING = ON{history}"));
            }
            let append = if l.append_only { ", APPEND_ONLY = ON" } else { "" };
            options.push(format!("LEDGER = ON (LEDGER_VIEW = {}{append})", l.view));
        }
        if !options.is_empty() {
            let _ = write!(sql, "\nWITH ({})", options.join(", "));
        }
        sql.push(';');
        sql
    }

    fn create_index(&self, i: &Index) -> String {
        let target = self.quoted();
        if i.columnstore {
            let clustered = if i.clustered { "CLUSTERED" } else { "NONCLUSTERED" };
            let mut sql = format!("CREATE {clustered} COLUMNSTORE INDEX {} ON {target}", quote(&i.name));
            if !i.clustered {
                let _ = write!(sql, " ({})", names(&i.included));
            }
            if !i.store_order.is_empty() {
                let _ = write!(sql, " ORDER ({})", names(&i.store_order));
            }
            if let Some(f) = &i.filter {
                let _ = write!(sql, " WHERE {f}");
            }
            return format!("{sql}{}{};", with(&index_options(i)), index_on(i, &self.table.space));
        }
        let unique = if i.unique { "UNIQUE " } else { "" };
        let clustered = if i.clustered { "CLUSTERED" } else { "NONCLUSTERED" };
        let mut sql = format!("CREATE {unique}{clustered} INDEX {} ON {target} ({})", quote(&i.name), key_list(i));
        if !i.included.is_empty() {
            let _ = write!(sql, " INCLUDE ({})", names(&i.included));
        }
        if let Some(f) = &i.filter {
            let _ = write!(sql, " WHERE {f}");
        }
        format!("{sql}{}{};", with(&index_options(i)), index_on(i, &self.table.space))
    }

    /// An index or key of a table that is there already.
    pub(crate) fn create_again(&self, i: &Index) -> String {
        if i.kind == IndexKind::Index {
            return self.create_index(i);
        }
        format!("ALTER TABLE {} ADD {}{}{};", self.quoted(), named(&i.name, i.unnamed), key(i), index_on(i, &self.table.space))
    }

    /// Indexes that are not keys, also those of a view.
    pub(crate) fn indexes_to(&self, out: &mut Script) {
        if self.table.memory.is_some() {
            // They were made with the table.
            return;
        }
        for i in self.indexes.iter().filter(|i| i.kind == IndexKind::Index) {
            out.batch(&self.create_index(i));
        }
        for i in self.indexes.iter().filter(|i| i.disabled) {
            out.batch(&format!("ALTER INDEX {} ON {} DISABLE;", quote(&i.name), self.quoted()));
        }
    }

    /// The table and everything in it except foreign keys and triggers.
    pub(crate) fn table_to(&self, out: &mut Script) {
        if !self.table.ansi_nulls {
            out.batch("SET ANSI_NULLS OFF");
        }
        out.batch(&self.create_table());
        if !self.table.ansi_nulls {
            out.batch("SET ANSI_NULLS ON");
        }
        self.indexes_to(out);
        let table = self.quoted();
        if !matches!(self.table.lock_escalation.as_str(), "" | "TABLE") && self.table.memory.is_none() {
            out.batch(&format!("ALTER TABLE {table} SET (LOCK_ESCALATION = {});", self.table.lock_escalation));
        }
        for c in &self.checks {
            add_check(&table, c).iter().for_each(|s| out.batch(s));
        }
    }

    pub(crate) fn foreign_keys_to(&self, out: &mut Script) {
        let table = self.quoted();
        for f in &self.foreign_keys {
            out.batch(&foreign_key(&table, f));
            if f.state.disabled {
                out.batch(&format!("ALTER TABLE {table} NOCHECK CONSTRAINT {};", quote(&f.name)));
            }
        }
    }

    pub(crate) fn properties_to(&self, kind: &'static str, out: &mut Script) {
        let unnamed = |name: &str| {
            let keys = self.indexes.iter().filter(|i| i.unnamed).map(|i| &i.name);
            let checks = self.checks.iter().filter(|c| c.unnamed).map(|c| &c.name);
            let foreign = self.foreign_keys.iter().filter(|c| c.unnamed).map(|c| &c.name);
            keys.chain(checks).chain(foreign).any(|n| n == name)
        };
        for p in &self.properties {
            let level = p.level.as_ref();
            let place = level.map(|(l, n)| format!(" of {} {n}", l.to_lowercase())).unwrap_or_default();
            let Some(value) = p.value.as_ref().filter(|_| !level.is_some_and(|l| l.0 == "CONSTRAINT" && unnamed(&l.1))) else {
                out.not_scripted(&format!("property {}{place}", p.name));
                continue;
            };
            let mut levels = vec![("SCHEMA", self.schema.as_str()), (kind, self.name.as_str())];
            levels.extend(level.map(|(l, n)| (*l, n.as_str())));
            out.batch(&property(&p.name, value, &levels));
        }
    }

    pub(crate) fn notes_to(&self, out: &mut Script) {
        self.unsupported.iter().for_each(|u| out.not_scripted(&format!("{u} ({}.{})", self.schema, self.name)));
        self.unseen.iter().for_each(|u| out.not_scripted(&format!("{u} ({}.{}), which this login may not see", self.schema, self.name)));
    }

    /// CREATE TYPE ... AS TABLE. Constraints in it cannot have names.
    pub(crate) fn create_type(&self) -> String {
        let mut lines = self.column_lines(true);
        for i in &self.indexes {
            lines.push(if i.kind == IndexKind::Index && self.table.memory.is_some() {
                index_inside(i)
            } else if i.kind == IndexKind::Index {
                let clustered = if i.clustered { "CLUSTERED" } else { "NONCLUSTERED" };
                let unique = if i.unique { "UNIQUE " } else { "" };
                format!("INDEX {} {unique}{clustered} ({})", quote(&i.name), key_list(i))
            } else {
                key(i)
            });
        }
        lines.extend(self.checks.iter().map(check));
        let memory = if self.table.memory.is_some() { "\nWITH (MEMORY_OPTIMIZED = ON)" } else { "" };
        format!("CREATE TYPE {} AS TABLE (\n    {}\n){memory};", self.quoted(), lines.join(",\n    "))
    }

    // ---- Statements to start from ----------------------------------------------

    pub fn select_top(&self, rows: u32) -> String {
        let graph: &[&str] = match self.table.graph {
            Some(Graph::Node) => &["$node_id"],
            Some(Graph::Edge) => &["$edge_id", "$from_id", "$to_id"],
            None => &[],
        };
        let columns = self.columns.iter().filter(|c| !c.column_set).map(|c| quote(&c.name));
        let columns: Vec<String> = graph.iter().map(ToString::to_string).chain(columns).collect();
        format!("SELECT TOP ({rows})\n    {}\nFROM {};", columns.join(",\n    "), self.quoted())
    }

    /// Values are comments with the type. Until they are filled in the
    /// statement is not valid, so it cannot run by accident.
    pub fn insert(&self) -> String {
        let columns: Vec<_> = self.columns.iter().filter(|c| !c.automatic).collect();
        let mut names: Vec<String> = columns.iter().map(|c| quote(&c.name)).collect();
        let mut values: Vec<String> = columns.iter().map(|c| format!("/* {}, {} */", c.name, c.type_name)).collect();
        if self.table.graph == Some(Graph::Edge) {
            names.splice(0..0, ["$from_id".into(), "$to_id".into()]);
            values.splice(0..0, ["/* $node_id of a row */".into(), "/* $node_id of another */".into()]);
        }
        format!("INSERT INTO {} (\n    {}\n)\nVALUES (\n    {}\n);", self.quoted(), names.join(",\n    "), values.join(",\n    "))
    }

    pub fn update(&self) -> String {
        let key = self.key_columns();
        let set = self.columns.iter().filter(|c| !c.automatic && !key.contains(&c.name));
        let set: Vec<String> = set.map(|c| format!("{} = /* {} */", quote(&c.name), c.type_name)).collect();
        format!("UPDATE {}\nSET\n    {}\nWHERE {};", self.quoted(), set.join(",\n    "), self.condition(&key))
    }

    pub fn delete(&self) -> String {
        format!("DELETE FROM {}\nWHERE {};", self.quoted(), self.condition(&self.key_columns()))
    }

    fn key_columns(&self) -> Vec<String> {
        let key = self.indexes.iter().find(|i| i.kind == IndexKind::PrimaryKey);
        key.map(|k| k.keys.iter().map(|c| c.0.clone()).collect()).unwrap_or_default()
    }

    fn condition(&self, key: &[String]) -> String {
        if key.is_empty() {
            return "/* condition */".into();
        }
        let type_of = |n: &String| self.columns.iter().find(|c| c.name == *n).map(|c| c.type_name.clone()).unwrap_or_default();
        key.iter().map(|n| format!("{} = /* {} */", quote(n), type_of(n))).collect::<Vec<_>>().join("\n    AND ")
    }
}

pub(crate) fn foreign_key(table: &str, f: &ForeignKey) -> String {
    let trust = if f.state.not_trusted { "NOCHECK" } else { "CHECK" };
    let mut sql = format!(
        "ALTER TABLE {table} WITH {trust} ADD {}FOREIGN KEY ({}) REFERENCES {} ({})",
        named(&f.name, f.unnamed && !f.state.disabled),
        names(&f.columns),
        f.target,
        names(&f.target_columns)
    );
    for (event, action) in [("DELETE", &f.on_delete), ("UPDATE", &f.on_update)] {
        if !action.is_empty() {
            let _ = write!(sql, " ON {event} {action}");
        }
    }
    if f.state.not_for_replication {
        sql.push_str(" NOT FOR REPLICATION");
    }
    sql.push(';');
    sql
}

/// The stored text of a procedure, view, function or trigger, with CREATE or
/// ALTER as asked and the name it has now. After `sp_rename` the server keeps
/// the old name in the text, and running that would make a second object.
///
/// `None` if the text does not start with a CREATE we understand.
pub(crate) fn module(text: &str, o: &Object, how: How) -> Option<String> {
    let t: Vec<_> = lex(text).into_iter().filter(|t| t.kind != Token::Comment).collect();
    let is = |i: usize, w: &str| t.get(i).is_some_and(|k| k.kind == Token::Word && k.text(text).eq_ignore_ascii_case(w));
    if !(is(0, "CREATE") || is(0, "ALTER")) {
        return None;
    }
    let kind = if is(1, "OR") && is(2, "ALTER") { 3 } else { 1 };
    if !["PROC", "PROCEDURE", "FUNCTION", "VIEW", "TRIGGER"].iter().any(|w| is(kind, w)) {
        return None;
    }
    // The name: up to three parts with dots between them.
    let first = kind + 1;
    let part = |i: usize| t.get(i).is_some_and(|k| matches!(k.kind, Token::Word | Token::Quoted));
    let dot = |i: usize| t.get(i).is_some_and(|k| k.kind == Token::Dot);
    if !part(first) {
        return None;
    }
    let (mut last, mut parts) = (first, vec![plain(t[first].text(text))]);
    while dot(last + 1) && part(last + 2) {
        last += 2;
        parts.push(plain(t[last].text(text)));
    }
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    let right = same(parts.last()?, &o.name) && (o.schema.is_empty() || parts.len() >= 2 && same(&parts[parts.len() - 2], &o.schema));
    let verb = match how {
        How::Create => "CREATE",
        How::Alter => "ALTER",
        How::CreateOrAlter => "CREATE OR ALTER",
    };
    let (verb_from, verb_to) = (t[0].start as usize, t[kind - 1].end as usize);
    let (name_from, name_to) = (t[first].start as usize, t[last].end as usize);
    let name = if right { text[name_from..name_to].to_string() } else { o.quoted() };
    Some(format!("{}{verb}{}{name}{}", &text[..verb_from], &text[verb_to..name_from], &text[name_to..]))
}

/// A name without its quotes.
fn plain(t: &str) -> String {
    if let Some(inner) = t.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        inner.replace("]]", "]")
    } else if let Some(inner) = t.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        inner.replace("\"\"", "\"")
    } else {
        t.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Kind;

    fn object(schema: &str, name: &str) -> Object {
        Object { id: 1, schema: schema.into(), name: name.into(), kind: Kind::Procedure, parent: 0, modified: 0 }
    }

    #[test]
    fn a_renamed_procedure_gets_its_new_name() {
        let o = object("dbo", "New Name");
        let text = "-- CREATE PROC dbo.Trap\r\ncreate  PROC /* x */ [dbo].OldName @a int AS\r\nSELECT 'dbo.OldName'";
        assert_eq!(
            module(text, &o, How::Alter).unwrap(),
            "-- CREATE PROC dbo.Trap\r\nALTER  PROC /* x */ [dbo].[New Name] @a int AS\r\nSELECT 'dbo.OldName'"
        );
        // Written another way but still right, so it stays as it was.
        let same = "CREATE OR ALTER PROCEDURE DBO.[new name] AS SELECT 1";
        assert_eq!(module(same, &o, How::Create).unwrap(), "CREATE PROCEDURE DBO.[new name] AS SELECT 1");
        // Without a schema it would go to the login's own one.
        assert_eq!(module("CREATE PROC [New Name] AS", &o, How::CreateOrAlter).unwrap(), "CREATE OR ALTER PROC [dbo].[New Name] AS");
        assert_eq!(module("CREATE TRIGGER t ON DATABASE", &object("", "t"), How::Create).unwrap(), "CREATE TRIGGER t ON DATABASE");
        assert_eq!(module("CREATE TABLE x (a int)", &o, How::Create), None);
        assert_eq!(module("", &o, How::Create), None);
    }

    /// As an ordinary table it would be another one, and nobody would notice.
    #[test]
    fn a_memory_optimized_table_stays_one() {
        let column = |name: &str| crate::details::Column { name: name.into(), type_name: "int".into(), ..Default::default() };
        let keys = |names: &[(&str, bool)]| names.iter().map(|(n, d)| (n.to_string(), *d)).collect();
        // The server gives every index a place, which must not be written here.
        let space = Space { name: "Other".into(), default: false, partitioned_by: None };
        let mut d = Details {
            schema: "dbo".into(),
            name: "Fast".into(),
            columns: vec![column("Id"), column("Code")],
            indexes: vec![
                Index {
                    name: "PK".into(),
                    kind: IndexKind::PrimaryKey,
                    buckets: 64,
                    keys: keys(&[("Id", false)]),
                    space: space.clone(),
                    ..Default::default()
                },
                Index { name: "IX".into(), unique: true, keys: keys(&[("Code", true), ("Id", false)]), space, ..Default::default() },
            ],
            ..Default::default()
        };
        d.table.ansi_nulls = true;
        d.table.memory = Some(InMemory::StructureOnly);
        let mut out = Script::default();
        d.table_to(&mut out);
        assert_eq!(
            out.0,
            "CREATE TABLE [dbo].[Fast] (\n    [Id] int NOT NULL,\n    [Code] int NOT NULL,\n    \
             CONSTRAINT [PK] PRIMARY KEY NONCLUSTERED HASH ([Id]) WITH (BUCKET_COUNT = 64),\n    \
             INDEX [IX] UNIQUE NONCLUSTERED ([Code] DESC, [Id])\n)\nWITH (MEMORY_OPTIMIZED = ON, DURABILITY = SCHEMA_ONLY);\nGO\n"
        );
        assert!(d.create_type().ends_with("\n)\nWITH (MEMORY_OPTIMIZED = ON);"), "{}", d.create_type());
        // The designer says so before it does anything.
        let mut design = crate::Design::of(&d);
        assert_eq!(design.changes(&d).unwrap().script, "");
        design.fields.remove(1);
        assert!(design.changes(&d).unwrap_err()[0].contains("memory-optimized"));
    }

    #[test]
    fn compression_is_written_per_partition() {
        let list = |k: &[&str]| -> Vec<Compression> {
            k.iter().enumerate().map(|(i, k)| Compression { partition: i as i64 + 1, kind: (*k).into() }).collect()
        };
        assert_eq!(compression(&list(&["NONE"]), false), [""; 0]);
        assert_eq!(compression(&list(&["PAGE", "PAGE"]), false), ["DATA_COMPRESSION = PAGE"]);
        let mixed = compression(&list(&["PAGE", "PAGE", "NONE", "ROW", "PAGE"]), false);
        assert_eq!(mixed, ["DATA_COMPRESSION = PAGE ON PARTITIONS (1 TO 2, 5)", "DATA_COMPRESSION = ROW ON PARTITIONS (4)"]);
        assert_eq!(compression(&list(&["COLUMNSTORE"]), true), [""; 0]);
    }
}
