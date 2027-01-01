//! Queries that also work on older servers.
//!
//! A catalog column that newer versions added is written as
//! `{t:tables.temporal_type|0}`: the column `t.temporal_type` where
//! `sys.tables` has it, and `0` elsewhere. A result set that needs a whole view
//! is written as `{?periods|SELECT ...|SELECT ... nothing}`.

use crate::rows::{Table, query};
use std::collections::HashSet;
use tds::{Connection, Error};

/// Catalog columns this server has, as `view.column` and `view`.
#[derive(Clone, Debug, Default)]
pub struct Columns(HashSet<String>);

/// Columns our queries use that SQL Server 2012 does not have, and the major
/// version that added them. Tests take them away to imitate older servers.
pub const ADDED: &[(&str, u32)] = &[
    ("tables.is_memory_optimized", 12),
    ("tables.durability", 12),
    ("table_types.is_memory_optimized", 12),
    ("hash_indexes", 12),
    ("tables.temporal_type", 13),
    ("tables.history_table_id", 13),
    ("tables.history_retention_period", 14),
    ("tables.history_retention_period_unit_desc", 14),
    ("tables.is_external", 13),
    ("tables.is_node", 14),
    ("tables.is_edge", 14),
    ("tables.ledger_type", 16),
    ("tables.ledger_view_id", 16),
    ("database_ledger_transactions", 16),
    ("columns.generated_always_type", 13),
    ("columns.is_hidden", 13),
    ("columns.is_masked", 13),
    ("columns.encryption_type", 13),
    ("columns.encryption_algorithm_name", 13),
    ("column_encryption_keys", 13),
    ("edge_constraints", 15),
    ("columns.graph_type", 14),
    ("columns.vector_dimensions", 17),
    ("indexes.compression_delay", 13),
    ("indexes.optimize_for_sequential_key", 15),
    ("index_columns.column_store_order_ordinal", 15),
    ("partitions.xml_compression", 16),
    ("stats.is_incremental", 12),
    ("masked_columns", 13),
    ("periods", 13),
    ("security_policies", 13),
    ("dm_exec_input_buffer", 13),
    ("dm_exec_query_statistics_xml", 13),
    ("database_query_store_options", 13),
];

impl Columns {
    pub(crate) async fn read(c: &mut Connection) -> Result<Self, Error> {
        const SQL: &str = "SELECT o.name + '.' + c.name AS name FROM sys.all_columns c JOIN sys.all_objects o ON o.object_id = c.object_id \
            WHERE o.schema_id = 4 AND o.type = 'V' UNION ALL SELECT name FROM sys.all_objects WHERE schema_id = 4 AND type IN ('V', 'IF', 'TF')";
        let t = query(c, SQL).await?;
        Ok(Self(t.first().map(|t| t.rows().map(|r| r.text("name")).collect()).unwrap_or_default()))
    }

    /// Whether the server has a view, a function that is used like one, or a column.
    pub fn has(&self, name: &str) -> bool {
        self.0.contains(name)
    }

    /// What a server of this major version would have. For tests.
    #[doc(hidden)]
    pub fn as_of(mut self, major: u32) -> Self {
        for (name, added) in ADDED.iter().filter(|a| a.1 > major) {
            assert!(*added <= 17);
            self.0.retain(|c| c != name && !c.strip_prefix(name).is_some_and(|r| r.starts_with('.')));
        }
        self
    }

    /// Fills in the placeholders for this server.
    pub(crate) fn adapt(&self, sql: &str) -> String {
        let (mut out, mut rest) = (String::with_capacity(sql.len()), sql);
        while let Some(i) = rest.find('{') {
            out.push_str(&rest[..i]);
            let end = i + rest[i..].find('}').expect("a placeholder is not closed");
            let body = &rest[i + 1..end];
            if let Some(view) = body.strip_prefix('?') {
                let mut parts = view.splitn(3, '|');
                let (name, yes, no) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                out.push_str(if self.has(name) { yes } else { no });
            } else {
                let (column, fallback) = body.split_once('|').expect("a placeholder has no fallback");
                let (alias, name) = column.split_once(':').expect("a placeholder has no alias");
                if self.has(name) {
                    out.push_str(alias);
                    out.push('.');
                    out.push_str(name.split_once('.').map_or(name, |n| n.1));
                } else {
                    out.push_str(fallback);
                }
            }
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        out
    }

    pub(crate) async fn query(&self, c: &mut Connection, sql: &str) -> Result<Vec<Table>, Error> {
        query(c, &self.adapt(sql)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_follow_the_server() {
        let c = Columns(["tables.a", "periods", "periods.x"].map(String::from).into());
        let sql = "SELECT {t:tables.a|0} AS a, {t:tables.b|0} AS b; {?periods|SELECT 1|SELECT 2}{?other|SELECT 3|SELECT 4}";
        assert_eq!(c.adapt(sql), "SELECT t.a AS a, 0 AS b; SELECT 1SELECT 4");
        let old = Columns(["periods", "periods.x", "tables.temporal_type", "tables.name"].map(String::from).into()).as_of(12);
        assert_eq!(old.0, HashSet::from(["tables.name".to_string()]));
    }
}
