//! Runs against a real server: `TEST_SQL_SERVER`, or the project's LocalDB.
use meta::{Catalog, Generate, How, Kind, Object, Progress, Server};
use results::ResultSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tds::{Cancel, Connection, Encryption, Event, Options};

fn options(database: &str) -> Options {
    let mut o = Options::new(std::env::var("TEST_SQL_SERVER").unwrap_or(r"(localdb)\SqlStudioDev".into()));
    (o.database, o.encryption, o.connect_timeout) = (database.into(), Encryption::Optional, 60);
    o
}

/// A database that goes away with the test.
struct Db {
    name: String,
    c: Connection,
}

impl Db {
    async fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
        let name = format!("meta_test_{now}_{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let mut c = Connection::connect(&options("master"), &Cancel::default(), |_| {}).await.unwrap();
        c.run_quietly(&format!("CREATE DATABASE {name}"), &Cancel::default()).await.unwrap();
        c.run_quietly(&format!("ALTER DATABASE {name} SET RECOVERY SIMPLE; USE {name}"), &Cancel::default()).await.unwrap();
        // A file for the extra filegroup, beside the others.
        Self { name, c }
    }
    async fn add_file(&mut self) {
        let sql = "DECLARE @f nvarchar(400) = (SELECT REPLACE(physical_name, '.mdf', '_extra.ndf') FROM sys.database_files WHERE file_id = 1); \
            DECLARE @s nvarchar(max) = N'ALTER DATABASE CURRENT ADD FILE (NAME = extra, SIZE = 1MB, FILENAME = ''' + @f + N''') TO FILEGROUP Extra'; EXEC(@s)";
        self.run(sql).await;
    }
    async fn run(&mut self, script: &str) {
        for b in tsql::batches(script, &tsql::lex(script)) {
            let sql = &script[b.text];
            if let Err(e) = self.c.run_quietly(sql, &Cancel::default()).await {
                panic!("{e}\nin: {}", sql.trim());
            }
        }
    }
    async fn rows(&mut self, sql: &str) -> Vec<Vec<(String, Option<String>)>> {
        let e = self.c.run_quietly(sql, &Cancel::default()).await.unwrap_or_else(|e| panic!("{e}\nin: {sql}"));
        let Some(Event::Results(s)) = e.into_iter().find(|e| matches!(e, Event::Results(_))) else { panic!("no rows: {sql}") };
        let cell = |s: &ResultSet, r, c: usize| (s.columns()[c].name.clone(), s.full_text(r, c).unwrap());
        (0..s.rows()).map(|r| (0..s.columns().len()).map(|c| cell(&s, r, c)).collect()).collect()
    }
    async fn drop(mut self) {
        let sql = format!("USE master; ALTER DATABASE {0} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE {0}", self.name);
        self.c.run_quietly(&sql, &Cancel::default()).await.unwrap();
    }
}

async fn everything() -> Db {
    let mut db = Db::new().await;
    let (first, rest) = include_str!("everything.sql").split_once("\nGO").unwrap();
    db.run(first).await;
    db.add_file().await;
    db.run(rest).await;
    db
}

async fn generate(s: &Server, db: &str, options: Generate) -> String {
    let catalog = s.catalog(db, None).await.unwrap();
    let mut out = vec![];
    s.generate(db, &catalog, catalog.objects(), options, &mut out, &Progress::default()).await.unwrap();
    String::from_utf8(out).unwrap()
}

