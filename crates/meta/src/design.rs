//! Changes to a table, as statements that change it in place.
//!
//! A table is never made anew behind anybody's back. What the server can only do
//! by copying all rows is refused, and the reason is given.

use crate::backup::Work;
use crate::details::{Check, Column, ConstraintState, Details, ForeignKey, Index, IndexKind};
use crate::rows::{Table, quote, text_literal};
use crate::script::{add_check, foreign_key, property};
use crate::server::Server;
use std::collections::HashSet;
use tds::Error;
use tsql::{Kind as Token, lex};

/// A column as somebody wants it.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Field {
    /// The name it has now. `None` for a new column.
    pub from: Option<String>,
    pub name: String,
    /// As in a script: `nvarchar(50)`.
    pub type_name: String,
    pub nullable: bool,
    pub key: bool,
    /// The server numbers the rows. Only for new columns.
    pub identity: bool,
    /// An expression, or empty.
    pub default: String,
    /// The formula of a computed column, or empty.
    pub computed: String,
}

/// An index, or a constraint that keeps columns unique. Those of columns kept
/// apart (columnstore) are not here, and stay as they are.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct IndexPart {
    pub from: Option<String>,
    pub name: String,
    pub unique: bool,
    /// It is a constraint, which cannot have included columns or a filter.
    pub constraint: bool,
    /// As in a script: `[Name] DESC, Id`.
    pub columns: String,
    pub included: String,
    pub filter: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ForeignPart {
    pub from: Option<String>,
    /// Empty to let the server choose one.
    pub name: String,
    pub columns: String,
    /// `dbo.Customers`
    pub target: String,
    pub target_columns: String,
    /// Empty for no action, or `CASCADE`, `SET NULL`, `SET DEFAULT`.
    pub on_delete: String,
    pub on_update: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct CheckPart {
    pub from: Option<String>,
    pub name: String,
    pub text: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Design {
    pub schema: String,
    pub name: String,
    pub fields: Vec<Field>,
    pub indexes: Vec<IndexPart>,
    pub foreign_keys: Vec<ForeignPart>,
    pub checks: Vec<CheckPart>,
}

/// Something to know before saying yes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Note {
    /// Data is lost or changed.
    pub loses: bool,
    pub text: String,
}

/// What would be done.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Steps {
    /// Empty when nothing changes.
    pub script: String,
    pub notes: Vec<Note>,
    /// Columns whose values are converted: the name now, the old and the new type.
    pub converted: Vec<(String, String, String)>,
    /// New columns that need a table without rows, because they have no value for
    /// those that are there.
    pub(crate) needs_no_rows: Vec<String>,
    /// Columns that cannot be NULL any more: the name now.
    pub(crate) not_null: Vec<String>,
    pub(crate) renames: bool,
}

impl Design {
    pub fn of(d: &Details) -> Self {
        let key = d.indexes.iter().find(|i| i.kind == IndexKind::PrimaryKey);
        let one = |c: &Column| Field {
            from: Some(c.name.clone()),
            name: c.name.clone(),
            type_name: if c.computed.is_some() { String::new() } else { c.type_name.clone() },
            nullable: c.nullable,
            key: key.is_some_and(|k| k.keys.iter().any(|k| k.0 == c.name)),
            identity: c.identity.is_some(),
            default: c.default.as_ref().map(|t| t.text.clone()).unwrap_or_default(),
            computed: c.computed.clone().unwrap_or_default(),
        };
        let index = |i: &Index| IndexPart {
            from: Some(i.name.clone()),
            name: i.name.clone(),
            unique: i.unique,
            constraint: i.kind == IndexKind::UniqueKey,
            columns: i
                .keys
                .iter()
                .map(|(c, down)| format!("{}{}", plain(c), if *down { " DESC" } else { "" }))
                .collect::<Vec<_>>()
                .join(", "),
            included: plain_list(&i.included),
            filter: i.filter.clone().unwrap_or_default(),
        };
        let foreign = |f: &ForeignKey| ForeignPart {
            from: Some(f.name.clone()),
            name: f.name.clone(),
            columns: plain_list(&f.columns),
            target: name_parts(&f.target).iter().map(|p| plain(p)).collect::<Vec<_>>().join("."),
            target_columns: plain_list(&f.target_columns),
            on_delete: f.on_delete.clone(),
            on_update: f.on_update.clone(),
        };
        let check = |c: &Check| CheckPart { from: Some(c.name.clone()), name: c.name.clone(), text: c.text.clone() };
        Self {
            schema: d.schema.clone(),
            name: d.name.clone(),
            fields: d.columns.iter().map(one).collect(),
            indexes: d.indexes.iter().filter(|i| i.kind != IndexKind::PrimaryKey && !i.columnstore).map(index).collect(),
            foreign_keys: d.foreign_keys.iter().map(foreign).collect(),
            checks: d.checks.iter().map(check).collect(),
        }
    }

    /// The column that a name in a list means. A name from before a column was
    /// renamed still means that column.
    fn column(&self, name: &str) -> Option<String> {
        let same = |n: &str| n.to_lowercase() == name.to_lowercase();
        let now = self.fields.iter().find(|f| same(f.name.trim()));
        now.or_else(|| self.fields.iter().find(|f| f.from.as_deref().is_some_and(same))).map(|f| f.name.trim().to_string())
    }

