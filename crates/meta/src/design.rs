//! Changes to a table, as statements that change it in place.
//!
//! A table is never made anew behind anybody's back. What the server can only do
//! by copying all rows is refused, and the reason is given.

use crate::backup::Work;
use crate::details::{Column, Details, Index, IndexKind};
use crate::rows::{Table, quote, text_literal};
use crate::script::property;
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

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Design {
    pub schema: String,
    pub name: String,
    pub fields: Vec<Field>,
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
    needs_no_rows: Vec<String>,
    /// Columns that cannot be NULL any more: the name now.
    not_null: Vec<String>,
    renames: bool,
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
        Self { schema: d.schema.clone(), name: d.name.clone(), fields: d.columns.iter().map(one).collect() }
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
        let mut lines: Vec<String> = self.fields.iter().map(Self::new_field).collect();
        let key: Vec<String> = self.fields.iter().filter(|f| f.key).map(|f| quote(&f.name)).collect();
        if !key.is_empty() {
            lines.push(format!("CONSTRAINT {} PRIMARY KEY CLUSTERED ({})", quote(&format!("PK_{}", self.name)), key.join(", ")));
        }
        let script = wrap(&[format!("CREATE TABLE {} (\n    {}\n);", self.quoted(), lines.join(",\n    "))]);
        Ok(Steps { script, ..Default::default() })
    }

    /// How to get from the table as it is to this one.
    pub fn changes(&self, old: &Details) -> Result<Steps, Vec<String>> {
        let mut wrong = self.mistakes();
        let before = Self::of(old);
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
            let has = |i: &&Index| i.kind != IndexKind::PrimaryKey && uses(i, &o.name);
            if let Some(i) = old.indexes.iter().find(has) {
                wrong.push(format!("{} is a part of the index {}. Drop that first.", o.name, i.name));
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
        let kept: Vec<(String, bool)> = old_key.iter().flat_map(|k| &k.keys).map(|(n, down)| (map(n), *down)).collect();
        let (mut drops, mut clustered_again, mut remade) = (vec![], false, HashSet::new());
        for i in &old.indexes {
            let is_key = i.kind == IndexKind::PrimaryKey;
            let again = touched.iter().any(|t| uses(i, t));
            if !(again || is_key && key != kept) {
                continue;
            }
            drops.push(match i.kind {
                IndexKind::Index => format!("DROP INDEX {} ON {table};", quote(&i.name)),
                _ => format!("ALTER TABLE {table} DROP CONSTRAINT {};", quote(&i.name)),
            });
            clustered_again |= i.clustered;
            remade.insert(&i.name);
            let mut new = i.clone();
            new.keys = if is_key { key.clone() } else { i.keys.iter().map(|(n, d)| (map(n), *d)).collect() };
            new.included = i.included.iter().map(map).collect();
            new.store_order = i.store_order.iter().map(map).collect();
            if !new.keys.is_empty() || i.columnstore {
                let again = old.create_again(&new);
                last.push(if i.filter.is_some() { apart(&again) } else { again });
                // This would be gone with the old one.
                let level = if i.kind == IndexKind::Index { "INDEX" } else { "CONSTRAINT" };
                for p in old.properties.iter().filter(|p| p.level.as_ref().is_some_and(|l| l.0 == level && l.1 == i.name)) {
                    if let Some(value) = &p.value {
                        last.push(property(&p.name, value, &[("SCHEMA", &old.schema), ("TABLE", &old.name), (level, &i.name)]));
                    }
                }
                s.notes.push(Note {
                    loses: false,
                    text: format!("The index {} is made again, which takes a while for a large table.", i.name),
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
            if i.kind != IndexKind::PrimaryKey || !key.is_empty() {
                last.push(format!("ALTER INDEX {} ON {table} DISABLE;", quote(&i.name)));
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
        let all: Vec<String> = [drops, first, renamed, altered, added, formulas, defaults, last].concat();
        if !all.is_empty() {
            s.script = wrap(&all);
        }
        Ok(s)
    }
}

/// All of it or nothing. A failing `sp_rename` does not end a batch by itself.
fn wrap(steps: &[String]) -> String {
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
fn apart(sql: &str) -> String {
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

fn uses(i: &Index, column: &str) -> bool {
    i.keys.iter().any(|k| k.0 == column) || i.included.iter().chain(&i.store_order).any(|c| c == column)
}

/// The same type in other words, such as `Decimal(18,2)`.
fn same_type(a: &str, b: &str) -> bool {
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
            let t = lease.query_object(USED_BY, id).await.map_err(failed)?;
            let names: Vec<String> = t.iter().flat_map(Table::rows).map(|r| r.text("name")).collect();
            let text = if names.is_empty() {
                "Programs that use the old name have to be changed.".into()
            } else {
                format!("The old name may be used in {}. They are not changed, and neither are programs.", names.join(", "))
            };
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
