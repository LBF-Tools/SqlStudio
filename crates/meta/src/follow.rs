//! From a row of a result to the rows of other tables that belong to it.
//!
//! The server says which column of which table a column of a result comes from,
//! also through joins, views and other names. That and the foreign keys are all
//! that is needed.

use crate::rows::{Row, Table, quote, text_literal};
use crate::server::Server;
use tds::Error;
use tsql::{batches, lex, whole_statements};

/// Where a column of a result comes from.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Origin {
    database: String,
    schema: String,
    table: String,
    column: String,
}

/// Rows of another table that belong to a row of a result.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Jump {
    pub database: String,
    pub schema: String,
    pub table: String,
    /// The row refers to that table. Otherwise that table refers to the row.
    pub outward: bool,
    /// Its columns, each with the column of the result that has the value.
    pub on: Vec<(String, usize)>,
}

impl Jump {
    /// `dbo.Orders`
    pub fn title(&self) -> String {
        format!("{}.{}", self.schema, self.table)
    }

    /// A query for the rows. `values` are literals, as many as there are columns.
    pub fn sql(&self, values: &[String]) -> String {
        let conditions: Vec<String> = self.on.iter().zip(values).map(|(c, v)| format!("{} = {v}", quote(&c.0))).collect();
        format!("SELECT TOP (1000) * FROM {}.{} WHERE {};\n", quote(&self.schema), quote(&self.table), conditions.join(" AND "))
    }
}

/// Statements of a script that are looked at. The question is asked in one go.
const MOST: usize = 60;

impl Server {
    /// Where one can go from the rows of a result with these columns, which came out
    /// of `script`. `None` if the server cannot say what the columns are: that is so
    /// for temporary tables.
    pub async fn jumps(&self, database: &str, script: &str, columns: &[String]) -> Result<Option<Vec<Jump>>, Error> {
        let Some(origins) = self.origins(database, script, columns).await? else { return Ok(None) };
        let mut tables: Vec<(String, String, String)> = vec![];
        for o in origins.iter().flatten() {
            let t = (o.database.clone(), o.schema.clone(), o.table.clone());
            if !tables.contains(&t) {
                tables.push(t);
            }
        }
        let mut out: Vec<Jump> = vec![];
        for (database, schema, table) in tables {
            let place = |column: &str| {
                let is_it = |o: &Origin| o.database == database && o.schema == schema && o.table == table && o.column == column;
                origins.iter().position(|o| o.as_ref().is_some_and(is_it))
            };
            let mut lease = self.lease(&database).await?;
            let name = text_literal(&format!("{}.{}", quote(&schema), quote(&table)));
            let t = lease.query(&KEYS.replace("$name", &name)).await?;
            let mut key = 0;
            for r in t.first().iter().flat_map(|t| t.rows()) {
                let outward = r.flag("outward");
                let (id, ours, theirs) = (r.number("id") * 2 + i64::from(outward), r.text("ours"), r.text("theirs"));
                if id != key {
                    key = id;
                    let (schema, table) = (r.text("other_schema"), r.text("other_table"));
                    out.push(Jump { database: database.clone(), schema, table, outward, on: vec![] });
                }
                // A key with a column that the result lacks leads nowhere.
                let Some(j) = out.last_mut() else { continue };
                j.on.push((theirs, place(&ours).unwrap_or(usize::MAX)));
            }
        }
        out.retain(|j| j.on.iter().all(|c| c.1 != usize::MAX));
        // What the row refers to comes first.
        out.sort_by_key(|j| !j.outward);
        out.dedup();
        Ok(Some(out))
    }