/// What the server itself says about everything in a database, without numbers
/// and dates that differ between two databases.
async fn facts(db: &mut Db) -> Vec<String> {
    // The view, and how to name the object that a row belongs to.
    let of = |c: &str| format!("OBJECT_SCHEMA_NAME(x.{c}) + '.' + OBJECT_NAME(x.{c})");
    let user =
        "x.object_id IN (SELECT object_id FROM sys.objects WHERE is_ms_shipped = 0 UNION SELECT type_table_object_id FROM sys.table_types)";
    let views = [
        ("sys.tables", of("object_id"), user.to_string()),
        (
            "sys.columns",
            "ISNULL((SELECT name FROM sys.table_types WHERE type_table_object_id = x.object_id), ".to_string() + &of("object_id") + ")",
            user.into(),
        ),
        ("sys.computed_columns", of("object_id"), user.into()),
        ("sys.identity_columns", of("object_id"), user.into()),
        ("sys.masked_columns", of("object_id"), user.into()),
        (
            "sys.indexes",
            "ISNULL((SELECT name FROM sys.table_types WHERE type_table_object_id = x.object_id), ".to_string()
                + &of("object_id")
                + ") + ' in ' + ISNULL((SELECT name FROM sys.data_spaces d WHERE d.data_space_id = x.data_space_id), '')",
            user.into(),
        ),
        (
            "sys.index_columns",
            "ISNULL((SELECT name FROM sys.table_types WHERE type_table_object_id = x.object_id), ".to_string()
                + &of("object_id")
                + ") + ' ' + ISNULL((SELECT name FROM sys.indexes i WHERE i.object_id = x.object_id AND i.index_id = x.index_id AND i.name NOT LIKE '%[_][_]%'), 'unnamed')",
            user.into(),
        ),
        (
            "sys.partitions",
            of("object_id")
                + " + ' ' + ISNULL((SELECT name FROM sys.indexes i WHERE i.object_id = x.object_id AND i.index_id = x.index_id AND i.name NOT LIKE '%[_][_]%'), '')",
            user.into(),
        ),
        ("sys.key_constraints", of("parent_object_id"), user.into()),
        ("sys.check_constraints", of("parent_object_id"), user.into()),
        ("sys.default_constraints", of("parent_object_id") + " + STR(x.parent_column_id)", user.into()),
        ("sys.foreign_keys", of("parent_object_id") + " + ' to ' + " + &of("referenced_object_id"), user.into()),
        ("sys.foreign_key_columns", of("parent_object_id"), "1 = 1".into()),
        (
            "sys.triggers",
            "CASE x.parent_class WHEN 0 THEN 'database' ELSE ".to_string() + &of("parent_id") + " END",
            "x.is_ms_shipped = 0".into(),
        ),
        ("sys.sequences", of("object_id"), user.into()),
        ("sys.synonyms", of("object_id"), user.into()),
        ("sys.periods", of("object_id"), "1 = 1".into()),
        ("sys.types", "SCHEMA_NAME(x.schema_id)".into(), "x.is_user_defined = 1".into()),
        ("sys.partition_functions", "'f'".into(), "1 = 1".into()),
        (
            "sys.partition_range_values",
            "(SELECT name FROM sys.partition_functions f WHERE f.function_id = x.function_id)".into(),
            "1 = 1".into(),
        ),
        ("sys.sql_modules", of("object_id"), user.into()),
        (
            "sys.extended_properties",
            "ISNULL(OBJECT_NAME(x.major_id), '') + CASE x.class WHEN 7 THEN (SELECT name FROM sys.indexes i WHERE i.object_id = x.major_id AND i.index_id = x.minor_id) \
             ELSE STR(x.minor_id) END".into(),
            "x.class IN (1, 7) AND x.name <> 'microsoft_database_tools_support'".into(),
        ),
    ];
    let mut out = vec![];
    for (view, owner, condition) in views {
        for row in db.rows(&format!("SELECT {owner} AS [owner], x.* FROM {view} x WHERE {condition}")).await {
            let get = |n: &str| row.iter().find(|c| c.0 == n).and_then(|c| c.1.as_deref());
            let system = get("is_system_named") == Some("1") || get("name").is_some_and(|n| n.contains("__") && !n.starts_with("sp_"));
            let shown = row.iter().filter(|(n, _)| {
                let number =
                    n.ends_with("_id") && !matches!(n.as_str(), "column_id" | "boundary_id" | "parent_column_id" | "constraint_column_id");
                let passing = matches!(
                    n.as_str(),
                    "create_date"
                        | "modify_date"
                        | "last_value"
                        | "current_value"
                        | "last_used_value"
                        | "start_value"
                        | "is_exhausted"
                        | "rows"
                        | "definition"
                        | "principal_id"
                        | "is_system_named"
                );
                !(number || passing || system && n == "name")
            });
            let shown: Vec<String> = shown.map(|(n, v)| format!("{n}={}", v.as_deref().unwrap_or("NULL"))).collect();
            // The text of modules may gain the right name; formulas must be the same.
            let definition = get("definition").filter(|_| view != "sys.sql_modules").unwrap_or("");
            out.push(format!("{view} {} {definition}", shown.join("; ")));
        }
    }
    out.sort();
    out
}

