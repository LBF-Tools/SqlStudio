//! Background connections to one server, apart from those of the query tabs.

use crate::catalog::{COMPUTED, Catalog, Column, IDENTITY, Kind, NULLABLE, Object, PRIMARY};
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
        let key = database.to_lowercase();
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
        // about; if one cannot be entered, opening it says so.
        const SQL: &str = "SELECT name, CASE WHEN database_id <= 4 THEN 1 ELSE 0 END AS system, LOWER(state_desc) AS state, \
            CASE WHEN state <> 0 THEN 0 WHEN is_auto_close_on = 1 AND is_cleanly_shutdown = 1 THEN 1 ELSE HAS_DBACCESS(name) END AS access FROM sys.databases WHERE source_database_id IS NULL ORDER BY name";
        // Not `master`: a contained user may only enter their own database.
        let mut lease = self.lease(&self.options.database).await?;
        let t = lease.query(SQL).await?;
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
        let mut t = lease.query(NAMES).await?.into_iter();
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
            keep_columns(&mut catalog, old, &HashMap::new());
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
        let tables = lease.query(&COLUMNS.replace("$since", &since)).await?;
        let mut fresh: HashMap<i32, Vec<Column>> = HashMap::new();
        catalog.texts = old.map(|o| o.texts.clone()).unwrap_or_default();
        for r in tables.iter().flat_map(Table::rows) {
            let number = |c| r.with_column(c, |t| t.parse::<i64>().ok()).flatten().unwrap_or(0);
            let shown = r.with_column(2, |t| type_name(t, number(3), number(4), number(5))).unwrap_or_default();
            let name = r.with_column(1, |t| catalog.texts.add(t)).unwrap_or_default();
            let mut flags = 0;
            for (column, flag) in [(6, NULLABLE), (7, IDENTITY), (8, COMPUTED), (9, PRIMARY)] {
                flags |= if number(column) != 0 { flag } else { 0 };
            }
            let type_name = catalog.texts.add(&shown);
            fresh.entry(number(0) as i32).or_default().push(Column { name, type_name, flags });
        }
        drop(lease);
        keep_columns(catalog, old.unwrap_or(&Catalog::default()), &fresh);
        catalog.has_columns = true;
        if let Some(file) = self.snapshot(database) {
            // Only a convenience, so a full disk is no reason to fail.
            let _ = snapshot::write(&file, catalog);
        }
        Ok(())
    }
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
        !o.kind.has_columns() || before.is_some_and(|b| b.modified == o.modified && b.kind == o.kind)
    };
    new.objects.iter().filter(|o| !same(o)).map(|o| o.modified).collect()
}

/// Lays out the columns again: fresh ones where there are any, else the old.
pub(crate) fn keep_columns(catalog: &mut Catalog, old: &Catalog, fresh: &HashMap<i32, Vec<Column>>) {
    let (mut all, mut ranges) = (vec![], HashMap::new());
    for o in catalog.objects.iter().filter(|o| o.kind.has_columns()) {
        let start = all.len() as u32;
        if let Some(f) = fresh.get(&o.id) {
            all.extend_from_slice(f);
        } else if let Some(r) = old.ranges.get(&o.id) {
            all.extend_from_slice(&old.columns[r.start as usize..r.end as usize]);
        }
        ranges.insert(o.id, start..all.len() as u32);
    }
    (catalog.columns, catalog.ranges) = (all, ranges);
}

/// The first result says which database this is, the others list its objects.
const NAMES: &str = "\
SELECT CONVERT(varchar(23), create_date, 121) + ' ' + CAST(database_id AS varchar(10)) AS [identity], \
    ISNULL(HAS_PERMS_BY_NAME(NULL, 'DATABASE', 'VIEW DEFINITION'), 0) AS complete FROM sys.databases WHERE database_id = DB_ID();
SELECT o.object_id, s.name, o.name, RTRIM(o.type), o.parent_object_id, CONVERT(char(23), o.modify_date, 121)
FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
WHERE o.is_ms_shipped = 0 AND o.type IN ('U', 'V', 'P', 'FN', 'IF', 'TF', 'PC', 'FS', 'FT', 'AF', 'TR', 'TA', 'SO', 'SN')
UNION ALL
SELECT object_id, '', name, 'DT', 0, CONVERT(char(23), modify_date, 121) FROM sys.triggers WHERE parent_class = 0 AND is_ms_shipped = 0
UNION ALL
SELECT tt.type_table_object_id, s.name, tt.name, 'TT', 0, CONVERT(char(23), o.modify_date, 121)
FROM sys.table_types tt JOIN sys.schemas s ON s.schema_id = tt.schema_id JOIN sys.all_objects o ON o.object_id = tt.type_table_object_id
UNION ALL
SELECT t.user_type_id, s.name, t.name, 'UT', 0, '' FROM sys.types t JOIN sys.schemas s ON s.schema_id = t.schema_id
WHERE t.is_user_defined = 1 AND t.is_table_type = 0;";

const COLUMNS: &str = "\
SELECT c.object_id, c.name, t.name, c.max_length, c.precision, c.scale, c.is_nullable, c.is_identity, c.is_computed, \
    CASE WHEN k.object_id IS NULL THEN 0 ELSE 1 END
FROM sys.all_objects o JOIN sys.all_columns c ON c.object_id = o.object_id JOIN sys.types t ON t.user_type_id = c.user_type_id
LEFT JOIN (SELECT ic.object_id, ic.column_id FROM sys.indexes i JOIN sys.index_columns ic \
    ON ic.object_id = i.object_id AND ic.index_id = i.index_id WHERE i.is_primary_key = 1) k \
    ON k.object_id = c.object_id AND k.column_id = c.column_id
WHERE o.modify_date >= '$since' AND o.type IN ('U', 'V', 'IF', 'TF', 'TT') \
    AND (o.is_ms_shipped = 0 OR o.object_id IN (SELECT type_table_object_id FROM sys.table_types))
ORDER BY c.object_id, c.column_id;";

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
        let fresh = HashMap::from([(3, vec![Column { name: id, type_name: ty, flags: 0 }])]);
        keep_columns(&mut new, &old, &fresh);
        assert_eq!(new.columns(3).map(|c| c.name.to_string()).collect::<Vec<_>>(), ["New"]);
        assert_eq!(new.columns(2).len(), 3);
    }
}