    fn columns(&self, list: &str, who: &str, wrong: &mut Vec<String>) -> Vec<(String, bool)> {
        let Some(all) = column_list(list) else {
            wrong.push(format!("The columns of {who} are written with commas between them, such as Name, City DESC."));
            return vec![];
        };
        let mut out = vec![];
        for (name, down) in all {
            match self.column(&name) {
                Some(n) => out.push((n, down)),
                None => wrong.push(format!("{who} names the column {name}, which is not there.")),
            }
        }
        out
    }

    /// An index as it is wanted. What cannot be said here stays as it was.
    fn index(&self, p: &IndexPart, old: Option<&Index>, wrong: &mut Vec<String>) -> Index {
        let who = if p.name.trim().is_empty() { "An index".to_string() } else { format!("The index {}", p.name.trim()) };
        if p.name.trim().is_empty() {
            wrong.push("An index needs a name.".into());
        }
        let keys = self.columns(&p.columns, &who, wrong);
        if keys.is_empty() && p.columns.trim().is_empty() {
            wrong.push(format!("{who} needs a column."));
        }
        let included = if p.included.trim().is_empty() { vec![] } else { self.columns(&p.included, &who, wrong) };
        let filter = p.filter.trim();
        if !filter.is_empty() && !is_expression(filter) {
            wrong.push(format!("The filter of {who} is not one condition."));
        }
        if p.constraint && !(included.is_empty() && filter.is_empty()) {
            wrong.push(format!("{who} is a constraint, so it has no included columns and no filter."));
        }
        let base = old.cloned().unwrap_or_default();
        Index {
            name: p.name.trim().into(),
            unnamed: base.unnamed && base.name == p.name.trim(),
            unique: p.unique || p.constraint,
            keys,
            included: included.into_iter().map(|c| c.0).collect(),
            filter: (!filter.is_empty()).then(|| filter.into()),
            ..base
        }
    }

    fn foreign_key(&self, p: &ForeignPart, old: Option<&ForeignKey>, wrong: &mut Vec<String>) -> ForeignKey {
        let who = if p.name.trim().is_empty() { "A foreign key".to_string() } else { format!("The foreign key {}", p.name.trim()) };
        let columns: Vec<String> = self.columns(&p.columns, &who, wrong).into_iter().map(|c| c.0).collect();
        let parts = name_parts(&p.target);
        let target = match parts.as_slice() {
            [name] => format!("{}.{}", quote("dbo"), quote(name)),
            [schema, name] => format!("{}.{}", quote(schema), quote(name)),
            _ => {
                wrong.push(format!("{who} needs a table it points to, such as dbo.Customers."));
                String::new()
            }
        };
        let target_columns: Vec<String> = column_list(&p.target_columns).unwrap_or_default().into_iter().map(|c| c.0).collect();
        if columns.is_empty() || columns.len() != target_columns.len() {
            wrong.push(format!("{who} needs as many columns here as in the table it points to."));
        }
        let mut action = |t: &str| {
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ").to_uppercase();
            match t.as_str() {
                "" | "NO ACTION" => String::new(),
                "CASCADE" | "SET NULL" | "SET DEFAULT" => t,
                _ => {
                    wrong.push(format!("{who} can do CASCADE, SET NULL or SET DEFAULT, or nothing."));
                    String::new()
                }
            }
        };
        let (on_delete, on_update) = (action(&p.on_delete), action(&p.on_update));
        let base = old.cloned().unwrap_or_default();
        let unnamed = p.name.trim().is_empty() || base.unnamed && base.name == p.name.trim();
        ForeignKey { name: p.name.trim().into(), unnamed, columns, target, target_columns, on_delete, on_update, ..base }
    }

    fn quoted(&self) -> String {
        format!("{}.{}", quote(&self.schema), quote(&self.name))
    }

    /// What is wrong with it, whatever the table was before.
    fn mistakes(&self) -> Vec<String> {
        let mut out = vec![];
        let mut seen = HashSet::new();
        if self.name.trim().is_empty() {
            out.push("The table needs a name.".to_string());
        }
        if self.fields.iter().all(|f| !f.computed.is_empty()) {
            out.push("A table needs at least one column that is not computed.".into());
        }
        for (i, f) in self.fields.iter().enumerate() {
            let who = if f.name.trim().is_empty() { format!("Column {}", i + 1) } else { f.name.clone() };
            if f.name.trim().is_empty() {
                out.push(format!("{who} needs a name."));
            } else if f.name.encode_utf16().count() > 128 {
                out.push(format!("The name {}... is longer than 128 characters.", f.name.chars().take(20).collect::<String>()));
            } else if !seen.insert(f.name.to_lowercase()) {
                out.push(format!("There are two columns {who}."));
            }
            if f.computed.trim().is_empty() {
                if !is_type(&f.type_name) {
                    out.push(format!("{who} needs a type, such as int or nvarchar(50)."));
                }
                if f.key && f.nullable {
                    out.push(format!("{who} is a part of the key, so it cannot be NULL."));
                }
                if !f.default.trim().is_empty() && !is_expression(&f.default) {
                    out.push(format!("The default of {who} is not one expression."));
                }
                if f.identity && (f.nullable || !f.default.trim().is_empty()) {
                    out.push(format!("{who} is numbered by the server, so it has no default and cannot be NULL."));
                }
            } else if !is_expression(&f.computed) {
                out.push(format!("The formula of {who} is not one expression."));
            }
        }
        out
    }

    fn new_field(f: &Field) -> String {
        let name = quote(&f.name);
        if !f.computed.trim().is_empty() {
            return format!("{name} AS ({})", f.computed.trim());
        }
        let identity = if f.identity { " IDENTITY(1, 1)" } else { "" };
        let null = if f.nullable { "NULL" } else { "NOT NULL" };
        let default = if f.default.trim().is_empty() { String::new() } else { format!(" DEFAULT {}", f.default.trim()) };
        format!("{name} {}{identity} {null}{default}", f.type_name.trim())
    }

