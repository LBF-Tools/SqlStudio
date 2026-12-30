//! Background connections to one server, apart from those of the query tabs.

use crate::catalog::{COMPUTED, Catalog, Column, IDENTITY, Kind, Link, Lists, NULLABLE, OUTPUT, Object, PRIMARY};
use crate::rows::Table;
use crate::snapshot;
use crate::types::type_name;
use crate::version::Columns;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tds::{Cancel, Connection, Error, Options};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// An idle connection closes soon, because one that stays in a database blocks
/// restoring, renaming and dropping it.
const IDLE: Duration = Duration::from_secs(3);
/// More than a slow server needs for the names of a large database.
/// The error for waiting too long for a lock.
const LOCKED: u32 = 1222;
const PATIENCE: Duration = Duration::from_secs(120);
/// Never wait long for someone's open transaction, and read past it: half a
/// CREATE TABLE in the user's own tab must not block the whole tree.
const SETTINGS: &str = "SET LOCK_TIMEOUT 5000; SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED; SET DEADLOCK_PRIORITY LOW;";

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Database {
    pub name: String,
    pub system: bool,
    /// Why it cannot be opened, for example "offline" or "no access".
    pub closed: Option<String>,
}

#[derive(Default)]
struct Slot {
    connection: Option<Connection>,
    /// Counts uses, so that the idle timer knows whether it is still the last.
    uses: u64,
}

/// Work runs one request at a time per database, on a connection of its own.
pub struct Server {
    options: Options,
    /// Where names are kept between starts. `None` keeps nothing.
    folder: Option<PathBuf>,
    columns: AsyncMutex<Option<Arc<Columns>>>,
    slots: Mutex<HashMap<String, Arc<AsyncMutex<Slot>>>>,
}

/// A connection in one database, given back when dropped.
pub(crate) struct Lease {
    slot: Option<OwnedMutexGuard<Slot>>,
    shared: Arc<AsyncMutex<Slot>>,
    pub columns: Arc<Columns>,
}