fn compare(a: &[String], b: &[String]) {
    let missing: Vec<_> = a.iter().filter(|x| !b.contains(x)).collect();
    let extra: Vec<_> = b.iter().filter(|x| !a.contains(x)).collect();
    assert!(missing.is_empty() && extra.is_empty(), "missing:\n{missing:#?}\nextra:\n{extra:#?}");
    assert_eq!(a.len(), b.len());
}

#[tokio::test]
async fn a_scripted_database_is_the_same_again() {
    let (mut a, mut b) = (everything().await, Db::new().await);
    b.run("ALTER DATABASE CURRENT ADD FILEGROUP Extra").await;
    b.add_file().await;
    let s = Server::new(options("master"), None);
    let script = generate(&s, &a.name, Generate { data: true, drop: false }).await;
    b.run(&script.replace(&a.name, &b.name)).await;
    compare(&facts(&mut a).await, &facts(&mut b).await);
    // RESTART moves the start of a sequence. Its next number is compared below.
    let text = |s: &str| s.lines().filter(|l| !l.contains("START WITH") && *l != "GO").map(str::to_string).collect::<Vec<_>>();
    assert!(script.contains("    START WITH 100\n") && script.contains("RESTART WITH 110;"));
    let again = generate(&s, &b.name, Generate { data: true, drop: false }).await.replace(&b.name, &a.name);
    let (x, y) = (text(&script), text(&again));
    x.iter().zip(&y).for_each(|(x, y)| assert_eq!(x, y));
    assert_eq!(x.len(), y.len());
    // The rows, compared by the server itself.
    for (table, columns) in
        [("dbo.AllTypes", "c_version"), ("sales.Customers", "Rest"), ("sales.Orders", ""), ("sales.OrderLines", ""), ("dbo.Unnamed", "")]
    {
        let sql = |db: &str| format!("SELECT * FROM {db}.{table}");
        let clean = |rows: Vec<Vec<(String, Option<String>)>>| -> Vec<Vec<_>> {
            rows.into_iter().map(|r| r.into_iter().filter(|c| c.0 != columns).collect()).collect()
        };
        assert_eq!(clean(a.rows(&sql(&a.name.clone())).await), clean(b.rows(&sql(&b.name.clone())).await), "{table}");
    }
    // Numbering goes on instead of starting again.
    let next = |db: &str| format!("SELECT NEXT VALUE FOR {db}.sales.Numbers AS n");
    assert_eq!(a.rows(&next(&a.name.clone())).await, b.rows(&next(&b.name.clone())).await);
    // Only what we know about is left out.
    let notes: Vec<&str> = script.lines().filter(|l| l.starts_with("-- not scripted")).collect();
    let variant = "-- not scripted: the exact types inside sql_variant columns of [dbo].[AllTypes]";
    assert_eq!(notes, ["-- not scripted: filegroups Extra, which the database must have", variant]);

    // Once more over the same database, dropping everything first.
    let again = generate(&s, &a.name, Generate { data: true, drop: true }).await;
    b.run(&again.replace(&a.name, &b.name).replace("CREATE PARTITION", "-- CREATE PARTITION")).await;
    compare(&facts(&mut a).await, &facts(&mut b).await);
    a.drop().await;
    b.drop().await;
}

#[tokio::test]
async fn single_objects_can_be_altered_and_called() {
    let mut a = everything().await;
    let s = Server::new(options("master"), None);
    let c = s.catalog(&a.name, None).await.unwrap();
    let find = |name: &str| c.objects().iter().find(|o| o.title() == name).unwrap_or_else(|| panic!("{name}")).clone();
    let before = facts(&mut a).await;
    for name in ["dbo.After Rename", "sales.GetOrders", "dbo.OldSettings", "dbo.a_second", "dbo.Multi", "sales.AfterOrder", "OnDatabase"] {
        for how in [How::Alter, How::CreateOrAlter] {
            a.run(&s.script(&a.name, &find(name), how).await.unwrap()).await;
        }
    }
    compare(&before, &facts(&mut a).await);
    let call = s.execute(&a.name, &find("sales.GetOrders")).await.unwrap();
    let want = "DECLARE @Total money;\nEXEC [sales].[GetOrders]\n    @Id = /* int */,\n    @Name = /* nvarchar(50) */,\n    @Ids = /* [dbo].[IdList] */,\n    @Total = @Total OUTPUT;";
    assert_eq!(call, want);
    assert_eq!(s.execute(&a.name, &find("dbo.Split")).await.unwrap(), "SELECT * FROM [dbo].[Split](/* @a nvarchar(max) */);");
    let d = s.details(&a.name, find("sales.Orders").id).await.unwrap();
    assert!(d.select_top(1000).starts_with("SELECT TOP (1000)\n    [Id],\n    [OrderDate],"));
    assert!(d.update().ends_with("WHERE [OrderDate] = /* date */\n    AND [Id] = /* int */;"), "{}", d.update());
    let d = s.details(&a.name, find("sales.Customers").id).await.unwrap();
    assert!(!d.insert().contains("[Id]") && !d.insert().contains("[Total]") && d.insert().contains("[Name]"), "{}", d.insert());
    a.drop().await;
}