    /// `CREATE TABLE` for a table that is not there yet.
    pub fn create(&self) -> Result<Steps, Vec<String>> {
        let wrong = self.mistakes();
        if !wrong.is_empty() {
            return Err(wrong);
        }
        let (mut wrong, mut after) = (vec![], vec![]);
        let table = Details { schema: self.schema.clone(), name: self.name.clone(), ..Default::default() };
        for p in &self.indexes {
            after.push(table.create_again(&self.index(p, None, &mut wrong)));
        }
        for p in &self.checks {
            after.extend(add_check(&self.quoted(), &new_check(p, None, &mut wrong)));
        }
        for p in &self.foreign_keys {
            after.push(foreign_key(&self.quoted(), &self.foreign_key(p, None, &mut wrong)));
        }
        if !wrong.is_empty() {
            return Err(wrong);
        }
        let mut lines: Vec<String> = self.fields.iter().map(Self::new_field).collect();
        let key: Vec<String> = self.fields.iter().filter(|f| f.key).map(|f| quote(&f.name)).collect();
        if !key.is_empty() {
            lines.push(format!("CONSTRAINT {} PRIMARY KEY CLUSTERED ({})", quote(&format!("PK_{}", self.name)), key.join(", ")));
        }
        let mut all = vec![format!("CREATE TABLE {} (\n    {}\n);", self.quoted(), lines.join(",\n    "))];
        all.extend(after);
        let script = wrap(&all);
        Ok(Steps { script, ..Default::default() })
    }