impl Server {
    pub fn new(options: Options, folder: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self { options, folder, columns: AsyncMutex::default(), slots: Mutex::default() })
    }

    /// Another one for the same server, with connections of its own, for work that is
    /// done side by side. What is known about its version goes along.
    pub(crate) async fn beside(&self) -> Self {
        let columns = AsyncMutex::new(self.columns.lock().await.clone());
        Self { options: self.options.clone(), folder: None, columns, slots: Mutex::default() }
    }

    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Pretends to be older. For tests.
    #[doc(hidden)]
    pub async fn pretend(&self, major: u32) -> Result<(), Error> {
        let real = self.lease("master").await?.columns.clone();
        *self.columns.lock().await = Some(Arc::new((*real).clone().as_of(major)));
        Ok(())
    }

    /// `database` may be empty for the login's own.
    pub(crate) async fn lease(&self, database: &str) -> Result<Lease, Error> {
        self.lease_as(database, database.to_lowercase()).await
    }

    /// A connection that only checks syntax, and so is no good for reading.
    pub(crate) async fn lease_to_check(&self, database: &str) -> Result<Lease, Error> {
        self.lease_as(database, format!("{} to check", database.to_lowercase())).await
    }

    async fn lease_as(&self, database: &str, key: String) -> Result<Lease, Error> {
        let shared = self.slots.lock().unwrap_or_else(PoisonError::into_inner).entry(key).or_default().clone();
        let mut slot = shared.clone().lock_owned().await;
        slot.uses += 1;
        if slot.connection.as_ref().is_none_or(Connection::is_dead) {
            slot.connection = None;
            let mut o = self.options.clone();
            o.database = database.into();
            let mut c = Connection::connect(&o, &Cancel::default(), |_| {}).await?;
            c.run_quietly(SETTINGS, &Cancel::default()).await?;
            slot.connection = Some(c);
        }
        // Read before anything else is set on the connection.
        let mut known = self.columns.lock().await;
        let columns = match &*known {
            Some(c) => c.clone(),
            None => {
                let c = slot.connection.as_mut().ok_or_else(lost)?;
                known.insert(Arc::new(Columns::read(c).await?)).clone()
            }
        };
        Ok(Lease { slot: Some(slot), shared, columns })
    }

    /// Every database, also those that cannot be opened.
    pub async fn databases(&self) -> Result<Vec<Database>, Error> {
        // LocalDB and Express close databases that nobody uses, and asking about
        // access opens them again, one after another. So those are not asked
        // about; if one cannot be entered, opening it says so. Asking goes into
        // each database, where it can deadlock with somebody who changes or
        // drops it. Administrators may enter all of them, so it is not asked.
        const SQL: &str = "SELECT name, CASE WHEN database_id <= 4 THEN 1 ELSE 0 END AS system, LOWER(state_desc) AS state, \
            CASE WHEN state <> 0 THEN 0 WHEN is_auto_close_on = 1 AND is_cleanly_shutdown = 1 THEN 1 \
            WHEN IS_SRVROLEMEMBER('sysadmin') = 1 THEN 1 ELSE HAS_DBACCESS(name) END AS access FROM sys.databases WHERE source_database_id IS NULL ORDER BY name";
        // Names alone are hardly ever locked. A database that turns out to be
        // closed says so when it is opened.
        const NAMES_ONLY: &str = "SELECT name, CASE WHEN database_id <= 4 THEN 1 ELSE 0 END AS system, 'online' AS state, 1 AS access \
            FROM sys.databases WHERE source_database_id IS NULL ORDER BY name";
        // Not `master`: a contained user may only enter their own database.
        let mut lease = self.lease(&self.options.database).await?;
        // The question about access is refused nearly always while someone creates
        // or changes a database. Then the list is worth more than the answer.
        // The rest is only locked for a moment.
        let locked = |t: &Result<Vec<Table>, Error>| matches!(t, Err(Error::Server(m)) if m.iter().any(|m| m.number == LOCKED));
        let mut t = lease.query(&format!("SET LOCK_TIMEOUT 500; {SQL}; SET LOCK_TIMEOUT 5000;")).await;
        for i in 0..8 {
            if !locked(&t) {
                break;
            }
            let sql = if i < 2 { SQL.replace("HAS_DBACCESS(name)", "1") } else { NAMES_ONLY.into() };
            t = lease.query(&format!("SET LOCK_TIMEOUT {}; {sql}; SET LOCK_TIMEOUT 5000;", if i < 2 { 1500 } else { 5000 })).await;
        }
        let t = t?;
        let rows = t.first().map(|t| t.rows().collect::<Vec<_>>()).unwrap_or_default();
        Ok(rows
            .into_iter()
            .map(|r| Database {
                name: r.text("name"),
                system: r.flag("system"),
                closed: match r.text("state").as_str() {
                    "online" if r.flag("access") => None,
                    "online" => Some("no access".into()),
                    state => Some(state.replace('_', " ")),
                },
            })
            .collect())
    }

    /// The names kept from last time, if they belong to this database. They may
    /// be out of date, so ask for [`catalog`](Self::catalog) as well.
    pub fn remembered(&self, database: &str) -> Option<Catalog> {
        snapshot::read(&self.snapshot(database)?)
    }

    fn snapshot(&self, database: &str) -> Option<PathBuf> {
        let user = if let tds::Auth::Sql { user, .. } = &self.options.auth { user.as_str() } else { "" };
        // The login matters, because it decides what is visible.
        Some(self.folder.as_ref()?.join(snapshot::file_name(&[&self.options.server, user, database])))
    }

    /// Reads the names, without columns. `old` saves most of the work when
    /// little has changed: then its columns are still good and stay.
    pub async fn names(&self, database: &str, old: Option<&Catalog>) -> Result<Catalog, Error> {
        let mut lease = self.lease(database).await?;
        self.names_from(&mut lease, NAMES, old).await
    }

    async fn names_from(&self, lease: &mut Lease, sql: &str, old: Option<&Catalog>) -> Result<Catalog, Error> {
        let mut t = lease.query(sql).await?.into_iter();
        let mut catalog = Catalog::default();
        if let Some(r) = t.next().as_ref().and_then(Table::first) {
            catalog.identity = r.text("identity");
            catalog.complete = r.flag("complete");
        }
        for t in t {
            for r in t.rows() {
                let Some(kind) = r.with_column(3, Kind::from_code).flatten() else { continue };
                let number = |c| r.with_column(c, |t| t.parse::<i64>().ok()).flatten().unwrap_or(0);
                catalog.objects.push(Object {
                    id: number(0) as i32,
                    schema: r.with_column(1, |t| t.into()).unwrap_or_default(),
                    name: r.with_column(2, |t| t.into()).unwrap_or_default(),
                    kind,
                    parent: number(4) as i32,
                    modified: r.with_column(5, digits).unwrap_or(0),
                });
            }
        }
        catalog.index();
        let old = old.filter(|o| o.identity == catalog.identity && o.has_columns);
        if let Some(old) = old
            && changed(old, &catalog).is_empty()
        {
            (catalog.texts, catalog.has_columns) = (old.texts.clone(), true);
            catalog.links.clone_from(&old.links);
            keep(&mut catalog, old, &Fresh::default());
        }
        Ok(catalog)
    }

    /// Names and columns. With `old`, only columns of changed objects are read.
    pub async fn catalog(&self, database: &str, old: Option<&Catalog>) -> Result<Catalog, Error> {
        let mut catalog = self.names(database, old).await?;
        if !catalog.has_columns {
            self.add_columns(database, &mut catalog, old).await?;
        }
        Ok(catalog)
    }

    /// Reads the columns that [`names`](Self::names) left out, and keeps the
    /// result for the next start.
    pub async fn add_columns(&self, database: &str, catalog: &mut Catalog, old: Option<&Catalog>) -> Result<(), Error> {
        let old = old.filter(|o| o.identity == catalog.identity && o.has_columns);
        let since = old.and_then(|o| changed(o, catalog).into_iter().min()).map(date).unwrap_or("19000101".into());
        let mut lease = self.lease(database).await?;
        columns_from(&mut lease, &COLUMNS.replace("sys.all_", "sys.").replace("$since", &since).replace("$which", OURS), catalog, old)
            .await?;
        drop(lease);
        if let Some(file) = self.snapshot(database) {
            // Only a convenience, so a full disk is no reason to fail.
            let _ = snapshot::write(&file, catalog);
        }
        Ok(())
    }

    /// SQL Server's own views, procedures and functions. They only change with
    /// the server's version, so they are read once and kept.
    pub async fn system(&self) -> Result<Catalog, Error> {
        const VERSION: &str = "SELECT CONVERT(nvarchar(50), SERVERPROPERTY('ProductVersion')) AS version";
        // `master` knows some more names than others. Whoever is a user of one
        // database only, without a login, may not enter it.
        let mut lease = match self.lease("master").await {
            Err(Error::Server(_)) if !self.options.database.is_empty() => self.lease(&self.options.database).await?,
            l => l?,
        };
        let version = lease.query(VERSION).await?.first().and_then(Table::first).map(|r| r.text("version")).unwrap_or_default();
        // Not the name of any database.
        let file = self.snapshot("\0system");
        if let Some(kept) = file.as_ref().and_then(|f| snapshot::read(f)).filter(|c| c.identity == version) {
            return Ok(kept);
        }
        let mut catalog = self.names_from(&mut lease, SYSTEM_NAMES, None).await?;
        columns_from(&mut lease, &COLUMNS.replace("$since", "19000101").replace("$which", "o.schema_id IN (3, 4)"), &mut catalog, None)
            .await?;
        (catalog.identity, catalog.complete) = (version, true);
        if let Some(f) = file {
            let _ = snapshot::write(&f, &catalog);
        }
        Ok(catalog)
    }
}

