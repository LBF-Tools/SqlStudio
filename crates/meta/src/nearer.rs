//! Brings a table nearer to another one of the same name, in place and without
//! losing anything.
//!
//! What is new is written as the other table has it. What is there already is
//! changed by the designer, after a look at the rows. Everything else stays as it is
//! and is named.

use crate::design::{Design, Steps, apart, same_type, wrap};
use crate::details::{Check, Column, Details, ForeignKey, Index, IndexKind};
use crate::rows::{Table, quote};
use crate::script::{add_check, foreign_key, property};
use crate::server::Server;
use std::collections::HashMap;
use tds::Error;

/// Scripts for one table, with `GO` after each batch.
#[derive(Debug, Default)]
pub(crate) struct Nearer {
    /// In place of its CREATE TABLE.
    pub now: String,
    /// Foreign keys, when all tables are there.
    pub keys: String,
    /// What stays different.
    pub left: Vec<String>,
}

fn eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn batch(steps: &[String]) -> String {
    if steps.is_empty() { String::new() } else { format!("{}GO\n", wrap(steps)) }
}

/// Why each column that something else holds on to cannot be converted.
type Held = HashMap<String, String>;

impl Server {
    /// From the table `id` of ours to `wanted`.
    pub(crate) async fn nearer(&self, database: &str, id: i32, wanted: &Details) -> Result<Nearer, Error> {
        let old = self.details(database, id).await?;
        // What cannot be seen cannot be compared either.
        let unseen: Vec<String> = [&old, wanted].iter().flat_map(|d| &d.unseen).map(|u| format!("a login may not see {u}")).collect();
        if !unseen.is_empty() {
            return Ok(Nearer { left: unseen, ..Default::default() });
        }
        if old.table.memory.is_some() || wanted.table.memory.is_some() {
            let why = if old.table.memory.is_some() == wanted.table.memory.is_some() {
                "it is memory-optimized, and the server does not change such a table in a transaction"
            } else {
                "only one of them is memory-optimized"
            };
            return Ok(Nearer { left: vec![why.into()], ..Default::default() });
        }
        let held = self.held(database, id).await?;
        let mut left = vec![];

        // Each change of a column by itself, so that one that cannot be made does
        // not keep the others from it.
        let mut fine = vec![];
        for w in &wanted.columns {
            let steps = match old.columns.iter().find(|o| eq(&o.name, &w.name)) {
                None if needs_value(w) => Steps { needs_no_rows: vec![w.name.clone()], ..Default::default() },
                None => Steps::default(),
                Some(o) if o.computed.is_some() || w.computed.is_some() => Steps::default(),
                Some(o) => {
                    let converts = !same_type(&o.type_name, &w.type_name);
                    if !converts && o.nullable == w.nullable {
                        continue;
                    }
                    if o.encrypted.is_some() || w.encrypted.is_some() {
                        left.push(format!("{} stays {}, because it is encrypted", o.name, kind_of(o)));
                        continue;
                    }
                    if let Some(by) = held.get(&o.name) {
                        left.push(format!("{} stays {}, because {by} needs it as it is", o.name, kind_of(o)));
                        continue;
                    }
                    Steps {
                        converted: if converts { vec![(o.name.clone(), o.type_name.clone(), w.type_name.clone())] } else { vec![] },
                        not_null: if o.nullable && !w.nullable { vec![o.name.clone()] } else { vec![] },
                        ..Default::default()
                    }
                }
            };
            let mut steps = steps;
            let refused = match self.check_design(database, id, &old, &mut steps).await {
                Err(why) => Some(why),
                Ok(()) => steps.notes.into_iter().find(|n| n.loses).map(|n| n.text),
            };
            match refused {
                Some(why) => left.push(format!("{}: {}", w.name, why.trim_end_matches('.'))),
                None => fine.push(w.name.clone()),
            }
        }
        let mut out = plan(&old, wanted, &fine);
        left.append(&mut out.left);
        out.left = left;
        Ok(out)
    }