    /// How to get from the table as it is to this one.
    pub fn changes(&self, old: &Details) -> Result<Steps, Vec<String>> {
        if !old.unseen.is_empty() {
            let text = "This login may not see all of the table, and what it cannot see would be lost. It needs the permission VIEW DEFINITION. Missing:";
            return Err(vec![format!("{text} {}.", old.unseen.join(", "))]);
        }
        let mut wrong = self.mistakes();
        let before = Self::of(old);
        if old.table.memory.is_some() && *self != before {
            return Err(vec![IN_MEMORY.into()]);
        }
        let was = |f: &Field| f.from.as_ref().and_then(|n| before.fields.iter().zip(&old.columns).find(|o| o.0.name == *n));
        let table = before.quoted();
        let mut s = Steps::default();
        let mut formulas = vec![];
        let (mut first, mut renamed, mut altered, mut added, mut defaults, mut last) = (vec![], vec![], vec![], vec![], vec![], vec![]);
        let now = |name: &str| self.fields.iter().find(|f| f.from.as_deref() == Some(name)).map(|f| f.name.clone());

        // Which columns the server converts. Everything that is made of them has to
        // step aside meanwhile.
        let mut touched: HashSet<String> = HashSet::new();
        for f in &self.fields {
            let Some((o, c)) = was(f) else {
                let add = format!("ALTER TABLE {table} ADD {};", Self::new_field(f));
                // Formulas come last, because they may use the others.
                if f.computed.trim().is_empty() {
                    added.push(add)
                } else {
                    formulas.push(apart(&add))
                }
                if !f.nullable && f.default.trim().is_empty() && !f.identity && f.computed.trim().is_empty() && !is_rowversion(&f.type_name)
                {
                    s.needs_no_rows.push(f.name.clone());
                }
                continue;
            };
            let special = c.generated.is_some() || c.column_set;
            if special && f != o {
                wrong.push(format!("{} is looked after by the server and cannot be changed here.", o.name));
                continue;
            }
            if o.computed.is_empty() != f.computed.trim().is_empty() {
                wrong.push(format!("{} cannot become computed, or stop being so. Delete it and add a new one.", o.name));
                continue;
            }
            if o.identity != f.identity {
                wrong.push(format!(
                    "{} is there already, so whether the server numbers it cannot be changed: that takes a new table and a copy of all rows.",
                    o.name
                ));
                continue;
            }
            if f.name != o.name {
                renamed.push(rename(&format!("{table}.{}", quote(&o.name)), &f.name, "COLUMN"));
                s.renames = true;
            }
            if !o.computed.is_empty() {
                if f.computed.trim() != o.computed {
                    let persisted = if c.persisted { " PERSISTED" } else { "" };
                    altered.push(format!("ALTER TABLE {table} DROP COLUMN {};", quote(&f.name)));
                    formulas.push(apart(&format!("ALTER TABLE {table} ADD {} AS ({}){persisted};", quote(&f.name), f.computed.trim())));
                }
                continue;
            }
            let converts = !same_type(&o.type_name, &f.type_name);
            let changes = converts || o.nullable != f.nullable;
            if c.encrypted.is_some() && (changes || f.default.trim() != o.default) {
                wrong.push(format!("{} is encrypted. Only a program that has its key can convert it.", o.name));
                continue;
            }
            if changes {
                touched.insert(o.name.clone());
                if converts {
                    s.converted.push((o.name.clone(), o.type_name.clone(), f.type_name.trim().into()));
                }
                if o.nullable && !f.nullable {
                    s.not_null.push(o.name.clone());
                }
                // Whatever is not said here again, the server forgets: an ordinary
                // looking change would show what a mask hides.
                let collation = c.collation.as_ref().filter(|_| is_text(&f.type_name)).map(|n| format!(" COLLATE {n}")).unwrap_or_default();
                let sparse = if c.sparse && f.nullable { " SPARSE" } else { "" };
                let null = if f.nullable { "NULL" } else { "NOT NULL" };
                altered.push(format!(
                    "ALTER TABLE {table} ALTER COLUMN {} {}{collation}{sparse} {null};",
                    quote(&f.name),
                    f.type_name.trim()
                ));
                if let Some(mask) = &c.mask {
                    altered.push(format!("ALTER TABLE {table} ALTER COLUMN {} ADD MASKED WITH (FUNCTION = '{mask}');", quote(&f.name)));
                }
            }
            let had = c.default.as_ref();
            let same_default = f.default.trim() == o.default;
            if had.is_some() && (changes || !same_default) {
                first.push(drop_default(&table, &o.name, had.map_or("", |d| d.name.as_str())));
            }
            if !f.default.trim().is_empty() && (changes && had.is_some() || !same_default) {
                // A name that somebody gave stays.
                let name = had.map(|d| d.name.as_str()).filter(|n| !n.is_empty()).map(|n| format!("CONSTRAINT {} ", quote(n)));
                defaults.push(format!(
                    "ALTER TABLE {table} ADD {}DEFAULT {} FOR {};",
                    name.unwrap_or_default(),
                    f.default.trim(),
                    quote(&f.name)
                ));
            }
        }

        // Columns that are gone.
        for (o, c) in before.fields.iter().zip(&old.columns).filter(|o| now(&o.0.name).is_none()) {
            if c.generated.is_some() || c.column_set {
                wrong.push(format!("{} is looked after by the server and cannot be deleted here.", o.name));
                continue;
            }
            // Others are named by what still wants the column.
            if let Some(i) = old.indexes.iter().find(|i| i.columnstore && uses(i, &o.name)) {
                wrong.push(format!("{} is a part of the index {}, which has to be deleted with a script first.", o.name, i.name));
                continue;
            }
            if let Some(d) = &c.default {
                first.push(drop_default(&table, &o.name, &d.name));
            }
            first.push(format!("ALTER TABLE {table} DROP COLUMN {};", quote(&o.name)));
            if o.computed.is_empty() {
                s.notes.push(Note { loses: true, text: format!("The column {} is deleted with everything in it.", o.name) });
            }
        }

        // The key, and indexes with a column that is converted.
        let old_key = old.indexes.iter().find(|i| i.kind == IndexKind::PrimaryKey);
        let mut key: Vec<(String, bool)> = vec![];
        // Those that stay keep their order.
        for (name, down) in old_key.iter().flat_map(|k| &k.keys) {
            key.extend(self.fields.iter().find(|f| f.key && f.from.as_ref() == Some(name)).map(|f| (f.name.clone(), *down)));
        }
        for f in self.fields.iter().filter(|f| f.key) {
            if !key.iter().any(|k| k.0 == f.name) {
                key.push((f.name.clone(), false));
            }
        }
        let map = |n: &String| now(n).unwrap_or_else(|| n.clone());
        let (mut drops, mut clustered_again, mut remade) = (vec![], false, HashSet::new());
        // Names that indexes have from now on.
        let mut called: Vec<(&Index, String)> = vec![];
        for i in &old.indexes {
            let is_key = i.kind == IndexKind::PrimaryKey;
            // As it would be if only columns were renamed.
            let mut same = i.clone();
            same.keys = i.keys.iter().map(|(n, d)| (map(n), *d)).collect();
            same.included = i.included.iter().map(map).collect();
            same.store_order = i.store_order.iter().map(map).collect();
            let mut new = same.clone();
            if is_key {
                new.keys = key.clone();
            } else if !i.columnstore {
                match self.indexes.iter().find(|p| p.from.as_deref() == Some(&i.name)) {
                    Some(p) => new = self.index(p, Some(&same), &mut wrong),
                    None => new.keys.clear(),
                }
            }
            let gone = new.keys.is_empty() && !i.columnstore;
            let renamed_only = {
                let mut n = new.clone();
                (n.name, n.unnamed) = (same.name.clone(), same.unnamed);
                n == same
            };
            if !gone {
                called.push((i, new.name.clone()));
            }
            if renamed_only && !touched.iter().any(|t| uses(i, t)) {
                if new.name != i.name {
                    let what = if i.kind == IndexKind::Index {
                        format!("{table}.{}", quote(&i.name))
                    } else {
                        format!("{}.{}", quote(&old.schema), quote(&i.name))
                    };
                    last.push(rename(&what, &new.name, if i.kind == IndexKind::Index { "INDEX" } else { "OBJECT" }));
                }
                continue;
            }
            drops.push(match i.kind {
                IndexKind::Index => format!("DROP INDEX {} ON {table};", quote(&i.name)),
                _ => format!("ALTER TABLE {table} DROP CONSTRAINT {};", quote(&i.name)),
            });
            clustered_again |= i.clustered;
            remade.insert(&i.name);
            if gone {
                s.notes
                    .push(Note { loses: false, text: format!("{} {} is deleted.", if is_key { "The key" } else { "The index" }, i.name) });
            } else {
                let again = old.create_again(&new);
                last.push(if new.filter.is_some() { apart(&again) } else { again });
                // This would be gone with the old one.
                let level = if i.kind == IndexKind::Index { "INDEX" } else { "CONSTRAINT" };
                for p in old.properties.iter().filter(|p| p.level.as_ref().is_some_and(|l| l.0 == level && l.1 == i.name)) {
                    if let Some(value) = &p.value {
                        last.push(property(&p.name, value, &[("SCHEMA", &old.schema), ("TABLE", &old.name), (level, &new.name)]));
                    }
                }
                s.notes.push(Note {
                    loses: false,
                    text: format!("The index {} is made again, which takes a while for a large table.", new.name),
                });
            }
        }
        if old_key.is_none() && !key.is_empty() {
            let clustered = if old.indexes.iter().any(|i| i.clustered) { "NONCLUSTERED" } else { "CLUSTERED" };
            clustered_again |= clustered == "CLUSTERED";
            let list: Vec<String> = key.iter().map(|k| quote(&k.0)).collect();
            let name = quote(&format!("PK_{}", self.name.trim()));
            last.push(format!("ALTER TABLE {table} ADD CONSTRAINT {name} PRIMARY KEY {clustered} ({});", list.join(", ")));
        }
        // One that was switched off is on again when it is made anew, and also when
        // the clustered one is: the server then rebuilds all others.
        for i in old.indexes.iter().filter(|i| i.disabled && (clustered_again || remade.contains(&i.name))) {
            if let Some((_, name)) = called.iter().find(|c| c.0.name == i.name) {
                last.push(format!("ALTER INDEX {} ON {table} DISABLE;", quote(name)));
            }
        }
        for p in self.indexes.iter().filter(|p| p.from.is_none()) {
            let mut new = self.index(p, None, &mut wrong);
            new.space = old.table.space.clone();
            let make = old.create_again(&new);
            last.push(if new.filter.is_some() { apart(&make) } else { make });
            s.notes.push(Note { loses: false, text: format!("Making the index {} takes a while for a large table.", new.name) });
        }

        // Checks and foreign keys step aside for the columns they are about, and are
        // put back as they were.
        let mut aside = vec![];
        let drop = |name: &str| format!("ALTER TABLE {table} DROP CONSTRAINT {};", quote(name));
        let described = |from: &str, to: &str| -> Vec<String> {
            let mine = old.properties.iter().filter(|p| p.level.as_ref().is_some_and(|l| l.0 == "CONSTRAINT" && l.1 == from));
            let one = |v: &String, n: &str| property(n, v, &[("SCHEMA", &old.schema), ("TABLE", &old.name), ("CONSTRAINT", to)]);
            mine.filter_map(|p| p.value.as_ref().map(|v| one(v, &p.name))).collect()
        };
        for c in &old.checks {
            let Some(p) = self.checks.iter().find(|p| p.from.as_deref() == Some(&c.name)) else {
                aside.push(drop(&c.name));
                s.notes.push(Note { loses: false, text: format!("The check {} is deleted.", c.name) });
                continue;
            };
            let new = new_check(p, Some(c), &mut wrong);
            if new.text == c.text && !touched.iter().any(|t| mentions(&c.text, t)) {
                if new.name != c.name {
                    last.push(rename(&format!("{}.{}", quote(&old.schema), quote(&c.name)), &new.name, "OBJECT"));
                }
                continue;
            }
            aside.push(drop(&c.name));
            last.extend(add_check(&table, &new).iter().map(|s| apart(s)));
            last.extend(described(&c.name, &new.name));
        }
        for p in self.checks.iter().filter(|p| p.from.is_none()) {
            last.extend(add_check(&table, &new_check(p, None, &mut wrong)).iter().map(|s| apart(s)));
        }
        for f in &old.foreign_keys {
            let Some(p) = self.foreign_keys.iter().find(|p| p.from.as_deref() == Some(&f.name)) else {
                aside.push(drop(&f.name));
                s.notes.push(Note { loses: false, text: format!("The foreign key {} is deleted.", f.name) });
                continue;
            };
            let mut same = f.clone();
            same.columns = f.columns.iter().map(map).collect();
            let mut new = self.foreign_key(p, Some(&same), &mut wrong);
            let only_name = {
                let mut n = new.clone();
                (n.name, n.unnamed) = (same.name.clone(), same.unnamed);
                n == same
            };
            if only_name && !touched.iter().any(|t| f.columns.contains(t)) {
                if new.name != f.name {
                    last.push(rename(&format!("{}.{}", quote(&old.schema), quote(&f.name)), &new.name, "OBJECT"));
                }
                continue;
            }
            // Another rule has to hold for the rows that are there.
            if !only_name && !new.state.disabled {
                new.state.not_trusted = false;
            }
            aside.push(drop(&f.name));
            last.push(foreign_key(&table, &new));
            if new.state.disabled {
                last.push(format!("ALTER TABLE {table} NOCHECK CONSTRAINT {};", quote(&new.name)));
            }
            last.extend(described(&f.name, &new.name));
        }
        for p in self.foreign_keys.iter().filter(|p| p.from.is_none()) {
            last.push(foreign_key(&table, &self.foreign_key(p, None, &mut wrong)));
        }
        let names =
            called.iter().map(|c| c.1.clone()).chain(self.indexes.iter().filter(|p| p.from.is_none()).map(|p| p.name.trim().to_string()));
        let mut seen = HashSet::new();
        for n in names.filter(|n| !n.is_empty()) {
            if !seen.insert(n.to_lowercase()) {
                wrong.push(format!("There are two indexes {n}."));
            }
        }
        // A clustered index goes last and comes first: the others are built on it.
        drops.reverse();
        if self.name.trim() != old.name {
            last.push(rename(&table, self.name.trim(), "OBJECT"));
            s.renames = true;
        }
        if !wrong.is_empty() {
            return Err(wrong);
        }
        if !s.converted.is_empty() || !s.not_null.is_empty() {
            let text = "The table is locked while its rows are converted. That takes a while if there are many.";
            s.notes.push(Note { loses: false, text: text.into() });
        }
        let all: Vec<String> = [aside, drops, first, renamed, altered, added, formulas, defaults, last].concat();
        if !all.is_empty() {
            s.script = wrap(&all);
        }
        Ok(s)
    }
}