/// Lists that were read again, by object.
#[derive(Default)]
pub(crate) struct Fresh {
    columns: HashMap<i32, Vec<Column>>,
    parameters: HashMap<i32, Vec<Column>>,
}

/// Fills in columns, parameters and keys. What did not change is taken over
/// from `old`.
async fn columns_from(lease: &mut Lease, sql: &str, catalog: &mut Catalog, old: Option<&Catalog>) -> Result<(), Error> {
    let tables = lease.query(sql).await?;
    let mut fresh = Fresh::default();
    catalog.texts = old.map(|o| o.texts.clone()).unwrap_or_default();
    let [columns, parameters, keys] = tables.as_slice() else { return Err(lost()) };
    for (table, to) in [(columns, &mut fresh.columns), (parameters, &mut fresh.parameters)] {
        for r in table.rows() {
            let number = |c| r.with_column(c, |t| t.parse::<i64>().ok()).flatten().unwrap_or(0);
            let shown = r.with_column(2, |t| type_name(t, number(3), number(4), number(5))).unwrap_or_default();
            let name = r.with_column(1, |t| catalog.texts.add(t)).unwrap_or_default();
            let mut flags = 0;
            for (column, flag) in [(6, NULLABLE), (7, IDENTITY), (8, COMPUTED), (9, PRIMARY), (10, OUTPUT)] {
                flags |= if number(column) != 0 { flag } else { 0 };
            }
            let type_name = catalog.texts.add(&shown);
            to.entry(number(0) as i32).or_default().push(Column { name, type_name, flags });
        }
    }
    let mut last = None;
    for r in keys.rows() {
        let number = |c| r.with_column(c, |t| t.parse::<i64>().ok()).flatten().unwrap_or(0) as i32;
        let mut text = |c| r.with_column(c, |t| catalog.texts.add(t)).unwrap_or_default();
        let (key, pair) = (number(0), (text(3), text(4)));
        if last != Some(key) {
            catalog.links.push(Link { from: number(1), to: number(2), pairs: vec![] });
        }
        last = Some(key);
        if let Some(l) = catalog.links.last_mut() {
            l.pairs.push(pair);
        }
    }
    keep(catalog, old.unwrap_or(&Catalog::default()), &fresh);
    catalog.has_columns = true;
    Ok(())
}