    /// Columns that a foreign key on either side, a computed column, or a view or
    /// function bound to the table depends on.
    async fn held(&self, database: &str, id: i32) -> Result<Held, Error> {
        let mut lease = self.lease(database).await?;
        let (t, _) = lease.dependencies(HELD, Some(id)).await?;
        Ok(t.iter().flat_map(Table::rows).map(|r| (r.text("name"), r.text("who"))).collect())
    }
}

fn kind_of(c: &Column) -> String {
    format!("{}{}", c.type_name, if c.nullable { "" } else { " NOT NULL" })
}

/// Rows that are there would have nothing to put into it.
fn needs_value(c: &Column) -> bool {
    let filled = c.default.is_some() || c.computed.is_some() || c.identity.is_some() || c.generated.is_some();
    !c.nullable && !filled && !matches!(c.type_name.as_str(), "timestamp" | "rowversion")
}

/// `fine` names the columns that may be added or converted.
fn plan(old: &Details, wanted: &Details, fine: &[String]) -> Nearer {
    let table = old.quoted();
    let mut left = vec![];
    let mut is = old.clone();
    let may = |c: &Column| fine.contains(&c.name);

    // Columns that are not there yet.
    // Computed ones come after those that they are made of have been converted.
    let (mut added, mut last, mut formulas) = (vec![], vec![], vec![]);
    for (w, line) in wanted.columns.iter().zip(wanted.column_lines(false)) {
        if is.columns.iter().any(|o| eq(&o.name, &w.name)) || !may(w) {
            continue;
        }
        if w.generated.is_some() || w.column_set {
            left.push(format!("the column {} is missing, which the server looks after", w.name));
        } else if w.identity.is_some() && is.columns.iter().any(|c| c.identity.is_some()) {
            left.push(format!("the column {} is missing, because another one is numbered already", w.name));
        } else {
            let add = format!("ALTER TABLE {table} ADD {line};");
            if w.computed.is_some() {
                last.push(apart(&add));
                formulas.push(w.clone());
            } else {
                added.push(add);
                is.columns.push(w.clone());
            }
        }
    }
    let mut now = batch(&added);

    // Those that are there.
    let mut design = Design::of(&is);
    for (o, f) in old.columns.iter().zip(&mut design.fields) {
        let Some(w) = wanted.columns.iter().find(|w| eq(&w.name, &o.name)) else {
            left.push(format!("the column {} is only here", o.name));
            continue;
        };
        if w.name != o.name {
            left.push(format!("{} is written {} there", o.name, w.name));
        }
        match (&o.computed, &w.computed) {
            (None, None) => {
                if may(w) {
                    if f.key && w.nullable {
                        left.push(format!("{} stays NOT NULL, because it is a part of the key", o.name));
                    } else {
                        f.nullable = w.nullable;
                    }
                    if !same_type(&o.type_name, &w.type_name) {
                        f.type_name = w.type_name.clone();
                    }
                }
                match (&o.default, &w.default) {
                    (_, Some(d)) => f.default = d.text.clone(),
                    (Some(d), None) => left.push(format!("{} keeps its default {}", o.name, d.text)),
                    _ => {}
                }
                let name = |c: &Column| c.default.as_ref().map(|d| d.name.clone());
                if o.default.is_some() && w.default.is_some() && name(o) != name(w) {
                    left.push(format!("the default of {} has another name", o.name));
                }
            }
            (Some(a), Some(b)) if a != b => match held_by_index(old, &o.name) {
                Some(i) => left.push(format!("the formula of {} is different, and the index {i} needs it", o.name)),
                None => f.computed = b.clone(),
            },
            (Some(_), Some(_)) => {}
            _ => left.push(format!("{} is computed in one of them only", o.name)),
        }
        let rest = [
            ("numbering", o.identity != w.identity || o.identity_not_for_replication != w.identity_not_for_replication),
            ("collation", o.collation != w.collation),
            ("mask", o.mask != w.mask),
            ("encryption", o.encrypted != w.encrypted),
            ("storage", o.sparse != w.sparse || o.column_set != w.column_set || o.persisted != w.persisted),
            ("role", o.rowguid != w.rowguid || o.generated != w.generated || o.hidden != w.hidden),
        ];
        left.extend(rest.iter().filter(|r| r.1).map(|r| format!("{} has another {}", o.name, r.0)));
    }
    let order: Vec<String> = is.columns.iter().chain(&formulas).map(|c| c.name.to_lowercase()).collect();
    let theirs: Vec<String> = wanted.columns.iter().map(|c| c.name.to_lowercase()).collect();
    if order.iter().filter(|n| theirs.contains(n)).ne(theirs.iter().filter(|n| order.contains(n))) {
        left.push("the columns are in another order".into());
    }

    let there = |name: &String| is.columns.iter().chain(&formulas).any(|c| eq(&c.name, name));
    let new = |name: &String| formulas.iter().any(|c| eq(&c.name, name));
    indexes(old, wanted, &there, &new, &mut design, &mut last, &mut left);

    // Checks.
    for w in &wanted.checks {
        let same = |c: &&Check| c.text == w.text && c.state == w.state;
        if old.checks.iter().any(|c| same(&c) && (c.name == w.name || c.unnamed && w.unnamed)) {
            continue;
        }
        if let Some(c) = old.checks.iter().find(|c| !c.unnamed && !w.unnamed && eq(&c.name, &w.name)) {
            if c.text == w.text {
                left.push(format!("the check {} is not switched on in the same way", c.name));
            } else if let Some(p) = design.checks.iter_mut().find(|p| p.from.as_ref() == Some(&c.name)) {
                p.text = w.text.clone();
            }
        } else if let Some(c) = old.checks.iter().find(|c| c.text == w.text) {
            left.push(format!("the check {} has another name or state", c.name));
        } else {
            last.extend(add_check(&table, w).iter().map(|s| apart(s)));
        }
    }
    for c in &old.checks {
        let known = |w: &Check| w.text == c.text || !c.unnamed && !w.unnamed && eq(&w.name, &c.name);
        if !wanted.checks.iter().any(known) {
            left.push(format!("the check {} is only here", c.name));
        }
    }

    match design.changes(&is) {
        Ok(s) => {
            for n in &s.notes {
                now += &format!("-- {}\n", n.text.replace(['\r', '\n'], " "));
            }
            if !s.script.is_empty() {
                now += &format!("{}GO\n", s.script);
            }
        }
        Err(wrong) => left.extend(wrong.iter().map(|w| w.trim_end_matches('.').to_string())),
    }
    now += &batch(&last);
    now += &batch(&properties(old, wanted, &there, &mut left));

    let keys = foreign_keys(old, wanted, &there, &mut left);
    let (a, b) = (&old.table, &wanted.table);
    if (a.ansi_nulls, &a.lock_escalation, &a.space, &a.large_values, &a.heap_compression)
        != (b.ansi_nulls, &b.lock_escalation, &b.space, &b.large_values, &b.heap_compression)
    {
        left.push("where or how its rows are stored is different".into());
    }
    if a.temporal != b.temporal {
        left.push("its history is kept in another way".into());
    }
    if a.graph != b.graph {
        left.push("only one of them is a table of a graph".into());
    }
    if a.ledger != b.ledger {
        left.push("its ledger is kept in another way".into());
    }
    if old.unsupported != wanted.unsupported {
        left.push("something is different that cannot be scripted".into());
    }
    Nearer { now, keys, left }
}