/// The server does not change such a table in a transaction. Without one, a change that
/// fails halfway would stay half done.
const IN_MEMORY: &str = "This table is memory-optimized. The server changes such a table only step by step, without a way back if a later step fails, so it cannot be changed here. Use ALTER TABLE in a query.";

/// All of it or nothing. A failing `sp_rename` does not end a batch by itself.
pub(crate) fn wrap(steps: &[String]) -> String {
    let renames = steps.iter().any(|s| s.contains("@failed"));
    let declare = if renames { "DECLARE @failed int;\n" } else { "" };
    format!("SET XACT_ABORT ON;\nSET LOCK_TIMEOUT 10000;\n{declare}BEGIN TRANSACTION;\n{}\nCOMMIT;\n", steps.join("\n"))
}

fn rename(what: &str, to: &str, kind: &str) -> String {
    format!(
        "EXEC @failed = sys.sp_rename {}, {}, N'{kind}';\nIF @failed <> 0 THROW 50000, 'The name could not be changed.', 1;",
        text_literal(what),
        text_literal(to)
    )
}

/// The server looks up the columns in a formula when it reads the batch, before
/// anything in it has run. So a formula gets a batch of its own.
pub(crate) fn apart(sql: &str) -> String {
    format!("EXEC({});", text_literal(sql))
}