impl Lease {
    /// Runs catalog SQL with placeholders for older servers.
    pub async fn query(&mut self, sql: &str) -> Result<Vec<Table>, Error> {
        let columns = self.columns.clone();
        let slot = self.slot.as_mut().ok_or_else(lost)?;
        let c = slot.connection.as_mut().ok_or_else(lost)?;
        match tokio::time::timeout(PATIENCE, columns.query(c, sql)).await {
            Ok(r) => r,
            Err(_) => {
                slot.connection = None; // still busy, so not usable again
                Err(Error::Connection("The server did not answer in time.".into()))
            }
        }
    }

    /// The same for one object, whose number is `@id` in the SQL. The server
    /// keeps the plan and uses it for the next object, which saves far more
    /// time than running takes.
    pub async fn query_object(&mut self, sql: &str, id: i32) -> Result<Vec<Table>, Error> {
        let sql = self.columns.adapt(sql);
        self.query(&format!("EXEC sys.sp_executesql {}, N'@id int', @id = {id}", crate::text_literal(&sql))).await
    }

    /// Only those who may read everything may ask what needs what. For others, such as
    /// `db_ddladmin`, there is an older view, which everybody may read. It does not know
    /// about what was made before the thing it needs. `false` when it was asked.
    pub async fn dependencies(&mut self, sql: &str, id: Option<i32>) -> Result<(Vec<Table>, bool), Error> {
        const NEW: &str = "sys.sql_expression_dependencies d";
        const OLD: &str = "(SELECT object_id AS referencing_id, referenced_major_id AS referenced_id, referenced_minor_id, \
            CASE class WHEN 2 THEN 6 WHEN 3 THEN 10 ELSE 1 END AS referenced_class, CASE class WHEN 0 THEN 0 ELSE 1 END AS is_schema_bound_reference \
            FROM sys.sql_dependencies) d";
        const MAY: &str = "SELECT HAS_PERMS_BY_NAME('sys.sql_expression_dependencies', 'OBJECT', 'SELECT') AS may;";
        let all = self.query(MAY).await?.first().and_then(Table::first).is_some_and(|r| r.flag("may"));
        let sql = if all { sql.to_string() } else { sql.replace(NEW, OLD) };
        let t = match id {
            Some(id) => self.query_object(&sql, id).await?,
            None => self.query(&sql).await?,
        };
        Ok((t, all))
    }

