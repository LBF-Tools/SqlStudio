//! What is known about a table before its rows are edited.

use crate::value;
use meta::quote;
use results::{Column, ResultSet};
use std::sync::Arc;
use tds::{Cancel, Connection, Error, Event, Options};
use tsql::Kind;

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Table {
    /// `dbo.Orders`
    pub title: String,
    /// `[dbo].[Orders]`
    pub name: String,
    pub fields: Vec<Field>,
    /// Columns that tell one row from every other. Empty if there are none, and
    /// then nothing can be edited.
    pub key: Vec<usize>,
    /// Triggers that will run too.
    pub triggers: Vec<String>,
    /// Tables whose rows go away or change along with a row deleted here.
    pub cascades: Vec<String>,
    /// Columns that are left out, because this login may not read them.
    pub unreadable: Vec<String>,
    pub may_insert: bool,
    pub may_delete: bool,
    /// Memory-optimized: the server keeps versions of its rows instead of locking them.
    pub in_memory: bool,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Field {
    pub name: String,
    pub nullable: bool,
    /// The server fills it in: identity, computed, rowversion and the like.
    pub automatic: bool,
    pub default: bool,
    /// Always Encrypted: only a program that has the key can write it.
    pub encrypted: bool,
    /// This login may change it in rows that are there.
    pub may_update: bool,
    collation: String,
}

/// Rows that were read for editing.
#[derive(Clone, Debug)]
pub struct Rows {
    pub set: Arc<ResultSet>,
    /// As many as were asked for, so there may be more.
    pub full: bool,
}

impl Table {
    /// Reads what there is to know about a table, and its rows.
    ///
    /// # Errors
    /// When the server refuses, the table is gone or the filter is no condition.
    pub async fn load(options: &Options, database: &str, id: i32, filter: &str, most: u32, cancel: &Cancel) -> Result<(Self, Rows), Error> {
        let mut c = connect(options, database).await?;
        let work = async {
            let t = Self::ask(&mut c, id, cancel).await?;
            let rows = t.fetch(&mut c, filter, most, cancel).await?;
            Ok((t, rows))
        };
        let done = work.await;
        c.close().await;
        done
    }

    async fn ask(c: &mut Connection, id: i32, cancel: &Cancel) -> Result<Self, Error> {
        // With a parameter the server keeps the plan for the next table.
        let sql = format!("EXEC sys.sp_executesql N'{}', N'@id int', @id = {id}", Self::query().replace('\'', "''"));
        let sets = sets(c.run_quietly(&sql, cancel).await?);
        let [name, columns, keys, triggers, cascades] = sets.as_slice() else {
            return Err(Error::Connection("The server did not describe the table.".into()));
        };
        let rows = |s: &ResultSet| -> Vec<Vec<String>> {
            let text = |r, c| s.full_text(r, c).ok().flatten().unwrap_or_default();
            (0..s.rows()).map(|r| (0..s.columns().len()).map(|c| text(r, c)).collect()).collect()
        };
        let first = |s: &ResultSet| rows(s).into_iter().filter_map(|r| r.into_iter().next()).collect::<Vec<_>>();
        let Some([schema, table, inserts, deletes, memory]) = rows(name).into_iter().next().and_then(|r| <[String; 5]>::try_from(r).ok())
        else {
            return Err(Error::Connection("The table is not there any more, or you may not see it.".into()));
        };
        let yes = |t: &str| t == "1";
        let (columns, hidden): (Vec<_>, Vec<_>) = rows(columns).into_iter().partition(|r| yes(&r[6]));
        let fields = columns
            .into_iter()
            .map(|r| Field {
                nullable: yes(&r[1]),
                automatic: yes(&r[2]),
                default: yes(&r[3]),
                collation: r[4].clone(),
                encrypted: yes(&r[5]),
                may_update: yes(&r[7]),
                name: r[0].clone(),
            })
            .collect::<Vec<_>>();
        // Each index is a run of rows: its number and the name of a column.
        let mut key: Vec<usize> = vec![];
        let keys = rows(keys);
        for index in keys.chunk_by(|a, b| a[0] == b[0]) {
            let places: Option<Vec<usize>> = index.iter().map(|r| fields.iter().position(|f| f.name == r[1] && !f.nullable)).collect();
            if let Some(p) = places {
                key = p;
                break;
            }
        }
        Ok(Self {
            title: format!("{schema}.{table}"),
            name: format!("{}.{}", quote(&schema), quote(&table)),
            fields,
            key,
            triggers: first(triggers),
            cascades: first(cascades),
            unreadable: hidden.into_iter().filter_map(|r| r.into_iter().next()).collect(),
            may_insert: yes(&inserts),
            may_delete: yes(&deletes),
            in_memory: yes(&memory),
        })
    }

    /// Asks about the table `@id`. For tests as well.
    #[doc(hidden)]
    pub fn query() -> String {
        TABLE.replace("$OLD", OLD).replace("$EXTRA", EXTRA)
    }

    /// Why nothing here can be edited, if that is so.
    pub fn read_only(&self) -> Option<&'static str> {
        if self.key.is_empty() {
            return Some(
                "This table has no primary key and no unique index without NULLs, or it is encrypted or hidden from you, so its rows cannot be told apart. They can only be read.",
            );
        }
        let nothing = !self.may_insert && !self.may_delete && !self.fields.iter().any(|f| f.may_update);
        nothing.then_some("This login may read this table, and change nothing in it.")
    }

    /// Why this login may not write a column, of a new row or of one that is there.
    pub fn forbidden(&self, column: usize, new: bool) -> Option<&'static str> {
        match new {
            true => (!self.may_insert).then_some("This login may not add rows to this table."),
            false => (!self.fields[column].may_update).then_some("This login may not change this column."),
        }
    }

    /// Why a column cannot be edited, if that is so.
    pub fn locked(&self, column: usize, c: &Column) -> Option<&'static str> {
        let f = &self.fields[column];
        let own = match () {
            () if f.encrypted => Some("This column is encrypted. Only a program that has its key can change it."),
            () if f.automatic => Some("The server fills in this column."),
            () => value::read_only(c),
        };
        self.read_only().or(own)
    }

    pub(crate) fn columns(&self) -> String {
        self.fields.iter().map(|f| quote(&f.name)).collect::<Vec<_>>().join(", ")
    }

    /// The query for the rows, in the order of their key.
    ///
    /// # Errors
    /// When the filter is more than a condition.
    pub fn select(&self, filter: &str, most: u32) -> Result<String, String> {
        is_condition(filter)?;
        let filter = if filter.trim().is_empty() { String::new() } else { format!("\nWHERE (\n{filter}\n)") };
        let key: Vec<String> = self.key.iter().map(|c| quote(&self.fields[*c].name)).collect();
        let order = if key.is_empty() { String::new() } else { format!("\nORDER BY {}", key.join(", ")) };
        Ok(format!("SELECT TOP ({most}) {}\nFROM {}{filter}{order};", self.columns(), self.name))
    }

    /// Reads rows for editing.
    ///
    /// # Errors
    /// When the server refuses, for example because of the filter.
    pub async fn read(&self, options: &Options, database: &str, filter: &str, most: u32, cancel: &Cancel) -> Result<Rows, Error> {
        let mut c = connect(options, database).await?;
        let rows = self.fetch(&mut c, filter, most, cancel).await;
        c.close().await;
        rows
    }

    async fn fetch(&self, c: &mut Connection, filter: &str, most: u32, cancel: &Cancel) -> Result<Rows, Error> {
        let sql = self.select(filter, most).map_err(Error::Connection)?;
        let set = sets(c.run_quietly(&sql, cancel).await?).pop().ok_or_else(|| Error::Connection("The server sent no rows.".into()))?;
        let full = set.rows() >= u64::from(most);
        Ok(Rows { set, full })
    }

    pub(crate) fn collation(&self, column: usize) -> &str {
        &self.fields[column].collation
    }
}