fn held_by_index<'a>(d: &'a Details, column: &str) -> Option<&'a str> {
    let uses = |i: &&Index| i.keys.iter().any(|k| k.0 == column) || i.included.iter().chain(&i.store_order).any(|c| c == column);
    d.indexes.iter().find(uses).map(|i| i.name.as_str())
}

/// Where the rows of this table are.
fn made(old: &Details, i: &Index) -> String {
    let make = old.create_again(&Index { space: old.table.space.clone(), ..i.clone() });
    if i.filter.is_some() { apart(&make) } else { make }
}

/// What an index does, whatever it is called.
fn does(i: &Index) -> impl PartialEq + use<> {
    let low = |l: &[String]| l.iter().map(|n| n.to_lowercase()).collect::<Vec<_>>();
    let keys: Vec<(String, bool)> = i.keys.iter().map(|k| (k.0.to_lowercase(), k.1)).collect();
    (i.kind, i.clustered, i.columnstore, i.unique, keys, low(&i.included), low(&i.store_order), i.filter.clone())
}

/// `there` knows the columns at the end, and `new` those that the designer does not
/// know, because they come after its changes.
fn indexes(
    old: &Details,
    wanted: &Details,
    there: &dyn Fn(&String) -> bool,
    new: &dyn Fn(&String) -> bool,
    design: &mut Design,
    last: &mut Vec<String>,
    left: &mut Vec<String>,
) {
    let mut clustered = old.indexes.iter().any(|i| i.clustered);
    let mut matched: Vec<&str> = vec![];
    for w in &wanted.indexes {
        let is_key = w.kind == IndexKind::PrimaryKey;
        let named = |i: &&Index| !i.unnamed && !w.unnamed && eq(&i.name, &w.name);
        let found = old
            .indexes
            .iter()
            .find(|i| if is_key { i.kind == IndexKind::PrimaryKey } else { named(i) })
            .or_else(|| old.indexes.iter().find(|i| does(i) == does(w) && !matched.contains(&i.name.as_str())));
        let Some(i) = found else {
            let columns = w.keys.iter().map(|k| &k.0).chain(&w.included).chain(&w.store_order);
            if let Some(c) = columns.clone().find(|c| !there(c)) {
                left.push(format!("the index {} is missing, because {c} is", w.name));
            } else if w.clustered && clustered {
                left.push(format!("the index {} is missing, because the rows are in the order of another one", w.name));
            } else if is_key && design.fields.iter().any(|f| f.nullable && w.keys.iter().any(|k| eq(&k.0, &f.name))) {
                left.push(format!("the key {} is missing, because a column of it can be NULL", w.name));
            } else {
                clustered |= w.clustered;
                last.push(made(old, w));
                if w.disabled && !w.unnamed {
                    last.push(format!("ALTER INDEX {} ON {} DISABLE;", quote(&w.name), old.quoted()));
                }
            }
            continue;
        };
        matched.push(&i.name);
        if does(i) != does(w) {
            let part = design.indexes.iter_mut().find(|p| p.from.as_ref() == Some(&i.name));
            let wants = Design::of(wanted).indexes.into_iter().find(|p| p.from.as_ref() == Some(&w.name));
            let missing = w.keys.iter().map(|k| &k.0).chain(&w.included).any(|c| !there(c));
            let alike = i.kind == w.kind && i.clustered == w.clustered && !missing;
            let late = w.keys.iter().map(|k| &k.0).chain(&w.included).any(new);
            match (part, wants) {
                (Some(_), Some(_)) if late && alike && i.kind == IndexKind::Index => {
                    last.push(format!("DROP INDEX {} ON {};", quote(&i.name), old.quoted()));
                    last.push(made(old, w));
                }
                // The designer keeps what kind of index it is.
                (Some(p), Some(q)) if alike && !late => {
                    (p.unique, p.columns, p.included, p.filter) = (q.unique, q.columns, q.included, q.filter);
                }
                _ => left.push(format!("the index {} is different", i.name)),
            }
        } else if (i.unnamed, &i.name) != (w.unnamed, &w.name) && !(i.unnamed && w.unnamed) {
            left.push(format!("the index {} is called {} there", i.name, w.name));
        }
        if (&i.options, i.disabled, &i.compression) != (&w.options, w.disabled, &w.compression) || i.space != w.space {
            left.push(format!("the index {} has other options", i.name));
        }
    }
    left.extend(old.indexes.iter().filter(|i| !matched.contains(&i.name.as_str())).map(|i| format!("the index {} is only here", i.name)));
}