    /// The connection itself, for reading large tables.
    pub fn connection(&mut self) -> Result<&mut Connection, Error> {
        self.slot.as_mut().and_then(|s| s.connection.as_mut()).ok_or_else(lost)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(slot) = self.slot.take() else { return };
        let (uses, shared) = (slot.uses, self.shared.clone());
        drop(slot);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                tokio::time::sleep(IDLE).await;
                let mut slot = shared.lock().await;
                if slot.uses == uses
                    && let Some(c) = slot.connection.take()
                {
                    c.close().await;
                }
            });
        }
    }
}

fn lost() -> Error {
    Error::Connection("The connection was lost.".into())
}

/// Digits of a date, as one number: 2026-12-22 16:52:00.270 is 20261222165200270.
fn digits(t: &str) -> u64 {
    t.bytes().filter(u8::is_ascii_digit).fold(0, |n, d| n * 10 + u64::from(d - b'0'))
}

/// The other way around, in a form that no language setting changes.
fn date(n: u64) -> String {
    let d = format!("{n:017}");
    format!("{}-{}-{}T{}:{}:{}.{}", &d[..4], &d[4..6], &d[6..8], &d[8..10], &d[10..12], &d[12..14], &d[14..17])
}

/// When the objects that are new or different were changed.
fn changed(old: &Catalog, new: &Catalog) -> Vec<u64> {
    let same = |o: &&Object| {
        let before = old.by_id.get(&(o.id, o.kind == Kind::Type)).map(|i| &old.objects[*i as usize]);
        !(o.kind.has_columns() || o.kind.has_parameters()) || before.is_some_and(|b| b.modified == o.modified && b.kind == o.kind)
    };
    new.objects.iter().filter(|o| !same(o)).map(|o| o.modified).collect()
}

/// Lays out the lists again: fresh ones where there are any, else the old.
pub(crate) fn keep(catalog: &mut Catalog, old: &Catalog, fresh: &Fresh) {
    let (mut columns, mut parameters) = (Lists::default(), Lists::default());
    for o in &catalog.objects {
        if o.kind.has_columns() {
            columns.add(o.id, fresh.columns.get(&o.id).map_or_else(|| old.columns.of(o.id), Vec::as_slice));
        }
        if o.kind.has_parameters() {
            parameters.add(o.id, fresh.parameters.get(&o.id).map_or_else(|| old.parameters.of(o.id), Vec::as_slice));
        }
    }
    (catalog.columns, catalog.parameters) = (columns, parameters);
}

/// The first result says which database this is, the others list its objects.
const NAMES: &str = "\
SELECT CONVERT(varchar(23), create_date, 121) + ' ' + CAST(database_id AS varchar(10)) AS [identity], \
    ISNULL(HAS_PERMS_BY_NAME(NULL, 'DATABASE', 'VIEW DEFINITION'), 0) AS complete FROM sys.databases WHERE database_id = DB_ID();
SELECT o.object_id, s.name, o.name, RTRIM(o.type), o.parent_object_id, CONVERT(char(23), o.modify_date, 121)
FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
WHERE (o.is_ms_shipped = 0 OR DB_ID() = 4) AND o.type IN ('U', 'V', 'P', 'FN', 'IF', 'TF', 'PC', 'FS', 'FT', 'AF', 'TR', 'TA', 'SO', 'SN')
UNION ALL
SELECT object_id, '', name, 'DT', 0, CONVERT(char(23), modify_date, 121) FROM sys.triggers WHERE parent_class = 0 AND is_ms_shipped = 0
UNION ALL
SELECT tt.type_table_object_id, s.name, tt.name, 'TT', 0, CONVERT(char(23), o.modify_date, 121)
FROM sys.table_types tt JOIN sys.schemas s ON s.schema_id = tt.schema_id JOIN sys.all_objects o ON o.object_id = tt.type_table_object_id
UNION ALL
SELECT t.user_type_id, s.name, t.name, 'UT', 0, '' FROM sys.types t JOIN sys.schemas s ON s.schema_id = t.schema_id
WHERE t.is_user_defined = 1 AND t.is_table_type = 0;";