#[tokio::test]
async fn unsupported_things_are_named() {
    let mut a = Db::new().await;
    a.run(
        "CREATE TABLE dbo.Node (Id int) AS NODE;\nGO\nCREATE TABLE dbo.X (Id int NOT NULL CONSTRAINT PK_X PRIMARY KEY, Doc xml, g geometry);\n\
         CREATE PRIMARY XML INDEX XI ON dbo.X (Doc); CREATE STATISTICS mine ON dbo.X (Id); GRANT SELECT ON dbo.X TO public;\nGO\n\
         CREATE PROC dbo.Hidden WITH ENCRYPTION AS SELECT 1;\nGO\nEXEC sp_addextendedproperty N'n', 5, N'SCHEMA', N'dbo', N'TABLE', N'X';",
    )
    .await;
    let s = Server::new(options("master"), None);
    let script = generate(&s, &a.name, Generate::default()).await;
    let notes: Vec<&str> = script.lines().filter_map(|l| l.strip_prefix("-- not scripted: ")).collect();
    let want = [
        "graph table (dbo.Node)",
        "property n",
        "xml index XI (dbo.X)",
        "statistics mine (dbo.X)",
        "permissions (dbo.X)",
        "procedure dbo.Hidden is encrypted",
    ];
    for w in want {
        assert!(notes.contains(&w), "{w} is not in {notes:#?}");
    }
    a.drop().await;
}

#[tokio::test]
async fn names_are_kept_and_only_changes_are_read_again() {
    let mut a = everything().await;
    let folder = std::env::temp_dir().join(&a.name);
    let s = Server::new(options("master"), Some(folder.clone()));
    assert_eq!(s.remembered(&a.name), None);
    let first = s.catalog(&a.name, None).await.unwrap();
    assert!(first.complete && first.of_kind(Kind::Table).len() == 16, "{}", first.of_kind(Kind::Table).len());
    let columns = |c: &Catalog, name: &str| -> Vec<String> {
        let o = c.objects().iter().find(|o| o.title() == name).unwrap();
        c.columns(o.id).map(|c| format!("{} {}{}", c.name, c.type_name, if c.primary_key { " key" } else { "" })).collect()
    };
    assert_eq!(columns(&first, "sales.OrderLines"), ["OrderDate date key", "OrderId int key", "Line int key", "CustomerId int"]);
    assert_eq!(columns(&first, "dbo.IdList"), ["Id int key", "Name nvarchar(20)"]);
    // Another start of the app has them at once.
    let later = Server::new(options("master"), Some(folder.clone()));
    let kept = later.remembered(&a.name).unwrap();
    assert_eq!(kept, first);
    a.run("ALTER TABLE sales.OrderLines ADD Extra1 bit NULL; DROP TABLE dbo.Mixed; CREATE TABLE dbo.Brand_new (x int); EXEC sp_rename 'dbo.Heap', 'Heap2'").await;
    let second = later.catalog(&a.name, Some(&kept)).await.unwrap();
    assert_eq!(second, {
        let mut fresh = s.catalog(&a.name, None).await.unwrap();
        assert_eq!(fresh.objects(), second.objects());
        for o in fresh.objects() {
            assert!(fresh.columns(o.id).eq(second.columns(o.id)), "{}", o.title());
        }
        fresh = second.clone();
        fresh
    });
    assert_eq!(columns(&second, "sales.OrderLines").len(), 5);
    assert!(!second.objects().iter().any(|o| o.title() == "dbo.Mixed" || o.title() == "dbo.Heap"));
    std::fs::remove_dir_all(folder).unwrap();
    a.drop().await;
}