/// A name that the server made up has to be looked up.
fn drop_default(table: &str, column: &str, name: &str) -> String {
    if !name.is_empty() {
        return format!("ALTER TABLE {table} DROP CONSTRAINT {};", quote(name));
    }
    let find = format!(
        "SELECT @sql = N'ALTER TABLE ' + {} + N' DROP CONSTRAINT ' + QUOTENAME(d.name) FROM sys.default_constraints d \
         JOIN sys.columns c ON c.object_id = d.parent_object_id AND c.column_id = d.parent_column_id \
         WHERE d.parent_object_id = OBJECT_ID({}) AND c.name = {}; EXEC(@sql);",
        text_literal(table),
        text_literal(table),
        text_literal(column)
    );
    // Also apart, so that the variable can be there more than once.
    apart(&format!("DECLARE @sql nvarchar(max); {find}"))
}

fn new_check(p: &CheckPart, old: Option<&Check>, wrong: &mut Vec<String>) -> Check {
    let (name, text) = (p.name.trim(), p.text.trim());
    if !is_expression(text) {
        let who = if name.is_empty() { "A check".into() } else { format!("The check {name}") };
        wrong.push(format!("{who} needs one condition, such as Total >= 0."));
    }
    match old {
        Some(c) if c.text == text => Check { name: name.into(), unnamed: c.unnamed && c.name == name, ..c.clone() },
        // Another rule has to hold for the rows that are there.
        _ => {
            let state = old.map(|c| ConstraintState { not_trusted: c.state.disabled, ..c.state }).unwrap_or_default();
            Check {
                name: name.into(),
                unnamed: name.is_empty() || old.is_some_and(|c| c.unnamed && c.name == name),
                text: format!("({text})"),
                state,
            }
        }
    }
}

/// Whether a formula names a column. Rather once too often: then it is only made
/// again.
fn mentions(text: &str, column: &str) -> bool {
    lex(text)
        .iter()
        .any(|k| matches!(k.kind, Token::Word | Token::Quoted) && unquoted(k.text(text)).to_lowercase() == column.to_lowercase())
}

fn unquoted(t: &str) -> String {
    match t.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        Some(t) => t.replace("]]", "]"),
        None => t.strip_prefix('"').and_then(|t| t.strip_suffix('"')).map_or_else(|| t.into(), |t| t.replace("\"\"", "\"")),
    }
}

/// A name as people write it: in brackets only where it needs them.
fn plain(name: &str) -> String {
    let t = lex(name);
    let simple = matches!(t.as_slice(), [one] if one.kind == Token::Word) && !["ASC", "DESC"].iter().any(|w| w.eq_ignore_ascii_case(name));
    if simple { name.into() } else { quote(name) }
}

fn plain_list(names: &[String]) -> String {
    names.iter().map(|n| plain(n)).collect::<Vec<_>>().join(", ")
}

/// `Name, [City] DESC` as names, and whether each goes down.
fn column_list(list: &str) -> Option<Vec<(String, bool)>> {
    let tokens = lex(list);
    let one = |part: &[tsql::Token]| match part {
        [n] if matches!(n.kind, Token::Word | Token::Quoted) => Some((unquoted(n.text(list)), false)),
        [n, way] if matches!(n.kind, Token::Word | Token::Quoted) && way.kind == Token::Word => {
            match way.text(list).to_uppercase().as_str() {
                "DESC" => Some((unquoted(n.text(list)), true)),
                "ASC" => Some((unquoted(n.text(list)), false)),
                _ => None,
            }
        }
        _ => None,
    };
    if tokens.is_empty() { Some(vec![]) } else { tokens.split(|k| k.kind == Token::Comma).map(one).collect() }
}

/// The parts of `dbo.[a table]`, or nothing if it is no name.
fn name_parts(name: &str) -> Vec<String> {
    let tokens = lex(name);
    let ok = tokens
        .iter()
        .enumerate()
        .all(|(i, k)| if i % 2 == 0 { matches!(k.kind, Token::Word | Token::Quoted) } else { k.kind == Token::Dot });
    if ok && tokens.len() % 2 == 1 { tokens.iter().step_by(2).map(|k| unquoted(k.text(name))).collect() } else { vec![] }
}