/// The name, the columns, the unique indexes with the best one first, the
/// triggers, and the tables that a deletion reaches. Asking for everything a
/// script needs would take the server most of a second the first time.
const TABLE: &str = "\
SELECT s.name, o.name, ISNULL(HAS_PERMS_BY_NAME(QUOTENAME(s.name) + '.' + QUOTENAME(o.name), 'OBJECT', 'INSERT'), 1), \
    ISNULL(HAS_PERMS_BY_NAME(QUOTENAME(s.name) + '.' + QUOTENAME(o.name), 'OBJECT', 'DELETE'), 1), \
    ISNULL(CONVERT(int, OBJECTPROPERTYEX(@id, 'TableIsMemoryOptimized')), 0)
FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id WHERE o.object_id = @id;
SELECT c.name, CAST(c.is_nullable AS int), CASE WHEN c.is_identity = 1 OR c.is_computed = 1 OR c.system_type_id = 189 OR c.is_column_set = 1 \
    OR COLUMNPROPERTY(c.object_id, c.name, 'GeneratedAlwaysType') > 0 THEN 1 ELSE 0 END, CASE WHEN c.default_object_id <> 0 THEN 1 ELSE 0 END, ISNULL(c.collation_name, ''), \
    CASE WHEN x.encrypted > 0 THEN 1 ELSE 0 END, ISNULL(HAS_PERMS_BY_NAME(n.name, 'OBJECT', 'SELECT', c.name, 'COLUMN'), 1), \
    ISNULL(HAS_PERMS_BY_NAME(n.name, 'OBJECT', 'UPDATE', c.name, 'COLUMN'), 1)