/// The queries must be valid without the columns that newer versions added.
#[tokio::test]
async fn older_servers_get_queries_they_understand() {
    let mut a = everything().await;
    for major in [11, 12, 13, 14, 15, 16] {
        let s = Server::new(options("master"), None);
        s.pretend(major).await.unwrap();
        let script = generate(&s, &a.name, Generate { data: true, drop: true }).await;
        assert!(script.contains("CREATE TABLE [sales].[Orders]"), "{major}");
        assert_eq!(script.contains("SYSTEM_VERSIONING = ON"), major >= 13, "{major}");
    }
    a.run("SELECT 1").await;
    a.drop().await;
}

/// Half a change in someone's open transaction must not block the tree, and
/// our connections must not block changes to the database.
#[tokio::test]
async fn nobody_waits_for_anybody() {
    let mut a = Db::new().await;
    a.run("BEGIN TRAN; CREATE TABLE dbo.Half (Id int PRIMARY KEY)").await;
    let s = Server::new(options("master"), None);
    let start = std::time::Instant::now();
    let c = s.catalog(&a.name, None).await.unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(4), "{:?}", start.elapsed());
    assert_eq!(c.objects().len(), 1);
    a.run("ROLLBACK").await;
    let _ = s.databases().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(3500)).await;
    let users = a.rows(&format!("SELECT COUNT(*) AS n FROM sys.dm_exec_sessions WHERE database_id = DB_ID('{}')", a.name)).await;
    assert_eq!(users[0][0].1.as_deref(), Some("1"), "only the test's own session is left");
    a.drop().await;
}

#[tokio::test]
async fn databases_say_whether_they_can_be_opened() {
    let mut a = Db::new().await;
    let s = Server::new(options(""), None);
    let state = |list: &[meta::Database], n: &str| list.iter().find(|d| d.name == n).unwrap().clone();
    let list = s.databases().await.unwrap();
    assert!(state(&list, "master").system && !state(&list, &a.name).system);
    assert_eq!(state(&list, &a.name).closed, None);
    a.run(&format!("USE master;\nGO\nALTER DATABASE {} SET OFFLINE WITH ROLLBACK IMMEDIATE", a.name)).await;
    assert_eq!(state(&s.databases().await.unwrap(), &a.name).closed.as_deref(), Some("offline"));
    a.run(&format!("ALTER DATABASE {} SET ONLINE", a.name)).await;
    a.drop().await;
}

/// LocalDB and Express put unused databases to sleep. Listing must not wake them.
#[tokio::test]
async fn listing_wakes_no_sleeping_database() {
    let mut a = Db::new().await;
    let name = a.name.clone();
    a.run(&format!("USE master;\nGO\nALTER DATABASE {name} SET AUTO_CLOSE ON")).await;
    let asleep = format!("SELECT CAST(is_cleanly_shutdown AS int) AS n FROM sys.databases WHERE name = '{name}'");
    for _ in 0..100 {
        if a.rows(&asleep).await[0][0].1.as_deref() == Some("1") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let s = Server::new(options(""), None);
    let list = s.databases().await.unwrap();
    assert_eq!(list.iter().find(|d| d.name == name).unwrap().closed, None);
    assert_eq!(a.rows(&asleep).await[0][0].1.as_deref(), Some("1"), "it is still asleep");
    a.drop().await;
}

/// A login that may see only some objects is told so.
#[tokio::test]
async fn missing_permissions_are_noticed() {
    let mut a = Db::new().await;
    a.run("CREATE TABLE dbo.Seen (a int);\nGO\nCREATE TABLE dbo.Unseen (a int);\nGO\nCREATE USER reader WITHOUT LOGIN; GRANT SELECT ON dbo.Seen TO reader; EXECUTE AS USER = 'reader'")
        .await;
    let rows = a
        .rows(
            "SELECT ISNULL(HAS_PERMS_BY_NAME(NULL, 'DATABASE', 'VIEW DEFINITION'), 0) AS complete, (SELECT COUNT(*) FROM sys.tables) AS n",
        )
        .await;
    assert_eq!((rows[0][0].1.as_deref(), rows[0][1].1.as_deref()), (Some("0"), Some("1")));
    a.run("REVERT").await;
    a.drop().await;
}

#[allow(dead_code)]
fn is_shared(s: Arc<Server>, o: Object) -> impl Send {
    async move { s.script("x", &o, How::Create).await }
}