fn uses(i: &Index, column: &str) -> bool {
    i.keys.iter().any(|k| k.0 == column) || i.included.iter().chain(&i.store_order).any(|c| c == column)
}

/// The same type in other words, such as `Decimal(18,2)`.
pub(crate) fn same_type(a: &str, b: &str) -> bool {
    let plain = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    plain(a) == plain(b)
}

fn first_word(t: &str) -> String {
    t.trim().split(|c: char| !c.is_alphanumeric()).next().unwrap_or("").to_lowercase()
}

fn is_text(t: &str) -> bool {
    matches!(first_word(t).as_str(), "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext")
}

fn is_rowversion(t: &str) -> bool {
    matches!(first_word(t).as_str(), "rowversion" | "timestamp")
}

/// A name with at most two parts, and numbers or `max` in brackets.
fn is_type(t: &str) -> bool {
    let tokens = lex(t);
    let kinds: Vec<Token> = tokens.iter().map(|k| k.kind).collect();
    let name = kinds.iter().take_while(|k| **k != Token::Open).count();
    let name_ok = match &kinds[..name] {
        [Token::Word | Token::Quoted] | [Token::Word | Token::Quoted, Token::Dot, Token::Word | Token::Quoted] => true,
        _ => first_word(t) == "double" && name == 2,
    };
    let rest = &kinds[name..];
    let inside_ok = rest.is_empty()
        || rest.first() == Some(&Token::Open)
            && rest.last() == Some(&Token::Close)
            && rest.len() > 2
            // A collection of XML schemas has a name of two parts.
            && rest[1..rest.len() - 1].iter().all(|k| matches!(k, Token::Number | Token::Comma | Token::Word | Token::Quoted | Token::Dot));
    name_ok && inside_ok
}

/// One expression, so that nothing can hide behind it.
fn is_expression(t: &str) -> bool {
    const NOT_HERE: &[&str] = &[
        "ALTER",
        "BACKUP",
        "BEGIN",
        "COMMIT",
        "CREATE",
        "DECLARE",
        "DELETE",
        "DROP",
        "EXEC",
        "EXECUTE",
        "GRANT",
        "INSERT",
        "KILL",
        "MERGE",
        "RESTORE",
        "REVOKE",
        "ROLLBACK",
        "SELECT",
        "SET",
        "SHUTDOWN",
        "TRUNCATE",
        "UPDATE",
        "USE",
        "CONSTRAINT",
    ];
    let mut open = 0i32;
    for k in lex(t) {
        match k.kind {
            Token::Open => open += 1,
            Token::Close => open -= 1,
            Token::Semicolon | Token::Go | Token::Comment => return false,
            // A comma outside of brackets would begin another column.
            Token::Comma if open == 0 => return false,
            Token::Word if NOT_HERE.iter().any(|w| w.eq_ignore_ascii_case(k.text(t))) => return false,
            Token::String | Token::Quoted => {
                let text = k.text(t);
                let end = if text.starts_with('[') {
                    ']'
                } else if text.ends_with('"') {
                    '"'
                } else {
                    '\''
                };
                if text.len() < 2 || !text.ends_with(end) {
                    return false;
                }
            }
            _ => {}
        }
        if open < 0 {
            return false;
        }
    }
    open == 0 && !t.trim().is_empty()
}