FROM sys.columns c CROSS JOIN $OLD CROSS APPLY $EXTRA x \
    CROSS JOIN (SELECT QUOTENAME(OBJECT_SCHEMA_NAME(@id)) + '.' + QUOTENAME(OBJECT_NAME(@id)) AS name) n WHERE c.object_id = @id AND x.graph = 0 ORDER BY c.column_id;
SELECT i.index_id, c.name FROM sys.indexes i JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id AND k.key_ordinal > 0 \
    JOIN sys.columns c ON c.object_id = k.object_id AND c.column_id = k.column_id CROSS JOIN $OLD CROSS APPLY $EXTRA x
WHERE i.object_id = @id AND i.is_unique = 1 AND x.graph = 0 AND NOT EXISTS (SELECT 1 FROM sys.index_columns m JOIN sys.columns c \
    ON c.object_id = m.object_id AND c.column_id = m.column_id CROSS APPLY $EXTRA y WHERE m.object_id = i.object_id AND m.index_id = i.index_id \
    AND m.key_ordinal > 0 AND y.encrypted > 0) AND i.has_filter = 0 AND i.is_disabled = 0 AND i.is_hypothetical = 0 AND i.type IN (1, 2, 7)
ORDER BY i.is_primary_key DESC, (SELECT COUNT(*) FROM sys.index_columns n WHERE n.object_id = i.object_id AND n.index_id = i.index_id AND n.key_ordinal > 0), i.index_id, k.key_ordinal;
SELECT t.name FROM sys.triggers t WHERE t.parent_id = @id AND t.is_disabled = 0 ORDER BY t.name;
SELECT s.name + '.' + t.name FROM sys.foreign_keys k JOIN sys.tables t ON t.object_id = k.parent_object_id JOIN sys.schemas s ON s.schema_id = t.schema_id
WHERE k.referenced_object_id = @id AND k.delete_referential_action <> 0 GROUP BY s.name, t.name ORDER BY 1;";