/// The same for what belongs to SQL Server itself.
const SYSTEM_NAMES: &str = "\
SELECT 'x' AS [identity], 1 AS complete;
SELECT o.object_id, s.name, o.name, CASE o.type WHEN 'X' THEN 'P' ELSE RTRIM(o.type) END, 0, ''
FROM sys.all_objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
WHERE o.schema_id IN (3, 4) AND o.type IN ('V', 'P', 'X', 'FN', 'IF', 'TF');";

/// Everything in a database that people made, and the types of tables.
const OURS: &str = "(o.is_ms_shipped = 0 OR DB_ID() = 4 OR o.type = 'TT')";

/// Columns, parameters and foreign keys, for objects changed since `$since`.
/// Foreign keys are few, so all of them are read. Whoever may read a table may
/// still not see the types that people made. Then the one below it is named.
const COLUMNS: &str = "\
SELECT c.object_id, {?edge_constraints|CASE WHEN c.graph_type IN (2, 5, 8) THEN LEFT(c.name, LEN(c.name) - 33) ELSE c.name END|c.name}, ISNULL(t.name, ISNULL(TYPE_NAME(c.system_type_id), 'unknown')), c.max_length, c.precision, c.scale, c.is_nullable, c.is_identity, c.is_computed, \
    CASE WHEN k.object_id IS NULL THEN 0 ELSE 1 END, 0
FROM sys.all_objects o JOIN sys.all_columns c ON c.object_id = o.object_id LEFT JOIN sys.types t ON t.user_type_id = c.user_type_id
LEFT JOIN (SELECT ic.object_id, ic.column_id FROM sys.indexes i JOIN sys.index_columns ic \
    ON ic.object_id = i.object_id AND ic.index_id = i.index_id WHERE i.is_primary_key = 1) k \
    ON k.object_id = c.object_id AND k.column_id = c.column_id
WHERE o.modify_date >= '$since' AND o.type IN ('U', 'V', 'IF', 'TF', 'TT') AND ISNULL({c:columns.graph_type|2}, 2) IN (2, 5, 8) AND $which
ORDER BY c.object_id, c.column_id;
SELECT p.object_id, p.name, ISNULL(t.name, ISNULL(TYPE_NAME(p.system_type_id), 'unknown')), p.max_length, p.precision, p.scale, 0, 0, 0, 0, p.is_output
FROM sys.all_objects o JOIN sys.all_parameters p ON p.object_id = o.object_id LEFT JOIN sys.types t ON t.user_type_id = p.user_type_id
WHERE o.modify_date >= '$since' AND o.type IN ('P', 'X', 'FN', 'IF', 'TF') AND p.parameter_id > 0 AND $which
ORDER BY p.object_id, p.parameter_id;
SELECT k.constraint_object_id, k.parent_object_id, k.referenced_object_id, a.name, b.name
FROM sys.foreign_key_columns k JOIN sys.columns a ON a.object_id = k.parent_object_id AND a.column_id = k.parent_column_id
JOIN sys.columns b ON b.object_id = k.referenced_object_id AND b.column_id = k.referenced_column_id
ORDER BY k.constraint_object_id, k.constraint_column_id;";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_survive_as_numbers() {
        assert_eq!(digits("2026-12-22 16:52:00.270"), 20_261_222_165_200_270);
        assert_eq!(date(20_261_222_165_200_270), "2026-12-22T16:52:00.270");
        assert_eq!(date(0), "0000-00-00T00:00:00.000");
    }

    #[test]
    fn only_changed_objects_lose_their_columns() {
        let old = crate::catalog::tests::sample();
        let mut new = old.clone();
        new.objects.iter_mut().filter(|o| o.id == 3).for_each(|o| o.modified = 5);
        assert_eq!(changed(&old, &new), [5]);
        assert_eq!(changed(&old, &old), [0u64; 0]);
        let id = new.texts.add("New");
        let ty = new.texts.add("int");
        let fresh = Fresh { columns: HashMap::from([(3, vec![Column { name: id, type_name: ty, flags: 0 }])]), ..Default::default() };
        keep(&mut new, &old, &fresh);
        assert_eq!(new.columns(3).map(|c| c.name.to_string()).collect::<Vec<_>>(), ["New"]);
        assert_eq!(new.columns(2).len(), 3);
    }
}