impl Server {
    /// Looks at the rows for what the changes would do to them, and adds that to
    /// the notes. What cannot work is an error.
    pub async fn check_design(&self, database: &str, id: i32, old: &Details, steps: &mut Steps) -> Result<(), String> {
        let table = format!("{}.{}", quote(&old.schema), quote(&old.name));
        let failed = |e: Error| e.to_string();
        let mut lease = self.lease(database).await.map_err(failed)?;
        // Counting may wait for somebody, but not for long.
        let mut count = async |sql: String| -> Result<i64, Error> {
            let t = lease.query(&sql).await?;
            Ok(t.first().and_then(Table::first).map_or(0, |r| r.number("n")))
        };
        if !steps.needs_no_rows.is_empty() {
            let any = count(format!("SELECT CASE WHEN EXISTS (SELECT 1 FROM {table}) THEN 1 ELSE 0 END AS n")).await.map_err(failed)?;
            if any > 0 {
                let which = steps.needs_no_rows.join(", ");
                return Err(format!("The table has rows, which need a value in {which}. Give it a default, or allow NULL."));
            }
        }
        for c in &steps.not_null {
            let n = count(format!("SELECT COUNT_BIG(*) AS n FROM {table} WHERE {} IS NULL", quote(c))).await.map_err(failed)?;
            if n > 0 {
                return Err(format!("{c} is NULL in {n} {}, so it has to stay allowed until they have a value.", rows(n)));
            }
        }
        for (name, from, to) in &steps.converted {
            // There and back: whatever is not the same then would change.
            let c = quote(name);
            let there = format!("TRY_CONVERT({to}, {c})");
            let sql = format!(
                "SELECT COUNT_BIG(*) AS n FROM {table} WHERE {c} IS NOT NULL AND ({there} IS NULL \
                 OR CONVERT(varbinary(max), TRY_CONVERT({from}, {there})) <> CONVERT(varbinary(max), {c}))"
            );
            match count(sql).await {
                Ok(0) => {}
                Ok(n) => steps.notes.insert(
                    0,
                    Note { loses: true, text: format!("{name} loses something in {n} {} when it becomes {to}, or does not fit.", rows(n)) },
                ),
                Err(Error::Server(m)) => {
                    let why = m.first().map(|m| m.text.clone()).unwrap_or_default();
                    steps
                        .notes
                        .insert(0, Note { loses: true, text: format!("It is not known whether {name} keeps its values as {to}: {why}") });
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        if steps.renames {
            let (t, all) = lease.dependencies(USED_BY, Some(id)).await.map_err(failed)?;
            let names: Vec<String> = t.iter().flat_map(Table::rows).map(|r| r.text("name")).collect();
            let text = if names.is_empty() {
                "Programs that use the old name have to be changed.".into()
            } else {
                format!("The old name may be used in {}. They are not changed, and neither are programs.", names.join(", "))
            };
            let text = if all { text } else { text + " This login may not see everything that uses it." };
            steps.notes.push(Note { loses: false, text });
        }
        Ok(())
    }

    /// The number of an object that was just made.
    pub async fn object_id(&self, database: &str, quoted: &str) -> Result<Option<i32>, Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query(&format!("SELECT OBJECT_ID({}) AS id", text_literal(quoted))).await?;
        Ok(t.first().and_then(Table::first).and_then(|r| r.maybe("id")).and_then(|i| i.parse().ok()))
    }

    /// Carries out the changes, unless the table is not what they were made for.
    pub async fn apply_design(&self, database: &str, of: Option<(i32, &Details)>, steps: &Steps) -> Result<(), Error> {
        if let Some((id, old)) = of
            && self.details(database, id).await? != *old
        {
            return Err(Error::Connection("Somebody else has changed this table meanwhile. Nothing was done. Open it again.".into()));
        }
        self.run_batches(database, &steps.script, &Work::default()).await
    }
}

fn rows(n: i64) -> &'static str {
    if n == 1 { "row" } else { "rows" }
}

const USED_BY: &str = "\
SELECT DISTINCT TOP (12) ISNULL(OBJECT_SCHEMA_NAME(d.referencing_id) + '.', '') + OBJECT_NAME(d.referencing_id) AS name \
FROM sys.sql_expression_dependencies d WHERE d.referenced_id = @id AND d.referencing_id <> @id AND OBJECT_NAME(d.referencing_id) IS NOT NULL ORDER BY 1;";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_and_expressions_are_no_place_to_hide() {
        for t in ["int", "nvarchar(50)", "decimal(18, 2)", "[dbo].[Phone]", "varchar(max)", "xml(DOCUMENT [dbo].[S])", "double precision"] {
            assert!(is_type(t), "{t}");
        }
        for t in ["", "int NULL", "int); DROP TABLE x --", "int(", "int, b int", "()", "int()", "varchar(50) COLLATE x"] {
            assert!(!is_type(t), "{t}");
        }
        for e in ["0", "((1))", "N'it''s, ok'", "GETDATE()", "[a] + COALESCE(b, 1)", "NEXT VALUE FOR dbo.S"] {
            assert!(is_expression(e), "{e}");
        }
        for e in ["", "1, b int", "1); DROP TABLE x", "1; SELECT 2", "(1", "1)", "1 -- x", "'x", "(SELECT 1)", "1 CONSTRAINT x"] {
            assert!(!is_expression(e), "{e}");
        }
        assert!(same_type("decimal(18, 2)", "Decimal(18,2)") && !same_type("int", "bigint"));
    }

    fn field(name: &str, type_name: &str) -> Field {
        Field { name: name.into(), type_name: type_name.into(), nullable: true, ..Default::default() }
    }

    #[test]
    fn lists_and_names_are_read_as_written() {
        let l = |t: &str| column_list(t);
        assert_eq!(l("Name, [a, b]] c] desc,Id ASC"), Some(vec![("Name".into(), false), ("a, b] c".into(), true), ("Id".into(), false)]));
        assert_eq!(l(" "), Some(vec![]));
        for bad in ["a b", "a,,b", "a,", "a); DROP TABLE x", "1", "a.b"] {
            assert_eq!(l(bad), None, "{bad}");
        }
        assert_eq!(name_parts("dbo.[a.b]"), ["dbo", "a.b"]);
        assert!(name_parts("dbo.").is_empty() && name_parts("a b").is_empty() && name_parts("").is_empty());
        assert_eq!((plain("Name").as_str(), plain("a b").as_str(), plain("desc").as_str()), ("Name", "[a b]", "[desc]"));
        assert!(mentions("([Amount]>(0))", "amount") && !mentions("(N'Amount'>(0))", "Amount"));
    }

    #[test]
    fn mistakes_are_named_and_nothing_is_nothing() {
        let d = Design {
            schema: "dbo".into(),
            name: " ".into(),
            fields: vec![
                field("a", "int"),
                field("A", ""),
                field("", "int"),
                Field { key: true, ..field("k", "int") },
                Field { identity: true, ..field("i", "int") },
            ],
            ..Default::default()
        };
        let wrong = d.create().unwrap_err().join("\n");
        for want in
            ["table needs a name", "two columns A", "A needs a type", "Column 3 needs a name", "k is a part of the key", "i is numbered"]
        {
            assert!(wrong.contains(want), "{want} is not in {wrong}");
        }
        let old = Details {
            schema: "dbo".into(),
            name: "T".into(),
            columns: vec![Column { name: "a".into(), type_name: "int".into(), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(Design::of(&old).changes(&old), Ok(Steps::default()));
        let mut d = Design::of(&old);
        d.fields[0].identity = true;
        assert!(d.changes(&old).unwrap_err()[0].contains("copy of all rows"));
    }
}