/// What older servers do not know about a column. A name that `sys.columns` lacks is
/// looked for further out, and found in `OLD`.
const OLD: &str = "(SELECT 0 AS encryption_type, 0 AS graph_type) old";
const EXTRA: &str = "(SELECT ISNULL(encryption_type, 0) AS encrypted, ISNULL(graph_type, 0) AS graph FROM sys.columns e \
    WHERE e.object_id = c.object_id AND e.column_id = c.column_id)";

/// A connection for one task, so that nothing left over from another one can
/// get in its way.
pub(crate) async fn connect(options: &Options, database: &str) -> Result<Connection, Error> {
    let mut o = options.clone();
    o.database = database.into();
    Connection::connect(&o, &Cancel::default(), |_| {}).await
}

pub(crate) fn sets(events: Vec<Event>) -> Vec<Arc<ResultSet>> {
    events.into_iter().filter_map(|e| if let Event::Results(s) = e { Some(s) } else { None }).collect()
}

/// Makes sure that a filter is one condition. It becomes part of a query, and
/// something like `1 = 1); DELETE ...` would run without anybody seeing it.
fn is_condition(filter: &str) -> Result<(), String> {
    const NOT_HERE: &[&str] = &[
        "INSERT",
        "UPDATE",
        "DELETE",
        "MERGE",
        "EXEC",
        "EXECUTE",
        "DROP",
        "ALTER",
        "CREATE",
        "TRUNCATE",
        "INTO",
        "GRANT",
        "DENY",
        "REVOKE",
        "BACKUP",
        "RESTORE",
        "DBCC",
        "SHUTDOWN",
        "KILL",
        "WAITFOR",
        "DECLARE",
        "SET",
        "USE",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "SAVE",
        "PRINT",
        "RAISERROR",
        "THROW",
        "OPENQUERY",
        "OPENROWSET",
        "OPENDATASOURCE",
        "ORDER",
        "RECONFIGURE",
        "CHECKPOINT",
        "REVERT",
        "BULK",
    ];
    let mut depth = 0i32;
    let tokens = tsql::lex(filter);
    for (i, t) in tokens.iter().enumerate() {
        let after_dot = i > 0 && tokens[i - 1].kind == Kind::Dot;
        match t.kind {
            Kind::Open => depth += 1,
            Kind::Close => depth -= 1,
            Kind::Semicolon | Kind::Go => return Err("The filter is a single condition, such as Total > 100.".into()),
            Kind::Word if !after_dot && NOT_HERE.iter().any(|w| w.eq_ignore_ascii_case(t.text(filter))) => {
                return Err(format!("{} has no place in a filter. It is a condition, such as Total > 100.", t.text(filter).to_uppercase()));
            }
            _ => {}
        }
        if depth < 0 {
            break;
        }
    }
    if depth == 0 { Ok(()) } else { Err("The brackets in the filter do not match.".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_is_only_a_condition() {
        for ok in [
            "",
            "Id = 5",
            "Name LIKE N'%;%' AND (Id > 1 OR Id IN (SELECT o.Id FROM dbo.Orders o))",
            "[Update] = 1",
            "t.[drop] = 1 -- DELETE",
            "Note = 'DROP TABLE x'",
            "CASE WHEN Id = 1 THEN 1 ELSE 0 END = 1",
        ] {
            assert_eq!(is_condition(ok), Ok(()), "{ok}");
        }
        for bad in [
            "1 = 1); DELETE FROM dbo.Orders; --",
            "1 = 1) DELETE dbo.Orders WHERE (1 = 1",
            "Id = 5;",
            "1 = 1\nGO\nDROP TABLE x",
            "(Id = 1",
            "Id = 1)",
            "Id = 1 ORDER BY Id",
            "EXEC('x')",
            "1=1 UPDATE t SET a = 1",
        ] {
            assert!(is_condition(bad).is_err(), "{bad}");
        }
    }
}