fn foreign_keys(old: &Details, wanted: &Details, there: &dyn Fn(&String) -> bool, left: &mut Vec<String>) -> String {
    let table = old.quoted();
    let low = |l: &[String]| l.iter().map(|n| n.to_lowercase()).collect::<Vec<_>>();
    let points = |f: &ForeignKey| {
        (low(&f.columns), f.target.to_lowercase(), low(&f.target_columns), f.on_delete.clone(), f.on_update.clone(), f.state)
    };
    let named = |a: &ForeignKey, b: &ForeignKey| !a.unnamed && !b.unnamed && eq(&a.name, &b.name);
    let mut out = String::new();
    for w in &wanted.foreign_keys {
        let mut steps = vec![];
        match old.foreign_keys.iter().find(|f| named(f, w)).or_else(|| old.foreign_keys.iter().find(|f| points(f) == points(w))) {
            Some(f) if points(f) == points(w) => {
                if !named(f, w) && !(f.unnamed && w.unnamed) {
                    left.push(format!("the foreign key {} is called {} there", f.name, w.name));
                }
                continue;
            }
            Some(f) => steps.push(format!("ALTER TABLE {table} DROP CONSTRAINT {};", quote(&f.name))),
            None => {}
        }
        if let Some(c) = w.columns.iter().find(|c| !there(c)) {
            left.push(format!("the foreign key {} is missing, because {c} is", w.name));
            continue;
        }
        steps.push(foreign_key(&table, w));
        if w.state.disabled {
            steps.push(format!("ALTER TABLE {table} NOCHECK CONSTRAINT {};", quote(&w.name)));
        }
        out += &batch(&steps);
    }
    let known = |f: &ForeignKey| wanted.foreign_keys.iter().any(|w| named(f, w) || points(f) == points(w));
    left.extend(old.foreign_keys.iter().filter(|f| !known(f)).map(|f| format!("the foreign key {} is only here", f.name)));
    out
}

