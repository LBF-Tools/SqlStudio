//! Everything about one table or view that a script or the tree shows.

use crate::catalog::Kind;
use crate::rows::Table as Rows;
use crate::server::Server;
use crate::types::type_name;
use tds::Error;

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Details {
    pub schema: String,
    pub name: String,
    pub columns: Vec<Column>,
    /// Keys and indexes, clustered first.
    pub indexes: Vec<Index>,
    pub checks: Vec<Check>,
    pub foreign_keys: Vec<ForeignKey>,
    pub triggers: Vec<Trigger>,
    /// Descriptions and other extended properties.
    pub properties: Vec<Property>,
    /// What we know is there and cannot script.
    pub unsupported: Vec<String>,
    /// What is there without this login being allowed to see how it is written. The
    /// table is not what it seems, so nothing may change it on the grounds of this.
    pub unseen: Vec<String>,
    pub(crate) table: TableOptions,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct TableOptions {
    pub ansi_nulls: bool,
    pub lock_escalation: String,
    /// Where the rows are, for a table without a clustered index as well.
    pub space: Space,
    /// Filegroup of large values, when it is not the one of the rows.
    pub large_values: Option<String>,
    pub heap_compression: Vec<Compression>,
    pub temporal: Option<Temporal>,
    pub graph: Option<Graph>,
    pub ledger: Option<Ledger>,
    pub memory: Option<InMemory>,
}

/// A memory-optimized table or table type. It has no place in a filegroup, all of its
/// indexes are made with it, and it cannot be changed in a transaction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum InMemory {
    Durable,
    /// Its rows are gone when the server starts again.
    StructureOnly,
}

/// The server adds columns of its own to these. They have names such as `$node_id`
/// that do not stand in brackets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Graph {
    Node,
    Edge,
}

/// A table whose changes the server can prove. It makes the view, and the history of
/// one that is not only added to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Ledger {
    pub append_only: bool,
    pub view: String,
    /// Empty when the server made the name up.
    pub history: String,
}

/// How Always Encrypted keeps a column. Only programs with the key can read it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Encrypted {
    pub key: String,
    pub deterministic: bool,
    pub algorithm: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Temporal {
    pub from: String,
    pub to: String,
    /// `[schema].[name]`, or empty when the period has no history.
    pub history: String,
    /// For example `6 MONTHS`.
    pub retention: Option<String>,
}