    async fn origins(&self, database: &str, script: &str, columns: &[String]) -> Result<Option<Vec<Option<Origin>>>, Error> {
        let asked: Vec<String> = candidates(script);
        if asked.is_empty() {
            return Ok(None);
        }
        let values: Vec<String> = asked.iter().enumerate().map(|(n, t)| format!("({n}, {})", text_literal(t))).collect();
        let mut lease = self.lease(database).await?;
        let t = lease.query(&ORIGINS.replace("$values", &values.join(", "))).await?;
        let rows: Vec<Row<'_>> = t.first().map(|t: &Table| t.rows().collect()).unwrap_or_default();
        // The same columns under the same names are taken to be that result.
        let found = rows
            .chunk_by(|a, b| a.number("n") == b.number("n"))
            .find(|r| r.len() == columns.len() && r.iter().zip(columns).all(|(r, c)| r.text("name") == *c));
        let origin = |r: &Row<'_>| {
            Some(Origin {
                database: r.maybe("source_database")?,
                schema: r.maybe("source_schema")?,
                table: r.maybe("source_table")?,
                column: r.maybe("source_column")?,
            })
        };
        Ok(found.map(|r| r.iter().map(origin).collect::<Vec<_>>()).filter(|o| o.iter().any(Option::is_some)))
    }
}

/// Everything in a script that may have made a result, each with the variables that
/// were declared before it.
fn candidates(script: &str) -> Vec<String> {
    let mut out = vec![];
    for b in batches(script, &lex(script)) {
        let text = &script[b.text];
        let mut declared = String::new();
        for s in whole_statements(text) {
            let s = &text[s];
            let is = |word: &str| s.get(..word.len()).is_some_and(|w| w.eq_ignore_ascii_case(word));
            if is("DECLARE") {
                declared += s.trim_end_matches(';');
                declared += ";\n";
            } else if !["SET", "PRINT", "USE", "INSERT", "UPDATE", "DELETE", "CREATE", "DROP", "ALTER"].into_iter().any(is) {
                out.push(format!("{declared}{s}"));
            }
        }
    }
    out.truncate(MOST);
    out
}

/// With browse information, which adds hidden columns.
const ORIGINS: &str = "SELECT v.n, ISNULL(r.name, '') AS name, r.source_database, r.source_schema, r.source_table, r.source_column \
    FROM (VALUES $values) v (n, t) CROSS APPLY sys.dm_exec_describe_first_result_set(v.t, NULL, 1) r \
    WHERE r.is_hidden = 0 AND r.error_number IS NULL ORDER BY v.n, r.column_ordinal;";

const KEYS: &str = "SELECT f.object_id AS id, d.outward, OBJECT_SCHEMA_NAME(d.other) AS other_schema, OBJECT_NAME(d.other) AS other_table, \
    COL_NAME(d.mine, CASE d.outward WHEN 1 THEN c.parent_column_id ELSE c.referenced_column_id END) AS ours, \
    COL_NAME(d.other, CASE d.outward WHEN 1 THEN c.referenced_column_id ELSE c.parent_column_id END) AS theirs \
    FROM sys.foreign_keys f \
    CROSS APPLY (SELECT 1 AS outward, f.parent_object_id AS mine, f.referenced_object_id AS other \
        UNION ALL SELECT 0, f.referenced_object_id, f.parent_object_id) d \
    JOIN sys.foreign_key_columns c ON c.constraint_object_id = f.object_id \
    WHERE d.mine = OBJECT_ID($name) ORDER BY d.outward DESC, other_schema, other_table, f.object_id, c.constraint_column_id;";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_statement_knows_its_variables() {
        let got = candidates(
            "DECLARE @a int = 1;\nSET @a = 2\nSELECT @a\nINSERT t SELECT 1; declare @b int\nEXEC p @a\nGO\nWITH x AS (SELECT 1 AS n) SELECT n FROM x",
        );
        assert_eq!(
            got,
            [
                "DECLARE @a int = 1;\nSELECT @a",
                "DECLARE @a int = 1;\ndeclare @b int;\nEXEC p @a",
                "WITH x AS (SELECT 1 AS n) SELECT n FROM x"
            ]
        );
        assert_eq!(candidates("-- nothing"), [""; 0]);
    }

    #[test]
    fn a_query_for_the_rows() {
        let j = Jump {
            database: "d".into(),
            schema: "dbo".into(),
            table: "a]b".into(),
            outward: true,
            on: vec![("x".into(), 0), ("y".into(), 3)],
        };
        assert_eq!(j.sql(&["1".into(), "N'z'".into()]), "SELECT TOP (1000) * FROM [dbo].[a]]b] WHERE [x] = 1 AND [y] = N'z';\n");
    }
}