/// Descriptions of the table and its columns.
fn properties(old: &Details, wanted: &Details, there: &dyn Fn(&String) -> bool, left: &mut Vec<String>) -> Vec<String> {
    let mut out = vec![];
    for w in &wanted.properties {
        let same_place = |p: &&crate::details::Property| p.name == w.name && p.level == w.level;
        let had = old.properties.iter().find(same_place);
        if had.is_some_and(|p| p.value == w.value) {
            continue;
        }
        let ours = w.level.as_ref().is_none_or(|l| l.0 == "COLUMN" && there(&l.1));
        let Some(value) = w.value.as_ref().filter(|_| ours) else {
            left.push(format!("the property {} of a part of it is different", w.name));
            continue;
        };
        let mut levels = vec![("SCHEMA", old.schema.as_str()), ("TABLE", old.name.as_str())];
        levels.extend(w.level.iter().map(|(l, n)| (*l, n.as_str())));
        let add = property(&w.name, value, &levels);
        out.push(if had.is_some() { add.replacen("sp_addextendedproperty", "sp_updateextendedproperty", 1) } else { add });
    }
    let gone = old.properties.iter().filter(|p| !wanted.properties.iter().any(|w| w.name == p.name && w.level == p.level));
    left.extend(gone.map(|p| format!("the property {} is only here", p.name)));
    out
}

const HELD: &str = "\
SELECT c.name, MIN(x.who) AS who FROM (\
SELECT k.referenced_column_id AS col, 'the foreign key ' + OBJECT_NAME(k.constraint_object_id) AS who FROM sys.foreign_key_columns k WHERE k.referenced_object_id = @id \
UNION ALL SELECT k.parent_column_id, 'the foreign key ' + OBJECT_NAME(k.constraint_object_id) FROM sys.foreign_key_columns k WHERE k.parent_object_id = @id \
UNION ALL SELECT d.referenced_minor_id, CASE WHEN o.object_id = @id THEN 'a computed column' ELSE OBJECT_NAME(o.object_id) END \
FROM sys.sql_expression_dependencies d JOIN sys.objects o ON o.object_id = d.referencing_id \
WHERE d.referenced_id = @id AND d.is_schema_bound_reference = 1 AND o.type IN ('U', 'V', 'FN', 'IF', 'TF')\
) x JOIN sys.columns c ON c.object_id = @id AND c.column_id = x.col GROUP BY c.name;";