/// A filegroup, or a partition scheme and its column.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct Space {
    pub name: String,
    /// The database's default, which a script need not name.
    pub default: bool,
    pub partitioned_by: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Compression {
    pub partition: i64,
    pub kind: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Column {
    pub id: i64,
    pub name: String,
    /// As written in a script: `nvarchar(50)` or `[dbo].[Phone]`.
    pub type_name: String,
    pub nullable: bool,
    /// Seed and increment.
    pub identity: Option<(String, String)>,
    pub computed: Option<String>,
    pub(crate) persisted: bool,
    pub(crate) identity_not_for_replication: bool,
    /// Only when it differs from the database's.
    pub(crate) collation: Option<String>,
    pub default: Option<NamedText>,
    pub(crate) sparse: bool,
    pub(crate) column_set: bool,
    pub(crate) rowguid: bool,
    /// For example `ROW START` of a temporal table.
    pub(crate) generated: Option<&'static str>,
    pub(crate) hidden: bool,
    pub(crate) mask: Option<String>,
    pub(crate) encrypted: Option<Encrypted>,
    /// The server fills it in, so INSERT and UPDATE leave it out.
    pub automatic: bool,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct NamedText {
    /// Empty when the server made the name up. It would be another one next time.
    pub name: String,
    pub text: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Index {
    pub(crate) id: i64,
    pub name: String,
    pub kind: IndexKind,
    pub clustered: bool,
    pub columnstore: bool,
    /// How many buckets a hash index has. 0 for every other kind.
    pub(crate) buckets: i64,
    pub unique: bool,
    /// The server made the name up.
    pub(crate) unnamed: bool,
    /// Column and descending.
    pub keys: Vec<(String, bool)>,
    pub included: Vec<String>,
    /// Columns that order an ordered columnstore index.
    pub(crate) store_order: Vec<String>,
    pub filter: Option<String>,
    pub(crate) options: Vec<String>,
    pub(crate) disabled: bool,
    pub(crate) space: Space,
    pub(crate) compression: Vec<Compression>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum IndexKind {
    PrimaryKey,
    UniqueKey,
    #[default]
    Index,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Check {
    pub name: String,
    pub(crate) unnamed: bool,
    pub text: String,
    pub(crate) state: ConstraintState,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct ConstraintState {
    pub disabled: bool,
    pub not_trusted: bool,
    pub not_for_replication: bool,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ForeignKey {
    pub(crate) id: i64,
    pub name: String,
    pub(crate) unnamed: bool,
    pub columns: Vec<String>,
    /// `[dbo].[Customers]`
    pub target: String,
    pub target_columns: Vec<String>,
    /// `CASCADE`, `SET NULL` or `SET DEFAULT`; empty for no action.
    pub(crate) on_delete: String,
    pub(crate) on_update: String,
    pub(crate) state: ConstraintState,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Trigger {
    pub id: i32,
    pub name: String,
    pub disabled: bool,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Property {
    pub name: String,
    /// `NULL` when it is not a text we can write.
    pub value: Option<String>,
    /// For example `COLUMN` and the column, or empty for the table itself.
    pub(crate) level: Option<(&'static str, String)>,
}

impl Server {
    /// Reads everything about a table, view or table type.
    pub async fn details(&self, database: &str, id: i32) -> Result<Details, Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query_object(DETAILS, id).await?;
        drop(lease);
        read(&t).ok_or_else(|| Error::Connection("The object is not there any more, or you may not see it.".into()))
    }
}

/// `None` when the object was not found.
fn read(t: &[Rows]) -> Option<Details> {
    let [object, columns, indexes, index_columns, compression, checks, keys, key_columns, triggers, properties, unsupported, periods] = t
    else {
        return None;
    };
    let o = object.first()?;
    let mut d = Details { schema: o.text("schema_name"), name: o.text("name"), ..Default::default() };
    for r in columns.rows() {
        let base = type_name(&r.text("type_name"), r.number("max_length"), r.number("precision"), r.number("scale"));
        let own = r.flag("is_user_defined") || r.flag("is_assembly_type") && r.text("type_schema") != "sys";
        let xml = r.maybe("xml_collection");
        let vector = r.number("vector_dimensions");
        let type_name = match (own, xml) {
            (true, _) => format!("{}.{}", crate::quote(&r.text("type_schema")), crate::quote(&r.text("type_name"))),
            (_, Some(xml)) => format!("xml({}{xml})", if r.flag("is_xml_document") { "DOCUMENT " } else { "" }),
            _ if vector > 0 => format!("vector({vector})"),
            _ => base,
        };
        let generated = match r.number("generated_always_type") {
            1 => Some("ROW START"),
            2 => Some("ROW END"),
            7 => Some("TRANSACTION_ID START"),
            8 => Some("TRANSACTION_ID END"),
            9 => Some("SEQUENCE_NUMBER START"),
            10 => Some("SEQUENCE_NUMBER END"),
            _ => None,
        };
        let (identity, mut computed) = (r.flag("is_identity"), r.maybe("computed"));
        let name = r.text("name");
        if r.flag("is_computed") && computed.is_none() {
            // A script with it fails. As an ordinary column it would be another table.
            computed = Some("(a formula you may not see)".into());
            d.unseen.push(format!("the formula of {name}"));
        }
        if r.flag("default_unseen") {
            d.unseen.push(format!("the default of {name}"));
        }
        if r.flag("type_unseen") {
            d.unseen.push(format!("the own type of {name}"));
        }
        if r.flag("xml_unseen") {
            d.unseen.push(format!("the XML schema of {name}"));
        }
        let encrypted = (r.number("encryption_type") > 0).then(|| Encrypted {
            // Whoever may not see the key gets a script that fails, not a table without protection.
            key: r.maybe("encryption_key").unwrap_or("a key you may not see".into()),
            deterministic: r.number("encryption_type") == 1,
            algorithm: r.text("encryption_algorithm"),
        });
        d.columns.push(Column {
            id: r.number("column_id"),
            name,
            nullable: r.flag("is_nullable"),
            identity: identity.then(|| (r.text("seed_value"), r.text("increment_value"))),
            identity_not_for_replication: r.flag("identity_nfr"),
            persisted: r.flag("is_persisted"),
            collation: r.maybe("collation_name").filter(|_| !own),
            default: r.maybe("default_text").map(|text| NamedText { name: r.text("default_name"), text }),
            sparse: r.flag("is_sparse"),
            column_set: r.flag("is_column_set"),
            rowguid: r.flag("is_rowguidcol"),
            hidden: r.flag("is_hidden"),
            mask: r.maybe("masking_function"),
            encrypted,
            automatic: identity || computed.is_some() || generated.is_some() || base_is_rowversion(&type_name) || r.flag("is_column_set"),
            generated,
            computed,
            type_name,
        });
    }
    let column = |id: i64| d.columns.iter().find(|c| c.id == id).map(|c| c.name.clone()).unwrap_or_default();
    let space = |r: crate::rows::Row, index: i64| Space {
        name: r.text("space_name"),
        default: r.flag("space_default"),
        partitioned_by: index_columns
            .rows()
            .find(|c| c.number("index_id") == index && c.number("partition_ordinal") == 1)
            .map(|c| column(c.number("column_id")))
            .filter(|_| r.text("space_type") == "PS"),
    };
    let compressed = |index: i64| -> Vec<Compression> {
        let mine = compression.rows().filter(|p| p.number("index_id") == index);
        mine.map(|p| Compression { partition: p.number("partition_number"), kind: p.text("data_compression_desc") }).collect()
    };
    for r in indexes.rows() {
        let (id, kind) = (r.number("index_id"), r.number("type"));
        if id <= 1 {
            d.table.space = space(r, id);
        }
        match kind {
            0 => {
                d.table.heap_compression = compressed(0);
                continue;
            }
            1 | 2 | 5 | 6 | 7 => {}
            _ => {
                d.unsupported.push(format!("{} index {}", r.text("type_desc").to_lowercase(), r.text("name")));
                continue;
            }
        }
        if r.flag("filter_unseen") {
            d.unseen.push(format!("the index {}, because of its filter", r.text("name")));
            continue;
        }
        let columnstore = matches!(kind, 5 | 6);
        let mut mine: Vec<_> = index_columns.rows().filter(|c| c.number("index_id") == id).collect();
        mine.sort_by_key(|c| (c.number("key_ordinal"), c.number("index_column_id")));
        if mine.iter().any(|c| c.number("graph_type") > 0) {
            // Every graph table has one that nobody asked for.
            if !r.text("name").starts_with("GRAPH_UNIQUE_INDEX_") {
                d.unsupported.push(format!("index {} on columns of the graph", r.text("name")));
            }
            continue;
        }
        let keys = mine.iter().filter(|c| c.number("key_ordinal") > 0);
        let keys = keys.map(|c| (column(c.number("column_id")), c.flag("is_descending_key"))).collect();
        // The partition column joins by itself, and is not included by anyone.
        let included = mine.iter().filter(|c| c.flag("is_included_column") || columnstore && c.number("partition_ordinal") == 0);
        let mut order: Vec<_> = mine.iter().filter(|c| c.number("store_order") > 0).collect();
        order.sort_by_key(|c| c.number("store_order"));
        let mut options = vec![];
        let mut option = |on: bool, text: &str| {
            if on {
                options.push(text.to_string());
            }
        };
        // An index in memory has neither pages nor locks, and the server refuses to hear of them.
        if !columnstore && !o.flag("in_memory") {
            option(r.flag("is_padded"), "PAD_INDEX = ON");
            option(r.flag("ignore_dup_key"), "IGNORE_DUP_KEY = ON");
            option(r.flag("no_recompute"), "STATISTICS_NORECOMPUTE = ON");
            option(r.flag("is_incremental"), "STATISTICS_INCREMENTAL = ON");
            option(!r.flag("allow_row_locks"), "ALLOW_ROW_LOCKS = OFF");
            option(!r.flag("allow_page_locks"), "ALLOW_PAGE_LOCKS = OFF");
            option(r.flag("sequential"), "OPTIMIZE_FOR_SEQUENTIAL_KEY = ON");
            let fill = r.number("fill_factor");
            option(fill > 0, &format!("FILLFACTOR = {fill}"));
        }
        let delay = r.number("compression_delay");
        option(delay > 0, &format!("COMPRESSION_DELAY = {delay}"));
        d.indexes.push(Index {
            id,
            name: r.text("name"),
            kind: match (r.flag("is_primary_key"), r.flag("is_unique_constraint")) {
                (true, _) => IndexKind::PrimaryKey,
                (_, true) => IndexKind::UniqueKey,
                _ => IndexKind::Index,
            },
            clustered: matches!(kind, 1 | 5),
            columnstore,
            buckets: r.number("buckets"),
            unique: r.flag("is_unique"),
            unnamed: r.flag("system_named"),
            keys,
            included: included.map(|c| column(c.number("column_id"))).collect(),
            store_order: order.iter().map(|c| column(c.number("column_id"))).collect(),
            filter: r.maybe("filter_definition"),
            options,
            disabled: r.flag("is_disabled"),
            space: space(r, id),
            compression: compressed(id),
        });
    }
    if compression.rows().any(|p| p.flag("xml_compression")) {
        d.unsupported.push("XML compression".into());
    }
    let state = |r: crate::rows::Row| ConstraintState {
        disabled: r.flag("is_disabled"),
        not_trusted: r.flag("is_not_trusted"),
        not_for_replication: r.flag("nfr"),
    };
    for r in checks.rows() {
        if r.maybe("definition").is_none() {
            d.unseen.push(format!("the check {}", r.text("name")));
            continue;
        }
        d.checks.push(Check { name: r.text("name"), unnamed: r.flag("system_named"), text: r.text("definition"), state: state(r) });
    }
    for r in keys.rows() {
        if r.maybe("target_name").is_none() {
            d.unseen.push(format!("the foreign key {}, because of the other table", r.text("name")));
            continue;
        }
        let action = |t: String| if t == "NO_ACTION" { String::new() } else { t.replace('_', " ") };
        let id = r.number("object_id");
        let mine: Vec<_> = key_columns.rows().filter(|c| c.number("object_id") == id).collect();
        d.foreign_keys.push(ForeignKey {
            id,
            name: r.text("name"),
            unnamed: r.flag("system_named"),
            columns: mine.iter().map(|c| column(c.number("column_id"))).collect(),
            target: format!("{}.{}", crate::quote(&r.text("target_schema")), crate::quote(&r.text("target_name"))),
            target_columns: mine.iter().map(|c| c.text("target_column")).collect(),
            on_delete: action(r.text("delete_action")),
            on_update: action(r.text("update_action")),
            state: state(r),
        });
    }
    for r in triggers.rows() {
        d.triggers.push(Trigger { id: r.number("object_id") as i32, name: r.text("name"), disabled: r.flag("is_disabled") });
    }
    for r in properties.rows() {
        let level = match r.text("level").as_str() {
            "COLUMN" => Some("COLUMN"),
            "INDEX" => Some("INDEX"),
            "CONSTRAINT" => Some("CONSTRAINT"),
            _ => None,
        };
        let value = r.maybe("value").filter(|_| r.flag("is_text"));
        d.properties.push(Property { name: r.text("name"), value, level: level.map(|l| (l, r.text("level_name"))) });
    }
    if o.flag("history_unseen") {
        d.unseen.push("the table with the history".into());
    }
    d.table.ansi_nulls = o.flag("uses_ansi_nulls");
    d.table.lock_escalation = o.text("lock_escalation_desc");
    d.table.large_values = o.maybe("large_values").filter(|l| *l != d.table.space.name && d.table.space.partitioned_by.is_none());
    if let Some(p) = periods.first() {
        d.table.temporal = Some(Temporal {
            from: column(p.number("start_column_id")),
            to: column(p.number("end_column_id")),
            history: o.text("history"),
            retention: (o.number("retention") > 0).then(|| format!("{} {}", o.number("retention"), o.text("retention_unit"))),
        });
    }
    d.table.graph = match (o.flag("is_node"), o.flag("is_edge")) {
        (true, _) => Some(Graph::Node),
        (_, true) => Some(Graph::Edge),
        _ => None,
    };
    d.table.memory = match (o.flag("in_memory"), o.number("durability")) {
        (false, _) => None,
        (true, 1) => Some(InMemory::StructureOnly),
        (true, _) => Some(InMemory::Durable),
    };
    if matches!(o.number("ledger_type"), 2 | 3) {
        d.table.ledger = Some(Ledger {
            append_only: o.number("ledger_type") == 3,
            view: o.text("ledger_view"),
            history: o.maybe("history").filter(|h| !h.contains(".[MSSQL_LedgerHistoryFor_")).unwrap_or_default(),
        });
    }
    // The same table always gives the same script: neither the order of creation
    // nor names that the server made up may decide.
    let shown = |unnamed: bool, name: &str| if unnamed { String::new() } else { name.to_string() };
    d.indexes.sort_by_cached_key(|i| (i.kind == IndexKind::Index, !i.clustered, shown(i.unnamed, &i.name), i.keys.clone()));
    d.checks.sort_by_cached_key(|c| (shown(c.unnamed, &c.name), c.text.clone()));
    d.foreign_keys.sort_by_cached_key(|f| (shown(f.unnamed, &f.name), f.target.clone(), f.columns.clone()));
    d.unsupported.extend(unsupported.rows().filter_map(|r| r.maybe("what")));
    Some(d)
}

fn base_is_rowversion(t: &str) -> bool {
    t == "timestamp" || t == "rowversion"
}

impl Kind {
    /// [`Server::details`] works for these.
    pub fn has_details(self) -> bool {
        matches!(self, Kind::Table | Kind::View | Kind::TableType)
    }
}

/// One result set for each part of [`Details`], in the order `read` expects.
const DETAILS: &str = "\
SELECT ISNULL(ts.name, s.name) AS schema_name, ISNULL(tt.name, o.name) AS name, ISNULL(t.uses_ansi_nulls, 1) AS uses_ansi_nulls, \
    t.lock_escalation_desc, lob.name AS large_values, \
    {?periods|(SELECT QUOTENAME(hs.name) + '.' + QUOTENAME(h.name) FROM sys.tables h JOIN sys.schemas hs ON hs.schema_id = h.schema_id \
        WHERE h.object_id = t.history_table_id)|NULL} AS history, \
    {?periods|CASE WHEN t.history_table_id IS NOT NULL AND OBJECT_NAME(t.history_table_id) IS NULL THEN 1 ELSE 0 END|0} AS history_unseen, \
    {t:tables.history_retention_period|0} AS retention, {t:tables.history_retention_period_unit_desc|''} AS retention_unit, \
    {t:tables.is_node|0} AS is_node, {t:tables.is_edge|0} AS is_edge, {t:tables.ledger_type|0} AS ledger_type, \
    CASE WHEN {t:tables.is_memory_optimized|0} = 1 OR {tt:table_types.is_memory_optimized|0} = 1 THEN 1 ELSE 0 END AS in_memory, {t:tables.durability|0} AS durability, \
    (SELECT QUOTENAME(OBJECT_SCHEMA_NAME(v.id)) + '.' + QUOTENAME(OBJECT_NAME(v.id)) FROM (SELECT {t:tables.ledger_view_id|NULL} AS id) v) AS ledger_view
FROM sys.all_objects o JOIN sys.schemas s ON s.schema_id = o.schema_id LEFT JOIN sys.tables t ON t.object_id = o.object_id
LEFT JOIN sys.table_types tt ON tt.type_table_object_id = o.object_id LEFT JOIN sys.schemas ts ON ts.schema_id = tt.schema_id
LEFT JOIN sys.data_spaces lob ON lob.data_space_id = t.lob_data_space_id
WHERE o.object_id = @id;
SELECT c.column_id, c.name, ISNULL(t.name, ISNULL(TYPE_NAME(c.system_type_id), 'a type you may not see')) AS type_name, \
    CASE WHEN t.user_type_id IS NULL THEN 1 ELSE 0 END AS type_unseen, CASE WHEN c.xml_collection_id > 0 AND x.name IS NULL THEN 1 ELSE 0 END AS xml_unseen, \
    CASE WHEN d.object_id IS NOT NULL AND d.definition IS NULL THEN 1 ELSE 0 END AS default_unseen, c.is_computed, t.is_user_defined, t.is_assembly_type, ts.name AS type_schema, c.max_length, c.precision, c.scale, \
    c.is_nullable, c.is_identity, CONVERT(nvarchar(50), i.seed_value) AS seed_value, CONVERT(nvarchar(50), i.increment_value) AS increment_value, \
    i.is_not_for_replication AS identity_nfr, cc.definition AS computed, cc.is_persisted, \
    CASE WHEN c.collation_name <> CONVERT(nvarchar(128), DATABASEPROPERTYEX(DB_NAME(), 'Collation')) THEN c.collation_name END AS collation_name, \
    CASE WHEN d.is_system_named = 1 THEN '' ELSE d.name END AS default_name, d.definition AS default_text, c.is_sparse, c.is_column_set, c.is_rowguidcol, \
    c.is_xml_document, QUOTENAME(xs.name) + '.' + QUOTENAME(x.name) AS xml_collection, \
    {c:columns.generated_always_type|0} AS generated_always_type, {c:columns.is_hidden|0} AS is_hidden, \
    {c:columns.vector_dimensions|0} AS vector_dimensions, \
    {?masked_columns|(SELECT m.masking_function FROM sys.masked_columns m WHERE m.object_id = c.object_id AND m.column_id = c.column_id AND m.is_masked = 1)|NULL} AS masking_function, \
    {c:columns.encryption_type|0} AS encryption_type, {c:columns.encryption_algorithm_name|NULL} AS encryption_algorithm, \
    {?column_encryption_keys|(SELECT k.name FROM sys.column_encryption_keys k WHERE k.column_encryption_key_id = c.column_encryption_key_id)|NULL} AS encryption_key
FROM sys.all_columns c LEFT JOIN sys.types t ON t.user_type_id = c.user_type_id LEFT JOIN sys.schemas ts ON ts.schema_id = t.schema_id
LEFT JOIN sys.identity_columns i ON i.object_id = c.object_id AND i.column_id = c.column_id
LEFT JOIN sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id
LEFT JOIN sys.default_constraints d ON d.parent_object_id = c.object_id AND d.parent_column_id = c.column_id
LEFT JOIN sys.xml_schema_collections x ON x.xml_collection_id = c.xml_collection_id AND c.xml_collection_id > 0
LEFT JOIN sys.schemas xs ON xs.schema_id = x.schema_id
WHERE c.object_id = @id AND {c:columns.graph_type|NULL} IS NULL ORDER BY c.column_id;
SELECT i.index_id, i.name, i.type, i.type_desc, i.is_unique, i.ignore_dup_key, i.is_primary_key, i.is_unique_constraint, i.fill_factor, i.is_padded, \
    i.is_disabled, i.allow_row_locks, i.allow_page_locks, i.filter_definition, \
    CASE WHEN i.has_filter = 1 AND i.filter_definition IS NULL THEN 1 ELSE 0 END AS filter_unseen, ds.name AS space_name, RTRIM(ds.type) AS space_type, ds.is_default AS space_default, \
    ISNULL(st.no_recompute, 0) AS no_recompute, {st:stats.is_incremental|0} AS is_incremental, ISNULL(k.is_system_named, 0) AS system_named, \
    {i:indexes.optimize_for_sequential_key|0} AS sequential, {i:indexes.compression_delay|0} AS compression_delay, \
    {?hash_indexes|(SELECT h.bucket_count FROM sys.hash_indexes h WHERE h.object_id = i.object_id AND h.index_id = i.index_id)|0} AS buckets
FROM sys.indexes i LEFT JOIN sys.data_spaces ds ON ds.data_space_id = i.data_space_id
LEFT JOIN sys.stats st ON st.object_id = i.object_id AND st.stats_id = i.index_id
LEFT JOIN sys.key_constraints k ON k.parent_object_id = i.object_id AND k.unique_index_id = i.index_id
WHERE i.object_id = @id AND i.is_hypothetical = 0 ORDER BY i.index_id;
SELECT c.index_id, c.index_column_id, c.column_id, c.key_ordinal, c.partition_ordinal, c.is_descending_key, c.is_included_column, \
    {c:index_columns.column_store_order_ordinal|0} AS store_order, ISNULL({k:columns.graph_type|0}, 0) AS graph_type
FROM sys.index_columns c JOIN sys.all_columns k ON k.object_id = c.object_id AND k.column_id = c.column_id WHERE c.object_id = @id;
SELECT p.index_id, p.partition_number, p.data_compression_desc, {p:partitions.xml_compression|0} AS xml_compression FROM sys.partitions p WHERE p.object_id = @id ORDER BY p.index_id, p.partition_number;
SELECT c.name, c.definition, c.is_disabled, c.is_not_trusted, c.is_not_for_replication AS nfr, c.is_system_named AS system_named
FROM sys.check_constraints c WHERE c.parent_object_id = @id ORDER BY c.name;
SELECT f.object_id, f.name, s.name AS target_schema, o.name AS target_name, f.delete_referential_action_desc AS delete_action, \
    f.update_referential_action_desc AS update_action, f.is_disabled, f.is_not_trusted, f.is_not_for_replication AS nfr, f.is_system_named AS system_named
FROM sys.foreign_keys f LEFT JOIN sys.objects o ON o.object_id = f.referenced_object_id LEFT JOIN sys.schemas s ON s.schema_id = o.schema_id
WHERE f.parent_object_id = @id ORDER BY f.name;
SELECT k.constraint_object_id AS object_id, k.parent_column_id AS column_id, c.name AS target_column
FROM sys.foreign_key_columns k JOIN sys.columns c ON c.object_id = k.referenced_object_id AND c.column_id = k.referenced_column_id
WHERE k.parent_object_id = @id ORDER BY k.constraint_object_id, k.constraint_column_id;
SELECT t.object_id, t.name, t.is_disabled FROM sys.triggers t WHERE t.parent_id = @id AND t.is_ms_shipped = 0 ORDER BY t.name;
SELECT p.name, CONVERT(nvarchar(max), p.value) AS value, \
    CASE WHEN CONVERT(varchar(30), SQL_VARIANT_PROPERTY(p.value, 'BaseType')) IN ('varchar', 'nvarchar', 'char', 'nchar') THEN 1 ELSE 0 END AS is_text, \
    CASE WHEN p.class = 7 THEN 'INDEX' WHEN p.major_id <> @id THEN 'CONSTRAINT' WHEN p.minor_id > 0 THEN 'COLUMN' ELSE '' END AS level, \
    CASE WHEN p.class = 7 THEN i.name WHEN p.major_id <> @id THEN o.name ELSE c.name END AS level_name
FROM sys.extended_properties p LEFT JOIN sys.objects o ON p.class = 1 AND o.object_id = p.major_id
LEFT JOIN sys.columns c ON p.class = 1 AND c.object_id = p.major_id AND c.column_id = p.minor_id
LEFT JOIN sys.indexes i ON p.class = 7 AND i.object_id = p.major_id AND i.index_id = p.minor_id
WHERE p.class IN (1, 7) AND (p.major_id = @id OR o.parent_object_id = @id AND o.type IN ('C', 'D', 'F', 'PK', 'UQ')) \
ORDER BY p.class, p.major_id, p.minor_id, p.name;
SELECT 'external table' AS what FROM sys.tables t WHERE t.object_id = @id AND {t:tables.is_external|0} = 1
{?edge_constraints|UNION ALL SELECT 'edge constraint ' + name FROM sys.edge_constraints WHERE parent_object_id = @id|}
UNION ALL SELECT 'FileTable' FROM sys.tables t WHERE t.object_id = @id AND t.is_filetable = 1
UNION ALL SELECT 'change data capture' FROM sys.tables t WHERE t.object_id = @id AND t.is_tracked_by_cdc = 1
UNION ALL SELECT 'replication' FROM sys.tables t WHERE t.object_id = @id AND (t.is_published = 1 OR t.is_merge_published = 1)
UNION ALL SELECT 'text in row option' FROM sys.tables t WHERE t.object_id = @id AND (t.text_in_row_limit > 0 OR t.large_value_types_out_of_row = 1)
UNION ALL SELECT 'change tracking' FROM sys.change_tracking_tables WHERE object_id = @id
UNION ALL SELECT 'full-text index' FROM sys.fulltext_indexes WHERE object_id = @id
UNION ALL SELECT 'statistics ' + name FROM sys.stats WHERE object_id = @id AND user_created = 1
UNION ALL SELECT DISTINCT 'permissions' FROM sys.database_permissions WHERE class = 1 AND major_id = @id
{?security_policies|UNION ALL SELECT DISTINCT 'row-level security policy' FROM sys.security_predicates WHERE target_object_id = @id|}
UNION ALL SELECT 'FILESTREAM column ' + c.name FROM sys.columns c WHERE c.object_id = @id AND c.is_filestream = 1
UNION ALL SELECT 'bound rule of column ' + c.name FROM sys.columns c WHERE c.object_id = @id AND c.rule_object_id <> 0
UNION ALL SELECT 'bound default of column ' + c.name FROM sys.columns c JOIN sys.objects o ON o.object_id = c.default_object_id \
    WHERE c.object_id = @id AND o.parent_object_id = 0
UNION ALL SELECT 'ANSI_PADDING OFF of column ' + c.name FROM sys.columns c JOIN sys.types t ON t.user_type_id = c.system_type_id \
    WHERE c.object_id = @id AND c.is_ansi_padded = 0 AND t.name IN ('char', 'varchar', 'binary', 'varbinary') AND EXISTS (SELECT 1 FROM sys.tables WHERE object_id = @id)
UNION ALL SELECT 'numbered or .NET trigger ' + t.name FROM sys.triggers t WHERE t.parent_id = @id AND t.type = 'TA';
{?periods|SELECT start_column_id, end_column_id FROM sys.periods WHERE object_id = @id|SELECT 1 AS start_column_id, 1 AS end_column_id WHERE 1 = 0};";
