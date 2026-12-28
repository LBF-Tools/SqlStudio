//! Sends many rows at once. All values are texts, and the server converts them to
//! the types of the table, so there is one way for every type.

use crate::{Connection, Error};
use mssql_tds::connection::bulk_copy::{BulkCopy, BulkLoadRow};
use mssql_tds::connection::metadata_retriever::MetadataRetriever;
use mssql_tds::connection::tds_client::TdsClient;
use mssql_tds::core::TdsResult;
use mssql_tds::datatypes::bulk_copy_metadata::{BulkCopyColumnMetadata, SqlDbType, TypeLength};
use mssql_tds::datatypes::column_values::ColumnValues;
use mssql_tds::datatypes::sql_string::SqlString;
use mssql_tds::message::bulk_load::StreamingBulkLoadWriter;
use std::pin::Pin;
use std::time::Duration;

/// A column of the table that the rows have a value for.
#[derive(Clone, Debug)]
pub struct BulkColumn {
    pub name: String,
    /// Values can have more than 4,000 letters. XML and JSON need this too.
    pub long: bool,
    /// The server would number it, and gets our numbers instead.
    pub identity: bool,
    /// As in the table. The server refuses all rows if this is wrong.
    pub nullable: bool,
}

/// Rows of texts, close together in memory.
#[derive(Default, Debug)]
pub struct TextRows {
    /// All texts one after the other. Write the next one to its end.
    pub text: String,
    /// Where each ends, and whether there is a value at all.
    ends: Vec<(usize, bool)>,
}

impl TextRows {
    /// Ends a value that was written to `text`.
    pub fn end(&mut self, has_value: bool) {
        self.ends.push((self.text.len(), has_value));
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    fn rows(&self, columns: usize) -> impl Iterator<Item = Row<'_>> {
        (0..self.ends.len() / columns.max(1)).map(move |r| Row { rows: self, from: r * columns, columns })
    }
}

struct Row<'a> {
    rows: &'a TextRows,
    from: usize,
    columns: usize,
}

type Later<'a, T> = Pin<Box<dyn Future<Output = TdsResult<T>> + Send + 'a>>;

// Written as `async_trait` would write it, which is not worth a dependency.
impl BulkLoadRow for Row<'_> {
    fn write_to_packet<'a, 'b, 'c, 'd, 'e>(&'a self, w: &'b mut StreamingBulkLoadWriter<'c>, index: &'d mut usize) -> Later<'e, ()>
    where
        'a: 'e,
        'b: 'e,
        'c: 'e,
        'd: 'e,
        Self: 'e,
    {
        Box::pin(async move {
            for i in self.from..self.from + self.columns {
                let start = if i == 0 { 0 } else { self.rows.ends[i - 1].0 };
                let (end, has_value) = self.rows.ends[i];
                let value = if has_value {
                    ColumnValues::String(SqlString::from_utf8_string(self.rows.text[start..end].to_string()))
                } else {
                    ColumnValues::Null
                };
                w.write_column_value(*index, &value).await?;
                *index += 1;
            }
            Ok(())
        })
    }
}

/// Says that all columns are texts, instead of asking the server for theirs.
struct AsText<'a>(&'a [BulkColumn]);

impl MetadataRetriever for AsText<'_> {
    fn retrieve_metadata<'a, 'b, 'c, 'd>(&'a mut self, _: &'b mut TdsClient, _: &'c str, _: u32) -> Later<'d, Vec<BulkCopyColumnMetadata>>
    where
        'a: 'd,
        'b: 'd,
        'c: 'd,
        Self: 'd,
    {
        const NVARCHAR: u8 = 0xE7;
        const BYTES: i32 = 8000;
        let one = |c: &BulkColumn| {
            let (length, kind) = if c.long { (-1, TypeLength::Plp) } else { (BYTES, TypeLength::Variable(BYTES)) };
            BulkCopyColumnMetadata::new(c.name.clone(), SqlDbType::NVarChar, NVARCHAR)
                .with_length(length, kind)
                .with_identity(c.identity)
                .with_nullable(c.nullable)
        };
        let all = self.0.iter().map(one).collect();
        Box::pin(async move { Ok(all) })
    }
}

impl Connection {
    /// Adds rows to a table. Checks and triggers work as for any other row, and
    /// no value stays no value, even where the column has a default. `alone`
    /// locks the table, which is faster for a new one.
    ///
    /// Stop it by dropping the future and the connection with it: a half sent
    /// request cannot be taken back, and the server undoes an open transaction.
    pub async fn bulk_insert(&mut self, table: &str, columns: &[BulkColumn], rows: &TextRows, alone: bool) -> Result<u64, Error> {
        let done = BulkCopy::with_retriever(&mut self.client, table, Box::new(AsText(columns)))
            .timeout(Duration::ZERO)
            .check_constraints(true)
            .fire_triggers(true)
            .keep_nulls(true)
            .keep_identity(true)
            .table_lock(alone)
            .write_to_server_zerocopy(rows.rows(columns.len()))
            .await?;
        Ok(done.rows_affected)
    }
}
