//! Runs against a real server: `TEST_SQL_SERVER`, or the project's LocalDB.
use meta::{
    Activity, Agent, Backup, BackupKind, Catalog, CheckPart, Design, Field, ForeignPart, Generate, How, Import, ImportColumn, IndexPart,
    JobOutcome, Kind, Object, Progress, Restore, Server, Session, SessionText, StoreState, TraceFilter, Work, chain,
};
use results::ResultSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tds::{Cancel, Connection, Encryption, Event, Options};

fn options(database: &str) -> Options {
    let mut o = Options::new(std::env::var("TEST_SQL_SERVER").unwrap_or(r"(localdb)\SqlStudioDev".into()));
    // Another server may want a login. It is never written down here.
    if let (Ok(user), Ok(password)) = (std::env::var("TEST_SQL_USER"), std::env::var("TEST_SQL_PASSWORD")) {
        o.auth = tds::Auth::Sql { user, password };
    }
    (o.database, o.encryption, o.connect_timeout) = (database.into(), Encryption::Optional, 60);
    o
}

/// The first LocalDB 2017 forgets a backslash and wants its files in `C:\Users`, so it is
/// told where they go (KB4096875). Everywhere else the server decides.
fn new_database(name: &str, collation: &str) -> String {
    format!(
        "DECLARE @p nvarchar(400) = CONVERT(nvarchar(400), SERVERPROPERTY('InstanceDefaultDataPath')), @s nvarchar(max) = N'CREATE DATABASE {name}'; \
         IF @p NOT LIKE N'%[\\/]' SET @s += N' ON (NAME = {name}, FILENAME = ''' + @p + N'\\{name}.mdf'')'; \
         SET @s += N' {collation}'; EXEC(@s);"
    )
}

/// The server makes one database at a time. Whoever waits too long for a turn gets an
/// error, and everybody else waits for locks meanwhile. So the tests stand in a queue, and
/// those of other programs are only waited for.
async fn create(c: &mut Connection, sql: &str) {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = TURN.lock().await;
    for left in (0..10).rev() {
        match c.run_quietly(sql, &Cancel::default()).await {
            Ok(_) => return,
            Err(tds::Error::Server(m)) if left > 0 && m.iter().any(|m| m.number == 1807) => {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            Err(e) => panic!("{e}\nin: {sql}"),
        }
    }
}

/// A database that goes away with the test.
struct Db {
    name: String,
    c: Connection,
    /// 13 is SQL Server 2016, 14 is 2017, 15 is 2019, 16 is 2022, 17 is 2025.
    major: u8,
}

impl Db {
    async fn new() -> Self {
        Self::on(options("master")).await
    }
    async fn on(server: Options) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
        let name = format!("meta_test_{now}_{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let mut c = Connection::connect(&server, &Cancel::default(), |_| {}).await.unwrap();
        create(&mut c, &new_database(&name, "")).await;
        c.run_quietly(&format!("ALTER DATABASE {name} SET RECOVERY SIMPLE; USE {name}"), &Cancel::default()).await.unwrap();
        // A file for the extra filegroup, beside the others.
        let major = c.server_version().unwrap().0;
        Self { name, c, major }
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
    everything_since(u8::MAX).await
}

/// Only what a server of this version knows, too.
async fn everything_since(major: u8) -> Db {
    let mut db = Db::new().await;
    let mut all = include_str!("everything.sql").to_string();
    // Without what this server does not know yet.
    for (since, what) in [(14, ", HISTORY_RETENTION_PERIOD = 6 MONTHS"), (15, ", OPTIMIZE_FOR_SEQUENTIAL_KEY = ON"), (16, " ORDER (Day)")] {
        assert!(all.contains(what), "{what}");
        if db.major.min(major) < since {
            all = all.replace(what, "");
        }
    }
    let (first, rest) = all.split_once("\nGO").unwrap();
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
            "CASE x.class WHEN 3 THEN SCHEMA_NAME(x.major_id) WHEN 6 THEN TYPE_NAME(x.major_id) ELSE ISNULL(OBJECT_NAME(x.major_id), '') END + CASE x.class WHEN 7 THEN (SELECT name FROM sys.indexes i WHERE i.object_id = x.major_id AND i.index_id = x.minor_id) \
             ELSE STR(x.minor_id) END".into(),
            "x.class IN (1, 2, 3, 6, 7) AND x.name <> 'microsoft_database_tools_support'".into(),
        ),
        ("sys.trigger_events", "(SELECT name FROM sys.triggers t WHERE t.object_id = x.object_id)".into(), "1 = 1".into()),
        (
            "sys.xml_schema_collections",
            "SCHEMA_NAME(x.schema_id) + CONVERT(nvarchar(max), XML_SCHEMA_NAMESPACE(SCHEMA_NAME(x.schema_id), x.name))".into(),
            "x.xml_collection_id > 1".into(),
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
    // Graph tables came with 2017, and what an edge may connect with 2019.
    if a.major >= 15 {
        a.run(
            "CREATE TABLE dbo.Node (Id int) AS NODE;\nGO\nCREATE UNIQUE INDEX IX_G ON dbo.Node ($node_id);\nGO\n\
             CREATE TABLE dbo.Edge (W int, CONSTRAINT EC CONNECTION (dbo.Node TO dbo.Node)) AS EDGE;",
        )
        .await;
    }
    a.run(
        "CREATE TABLE dbo.X (Id int NOT NULL CONSTRAINT PK_X PRIMARY KEY, Doc xml, g geometry);\n\
         CREATE PRIMARY XML INDEX XI ON dbo.X (Doc); CREATE STATISTICS mine ON dbo.X (Id); GRANT SELECT ON dbo.X TO public;\nGO\n\
         CREATE PROC dbo.Hidden WITH ENCRYPTION AS SELECT 1;\nGO\nEXEC sp_addextendedproperty N'n', 5, N'SCHEMA', N'dbo', N'TABLE', N'X';\nGO\n\
         CREATE USER someone WITHOUT LOGIN;\nGO\nCREATE SCHEMA owned AUTHORIZATION someone;\nGO\nCREATE PROC owned.Allowed AS SELECT 1;\nGO\n\
         CREATE VIEW owned.Shown AS SELECT 1 AS a;\nGO\nCREATE TYPE owned.Kind FROM int;\nGO\nGRANT EXECUTE ON owned.Allowed TO public; \
         GRANT SELECT ON owned.Shown TO public; GRANT REFERENCES ON TYPE::owned.Kind TO public; GRANT SELECT ON SCHEMA::owned TO public; \
         EXEC sp_addextendedproperty N'm', 5, N'SCHEMA', N'owned', N'PROCEDURE', N'Allowed';\nGO\n\
         CREATE XML SCHEMA COLLECTION dbo.Shape AS N'<xs:schema xmlns:xs=\"http://www.w3.org/2001/XMLSchema\"><xs:element name=\"a\"/></xs:schema>';\nGO\n\
         CREATE TABLE dbo.Typed (d xml(dbo.Shape));",
    )
    .await;
    let s = Server::new(options("master"), None);
    let script = generate(&s, &a.name, Generate::default()).await;
    let notes: Vec<&str> = script.lines().filter_map(|l| l.strip_prefix("-- not scripted: ")).collect();
    let want = [
        "index IX_G on columns of the graph (dbo.Node)",
        "edge constraint EC (dbo.Edge)",
        "property n",
        "xml index XI (dbo.X)",
        "statistics mine (dbo.X)",
        "permissions (dbo.X)",
        "procedure dbo.Hidden is encrypted",
        "owner someone of schema owned",
        "permissions of schema owned",
        "permissions (owned.Allowed)",
        "permissions (owned.Shown)",
        "permissions (owned.Kind)",
        "property m (owned.Allowed)",
    ];
    for w in want.iter().filter(|w| a.major >= 15 || !w.contains("graph") && !w.contains("edge")) {
        assert!(notes.contains(w), "{w} is not in {notes:#?}");
    }
    // One table alone does not bring what others may use as well.
    let c = s.catalog(&a.name, None).await.unwrap();
    let typed = c.objects().iter().find(|o| &*o.name == "Typed").unwrap();
    let one = s.script(&a.name, typed, How::Create).await.unwrap();
    assert!(one.contains("-- not scripted: XML schema collection [dbo].[Shape], which the database must have"), "{one}");
    a.drop().await;
}

#[tokio::test]
async fn names_are_kept_and_only_changes_are_read_again() {
    let mut a = everything().await;
    let folder = std::env::temp_dir().join(&a.name);
    let s = Server::new(options("master"), Some(folder.clone()));
    assert_eq!(s.remembered(&a.name), None);
    let first = s.catalog(&a.name, None).await.unwrap();
    assert!(first.complete && first.of_kind(Kind::Table).len() == 17, "{}", first.of_kind(Kind::Table).len());
    let columns = |c: &Catalog, name: &str| -> Vec<String> {
        let o = c.objects().iter().find(|o| o.title() == name).unwrap();
        c.columns(o.id).map(|c| format!("{} {}{}", c.name, c.type_name, if c.primary_key { " key" } else { "" })).collect()
    };
    assert_eq!(columns(&first, "sales.OrderLines"), ["OrderDate date key", "OrderId int key", "Line int key", "CustomerId int"]);
    assert_eq!(columns(&first, "dbo.IdList"), ["Id int key", "Name nvarchar(20)"]);
    // Parameters and foreign keys, for completion.
    let find = |name: &str| first.objects().iter().find(|o| o.title() == name).unwrap().id;
    let parameters: Vec<_> =
        first.parameters(find("sales.GetOrders")).map(|p| format!("{} {} {}", p.name, p.type_name, p.output)).collect();
    assert_eq!(parameters, ["@Id int false", "@Name nvarchar(50) false", "@Ids IdList false", "@Total money true"]);
    let relations = first.relations(find("sales.OrderLines"));
    assert!(
        relations.iter().any(|r| r.other == find("sales.Orders") && r.pairs == [("OrderDate", "OrderDate"), ("OrderId", "Id")]),
        "{relations:?}"
    );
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
        let me = s.activity().await.unwrap().sessions.first().cloned().unwrap();
        let text = s.session_text(&me).await.unwrap();
        assert!(major >= 13 || text.is_none_or(|t| t.sent.is_none()), "{major}");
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
    // The transaction stays open, so whatever waited for it would fail with a
    // lock timeout. How long this takes only says how busy the computer is.
    let c = s.catalog(&a.name, None).await.unwrap();
    assert_eq!(c.objects().len(), 1);
    a.run("ROLLBACK").await;
    let _ = s.databases().await.unwrap();
    // Closed after 3 seconds of doing nothing, on a busy computer somewhat later.
    let mut left = None;
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let users = a.rows(&format!("SELECT COUNT(*) AS n FROM sys.dm_exec_sessions WHERE database_id = DB_ID('{}')", a.name)).await;
        left = users[0][0].1.clone();
        if left.as_deref() == Some("1") {
            break;
        }
    }
    assert_eq!(left.as_deref(), Some("1"), "only the test's own session is left");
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
    // While other tests make and change databases, only the names may be there to have,
    // and then all count as open. A list that is wrong stays wrong.
    let mut closed = None;
    for _ in 0..10 {
        closed = state(&s.databases().await.unwrap(), &a.name).closed;
        if closed.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert_eq!(closed.as_deref(), Some("offline"));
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
    // Other tests on this server may wake it by chance or keep it awake. If
    // listing did, it would be awake every time.
    let s = Server::new(options(""), None);
    let (mut slept, mut tries) = (false, 0);
    for _ in 0..400 {
        if a.rows(&asleep).await[0][0].1.as_deref() != Some("1") {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            continue;
        }
        let list = s.databases().await.unwrap();
        let closed = list.iter().find(|d| d.name == name).unwrap().closed.clone();
        slept = closed.is_none() && a.rows(&asleep).await[0][0].1.as_deref() == Some("1");
        tries += 1;
        if slept || tries == 40 {
            break;
        }
    }
    assert!(slept || tries < 40, "listing wakes it");
    if !slept {
        println!("no answer: it was never left alone");
    }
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

#[tokio::test]
async fn the_servers_own_objects_are_known_and_kept() {
    let folder = std::env::temp_dir().join(format!("meta_system_{}", std::process::id()));
    for round in 0..2 {
        let s = Server::new(options("master"), Some(folder.clone()));
        let c = s.system().await.unwrap();
        let view = c.named(Some("sys"), "dm_exec_requests", |k| k == Kind::View).unwrap();
        assert!(c.columns(view.id).any(|c| c.name == "blocking_session_id"), "{round}");
        let help = c.named(Some("sys"), "sp_help", |k| k == Kind::Procedure).unwrap();
        assert_eq!(c.parameters(help.id).map(|p| p.name.to_string()).collect::<Vec<_>>(), ["@objname"]);
        assert!(c.named(Some("INFORMATION_SCHEMA"), "TABLES", |_| true).is_some());
    }
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn syntax_errors_are_found_and_nothing_runs() {
    let mut db = Db::new().await;
    let server = Server::new(options(""), None);
    let check = async |sql: &str| {
        let found = server.check(&db.name, sql).await.unwrap();
        found.into_iter().map(|m| format!("{} {} | {}", m.range.start, &sql[m.range.clone()], m.text)).collect::<Vec<_>>()
    };
    assert_eq!(check("CREATE TABLE dbo.Made (Id int)\nGO\nSELECT * FROM dbo.Missing WHERE NoColumn = 1").await, Vec::<String>::new());
    assert_eq!(check("SELECT 1 WHERE 1 = @no").await, ["19 @no | Must declare the scalar variable \"@no\"."]);
    assert_eq!(check("SELECT 1\nSELECT * FORM x").await, ["18 FORM | Incorrect syntax near 'FORM'."]);
    assert_eq!(check("SELECT 1\nGO\n\nSELECT 2,\nFROM x\nGO\nSELECT 3").await, ["23 FROM | Incorrect syntax near the keyword 'FROM'."]);
    assert_eq!(check("SELECT * FROM").await, ["9 FROM | Incorrect syntax near 'FROM'."]);
    // A database that the script makes itself is no mistake, one that is missing is.
    assert_eq!(
        check(
            "CREATE DATABASE NotYetThere
GO
USE NotYetThere"
        )
        .await,
        Vec::<String>::new()
    );
    assert!(
        check(
            "USE NotYetThere
GO
CREATE DATABASE NotYetThere"
        )
        .await
        .iter()
        .any(|m| m.contains("NotYetThere"))
    );
    let open = check("SELECT 'abc").await;
    assert!(open[0].starts_with("7 'abc") || open[0].starts_with("0 SELECT 'abc"), "{open:?}");
    // It would run everything after it, so it is not even sent.
    assert_eq!(check("SET PARSEONLY OFF\nCREATE TABLE dbo.Made (Id int").await, Vec::<String>::new());
    let made = db.rows("SELECT COUNT(*) AS n FROM sys.objects WHERE name = 'Made'").await;
    assert_eq!(made[0][0].1.as_deref(), Some("0"));
    db.drop().await;
}

#[tokio::test]
async fn a_database_being_changed_does_not_hide_the_others() {
    let mut db = Db::new().await;
    let mut user = Connection::connect(&options(&db.name), &Cancel::default(), |_| {}).await.unwrap();
    user.run_quietly("SELECT 1", &Cancel::default()).await.unwrap();
    // Waits for that user, and everybody who asks about the database waits too.
    db.run("USE master").await;
    let (name, stop) = (db.name.clone(), Cancel::default());
    let change = async { db.c.run_quietly(&format!("ALTER DATABASE {name} SET SINGLE_USER"), &stop).await };
    let look = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let start = std::time::Instant::now();
        let all = Server::new(options(""), None).databases().await;
        stop.cancel();
        (all, start.elapsed())
    };
    let (_, (all, took)) = tokio::join!(change, look);
    assert!(all.unwrap().iter().any(|d| d.name == name), "the list is there");
    println!("listed in {took:?}");
    user.close().await;
    db.drop().await;
}

/// One of ours, by the number the server gave it.
async fn number(c: &mut Connection) -> i32 {
    let e = c.run_quietly("SELECT @@SPID", &Cancel::default()).await.unwrap();
    let Some(Event::Results(s)) = e.into_iter().find(|e| matches!(e, Event::Results(_))) else { panic!("no number") };
    s.full_text(0, 0).unwrap().unwrap().parse().unwrap()
}

#[tokio::test]
async fn whoever_holds_up_others_is_seen_and_can_be_ended() {
    let mut db = Db::new().await;
    db.run("CREATE TABLE dbo.T (Id int PRIMARY KEY, n int); INSERT dbo.T VALUES (1, 0);").await;
    let s = Server::new(options("master"), None);
    let connect = async || Connection::connect(&options(&db.name), &Cancel::default(), |_| {}).await.unwrap();
    let (mut a, mut b, mut c) = (connect().await, connect().await, connect().await);
    let (first, second, third) = (number(&mut a).await, number(&mut b).await, number(&mut c).await);
    a.run_quietly("BEGIN TRAN; UPDATE dbo.T SET n = 1;", &Cancel::default()).await.unwrap();
    // More than letters, so that the places are not simply bytes.
    let sql = "DECLARE @a nvarchar(9) = N'é🙂';\nUPDATE dbo.T SET n = 2 WHERE Id = (SELECT MIN(Id) FROM dbo.T);\nSELECT 'after' AS a;";
    let waiting = tokio::spawn(async move {
        let r = b.run_quietly(sql, &Cancel::default()).await;
        (b, r)
    });
    let mut seen = Activity::default();
    for _ in 0..200 {
        seen = s.activity().await.unwrap();
        if seen.sessions.iter().any(|x| x.id == second && x.blocked_by == first) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(seen.sees_all && seen.may_end);
    let at = |id| seen.sessions.iter().position(|x| x.id == id).unwrap_or_else(|| panic!("{id} is not in {seen:#?}"));
    assert_eq!(at(second), at(first) + 1, "who waits comes right after whom it waits for");
    let (x, y) = (seen.sessions[at(first)].clone(), seen.sessions[at(second)].clone());
    assert_eq!((x.blocks, x.blocked_by, x.open_transactions, x.elapsed_ms), (1, 0, 1, None));
    assert!(x.statement.starts_with("BEGIN TRAN"), "{x:?}");
    assert_eq!((y.blocked_by, y.blocks, y.status.as_str(), y.command.as_str()), (first, 0, "suspended", "UPDATE"));
    assert!(y.wait.starts_with("LCK_M_") && y.elapsed_ms.is_some() && y.database == db.name, "{y:?}");
    assert!(y.statement.starts_with("UPDATE"), "{y:?}");
    // The one that asks is not in the list, and neither are the server's own.
    let odd: Vec<_> = seen.sessions.iter().filter(|x| x.id <= 50 || x.user.is_empty()).collect();
    assert!(odd.is_empty(), "{odd:#?}");

    let text = s.session_text(&y).await.unwrap().unwrap();
    assert_eq!(text.text, sql);
    assert_eq!(&sql[text.statement.clone().unwrap()], "UPDATE dbo.T SET n = 2 WHERE Id = (SELECT MIN(Id) FROM dbo.T)");
    assert!(!text.cut && text.sent.is_none(), "{text:?}");
    // The server puts parameters in place of values. What was sent has them.
    let simple = "UPDATE dbo.T SET n = 3 WHERE Id = 1";
    let also = tokio::spawn(async move { c.run_quietly(simple, &Cancel::default()).await.map(|_| c) });
    let mut text = SessionText::default();
    for _ in 0..200 {
        let now = s.activity().await.unwrap();
        if let Some(z) = now.sessions.iter().find(|z| z.id == third && z.blocked_by != 0) {
            assert_eq!(now.sessions.iter().find(|x| x.id == first).unwrap().blocks, 2, "also those who wait behind others");
            text = s.session_text(z).await.unwrap().unwrap();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(text.text.contains("@1") && text.sent.as_deref() == Some(simple), "{text:?}");
    let idle = s.session_text(&x).await.unwrap().unwrap();
    assert!(idle.statement.is_none() && idle.transaction_since.is_some(), "{idle:?}");

    // The number alone is not enough: it may belong to somebody else by now.
    let other = Session { since: "2020-01-01 00:00:00.000".into(), ..x.clone() };
    let e = s.end_session(&other).await.unwrap_err().to_string();
    assert!(e.contains("not there any more"), "{e}");
    assert_eq!(s.session_text(&other).await.unwrap(), None);
    assert_eq!(number(&mut a).await, first, "it is still there");

    s.end_session(&x).await.unwrap();
    let (mut b, done) = waiting.await.unwrap();
    done.unwrap();
    also.await.unwrap().unwrap().close().await;
    assert!(a.run_quietly("SELECT 1", &Cancel::default()).await.is_err());
    let n = b.run_quietly("SELECT n FROM dbo.T", &Cancel::default()).await.unwrap();
    let Some(Event::Results(set)) = n.into_iter().find(|e| matches!(e, Event::Results(_))) else { panic!("no rows") };
    assert!(matches!(set.full_text(0, 0).unwrap().as_deref(), Some("2" | "3")), "the first change was undone, the others made");
    // It stays in the list of the server for a moment.
    for _ in 0..100 {
        if s.session_text(&x).await.unwrap().is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let e = s.end_session(&x).await.unwrap_err().to_string();
    assert!(e.contains("not there any more"), "{e}");
    b.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_backup_becomes_the_same_database_again() {
    let mut db = Db::new().await;
    let folder = std::env::temp_dir().join(format!("{} it's", db.name));
    std::fs::create_dir(&folder).unwrap();
    let file = folder.join("all.bak").to_string_lossy().to_string();
    let s = Server::new(options("master"), None);
    let facts = s.backup_facts(&db.name).await.unwrap();
    assert!(!facts.keeps_log && facts.may_backup && facts.last_full.is_none(), "{facts:?}");
    db.run("ALTER DATABASE CURRENT SET RECOVERY FULL").await;
    db.run("CREATE TABLE dbo.T (Id int PRIMARY KEY); INSERT dbo.T VALUES (1)").await;
    assert!(s.backup_facts(&db.name).await.unwrap().keeps_log);
    let original = db.name.clone();
    let backup = |kind| Backup { database: original.clone(), kind, file: file.clone(), verify: true, ..Default::default() };
    // A log cannot come first. The server says so, and that is passed on.
    let e = s.back_up(&backup(BackupKind::Log), &Work::default()).await.unwrap_err().to_string();
    assert!(e.contains("no current database backup"), "{e}");
    let work = Work::default();
    s.back_up(&backup(BackupKind::Full), &work).await.unwrap();
    assert_eq!(work.percent.load(Ordering::Relaxed), 100);
    assert!(s.backup_facts(&db.name).await.unwrap().last_full.is_some());
    db.run("INSERT dbo.T VALUES (2)").await;
    s.back_up(&backup(BackupKind::Differential), &Work::default()).await.unwrap();
    db.run("INSERT dbo.T VALUES (3)").await;
    s.back_up(&backup(BackupKind::Log), &Work::default()).await.unwrap();
    db.run("INSERT dbo.T VALUES (4)").await;

    // All are in one file, because none replaced another.
    let sets = s.backups_in(&file).await.unwrap();
    let kinds: Vec<_> = sets.iter().map(|x| (x.position, x.kind.unwrap())).collect();
    assert_eq!(kinds, [(1, BackupKind::Full), (2, BackupKind::Differential), (3, BackupKind::Log)]);
    assert!(sets.iter().all(|x| x.database == db.name && x.bytes > 0 && x.finished.starts_with("20") && x.version >= 11), "{sets:?}");
    assert_eq!(chain(&sets, 3), Ok(vec![1, 2, 3]));
    let files = s.files_in(&file, 1).await.unwrap();
    assert_eq!(files.iter().map(|f| f.is_log).collect::<Vec<_>>(), [false, true]);

    // A name that needs every kind of care.
    let copy = format!("{} it's ]é", db.name);
    let places = s.places_for(&copy, &files).await.unwrap();
    let whole = Restore {
        file: file.clone(),
        sets: vec![(1, false), (2, false), (3, true)],
        database: copy.clone(),
        files: places.clone(),
        ..Default::default()
    };
    let work = Work::default();
    s.restore(&whole, &work).await.unwrap();
    let ids = async |db: &mut Db| -> Vec<String> {
        let rows = db.rows(&format!("SELECT Id FROM {}.dbo.T ORDER BY Id", meta::quote(&copy))).await;
        rows.into_iter().map(|mut r| r.remove(0).1.unwrap()).collect()
    };
    assert_eq!(ids(&mut db).await, ["1", "2", "3"]);

    // The same once more: there is one now, so nothing happens.
    db.run(&format!("INSERT {}.dbo.T VALUES (99)", meta::quote(&copy))).await;
    let e = s.restore(&whole, &Work::default()).await.unwrap_err().to_string();
    assert!(e.contains("with this name already"), "{e}");
    assert_eq!(ids(&mut db).await, ["1", "2", "3", "99"]);

    // Replacing fails before it begins: the old one stays, open for everybody.
    let state = format!("SELECT user_access_desc + ' ' + state_desc FROM sys.databases WHERE name = {}", meta::text_literal(&copy));
    let wrong = Restore { sets: vec![(7, false)], replace: true, ..whole.clone() };
    s.restore(&wrong, &Work::default()).await.unwrap_err();
    assert_eq!(ids(&mut db).await, ["1", "2", "3", "99"]);
    assert_eq!(db.rows(&state).await[0][0].1.as_deref(), Some("MULTI_USER ONLINE"));
    // And now for real, although somebody is in it.
    let mut other = Connection::connect(&options(&copy), &Cancel::default(), |_| {}).await.unwrap();
    s.restore(&Restore { sets: vec![(1, false)], replace: true, ..whole.clone() }, &Work::default()).await.unwrap();
    assert_eq!(ids(&mut db).await, ["1"]);
    assert_eq!(db.rows(&state).await[0][0].1.as_deref(), Some("MULTI_USER ONLINE"));
    assert!(other.run_quietly("SELECT 1", &Cancel::default()).await.is_err(), "whoever was in it is out");

    let stopped = Work::default();
    stopped.cancel.cancel();
    assert!(matches!(s.back_up(&backup(BackupKind::Full), &stopped).await, Err(tds::Error::Cancelled)));
    assert_eq!(s.backups_in(&file).await.unwrap().len(), 3);
    let e = s.backups_in(&folder.join("none.bak").to_string_lossy()).await.unwrap_err().to_string();
    assert!(e.contains("Cannot open backup device"), "{e}");

    db.run(&format!("DROP DATABASE {}", meta::quote(&copy))).await;
    db.drop().await;
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn a_table_is_changed_in_place_and_nothing_is_forgotten() {
    let mut db = Db::new().await;
    db.run(
        "CREATE TABLE dbo.T (Id int IDENTITY(5, 5) NOT NULL CONSTRAINT PK_T PRIMARY KEY, Name nvarchar(20) COLLATE Latin1_General_BIN2 NOT NULL CONSTRAINT DF_Name DEFAULT N'x',
             Secret varchar(20) MASKED WITH (FUNCTION = 'partial(1,\"x''y\",0)') NULL, Few int SPARSE NULL, Amount decimal(18, 4) NULL, Made datetime2(7) NOT NULL DEFAULT '2026-01-02T03:04:05',
             Old int NULL DEFAULT 7, Twice AS (Id * 2) PERSISTED, Version rowversion);
         CREATE INDEX IX_Name ON dbo.T (Name DESC) INCLUDE (Amount) WHERE Amount > 0 WITH (FILLFACTOR = 70);
         CREATE INDEX IX_Off ON dbo.T (Amount); ALTER INDEX IX_Off ON dbo.T DISABLE;
         EXEC sp_addextendedproperty N'd', N'by name', N'SCHEMA', N'dbo', N'TABLE', N'T', N'INDEX', N'IX_Name';
         EXEC sp_addextendedproperty N'd', N'the key', N'SCHEMA', N'dbo', N'TABLE', N'T', N'CONSTRAINT', N'PK_T';
         INSERT dbo.T (Name, Secret, Few, Amount) VALUES (N'سلام', 'secret', 1, 1.2345), (N'b', NULL, NULL, 2.5);
         GO
         CREATE VIEW dbo.V AS SELECT Id, Secret FROM dbo.T;",
    )
    .await;
    let s = Server::new(options("master"), None);
    let id: i32 = db.rows("SELECT OBJECT_ID('dbo.T') AS id").await[0][0].1.as_ref().unwrap().parse().unwrap();
    let old = s.details(&db.name, id).await.unwrap();
    let set = |d: &mut Design, name: &str, f: &dyn Fn(&mut Field)| f(d.fields.iter_mut().find(|x| x.name == name).unwrap());

    // What would be lost is counted before anything happens.
    let mut d = Design::of(&old);
    set(&mut d, "Name", &|f| f.type_name = "varchar(20)".into());
    set(&mut d, "Amount", &|f| f.type_name = "decimal(18, 1)".into());
    let mut steps = d.changes(&old).unwrap();
    s.check_design(&db.name, id, &old, &mut steps).await.unwrap();
    let lost: Vec<&str> = steps.notes.iter().filter(|n| n.loses).map(|n| n.text.as_str()).collect();
    assert_eq!(lost.len(), 2, "{lost:#?}");
    assert!(
        lost.iter().any(|t| t.starts_with("Name loses something in 1 row "))
            && lost.iter().any(|t| t.starts_with("Amount loses something in 1 row "))
    );
    // What cannot work is said at once.
    let refuse = async |change: &dyn Fn(&mut Design)| -> String {
        let mut d = Design::of(&old);
        change(&mut d);
        let mut steps = d.changes(&old).unwrap();
        s.check_design(&db.name, id, &old, &mut steps).await.unwrap_err()
    };
    let e = refuse(&|d| set(d, "Secret", &|f| f.nullable = false)).await;
    assert!(e.contains("Secret is NULL in 1 row"), "{e}");
    let e = refuse(&|d| d.fields.push(Field { name: "New".into(), type_name: "int".into(), ..Default::default() })).await;
    assert!(e.contains("need a value in New"), "{e}");

    // Much at once.
    let mut d = Design::of(&old);
    d.name = "T it's".into();
    set(&mut d, "Id", &|f| f.type_name = "bigint".into());
    set(&mut d, "Name", &|f| (f.type_name, f.name) = ("nvarchar(100)".into(), "Full name".into()));
    set(&mut d, "Secret", &|f| f.type_name = "varchar(50)".into());
    set(&mut d, "Few", &|f| f.type_name = "bigint".into());
    set(&mut d, "Made", &|f| f.default = "SYSUTCDATETIME()".into());
    d.fields.retain(|f| f.name != "Old");
    d.fields.push(Field { name: "New".into(), type_name: "int".into(), default: "42".into(), ..Default::default() });
    d.fields.push(Field { name: "Sum".into(), computed: "[New] + 1".into(), nullable: true, ..Default::default() });
    let mut steps = d.changes(&old).unwrap();
    // The filter of the index names a column that is renamed; the computed one is made of the key.
    let e = s.apply_design(&db.name, Some((id, &old)), &steps).await.unwrap_err().to_string();
    assert!(e.contains("Twice") || e.contains("dependent"), "{e}");
    assert_eq!(s.details(&db.name, id).await.unwrap(), old, "all of it was undone");
    // Without the computed column in the way it works.
    d.fields.retain(|f| f.name != "Twice");
    steps = d.changes(&old).unwrap();
    s.check_design(&db.name, id, &old, &mut steps).await.unwrap();
    assert!(steps.notes.iter().any(|n| n.loses && n.text.contains("column Old is deleted")), "{:#?}", steps.notes);
    assert!(steps.notes.iter().any(|n| n.text.contains("dbo.V")), "{:#?}", steps.notes);
    s.apply_design(&db.name, Some((id, &old)), &steps).await.unwrap_or_else(|e| panic!("{e}\n{}", steps.script));
    let new = s.details(&db.name, id).await.unwrap();
    let mut want = d.clone();
    want.fields.iter_mut().for_each(|f| f.from = Some(f.name.clone()));
    let mut got = Design::of(&new);
    // The server writes expressions in its own way.
    for f in got.fields.iter_mut().chain(&mut want.fields) {
        (f.default, f.computed) =
            (f.default.replace(['(', ')', '[', ']'], "").to_lowercase(), f.computed.replace(['(', ')', '[', ']', ' '], ""));
    }
    // The lists of the indexes have the new names now. They are looked at below.
    assert_eq!((got.name, got.fields), (want.name, want.fields));
    let facts = "SELECT CONCAT(c.name, ' ', c.collation_name COLLATE DATABASE_DEFAULT, ' ', c.is_sparse, ' ', c.is_identity, ' ', m.masking_function COLLATE DATABASE_DEFAULT, ' ', d.name) AS f FROM sys.columns c \
        LEFT JOIN sys.masked_columns m ON m.object_id = c.object_id AND m.column_id = c.column_id AND m.is_masked = 1 \
        LEFT JOIN sys.default_constraints d ON d.parent_object_id = c.object_id AND d.parent_column_id = c.column_id AND d.is_system_named = 0 \
        WHERE c.object_id = OBJECT_ID(N'dbo.[T it''s]') AND c.name IN ('Id', 'Full name', 'Secret', 'Few')";
    let mut facts: Vec<String> = db.rows(facts).await.into_iter().map(|mut r| r.remove(0).1.unwrap()).collect();
    facts.sort();
    assert!(facts[0].starts_with("Few  1 0"), "still sparse: {facts:?}");
    assert_eq!(facts[1], "Full name Latin1_General_BIN2 0 0  DF_Name");
    assert!(facts[2].starts_with("Id  0 1"), "{facts:?}");
    assert!(facts[3].contains(r#"partial(1, "x''y", 0)"#), "what was hidden is still hidden: {facts:?}");
    let indexes = "SELECT CONCAT(i.name, ' ', i.is_primary_key, ' ', i.is_disabled, ' ', i.fill_factor, ' ', i.filter_definition COLLATE DATABASE_DEFAULT, ' ', CONVERT(nvarchar(50), p.value) COLLATE DATABASE_DEFAULT) AS f FROM sys.indexes i \
        LEFT JOIN sys.key_constraints k ON k.parent_object_id = i.object_id AND k.unique_index_id = i.index_id \
        LEFT JOIN sys.extended_properties p ON p.class = 7 AND p.major_id = i.object_id AND p.minor_id = i.index_id OR p.class = 1 AND p.major_id = k.object_id \
        WHERE i.object_id = OBJECT_ID(N'dbo.[T it''s]') ORDER BY i.name";
    let indexes: Vec<String> = db.rows(indexes).await.into_iter().map(|mut r| r.remove(0).1.unwrap()).collect();
    assert_eq!(indexes, ["IX_Name 0 0 70 ([Amount]>(0)) by name", "IX_Off 0 1 0  ", "PK_T 1 0 0  the key"]);
    let rows = db.rows("SELECT CONCAT(Id, ' ', [Full name] COLLATE DATABASE_DEFAULT, ' ', Secret, ' ', Few, ' ', Amount, ' ', New, ' ', Sum) AS r FROM dbo.[T it's] ORDER BY Id").await;
    assert_eq!(
        rows.into_iter().map(|mut r| r.remove(0).1.unwrap()).collect::<Vec<_>>(),
        ["5 سلام secret 1 1.2345 42 43", "10 b   2.5000 42 43"]
    );

    // Made for a table that is not like that any more.
    let mut d = Design::of(&old);
    set(&mut d, "Few", &|f| f.name = "Rare".into());
    let e = s.apply_design(&db.name, Some((id, &old)), &d.changes(&old).unwrap()).await.unwrap_err().to_string();
    assert!(e.contains("Somebody else has changed"), "{e}");

    // The key: another order of columns, none, and one again.
    let now = s.details(&db.name, id).await.unwrap();
    let mut d = Design::of(&now);
    set(&mut d, "New", &|f| f.key = true);
    s.apply_design(&db.name, Some((id, &now)), &d.changes(&now).unwrap()).await.unwrap();
    let now = s.details(&db.name, id).await.unwrap();
    assert_eq!(now.indexes[0].keys, [("Id".to_string(), false), ("New".to_string(), false)]);
    let mut d = Design::of(&now);
    d.fields.iter_mut().for_each(|f| f.key = false);
    s.apply_design(&db.name, Some((id, &now)), &d.changes(&now).unwrap()).await.unwrap();
    let now = s.details(&db.name, id).await.unwrap();
    assert!(now.indexes.iter().all(|i| !i.name.starts_with("PK")));
    let mut d = Design::of(&now);
    set(&mut d, "Id", &|f| f.key = true);
    s.apply_design(&db.name, Some((id, &now)), &d.changes(&now).unwrap()).await.unwrap();
    let off = "SELECT name FROM sys.indexes WHERE object_id = OBJECT_ID(N'dbo.[T it''s]') AND is_disabled = 1";
    assert_eq!(db.rows(off).await[0][0].1.as_deref(), Some("IX_Off"), "a new key does not switch it on");

    // A table that is new.
    let new = Design {
        schema: "dbo".into(),
        name: "Fresh".into(),
        fields: vec![
            Field { name: "Id".into(), type_name: "int".into(), key: true, identity: true, ..Default::default() },
            Field { name: "At".into(), type_name: "datetime2(3)".into(), default: "SYSUTCDATETIME()".into(), ..Default::default() },
            Field { name: "Note".into(), type_name: "nvarchar(max)".into(), nullable: true, ..Default::default() },
        ],
        ..Default::default()
    };
    s.apply_design(&db.name, None, &new.create().unwrap()).await.unwrap();
    db.run("INSERT dbo.Fresh (Note) VALUES (N'a')").await;
    assert_eq!(db.rows("SELECT CONCAT(Id, Note) AS a FROM dbo.Fresh WHERE At > '20200101'").await[0][0].1.as_deref(), Some("1a"));
    db.drop().await;
}

#[tokio::test]
async fn indexes_foreign_keys_and_checks_are_designed() {
    let mut db = Db::new().await;
    db.run(
        "CREATE TABLE dbo.Customers (Id int NOT NULL PRIMARY KEY, Code varchar(10) NOT NULL UNIQUE);
         CREATE TABLE dbo.Orders (Id int NOT NULL CONSTRAINT PK_O PRIMARY KEY, CustomerId int NULL CONSTRAINT FK_Id REFERENCES dbo.Customers (Id) ON DELETE CASCADE,
             Code varchar(10) NULL CONSTRAINT FK_Code REFERENCES dbo.Customers (Code), Amount decimal(18, 2) NOT NULL CONSTRAINT CK_Amount CHECK (Amount >= 0),
             Name nvarchar(20) NOT NULL CONSTRAINT UQ_Name UNIQUE, Quantity int NULL CHECK (Quantity < 100));
         CREATE INDEX IX_A ON dbo.Orders (CustomerId) INCLUDE (Name) WITH (FILLFACTOR = 60);
         INSERT dbo.Customers VALUES (1, 'a'); INSERT dbo.Orders VALUES (1, 1, 'a', 5, N'x', 1), (2, NULL, 'a', 9, N'y', NULL);
         ALTER TABLE dbo.Orders WITH NOCHECK ADD CONSTRAINT FK_Off FOREIGN KEY (Code) REFERENCES dbo.Customers (Code); ALTER TABLE dbo.Orders NOCHECK CONSTRAINT FK_Off;
         EXEC sp_addextendedproperty N'd', N'by code', N'SCHEMA', N'dbo', N'TABLE', N'Orders', N'CONSTRAINT', N'FK_Code';
         EXEC sp_addextendedproperty N'd', N'not less', N'SCHEMA', N'dbo', N'TABLE', N'Orders', N'CONSTRAINT', N'CK_Amount';",
    )
    .await;
    let s = Server::new(options("master"), None);
    let id: i32 = db.rows("SELECT OBJECT_ID('dbo.Orders') AS id").await[0][0].1.as_ref().unwrap().parse().unwrap();
    // Name, whether it is switched off, whether the server trusts it, its description.
    let rules = "SELECT CONCAT(c.name, ' ', c.is_disabled, c.is_not_trusted, ' ', CONVERT(nvarchar(50), p.value) COLLATE DATABASE_DEFAULT) AS r FROM \
        (SELECT object_id, name, is_disabled, is_not_trusted, parent_object_id, is_system_named FROM sys.foreign_keys UNION ALL \
         SELECT object_id, name, is_disabled, is_not_trusted, parent_object_id, is_system_named FROM sys.check_constraints) c \
        LEFT JOIN sys.extended_properties p ON p.class = 1 AND p.major_id = c.object_id WHERE c.parent_object_id = OBJECT_ID('dbo.Orders') AND c.is_system_named = 0 ORDER BY c.name";
    let list =
        async |db: &mut Db, sql: &str| -> Vec<String> { db.rows(sql).await.into_iter().map(|mut r| r.remove(0).1.unwrap()).collect() };
    let set = |d: &mut Design, name: &str, f: &dyn Fn(&mut Field)| f(d.fields.iter_mut().find(|x| x.name == name).unwrap());

    // Everything that stands in the way of other types is as it was afterwards.
    let old = s.details(&db.name, id).await.unwrap();
    assert_eq!(Design::of(&old).changes(&old).unwrap().script, "", "reading and writing alone changes nothing");
    let mut d = Design::of(&old);
    set(&mut d, "Code", &|f| f.nullable = false);
    set(&mut d, "Amount", &|f| f.type_name = "decimal(20, 2)".into());
    set(&mut d, "Name", &|f| f.type_name = "nvarchar(50)".into());
    set(&mut d, "Quantity", &|f| f.type_name = "bigint".into());
    let before = list(&mut db, rules).await;
    assert_eq!(before, ["CK_Amount 00 not less", "FK_Code 00 by code", "FK_Id 00 ", "FK_Off 11 "]);
    let steps = d.changes(&old).unwrap();
    s.apply_design(&db.name, Some((id, &old)), &steps).await.unwrap_or_else(|e| panic!("{e}\n{}", steps.script));
    assert_eq!(list(&mut db, rules).await, before);
    let now = s.details(&db.name, id).await.unwrap();
    assert_eq!((now.indexes.len(), now.checks.len(), now.foreign_keys.len()), (3, 2, 3));

    // A column gets another name. The lists still have the old one, and that is fine.
    let mut d = Design::of(&now);
    set(&mut d, "Name", &|f| f.name = "Title of it".into());
    let part = |d: &mut Design, name: &str, f: &dyn Fn(&mut IndexPart)| f(d.indexes.iter_mut().find(|x| x.name == name).unwrap());
    part(&mut d, "IX_A", &|i| {
        (i.name, i.columns, i.included, i.filter) = ("IX_B".into(), "Name DESC, CustomerId".into(), "Amount".into(), "[Amount] > 5".into())
    });
    part(&mut d, "UQ_Name", &|i| i.name = "UQ_Title".into());
    d.indexes.push(IndexPart { name: "IX_New".into(), unique: true, columns: "Id, [Title of it]".into(), ..Default::default() });
    let foreign = |d: &mut Design, name: &str, f: &dyn Fn(&mut ForeignPart)| f(d.foreign_keys.iter_mut().find(|x| x.name == name).unwrap());
    foreign(&mut d, "FK_Id", &|f| (f.on_delete, f.on_update) = ("set null".into(), "cascade".into()));
    foreign(&mut d, "FK_Code", &|f| f.name = "FK_By_Code".into());
    d.foreign_keys.retain(|f| f.name != "FK_Off");
    d.foreign_keys.push(ForeignPart { columns: "Id".into(), target: "orders".into(), target_columns: "Id".into(), ..Default::default() });
    d.checks.iter_mut().find(|c| c.name == "CK_Amount").unwrap().text = "Amount BETWEEN 0 AND 1000".into();
    d.checks.push(CheckPart { name: "CK_Title".into(), text: "LEN([Title of it]) > 0".into(), ..Default::default() });
    let steps = d.changes(&now).unwrap();
    s.apply_design(&db.name, Some((id, &now)), &steps).await.unwrap_or_else(|e| panic!("{e}\n{}", steps.script));
    let after = s.details(&db.name, id).await.unwrap();
    let shown = Design::of(&after);
    let mut indexes: Vec<String> = shown
        .indexes
        .iter()
        .map(|i| format!("{} | {} | {} | {} | {}{}", i.name, i.columns, i.included, i.filter, i.unique, i.constraint))
        .collect();
    indexes.sort();
    assert_eq!(
        indexes,
        [
            "IX_B | [Title of it] DESC, CustomerId | Amount | ([Amount]>(5)) | falsefalse",
            "IX_New | Id, [Title of it] |  |  | truefalse",
            "UQ_Title | [Title of it] |  |  | truetrue"
        ]
    );
    let fill = "SELECT CONVERT(varchar(9), fill_factor) AS f FROM sys.indexes WHERE name = 'IX_B'";
    assert_eq!(list(&mut db, fill).await, ["60"], "what the designer does not show is kept");
    assert_eq!(list(&mut db, rules).await, ["CK_Amount 00 not less", "CK_Title 00 ", "FK_By_Code 00 by code", "FK_Id 00 "]);
    let fk = shown.foreign_keys.iter().find(|f| f.name == "FK_Id").unwrap();
    assert_eq!((fk.target.as_str(), fk.on_delete.as_str(), fk.on_update.as_str()), ("dbo.Customers", "SET NULL", "CASCADE"));
    assert_eq!(shown.foreign_keys.len(), 3);

    // A rule that the rows break. The server says so, and nothing is different.
    let mut d = Design::of(&after);
    d.checks.push(CheckPart { name: "CK_No".into(), text: "Amount > 6".into(), ..Default::default() });
    set(&mut d, "Quantity", &|f| f.name = "Pieces".into());
    d.checks.retain(|c| !c.text.contains("Quantity"));
    let e = s.apply_design(&db.name, Some((id, &after)), &d.changes(&after).unwrap()).await.unwrap_err().to_string();
    assert!(e.contains("CK_No"), "{e}");
    assert_eq!(s.details(&db.name, id).await.unwrap(), after);

    // What is wrong is said before anything is sent.
    let mut d = Design::of(&after);
    d.fields.retain(|f| f.name != "CustomerId");
    d.indexes.push(IndexPart { name: "ix_new".into(), columns: "Nothing".into(), ..Default::default() });
    d.foreign_keys.push(ForeignPart {
        columns: "Id, Code".into(),
        target: "x.y.z".into(),
        target_columns: "Id".into(),
        on_delete: "explode".into(),
        ..Default::default()
    });
    let wrong = d.changes(&after).unwrap_err().join("\n");
    for want in [
        "The index IX_B names the column CustomerId, which is not there",
        "The foreign key FK_Id names the column CustomerId",
        "ix_new names the column Nothing",
        "two indexes ix_new",
        "needs a table it points to",
        "as many columns",
        "CASCADE, SET NULL or SET DEFAULT",
    ] {
        assert!(wrong.contains(want), "{want} is not in\n{wrong}");
    }

    // All of it in a new table.
    let new = Design {
        schema: "dbo".into(),
        name: "Lines".into(),
        fields: vec![
            Field { name: "Id".into(), type_name: "int".into(), key: true, identity: true, ..Default::default() },
            Field { name: "OrderId".into(), type_name: "int".into(), ..Default::default() },
        ],
        indexes: vec![IndexPart { name: "IX_Order".into(), columns: "OrderId".into(), ..Default::default() }],
        foreign_keys: vec![ForeignPart {
            name: "FK_Order".into(),
            columns: "OrderId".into(),
            target: "dbo.Orders".into(),
            target_columns: "Id".into(),
            on_delete: "CASCADE".into(),
            ..Default::default()
        }],
        checks: vec![CheckPart { text: "OrderId <> 0".into(), ..Default::default() }],
    };
    s.apply_design(&db.name, None, &new.create().unwrap()).await.unwrap();
    let id = s.object_id(&db.name, "dbo.Lines").await.unwrap().unwrap();
    let made = s.details(&db.name, id).await.unwrap();
    assert_eq!((made.indexes.len(), made.foreign_keys.len(), made.checks.len()), (2, 1, 1));
    db.drop().await;
}

#[tokio::test]
async fn the_plan_of_a_running_query_counts_up() {
    let db = Db::new().await;
    let s = Server::new(options("master"), None);
    let mut c = Connection::connect(&options(&db.name), &Cancel::default(), |_| {}).await.unwrap();
    let number = c.number();
    assert_eq!(self::number(&mut c).await, number, "it is known without asking");
    assert_eq!(s.live_plan_of(number).await.unwrap(), None, "it runs nothing");
    // Before 2019 the server only counts for whoever wants the plan with the rows.
    if db.major < 15 {
        c.run_quietly("SET STATISTICS XML ON", &Cancel::default()).await.unwrap();
    }
    let stop = Cancel::default();
    let cancel = stop.clone();
    let running = tokio::spawn(async move {
        let sql = "SELECT COUNT_BIG(*) FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c";
        let r = c.run_quietly(sql, &cancel).await;
        (c, r)
    });
    let rows = |text: &str| -> u64 {
        let counts = text.split("ActualRows=\"").skip(1).filter_map(|t| t.split('"').next()?.parse::<u64>().ok());
        counts.max().unwrap_or(0)
    };
    let mut seen = vec![];
    for _ in 0..200 {
        if let Some(p) = s.live_plan_of(number).await.unwrap() {
            assert!(p.starts_with("<ShowPlanXML"), "{}", &p[..80]);
            seen.push(rows(&p));
            if seen.last() > seen.first() {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(seen.last() > seen.first(), "{seen:?}");
    // The same through what the activity shows, but not for somebody who had the number before.
    let me = s.activity().await.unwrap().sessions.into_iter().find(|x| x.id == number).unwrap();
    assert!(s.live_plan(&me).await.unwrap().is_some());
    assert_eq!(s.live_plan(&Session { since: "2020-01-01 00:00:00.000".into(), ..me }).await.unwrap(), None);
    // Older servers have no such thing, and that is no error.
    let old = Server::new(options("master"), None);
    old.pretend(12).await.unwrap();
    assert_eq!(old.live_plan_of(number).await.unwrap(), None);
    stop.cancel();
    let (c, r) = running.await.unwrap();
    assert!(matches!(r, Err(tds::Error::Cancelled)));
    c.close().await;
    db.drop().await;
}

#[tokio::test]
async fn query_store_says_what_took_long() {
    let mut db = Db::new().await;
    let s = Server::new(options("master"), None);
    db.run("ALTER DATABASE CURRENT SET QUERY_STORE = OFF").await;
    assert_eq!(s.top_queries(&db.name, 24).await.unwrap(), (StoreState::Off, vec![]));
    db.run("ALTER DATABASE CURRENT SET QUERY_STORE = ON (OPERATION_MODE = READ_WRITE, QUERY_CAPTURE_MODE = ALL)").await;
    db.run(
        "CREATE TABLE dbo.T (Id int NOT NULL, n int NOT NULL); INSERT dbo.T SELECT TOP 20000 ROW_NUMBER() OVER (ORDER BY (SELECT 1)), 1 FROM sys.all_columns a CROSS JOIN sys.all_columns b;
         GO
         CREATE PROCEDURE dbo.Slow AS SELECT COUNT(*) AS n FROM dbo.T a JOIN dbo.T b ON b.Id = a.Id % 50;",
    )
    .await;
    // It is on at once, but only keeps what runs a moment later.
    for n in 0..100 {
        db.run("SELECT COUNT(*) AS probe FROM sys.schemas").await;
        let seen = values(db.rows("SELECT COUNT(*) AS n FROM sys.query_store_query_text WHERE query_sql_text LIKE '%AS probe%' AND query_sql_text NOT LIKE '%LIKE%'").await);
        if seen != [["0"]] {
            break;
        }
        assert!(n < 99, "Query Store keeps nothing");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let find = "SELECT n AS found FROM dbo.T WHERE Id = 77";
    for _ in 0..3 {
        db.run("EXEC dbo.Slow").await;
        db.run(find).await;
    }
    // The same query with another plan.
    db.run("CREATE UNIQUE CLUSTERED INDEX IX ON dbo.T (Id)").await;
    db.run(find).await;
    db.run("EXEC sys.sp_query_store_flush_db").await;
    let (state, top) = s.top_queries(&db.name, 1).await.unwrap();
    assert_eq!(state, StoreState::On);
    assert!(top.windows(2).all(|w| w[0].total >= w[1].total), "the longest first");
    let shares = |top: &[meta::TopQuery]| top.iter().map(|q| q.share).sum::<f64>();
    assert!((shares(&top) - 100.0).abs() < 0.01 && top.iter().all(|q| q.of == top.len() as i64), "{top:#?}");
    let slow = top.iter().find(|q| q.module == "dbo.Slow").unwrap_or_else(|| panic!("{top:#?}"));
    assert!(
        slow.runs == 3 && slow.average > 0.0 && slow.longest >= slow.average && (slow.total - slow.average * 3.0).abs() < 0.01,
        "{slow:?}"
    );
    assert_eq!((slow.rows, slow.last_run.len()), (1.0, 19));
    let found = top.iter().find(|q| q.text.contains("AS found") || q.text.contains("[found]")).unwrap_or_else(|| panic!("{top:#?}"));
    assert_eq!((found.runs, found.plans), (4, 2), "{found:?}");
    assert!(!found.text.starts_with('('), "without its parameters");
    let whole = s.stored_text(&db.name, found.id).await.unwrap().unwrap();
    assert!(whole.contains("77") || whole.starts_with("(@1"), "{whole}");
    assert_eq!(s.stored_text(&db.name, 999_999).await.unwrap(), None);
    let plans = s.stored_plans(&db.name, found.id, 1).await.unwrap();
    assert_eq!((plans.len(), plans.iter().map(|p| p.runs).sum::<i64>()), (2, 4));
    assert!(plans.iter().all(|p| p.text.starts_with("<ShowPlanXML") && !p.forced) && plans[0].average >= plans[1].average);
    // More than the list holds. The shares are still those of all of them.
    db.run("DECLARE @i int = 0, @s nvarchar(200); WHILE @i < 600 BEGIN SET @s = CONCAT(N'SELECT COUNT(*) AS n', @i, N' FROM dbo.T'); EXEC (@s); SET @i += 1 END").await;
    db.run("EXEC sys.sp_query_store_flush_db").await;
    let (_, top) = s.top_queries(&db.name, 1).await.unwrap();
    assert!(top.len() == 500 && top[0].of >= 600 && shares(&top) < 99.999, "{} {} {}", top.len(), top[0].of, shares(&top));
    // A server from before it.
    let old = Server::new(options("master"), None);
    old.pretend(12).await.unwrap();
    assert_eq!(old.top_queries(&db.name, 1).await.unwrap(), (StoreState::Unknown, vec![]));
    db.drop().await;
}

/// A file for an import, and the import as the window would propose it.
fn import(database: &str, name: &str, bytes: &[u8]) -> (std::path::PathBuf, Import) {
    let path = std::env::temp_dir().join(format!("{database}_{name}.csv"));
    std::fs::write(&path, bytes).unwrap();
    let scan = flat::Scan::of(&path, flat::Format::guess(&path).unwrap(), |_| true).unwrap();
    let reading = scan.reading();
    let one = |c: &flat::Column| ImportColumn { name: c.name.clone(), ty: c.sql_type(reading), nullable: true, identity: false };
    let columns = scan.columns.iter().map(|c| Some(one(c))).collect();
    let (database, schema, table) = (database.into(), "dbo".into(), name.into());
    let i = Import { file: path.clone(), format: scan.format, reading, database, schema, table, create: true, columns };
    (path, i)
}

fn values(rows: Vec<Vec<(String, Option<String>)>>) -> Vec<Vec<String>> {
    rows.into_iter().map(|r| r.into_iter().map(|c| c.1.unwrap_or("-".into())).collect()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_becomes_a_table() {
    let mut db = Db::new().await;
    let s = Server::new(options("master"), None);
    let work = Work::default();
    let text = "Id;Price;Day;At;Zone;Clock;Key;Ok;Rate;Name;Odd ]name\n\
        1;1,5;03/04/2024;03/04/2024 5:06 PM;2024-01-31T10:00:00.5+02:00;10:00;6F9619FF-8B86-D011-B42D-00C04FC964FF;true;1e-5;caf\u{e9} \u{142} \u{1f600};a\n\
        -2;;31/12/2023;31/12/2023 00:00;2024-01-31T10:00:00Z;23:59:59.25;{6F9619FF-8B86-D011-B42D-00C04FC964FF};false;-3;\"\";\"x\r\ny\"\n";
    let (path, i) = import(&db.name, "New", text.as_bytes());
    // The language of the server's session changes nothing.
    assert_eq!(s.import(&i, &work).await.unwrap(), 2);
    let sql = "SELECT Id, Price, CONVERT(char(10), Day, 126) AS d, CONVERT(char(19), At, 126) AS a, CONVERT(varchar(40), Zone, 126) AS z, \
        CONVERT(varchar(20), Clock) AS c, CONVERT(char(36), [Key]) AS k, Ok, Rate, Name, DATALENGTH([Odd ]]name]) AS o FROM dbo.New ORDER BY Id DESC";
    let guid = "6F9619FF-8B86-D011-B42D-00C04FC964FF";
    assert_eq!(
        values(db.rows(sql).await),
        [
            [
                "1",
                "1.5",
                "2024-04-03",
                "2024-04-03T17:06:00",
                "2024-01-31T10:00:00.500+02:00",
                "10:00:00.000",
                guid,
                "1",
                "0.00001",
                "caf\u{e9} \u{142} \u{1f600}",
                "2"
            ],
            ["-2", "-", "2023-12-31", "2023-12-31T00:00:00", "2024-01-31T10:00:00+00:00", "23:59:59.250", guid, "0", "-3", "", "8"],
        ]
    );
    // It exists now, so it cannot be made again.
    let e = s.import(&i, &work).await.unwrap_err().to_string();
    assert!(e.contains("New"), "{e}");
    std::fs::remove_file(path).unwrap();
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_added_to_a_table_or_nothing_is() {
    let mut db = Db::new().await;
    db.run(
        "CREATE TYPE dbo.Code FROM varchar(10);
         GO
         CREATE TABLE dbo.T (Id int IDENTITY NOT NULL PRIMARY KEY, Name varchar(20) COLLATE Latin1_General_CI_AS NOT NULL, Price decimal(6, 2) NULL CHECK (Price >= 0), \
             At datetime NOT NULL DEFAULT GETDATE(), Twice AS Price * 2, V rowversion, Code dbo.Code NULL, Doc xml NULL, B varbinary(5) NULL);
         CREATE TABLE dbo.Log (n int NOT NULL);
         GO
         CREATE TRIGGER dbo.Tr ON dbo.T AFTER INSERT AS INSERT dbo.Log SELECT COUNT(*) FROM inserted;
         GO
         CREATE VIEW dbo.Vw AS SELECT 1 AS a;",
    )
    .await;
    let s = Server::new(options("master"), None);
    let columns = s.import_columns(&db.name, "dbo", "T").await.unwrap().unwrap();
    let short: Vec<_> = columns.iter().map(|c| (c.name.as_str(), c.ty.as_str(), c.nullable, c.identity, c.has_default)).collect();
    let wanted = [
        ("Id", "int", false, true, false),
        ("Name", "varchar(20)", false, false, false),
        ("Price", "decimal(6, 2)", true, false, false),
        ("At", "datetime", false, false, true),
        ("Code", "varchar(10)", true, false, false),
        ("Doc", "xml", true, false, false),
        ("B", "varbinary(5)", true, false, false),
    ];
    assert_eq!(short, wanted, "without what the server fills in");
    assert_eq!(s.import_columns(&db.name, "dbo", "Nothing").await.unwrap(), None);
    assert!(s.import_columns(&db.name, "dbo", "Vw").await.unwrap_err().to_string().contains("no table"));
    // What an older server lacks is not asked for.
    let old = Server::new(options("master"), None);
    old.pretend(11).await.unwrap();
    assert_eq!(old.import_columns(&db.name, "dbo", "T").await.unwrap().unwrap().len(), 7);

    let to = |names: &[&str]| -> Vec<Option<ImportColumn>> {
        let one = |n: &&str| {
            let c = columns.iter().find(|c| c.name == *n)?;
            Some(ImportColumn { name: c.name.clone(), ty: c.ty.clone(), nullable: c.nullable, identity: c.identity })
        };
        names.iter().map(one).collect()
    };
    let database = db.name.clone();
    let add = |name: &str, text: &str, names: &[&str]| {
        let (path, i) = import(&database, name, text.as_bytes());
        (path, Import { table: "T".into(), create: false, columns: to(names), ..i })
    };
    let work = Work::default();
    let (path, i) = add("good", "Name,x,Price,Doc\ncaf\u{e9},1,1.50,<a/>\nb,2,NULL,\n", &["Name", "", "Price", "Doc"]);
    assert_eq!(s.import(&i, &work).await.unwrap(), 2);
    std::fs::remove_file(path).unwrap();
    // One can give the numbers oneself.
    let (path, i) = add("ids", "Id,Name\n70,c\n", &["Id", "Name"]);
    assert_eq!(s.import(&i, &work).await.unwrap(), 1);
    std::fs::remove_file(path).unwrap();
    let all = "SELECT Id, Name, Price, CONVERT(varchar(20), Doc) AS d, CASE WHEN At > DATEADD(day, -1, GETDATE()) THEN 1 ELSE 0 END AS now, \
        STUFF((SELECT CONCAT('+', n) FROM dbo.Log FOR XML PATH('')), 1, 1, '') AS log, (SELECT is_not_trusted FROM sys.check_constraints) AS untrusted FROM dbo.T ORDER BY Id";
    let now = values(db.rows(all).await);
    let rows = [
        ["1", "caf\u{e9}", "1.50", "<a/>", "1", "2+1", "0"],
        ["2", "b", "-", "-", "1", "2+1", "0"],
        ["70", "c", "-", "-", "1", "2+1", "0"],
    ];
    assert_eq!(now, rows, "defaults, triggers and checks work");

    // Whatever goes wrong late in the file, nothing stays.
    let many = |last: &str| {
        let mut t = String::from("Name,Price\n");
        (0..25_000).for_each(|n| t += &format!("n{n},{}\n", n % 100));
        t + last
    };
    for (name, last, parts) in [
        (
            "value",
            "a,1.234\nb,x\n\"far too long for this\",1\nc,1\n",
            vec!["Line 25002, Price: '1.234', it has 3 digits after the point, and 2 are kept.", "Line 25003", "3 rows have"],
        ),
        ("count", "a\n", vec!["Line 25002: it has 1 values and not 2.", "1 row has"]),
        ("needed", ",1\n", vec!["Line 25002, Name: '', and this column needs a value."]),
        ("check", "a,-1\n", vec!["lines 20002 to 25002", "CHECK"]),
        ("letter", "\u{142}\u{f3}d\u{17a},1\n", vec!["Line 25002, Name", "'\u{142}'", "nvarchar"]),
    ] {
        let (path, i) = add(name, &many(last), &["Name", "Price"]);
        let e = s.import(&i, &Work::default()).await.unwrap_err().to_string();
        assert!(parts.iter().all(|p| e.contains(p)), "{name}: {e}");
        std::fs::remove_file(path).unwrap();
        assert_eq!(values(db.rows(all).await), now, "{name}");
    }
    // Binary columns are refused before anything is read.
    let (path, i) = add("binary", "B\n0x01\n", &["B"]);
    assert!(s.import(&i, &work).await.unwrap_err().to_string().contains("varbinary(5)"));
    std::fs::remove_file(path).unwrap();
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_is_stopped_and_leaves_nothing() {
    let mut db = Db::new().await;
    let s = Server::new(options("master"), None);
    let mut text = String::from("Id,Name\n");
    (0..400_000).for_each(|n| text += &format!("{n},Customer number {n}\n"));
    let (path, i) = import(&db.name, "Big", text.as_bytes());
    let work = Arc::new(Work::default());
    let (w, server, import) = (work.clone(), s.clone(), i.clone());
    let running = tokio::spawn(async move { server.import(&import, &w).await });
    while work.percent.load(Ordering::Relaxed) == 0 && !running.is_finished() {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    work.cancel.cancel();
    let r = running.await.unwrap();
    assert!(matches!(r, Err(meta::ImportError::Server(tds::Error::Cancelled))), "{r:?}");
    // The server notices the lost connection and takes everything back.
    let start = std::time::Instant::now();
    while values(db.rows("SELECT COUNT(*) AS n FROM sys.tables WITH (NOLOCK)").await) != [["0"]] {
        assert!(start.elapsed().as_secs() < 30, "the table is still there");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let start = std::time::Instant::now();
    assert_eq!(s.import(&i, &Work::default()).await.unwrap(), 400_000);
    println!("400,000 rows in {:?}", start.elapsed());
    assert_eq!(values(db.rows("SELECT COUNT(*) AS n, MAX(Id) AS m, MAX(LEN(Name)) AS l FROM dbo.Big").await), [["400000", "399999", "22"]]);
    std::fs::remove_file(path).unwrap();
    db.drop().await;
}

/// Whenever it is stopped, all rows are there or none, and the answer says which.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_import_is_never_half_done() {
    let mut db = Db::new().await;
    db.run("CREATE TABLE dbo.Part (Id int NOT NULL)").await;
    let s = Server::new(options("master"), None);
    const ROWS: u64 = 60_000;
    let text = (0..ROWS).fold(String::from("Id\n"), |t, n| t + &format!("{n}\n"));
    let (path, i) = import(&db.name, "Part", text.as_bytes());
    let mut i = Import { create: false, ..i };
    i.columns.iter_mut().flatten().for_each(|c| c.nullable = false);
    let start = std::time::Instant::now();
    s.import(&i, &Work::default()).await.unwrap();
    let whole = start.elapsed();
    let (mut wanted, mut stopped) = (ROWS, 0);
    // From the beginning to a little after the end, closer together near the end.
    for n in 0..25u32 {
        let work = Arc::new(Work::default());
        let (w, server, import) = (work.clone(), s.clone(), i.clone());
        let running = tokio::spawn(async move { server.import(&import, &w).await });
        tokio::time::sleep(whole.mul_f64(if n < 10 { f64::from(n) / 14.0 } else { 0.7 + f64::from(n - 10) / 33.0 })).await;
        work.cancel.cancel();
        match running.await.unwrap() {
            Ok(rows) => {
                assert_eq!(rows, ROWS);
                wanted += ROWS;
            }
            Err(meta::ImportError::Server(tds::Error::Cancelled)) => stopped += 1,
            Err(e) => panic!("{e}"),
        }
        // Waits until the server has taken back what was stopped.
        let now = values(db.rows("SELECT COUNT(*) AS n FROM dbo.Part WITH (TABLOCKX)").await);
        assert_eq!(now, [[wanted.to_string()]], "stopped at step {n}");
    }
    println!("{stopped} of 25 were stopped");
    assert!(stopped > 0);
    std::fs::remove_file(path).unwrap();
    db.drop().await;
}

/// Makes a job with two steps, a schedule, and a history of a good and a bad run.
/// No Agent is needed for any of it.
const JOB: &str = "
USE msdb;
DECLARE @id uniqueidentifier, @s sysname = @@SERVERNAME;
EXEC dbo.sp_add_job @job_name = N'$name', @description = N'It''s for tests', @enabled = 0, @job_id = @id OUTPUT;
EXEC dbo.sp_add_jobstep @job_id = @id, @step_name = N'load', @subsystem = N'TSQL', @command = N'SELECT 1', @database_name = N'tempdb', @on_success_action = 3;
EXEC dbo.sp_add_jobstep @job_id = @id, @step_name = N'clean', @subsystem = N'CmdExec', @command = N'dir', @on_fail_action = 4, @on_fail_step_id = 1;
EXEC dbo.sp_add_jobschedule @job_id = @id, @name = N'nightly', @freq_type = 4, @freq_interval = 1, @active_start_time = 23000;
EXEC dbo.sp_add_jobserver @job_id = @id;
INSERT dbo.sysjobhistory (job_id, step_id, step_name, sql_message_id, sql_severity, message, run_status, run_date, run_time, run_duration,
    operator_id_emailed, operator_id_netsent, operator_id_paged, retries_attempted, server)
VALUES (@id, 1, N'load', 0, 0, N'One.', 1, 20261227, 23000, 5, 0, 0, 0, 0, @s), (@id, 2, N'clean', 0, 0, N'Two.', 1, 20261227, 23005, 10, 0, 0, 0, 0, @s),
    (@id, 0, N'(Job outcome)', 0, 0, N'The job succeeded.', 1, 20261227, 23000, 15, 0, 0, 0, 0, @s),
    (@id, 1, N'load', 208, 16, N'Invalid object name.', 0, 20261228, 23000, 13005, 0, 0, 0, 0, @s),
    (@id, 0, N'(Job outcome)', 0, 0, N'The job failed.', 0, 20261228, 23000, 13005, 0, 0, 0, 0, @s);
UPDATE dbo.sysjobservers SET last_run_outcome = 0, last_run_date = 20261228, last_run_time = 23000 WHERE job_id = @id;";

#[tokio::test]
async fn jobs_say_what_they_do_and_how_they_went() {
    let mut c = Connection::connect(&options("msdb"), &Cancel::default(), |_| {}).await.unwrap();
    let name = format!("meta_test_{}", std::process::id());
    let never = format!("{name} it''s new");
    let make = format!("{}\nEXEC dbo.sp_add_job @job_name = N'{never}';", JOB.replace("$name", &name));
    let remove = format!("EXEC dbo.sp_delete_job @job_name = N'{name}'; EXEC dbo.sp_delete_job @job_name = N'{never}';");
    c.run_quietly(&make, &Cancel::default()).await.unwrap();
    let s = Server::new(options(""), None);
    let got = async {
        let (agent, jobs) = s.jobs().await?;
        let job = jobs.iter().find(|j| j.name == name).cloned().unwrap();
        let new = jobs.iter().find(|j| j.name.ends_with("it's new")).cloned().unwrap();
        let (details, nothing) = (s.job_details(&job.id).await?, s.job_details(&new.id).await?);
        let refused = s.start_job(&job.id).await;
        Ok::<_, tds::Error>((agent, job, new, details, refused, nothing))
    }
    .await;
    c.run_quietly(&remove, &Cancel::default()).await.unwrap();
    let (agent, job, new, d, refused, nothing) = got.unwrap();
    assert_eq!((job.enabled, job.description.as_str(), job.doing), (false, "It's for tests", None));
    assert_eq!((job.last, job.last_run.as_deref()), (JobOutcome::Failed, Some("2026-12-28 02:30:00")));
    assert_eq!((new.enabled, new.last, new.last_run, new.next_run), (true, JobOutcome::Unknown, None, None));
    assert_eq!(nothing, Default::default());
    let step = |i: usize| (d.steps[i].name.as_str(), d.steps[i].kind.as_str(), d.steps[i].then.as_str(), d.steps[i].otherwise.as_str());
    assert_eq!((step(0), step(1)), (("load", "TSQL", "Next step", "End, failed"), ("clean", "CmdExec", "End, succeeded", "Step 1")));
    assert!(
        d.schedules.len() == 1 && d.schedules[0].starts_with("nightly: ") && !d.schedules[0].contains("not requested"),
        "{:?}",
        d.schedules
    );
    let line = |r: &meta::JobRun| format!("{} {} {}", r.step.as_ref().map_or("job", |s| &s.1), r.outcome.name(), r.seconds);
    assert_eq!(
        d.history.iter().map(line).collect::<Vec<_>>(),
        ["job Failed 5405", "load Failed 5405", "job Succeeded 15", "load Succeeded 5", "clean Succeeded 10"]
    );
    assert_eq!(d.history[1].message, "Invalid object name.");
    // An edition without the Agent says so, and nothing pretends to have started.
    if agent == Agent::Missing {
        assert!(refused.unwrap_err().to_string().contains("not currently running"));
    }
}

/// Tests that look at the traces of the whole server take turns.
static TRACES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Runs a trace while `work` goes on, and returns what it saw and lost.
async fn traced(f: TraceFilter, work: impl Future<Output = ()>) -> (Vec<meta::TraceEvent>, u64) {
    let s = Server::new(options(""), None);
    let trace = s.start_trace(&f).await.unwrap();
    let (stop, seen) = (Cancel::default(), std::sync::Mutex::new((vec![], 0)));
    let watch = trace.run(stop.clone(), |e, lost| {
        let mut s = seen.lock().unwrap();
        s.0.extend(e);
        s.1 += lost;
    });
    let (done, ()) = tokio::join!(watch, async {
        work.await;
        // The server passes events on after a second at most.
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        stop.cancel();
    });
    done.unwrap();
    seen.into_inner().unwrap()
}

/// A connection with a name of its own.
async fn called(application: &str, database: &str) -> Connection {
    Connection::connect(&Options { application: application.into(), ..options(database) }, &Cancel::default(), |_| {}).await.unwrap()
}

async fn traces_left(c: &mut Connection) -> i32 {
    let e = c
        .run_quietly("SELECT COUNT(*) FROM sys.server_event_sessions WHERE name LIKE 'MsSqlDevClient trace %'", &Cancel::default())
        .await
        .unwrap();
    let Some(Event::Results(s)) = e.into_iter().next() else { panic!() };
    s.full_text(0, 0).unwrap().unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trace_sees_what_the_server_is_asked() {
    let _turn = TRACES.lock().await;
    let name = format!("traced {}", std::process::id());
    let mut c = called(&name, "tempdb").await;
    // Deadlocks of other tests would turn up here, because those have no filter.
    let filter = || TraceFilter { application: name.clone(), deadlocks: false, ..Default::default() };
    let (seen, lost) = traced(filter(), async {
        for sql in ["SELECT N'سلام ]]> <b>&' AS x", "SELECT 1/0 AS x", "EXEC sp_executesql N'WAITFOR DELAY ''00:00:00.05'''"] {
            let _ = c.run_quietly(sql, &Cancel::default()).await;
        }
        let stop = Cancel::default();
        let wait = c.run_quietly("WAITFOR DELAY '00:00:20'", &stop);
        let _ = tokio::join!(wait, async {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            stop.cancel();
        });
    })
    .await;
    assert_eq!(lost, 0);
    let kinds: Vec<&str> = seen.iter().map(|e| e.kind).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "Batch").count(), 4, "{seen:#?}");
    assert!(kinds.contains(&"Error") && kinds.contains(&"Given up"), "{kinds:?}");
    assert_eq!(
        (seen[0].sql.as_str(), seen[0].database.as_str(), seen[0].program.as_str()),
        ("SELECT N'سلام ]]> <b>&' AS x", "tempdb", name.as_str())
    );
    let error = seen.iter().find(|e| e.kind == "Error").unwrap();
    assert_eq!(
        (error.message.as_str(), error.sql.as_str()),
        ("Msg 8134, Level 16, State 1: Divide by zero error encountered.", "SELECT 1/0 AS x")
    );
    let slow = seen.iter().find(|e| e.sql.contains("00:00:00.05")).unwrap();
    assert!(slow.milliseconds.unwrap() >= 45.0, "{slow:?}");

    // Only slow ones, and only of one database.
    let (seen, _) = traced(TraceFilter { at_least: 40, database: "empd".into(), errors: false, ..filter() }, async {
        for sql in ["SELECT 1", "WAITFOR DELAY '00:00:00.06'", "USE master", "WAITFOR DELAY '00:00:00.07'"] {
            c.run_quietly(sql, &Cancel::default()).await.unwrap();
        }
    })
    .await;
    assert_eq!(seen.iter().map(|e| e.sql.as_str()).collect::<Vec<_>>(), ["WAITFOR DELAY '00:00:00.06'"]);

    // Whatever cannot be kept is counted.
    let (seen, lost) = traced(TraceFilter { errors: false, ..filter() }, async {
        for n in 0..3000 {
            c.run_quietly(&format!("SELECT {n}"), &Cancel::default()).await.unwrap();
        }
    })
    .await;
    assert_eq!(seen.len() as u64 + lost, 3000, "{} seen, {lost} lost", seen.len());

    // Nothing stays on the server, not even from a program that crashed.
    assert_eq!(traces_left(&mut c).await, 0);
    let s = Server::new(options(""), None);
    drop(s.start_trace(&filter()).await.unwrap());
    assert_eq!(traces_left(&mut c).await, 1);
    // Another one that is still wanted stays.
    let kept = s.start_trace(&filter()).await.unwrap();
    let mut left = 0;
    for _ in 0..50 {
        // The server needs a moment to see that a connection is gone.
        s.start_trace(&filter())
            .await
            .unwrap()
            .run(
                {
                    let c = Cancel::default();
                    c.cancel();
                    c
                },
                |_, _| {},
            )
            .await
            .unwrap();
        left = traces_left(&mut c).await;
        if left == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(left, 1);
    let stop = Cancel::default();
    stop.cancel();
    kept.run(stop, |_, _| {}).await.unwrap();
    assert_eq!(traces_left(&mut c).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deadlock_is_seen() {
    let _turn = TRACES.lock().await;
    let mut db = Db::new().await;
    db.run("CREATE TABLE dbo.a (i int); CREATE TABLE dbo.b (i int); INSERT dbo.a VALUES (1); INSERT dbo.b VALUES (1);").await;
    let (mut one, mut two) = (called("deadlock", &db.name).await, called("deadlock", &db.name).await);
    let filter = TraceFilter { queries: false, errors: false, ..Default::default() };
    let name = db.name.clone();
    let (seen, _) = traced(filter, async {
        let never = Cancel::default();
        one.run_quietly("BEGIN TRAN; UPDATE dbo.a SET i = 2", &never).await.unwrap();
        two.run_quietly("BEGIN TRAN; UPDATE dbo.b SET i = 2", &never).await.unwrap();
        let (x, y) = tokio::join!(one.run_quietly("UPDATE dbo.b SET i = 3", &never), two.run_quietly("UPDATE dbo.a SET i = 3", &never));
        assert!(x.is_err() != y.is_err(), "one of them has to give way");
    })
    .await;
    drop((one, two));
    db.drop().await;
    let ours: Vec<_> = seen.iter().filter(|e| e.sql.contains(&name)).collect();
    assert_eq!(ours.len(), 1, "{seen:?}");
    assert!(ours[0].kind == "Deadlock" && ours[0].sql.starts_with("<deadlock>") && ours[0].sql.ends_with("</deadlock>"), "{:?}", ours[0]);
}

#[tokio::test]
async fn a_row_leads_to_the_rows_that_belong_to_it() {
    let mut db = Db::new().await;
    let make = "CREATE SCHEMA shop\nGO\n\
        CREATE TABLE shop.Customers (Id int PRIMARY KEY, Name nvarchar(20));\n\
        CREATE TABLE shop.Orders (Year int, Number int, CustomerId int REFERENCES shop.Customers, PRIMARY KEY (Year, Number));\n\
        CREATE TABLE dbo.Lines (Id int PRIMARY KEY, Year int, Number int, FOREIGN KEY (Year, Number) REFERENCES shop.Orders);\nGO\n\
        CREATE VIEW dbo.Names AS SELECT Id AS Customer, Name FROM shop.Customers;\nGO\n\
        CREATE PROC dbo.Get @y int AS SELECT Number, Year FROM shop.Orders WHERE Year = @y;";
    db.run(make).await;
    let s = Server::new(options(""), None);
    let jumps = async |script: &str, columns: &[&str]| {
        let columns: Vec<String> = columns.iter().map(|c| c.to_string()).collect();
        let found = s.jumps(&db.name, script, &columns).await.unwrap()?;
        let one = |j: &meta::Jump| {
            let on: Vec<String> = j.on.iter().map(|(c, i)| format!("{c}={i}")).collect();
            format!("{} {} {}", if j.outward { "to" } else { "from" }, j.title(), on.join(","))
        };
        Some(found.iter().map(one).collect::<Vec<_>>())
    };
    // Both ways, and with a key of two columns.
    let all = jumps("SELECT * FROM shop.Orders", &["Year", "Number", "CustomerId"]).await.unwrap();
    assert_eq!(all, ["to shop.Customers Id=2", "from dbo.Lines Year=0,Number=1"]);
    // Half of a key leads nowhere.
    assert_eq!(jumps("SELECT Year, CustomerId AS c FROM shop.Orders", &["Year", "c"]).await.unwrap(), ["to shop.Customers Id=1"]);
    // Through a join, a view, a procedure and with variables, among other statements.
    let script = "DECLARE @y int = 1; SELECT 1 AS other; SELECT n.Name, o.CustomerId, n.Customer FROM shop.Orders o JOIN dbo.Names n ON n.Customer = o.CustomerId WHERE Year = @y";
    let all = jumps(script, &["Name", "CustomerId", "Customer"]).await.unwrap();
    assert_eq!(all, ["to shop.Customers Id=1", "from shop.Orders CustomerId=2"]);
    assert_eq!(jumps("EXEC dbo.Get 5", &["Number", "Year"]).await.unwrap(), ["from dbo.Lines Year=1,Number=0"]);
    // Nothing to say about these.
    assert_eq!(jumps("CREATE TABLE #t (i int); SELECT i FROM #t", &["i"]).await, None);
    assert_eq!(jumps("SELECT 1 AS a", &["a"]).await, None);
    assert_eq!(jumps("SELECT Id FROM shop.Customers", &["other"]).await, None);
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_databases_are_compared_and_brought_together() {
    use meta::schemas::{Differs, Place, compare_schemas};
    let (mut a, mut b) = (Db::new().await, Db::new().await);
    // The server makes up other names for the keys, and that is no difference.
    let both = "CREATE TABLE dbo.Same (Id int PRIMARY KEY, X int UNIQUE DEFAULT 1 CHECK (X > 0));\nGO\nCREATE VIEW dbo.V AS SELECT Id FROM dbo.Same;\nGO\n";
    a.run(&format!(
        "{both}CREATE SCHEMA shop\nGO\nCREATE TABLE dbo.Orders (Id int PRIMARY KEY, Note nvarchar(50));\nGO\n\
         CREATE TABLE shop.Lines (Id int PRIMARY KEY, OrderId int REFERENCES dbo.Orders);\nGO\n\
         CREATE TRIGGER shop.Watch ON shop.Lines AFTER INSERT AS SET NOCOUNT ON;\nGO\n\
         CREATE FUNCTION shop.Twice (@i int) RETURNS int AS BEGIN RETURN @i * 2 END\nGO\n\
         CREATE PROC dbo.P AS SELECT 'new' AS v;\nGO\nCREATE VIEW shop.Uses AS SELECT shop.Twice(Id) AS t FROM shop.Lines;"
    ))
    .await;
    b.run(&format!(
        "{both}CREATE TABLE dbo.Orders (Id int PRIMARY KEY, Note nvarchar(20));\nGO\nCREATE TABLE dbo.Old (Id int);\nGO\n\
         CREATE PROC dbo.P AS SELECT 'old' AS v;"
    ))
    .await;
    let s = Server::new(options(""), None);
    let (first, second) = (Place { server: s.clone(), database: a.name.clone() }, Place { server: s.clone(), database: b.name.clone() });
    let compare = async || compare_schemas(&first, &second, &Progress::default()).await.unwrap().unwrap();
    let found = |s: &meta::schemas::Schemas| s.differences.iter().map(|d| format!("{:?} {}", d.how, d.object.title())).collect::<Vec<_>>();
    let one = compare().await;
    assert_eq!(
        found(&one),
        [
            "OnlySecond dbo.Old",
            "Changed dbo.Orders",
            "OnlyFirst shop.Lines",
            "OnlyFirst shop.Uses",
            "Changed dbo.P",
            "OnlyFirst shop.Twice"
        ]
    );
    assert_eq!(one.same, 2);
    let orders = one.differences.iter().find(|d| d.how == Differs::Changed).unwrap();
    assert!(orders.first.contains("nvarchar(50)") && orders.second.contains("nvarchar(20)") && !orders.first.contains(&a.name));

    // The script does what can be done without losing anything, and says the rest.
    let script = one.script(&first, &second).await.unwrap();
    assert!(script.contains("ALTER COLUMN [Note] nvarchar(50)") && script.contains("left alone: the table dbo.Old"), "{script}");
    assert!(!script.contains("DROP") && !script.contains(&format!("USE [{}]", a.name)), "{script}");
    b.run(&script).await;
    assert_eq!(found(&compare().await), ["OnlySecond dbo.Old"], "{script}");

    // Against itself, and stopped.
    let itself = compare_schemas(&first, &first, &Progress::default()).await.unwrap().unwrap();
    assert_eq!((itself.differences.len(), itself.same), (0, 7));
    let stop = Progress::default();
    stop.stop.store(true, Ordering::Relaxed);
    assert!(compare_schemas(&first, &second, &stop).await.unwrap().is_none());
    a.drop().await;
    b.drop().await;
}

/// Runs the script that brings `b` nearer to `a`, and says what is different then.
async fn bring_nearer(a: &Db, b: &mut Db) -> (String, Vec<String>) {
    use meta::schemas::{Place, compare_schemas};
    let s = Server::new(options(""), None);
    let (first, second) = (Place { server: s.clone(), database: a.name.clone() }, Place { server: s.clone(), database: b.name.clone() });
    let compare = async || compare_schemas(&first, &second, &Progress::default()).await.unwrap().unwrap();
    let script = compare().await.script(&first, &second).await.unwrap();
    b.run(&script).await;
    let left =
        compare().await.differences.iter().map(|d| format!("{:?} {}\n{}\n---\n{}", d.how, d.object.title(), d.first, d.second)).collect();
    (script, left)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_table_is_brought_nearer_in_place() {
    let (mut a, mut b) = (Db::new().await, Db::new().await);
    // The view needs a column that the table only gets from the script, a new table
    // points to the changed one, and the changed one to a new one.
    a.run(
        "CREATE SCHEMA shop\nGO\nCREATE TABLE shop.Cities (Id int NOT NULL CONSTRAINT PK_Cities PRIMARY KEY);\nGO\n\
         CREATE FUNCTION shop.Twice (@i int) RETURNS int AS BEGIN RETURN @i * 2 END\nGO\n\
         CREATE TABLE shop.Orders (\n Id int IDENTITY(5, 5) NOT NULL CONSTRAINT PK_Orders PRIMARY KEY,\n Note nvarchar(80) COLLATE Latin1_General_BIN NULL,\n \
         Price decimal(18, 4) NOT NULL CONSTRAINT DF_Price DEFAULT 1,\n Number bigint NOT NULL,\n CityId int NULL CONSTRAINT FK_City REFERENCES shop.Cities,\n \
         Made datetime2(3) NOT NULL CONSTRAINT DF_Made DEFAULT SYSUTCDATETIME(),\n Twice AS (shop.Twice(Id)),\n Total AS (Price * Number) PERSISTED,\n \
         CONSTRAINT CK_Price CHECK (Price >= 0),\n CONSTRAINT CK_City CHECK (CityId > 0));\nGO\n\
         CREATE INDEX IX_Number ON shop.Orders (Number DESC) INCLUDE (Note, Made);\nCREATE INDEX IX_Total ON shop.Orders (Total);\nCREATE UNIQUE INDEX IX_City ON shop.Orders (CityId, Id) WHERE CityId IS NOT NULL;\nGO\n\
         EXEC sys.sp_addextendedproperty N'MS_Description', N'what it cost', N'SCHEMA', N'shop', N'TABLE', N'Orders', N'COLUMN', N'Price';\n\
         EXEC sys.sp_addextendedproperty N'MS_Description', N'new', N'SCHEMA', N'shop', N'TABLE', N'Orders';\nGO\n\
         CREATE TRIGGER shop.Watch ON shop.Orders AFTER INSERT AS SET NOCOUNT ON;\nGO\nCREATE TRIGGER shop.Other ON shop.Orders AFTER DELETE AS SELECT 'new' AS v;\nGO\n\
         CREATE TABLE shop.Lines (Id int NOT NULL PRIMARY KEY, OrderId int REFERENCES shop.Orders);\nGO\n\
         CREATE VIEW shop.Changed AS SELECT Id, CityId FROM shop.Orders;\nGO\nCREATE VIEW dbo.Added AS SELECT CityId, Made FROM shop.Changed c JOIN shop.Orders o ON o.Id = c.Id;"
            .replace("SELECT CityId, Made", "SELECT c.CityId, o.Made")
            .as_str(),
    )
    .await;
    b.run(
        "CREATE SCHEMA shop\nGO\nCREATE TABLE shop.Orders (\n Id int IDENTITY(5, 5) NOT NULL CONSTRAINT PK_Orders PRIMARY KEY,\n Note nvarchar(20) COLLATE Latin1_General_BIN NULL,\n \
         Price decimal(9, 2) NULL CONSTRAINT DF_Price DEFAULT 0,\n Number int NOT NULL,\n CONSTRAINT CK_Price CHECK (Price > 0));\nGO\n\
         CREATE INDEX IX_Number ON shop.Orders (Number);\nCREATE INDEX IX_Total ON shop.Orders (Price);\nGO\n\
         EXEC sys.sp_addextendedproperty N'MS_Description', N'old', N'SCHEMA', N'shop', N'TABLE', N'Orders';\nGO\n\
         CREATE TRIGGER shop.Other ON shop.Orders AFTER DELETE AS SELECT 'old' AS v;\nGO\nCREATE VIEW shop.Changed AS SELECT Id FROM shop.Orders;\nGO\n\
         INSERT shop.Orders (Note, Price, Number) VALUES (N'one', 1.5, 7), (NULL, 2.25, 8);",
    )
    .await;
    let (script, left) = bring_nearer(&a, &mut b).await;
    assert!(left.is_empty(), "{}\n\n{script}", left.join("\n"));
    assert!(!script.contains("does not do"), "{script}");
    let rows =
        b.c.run_quietly(
            &format!("USE [{}]; SELECT COUNT(*) AS n FROM shop.Orders WHERE Price IN (1.5, 2.25) AND Total = Price * Number", b.name),
            &Cancel::default(),
        )
        .await;
    let rows = rows.unwrap();
    let set = rows.iter().find_map(|e| if let tds::Event::Results(s) = e { Some(s.clone()) } else { None }).unwrap();
    assert_eq!(results::View::new(set).full_text(0, 0).unwrap().as_deref(), Some("2"));
    a.drop().await;
    b.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_would_lose_something_stays_and_is_named() {
    let (mut a, mut b) = (Db::new().await, Db::new().await);
    a.run(
        "CREATE TABLE dbo.Parents (Id bigint NOT NULL CONSTRAINT PK_P PRIMARY KEY);\nGO\n\
         CREATE TABLE dbo.T (Id int NOT NULL, Short nvarchar(3) NULL, Price decimal(9, 1) NULL, Always int NOT NULL, Must int NOT NULL,\n \
         Fits varchar(10) NULL, Bound bigint NULL, Base bigint NULL, Twice AS (Base * 2), CONSTRAINT PK_T PRIMARY KEY (Id));\nGO\nCREATE INDEX IX_Must ON dbo.T (Must);",
    )
    .await;
    b.run(
        "CREATE TABLE dbo.Parents (Id int NOT NULL CONSTRAINT PK_P PRIMARY KEY);\nGO\nCREATE TABLE dbo.Kids (P int REFERENCES dbo.Parents);\nGO\n\
         CREATE TABLE dbo.T (Id int NOT NULL, Short nvarchar(9) NULL, Price decimal(9, 3) NULL, Always int NULL,\n \
         Fits varchar(50) NULL, Bound int NULL, Base int NULL, Twice AS (Base * 2), Own int NULL CONSTRAINT DF_Own DEFAULT 5, CONSTRAINT CK_Own CHECK (Own > 0));\nGO\n\
         CREATE INDEX IX_Own ON dbo.T (Own);\nGO\nCREATE VIEW dbo.Holds WITH SCHEMABINDING AS SELECT Bound FROM dbo.T;\nGO\n\
         INSERT dbo.T (Id, Short, Price, Always, Fits) VALUES (1, N'too long', 1.234, 1, 'fits'), (2, N'ok', 1.5, NULL, 'too');",
    )
    .await;
    let (script, left) = bring_nearer(&a, &mut b).await;
    for want in [
        "Short loses something in 1 row",
        "Price loses something in 1 row",
        "Always is NULL in 1 row",
        "need a value in Must",
        "the index IX_Must is missing, because Must is",
        "Bound stays int, because Holds needs it",
        "Base stays int, because a computed column needs it",
        "the column Own is only here",
        "the check CK_Own is only here",
        "the index IX_Own is only here",
        "In the table dbo.Parents: Id stays int NOT NULL, because the foreign key",
        "left alone: the table dbo.Kids",
    ] {
        assert!(script.contains(want), "{want} is not in\n{script}");
    }
    // What can be done is done: the text that fits, and the key.
    assert!(
        script.contains("ALTER COLUMN [Fits] varchar(10)") && script.contains("[PK_T] PRIMARY KEY") && !script.contains("DROP"),
        "{script}"
    );
    assert_eq!(
        left.iter().map(|l| l.lines().next().unwrap()).collect::<Vec<_>>(),
        ["OnlySecond dbo.Kids", "Changed dbo.Parents", "Changed dbo.T", "OnlySecond dbo.Holds"]
    );
    a.drop().await;
    b.drop().await;
}

#[tokio::test]
async fn users_and_permissions_are_read_and_changed() {
    use meta::access::{AccessChange as Change, Give, Permission, Securable};
    let mut db = Db::new().await;
    db.run("CREATE SCHEMA shop\nGO\nCREATE TABLE shop.Orders (Id int, Price money);").await;
    let s = Server::new(options(""), None);
    let name = db.name.clone();
    let d = Some(name.as_str());
    let change = async |c: Change| s.change_access(d, &c).await;
    let find = async |name: &str| s.principals(d).await.unwrap().into_iter().find(|p| p.name == name);
    // A user without a login, a role of ours, and one of the server's.
    change(Change::NewUser { name: "o'app".into(), login: None }).await.unwrap();
    change(Change::NewRole { name: "clerks".into(), server: false }).await.unwrap();
    for role in ["clerks", "db_datareader"] {
        change(Change::Member { role: role.into(), name: "o'app".into(), add: true, server: false }).await.unwrap();
    }
    let user = find("o'app").await.unwrap();
    assert_eq!(
        (user.roles.clone(), user.kind.as_str(), user.is_role, user.fixed, user.orphan),
        (vec!["clerks".into(), "db_datareader".into()], "user without login", false, false, false)
    );
    assert!(find("db_owner").await.unwrap().fixed && find("dbo").await.unwrap().fixed && find("sys").await.is_none());
    change(Change::Member { role: "clerks".into(), name: "o'app".into(), add: false, server: false }).await.unwrap();
    assert_eq!(find("o'app").await.unwrap().roles, ["db_datareader"]);

    // On everything, a schema, a table and one of its columns.
    let table = Securable::Object("shop".into(), "Orders".into(), None);
    let column = Securable::Object("shop".into(), "Orders".into(), Some("Price".into()));
    let give = |give, name: &str, on: &Securable| Change::Permission {
        give,
        name: name.into(),
        on: on.clone(),
        to: "o'app".into(),
        with_grant: false,
    };
    change(give(Give::Grant, "CREATE TABLE", &Securable::All)).await.unwrap();
    change(give(Give::Grant, "EXECUTE", &Securable::Schema("shop".into()))).await.unwrap();
    change(give(Give::Grant, "SELECT", &table)).await.unwrap();
    change(give(Give::Deny, "SELECT", &column)).await.unwrap();
    db.run("GRANT INSERT ON shop.Orders TO [o'app] WITH GRANT OPTION").await;
    let given = s.permissions(d, user.id).await.unwrap();
    let has =
        |state: &str, name: &str, on: &Securable| given.contains(&Permission { state: state.into(), name: name.into(), on: on.clone() });
    assert!(
        has("GRANT", "CONNECT", &Securable::All)
            && has("GRANT", "CREATE TABLE", &Securable::All)
            && has("GRANT", "EXECUTE", &Securable::Schema("shop".into())),
        "{given:?}"
    );
    assert!(
        has("GRANT", "SELECT", &table) && has("DENY", "SELECT", &column) && has("GRANT_WITH_GRANT_OPTION", "INSERT", &table),
        "{given:?}"
    );
    // What was given can be taken back, also what could be passed on.
    for p in given.iter().filter(|p| p.name != "CONNECT") {
        let with_grant = p.state == "GRANT_WITH_GRANT_OPTION";
        change(Change::Permission { give: Give::Revoke, name: p.name.clone(), on: p.on.clone(), to: "o'app".into(), with_grant })
            .await
            .unwrap();
    }
    assert_eq!(s.permissions(d, user.id).await.unwrap().len(), 1);
    // The server says what there is to give.
    let names = async |on: &Securable| s.permission_names(d, on).await.unwrap();
    assert!(names(&table).await.contains(&"SELECT".into()) && !names(&table).await.contains(&"CREATE TABLE".into()));
    assert!(names(&Securable::All).await.contains(&"CREATE TABLE".into()));
    assert_eq!(s.schema_names(&name).await.unwrap(), ["dbo", "shop"]);

    // A login, with a user that loses it and gets it back.
    let login = format!("meta_test_{}", std::process::id());
    let on_server = async |c: Change| s.change_access(None, &c).await;
    let password = |p: &str| format!("{p}-{}-Aa1!", name);
    on_server(Change::NewLogin { name: login.clone(), password: Some(password("one")) }).await.unwrap();
    let checked = async {
        change(Change::NewUser { name: login.clone(), login: Some(login.clone()) }).await?;
        let user = find(&login).await.unwrap();
        on_server(Change::Password { login: login.clone(), password: password("two") }).await?;
        on_server(Change::Enable { login: login.clone(), on: false }).await?;
        on_server(Change::Member { role: "dbcreator".into(), name: login.clone(), add: true, server: true }).await?;
        let there = s.principals(None).await?.into_iter().find(|p| p.name == login).unwrap();
        on_server(Change::Remove { principal: there.clone(), server: true }).await?;
        let orphan = find(&login).await.unwrap();
        on_server(Change::NewLogin { name: login.clone(), password: Some(password("one")) }).await?;
        change(Change::Reconnect { user: login.clone(), login: login.clone() }).await?;
        Ok::<_, tds::Error>((user, there, orphan, find(&login).await.unwrap()))
    }
    .await;
    let mine = s.principals(None).await.unwrap().into_iter().find(|p| p.name == login);
    if let Some(principal) = mine {
        on_server(Change::Remove { principal, server: true }).await.unwrap();
    }
    let (user, there, orphan, again) = checked.unwrap();
    assert_eq!((user.login.as_str(), user.orphan, user.kind.as_str()), (login.as_str(), false, "SQL user"));
    assert_eq!((there.disabled, there.roles, there.kind.as_str()), (true, vec!["dbcreator".to_string()], "SQL login"));
    assert!(orphan.orphan && orphan.login.is_empty() && !again.orphan && again.login == login);
    // What the server refuses changes nothing, and it says why.
    let e = change(Change::NewUser { name: "x".into(), login: Some("no such login".into()) }).await.unwrap_err();
    assert!(e.to_string().contains("no such login"), "{e}");
    change(Change::Remove { principal: find("o'app").await.unwrap(), server: false }).await.unwrap();
    assert!(find("o'app").await.is_none());
    db.drop().await;
}

/// Microsoft's program, if somebody has put it into `target/tools/sqlpackage` or has
/// it anyway. Without it these tests have nothing to do.
fn sqlpackage() -> Option<std::path::PathBuf> {
    let ours = std::path::absolute(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tools/sqlpackage")).unwrap();
    let found = meta::dac::find_tool(&ours);
    if found.is_none() {
        println!("SKIPPED: there is no SqlPackage here");
    }
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_goes_into_a_file_and_comes_back() {
    use meta::dac::{Dac, DacProgress};
    let Some(tool) = sqlpackage() else { return };
    let mut db = Db::new().await;
    db.run("CREATE TABLE dbo.T (Id int PRIMARY KEY, Name nvarchar(20));\nGO\nCREATE VIEW dbo.V AS SELECT Id FROM dbo.T;\nGO\nINSERT dbo.T VALUES (1, N'سلام'), (2, NULL)").await;
    let folder = std::env::temp_dir().join(format!("dac test {}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let go = async |d: Dac| {
        let tool = tool.clone();
        tokio::task::spawn_blocking(move || d.run(&tool, &options(""), &DacProgress::default())).await.unwrap()
    };
    let base = db.name.clone();
    let name = |end: &str| format!("{base}_{end}");
    let (rows, structure) = (folder.join("rows.bacpac"), folder.join("only structure.dacpac"));
    // Side by side, because each takes ten seconds and more only to begin.
    let (a, b) = tokio::join!(
        go(Dac::WithRows { database: db.name.clone(), file: rows.clone() }),
        go(Dac::Structure { database: db.name.clone(), file: structure.clone() })
    );
    assert_eq!((a, b), (Ok(true), Ok(true)));
    // Two new databases, and a script for one that lacks something.
    db.run("DROP VIEW dbo.V;").await;
    let script = folder.join("update.sql");
    let (a, b, c) = tokio::join!(
        go(Dac::Create { file: rows, database: name("rows") }),
        go(Dac::Create { file: structure.clone(), database: name("structure") }),
        go(Dac::Script { file: structure, database: db.name.clone(), script: script.clone() })
    );
    let count = |of: &str| {
        format!(
            "SELECT (SELECT COUNT(*) FROM {0}.dbo.T) AS a, (SELECT COUNT(*) FROM {0}.sys.views) AS b, (SELECT MAX(Name) FROM {0}.dbo.T) AS c",
            name(of)
        )
    };
    let mut seen = vec![];
    if a == Ok(true) && b == Ok(true) {
        for of in ["rows", "structure"] {
            seen.push(db.rows(&count(of)).await[0].iter().map(|c| c.1.clone().unwrap_or("-".into())).collect::<Vec<_>>().join(" "));
        }
    }
    for of in ["rows", "structure"] {
        db.run(&format!(
            "IF DB_ID('{0}') IS NOT NULL BEGIN ALTER DATABASE {0} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE {0} END",
            name(of)
        ))
        .await;
    }
    assert_eq!((a, b, c), (Ok(true), Ok(true), Ok(true)));
    assert_eq!(seen, ["2 1 سلام", "0 1 -"]);
    let script = std::fs::read_to_string(&script).unwrap();
    assert!(script.contains("CREATE VIEW dbo.V") && tsql::sqlcmd::has_commands(&script), "{script}");
    // Nothing is left beside the files, and no parameters in the temp folder.
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);
    std::fs::remove_dir_all(&folder).unwrap();
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_only_replaced_by_a_whole_one() {
    use meta::dac::{Dac, DacProgress};
    let Some(tool) = sqlpackage() else { return };
    let file = std::env::temp_dir().join(format!("dac-test-{}.dacpac", std::process::id()));
    std::fs::write(&file, "the old one").unwrap();
    let progress = Arc::new(DacProgress::default());
    let d = Dac::Structure { database: "msdb".into(), file: file.clone() };
    let (p, begun) = (progress.clone(), std::time::Instant::now());
    let work = tokio::task::spawn_blocking(move || d.run(&tool, &options(""), &p));
    // Once it speaks it is at work.
    while progress.line.lock().unwrap().is_empty() && begun.elapsed().as_secs() < 60 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    progress.stop.store(true, Ordering::Relaxed);
    assert_eq!(work.await.unwrap(), Ok(false));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "the old one");
    std::fs::remove_file(&file).unwrap();
}

/// A SQL login with a password of its own. LocalDB lets them in, too.
struct Guest {
    name: String,
    password: String,
    c: Connection,
}

impl Guest {
    /// `rights` are statements for `{}`, its name.
    async fn new(what: &str, rights: &[&str]) -> Self {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let mut g = Self {
            name: format!("meta_guest_{what}_{}", std::process::id()),
            password: format!("aA1! ' ; {{ {now:x}"),
            c: Connection::connect(&options("master"), &Cancel::default(), |_| {}).await.unwrap(),
        };
        let make = format!("CREATE LOGIN [{}] WITH PASSWORD = N'{}'", g.name, g.password.replace('\'', "''"));
        g.c.run_quietly(&make, &Cancel::default()).await.unwrap();
        for r in rights {
            g.c.run_quietly(&r.replace("{}", &format!("[{}]", g.name)), &Cancel::default()).await.unwrap();
        }
        g
    }
    fn options(&self, database: &str) -> Options {
        Options { auth: tds::Auth::Sql { user: self.name.clone(), password: self.password.clone() }, ..options(database) }
    }
    async fn drop(mut self) {
        // The server needs a moment to see that its connections are gone.
        for _ in 0..100 {
            if self.c.run_quietly(&format!("DROP LOGIN [{}]", self.name), &Cancel::default()).await.is_ok() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the login {} is still there", self.name);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_may_little_is_told_so() {
    use meta::access::{AccessChange as Change, Give, Securable};
    let g = Guest::new("little", &[]).await;
    let s = Server::new(g.options("master"), None);
    // It sees itself and nobody else, and says that this is so.
    let a = s.activity().await.unwrap();
    assert!(!a.sees_all && !a.may_end && a.sessions.iter().all(|x| x.user == g.name), "{:?}", a.sessions);
    let e = match s.start_trace(&TraceFilter::default()).await {
        Ok(_) => panic!("it may not"),
        Err(e) => e.to_string(),
    };
    assert!(e.contains("ALTER ANY EVENT SESSION"), "{e}");
    // It may look at itself, and change nothing.
    assert!(s.principals(None).await.unwrap().iter().any(|p| p.name == g.name));
    let grab = Change::Member { role: "sysadmin".into(), name: g.name.clone(), add: true, server: true };
    assert!(s.change_access(None, &grab).await.is_err());
    let give =
        Change::Permission { give: Give::Grant, name: "CONTROL SERVER".into(), on: Securable::All, to: g.name.clone(), with_grant: false };
    // The server only mentions this one, as if it went well.
    let e = s.change_access(None, &give).await.unwrap_err().to_string();
    assert!(e.contains("yourself"), "{e}");
    // Databases that it may not enter are listed as closed, not left out.
    assert!(s.databases().await.unwrap().iter().any(|d| d.name == "master" && d.closed.is_none()));
    // The wrong password is refused with the server's own words.
    let wrong = Options { auth: tds::Auth::Sql { user: g.name.clone(), password: "no".into() }, ..options("master") };
    let e = Server::new(wrong, None).activity().await.unwrap_err().to_string();
    assert!(e.contains("Login failed for user"), "{e}");
    drop(s);
    g.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trace_needs_no_more_than_it_says() {
    let _turn = TRACES.lock().await;
    let g = Guest::new("trace", &["GRANT ALTER ANY EVENT SESSION TO {}", "GRANT VIEW SERVER STATE TO {}"]).await;
    let s = Server::new(g.options("master"), None);
    let name = format!("guest traced {}", std::process::id());
    let trace = s.start_trace(&TraceFilter { application: name.clone(), deadlocks: false, ..Default::default() }).await.unwrap();
    let (stop, seen) = (Cancel::default(), std::sync::Mutex::new(vec![]));
    let (done, ()) = tokio::join!(trace.run(stop.clone(), |e, _| seen.lock().unwrap().extend(e)), async {
        let mut c = called(&name, "tempdb").await;
        c.run_quietly("SELECT 7 AS seven", &Cancel::default()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        stop.cancel();
    });
    done.unwrap();
    assert!(seen.into_inner().unwrap().iter().any(|e| e.sql == "SELECT 7 AS seven"));
    // It sees the sessions of all others now, and may still not end them.
    let a = s.activity().await.unwrap();
    assert!(a.sees_all && !a.may_end);
    drop(s);
    g.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_goes_into_a_file_for_a_sql_login() {
    use meta::dac::{Dac, DacProgress};
    let Some(tool) = sqlpackage() else { return };
    let mut db = Db::new().await;
    db.run("CREATE TABLE dbo.T (Id int PRIMARY KEY); INSERT dbo.T VALUES (1)").await;
    let g =
        Guest::new("dac", &[&format!("USE {}; CREATE USER {{}} FOR LOGIN {{}}; ALTER ROLE db_owner ADD MEMBER {{}}; USE master", db.name)])
            .await;
    let file = std::env::temp_dir().join(format!("{}.dacpac", g.name));
    let (d, o) = (Dac::Structure { database: db.name.clone(), file: file.clone() }, g.options(""));
    let done = tokio::task::spawn_blocking(move || d.run(&tool, &o, &DacProgress::default())).await.unwrap();
    let there = std::fs::remove_file(&file).is_ok();
    db.drop().await;
    g.drop().await;
    assert_eq!((done, there), (Ok(true), true));
}

#[tokio::test(flavor = "multi_thread")]
async fn databases_with_other_rules_for_names_are_compared() {
    use meta::schemas::{Place, compare_schemas};
    let (mut a, mut b) = (Db::new().await, Db::new().await);
    // In the first one, small and capital letters make another name.
    a.run(&format!("USE master; ALTER DATABASE {0} COLLATE Latin1_General_CS_AS; USE {0}", a.name)).await;
    a.run("CREATE TABLE dbo.item (small int);\nGO\nCREATE TABLE dbo.Item (large int);\nGO\nCREATE TABLE dbo.ORDERS (Id int);").await;
    b.run("CREATE TABLE dbo.Item (large int);\nGO\nCREATE TABLE dbo.Orders (Id int);").await;
    let s = Server::new(options(""), None);
    let (first, second) = (Place { server: s.clone(), database: a.name.clone() }, Place { server: s.clone(), database: b.name.clone() });
    let (p, q) = (Progress::default(), Progress::default());
    let (x, y) = tokio::join!(compare_schemas(&first, &second, &p), compare_schemas(&second, &first, &q));
    a.drop().await;
    b.drop().await;
    let found = |s: Option<meta::schemas::Schemas>| {
        s.unwrap().differences.iter().map(|d| format!("{:?} {}", d.how, d.object.title())).collect::<Vec<_>>()
    };
    // `Item` is the same, `item` has no counterpart, and one that is only written
    // in another way is the same table with another name.
    assert_eq!(found(x.unwrap()), ["OnlyFirst dbo.item", "Changed dbo.ORDERS"]);
    assert_eq!(found(y.unwrap()), ["OnlySecond dbo.item", "Changed dbo.Orders"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_temporal_table_is_filled_and_designed() {
    let mut db = Db::new().await;
    db.run(
        "CREATE TABLE dbo.Prices (Id int PRIMARY KEY, Price decimal(9, 2) NOT NULL, Since datetime2 GENERATED ALWAYS AS ROW START NOT NULL, \
             Until datetime2 GENERATED ALWAYS AS ROW END NOT NULL, PERIOD FOR SYSTEM_TIME (Since, Until)) \
             WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = dbo.OldPrices)); INSERT dbo.Prices (Id, Price) VALUES (1, 5);",
    )
    .await;
    let s = Server::new(options("master"), None);
    let (path, mut i) = import(&db.name, "Prices", b"Id,Price\n2,7.5\n3,8\n");
    i.create = false;
    // The columns of the period are not among those that can be filled.
    let columns = s.import_columns(&db.name, "dbo", "Prices").await.unwrap().unwrap();
    let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
    let one =
        |c: &meta::TableColumn| Some(ImportColumn { name: c.name.clone(), ty: c.ty.clone(), nullable: c.nullable, identity: c.identity });
    i.columns = columns.iter().take(2).map(one).collect();
    let filled = s.import(&i, &Work::default()).await.map_err(|e| e.to_string());
    std::fs::remove_file(path).unwrap();
    // Another column, and one that is wider.
    let id: i32 = db.rows("SELECT OBJECT_ID('dbo.Prices') AS id").await[0][0].1.as_ref().unwrap().parse().unwrap();
    let old = s.details(&db.name, id).await.unwrap();
    let mut d = Design::of(&old);
    d.fields.push(Field { name: "Note".into(), type_name: "nvarchar(50)".into(), nullable: true, ..Default::default() });
    d.fields.iter_mut().find(|f| f.name == "Price").unwrap().type_name = "decimal(12, 2)".into();
    let designed = match d.changes(&old) {
        Ok(steps) => s.apply_design(&db.name, Some((id, &old)), &steps).await.map_err(|e| e.to_string()),
        Err(e) => Err(e.join(" ")),
    };
    // Its history has to follow, and it is still kept.
    db.run("UPDATE dbo.Prices SET Price = 9 WHERE Id = 1").await;
    let now = db
        .rows(
            "SELECT (SELECT COUNT(*) FROM dbo.Prices) AS n, (SELECT COUNT(*) FROM dbo.OldPrices WHERE Price = 5) AS o, COL_LENGTH('dbo.OldPrices', 'Note') AS l, \
             (SELECT temporal_type FROM sys.tables WHERE name = 'Prices') AS t",
        )
        .await;
    // A temporal table cannot be dropped with its database in use, but the database can.
    db.drop().await;
    assert_eq!((names, filled, designed), (vec!["Id".into(), "Price".into()], Ok(2), Ok(())));
    assert_eq!(now[0].iter().map(|c| c.1.clone().unwrap_or("-".into())).collect::<Vec<_>>(), ["3", "1", "100", "2"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn many_sessions_and_long_histories_are_read() {
    let s = Server::new(options("master"), None);
    // Twenty at a time, because each has to sign in.
    let mut all = vec![];
    for _ in 0..3 {
        let some: Vec<_> = (0..20).map(|_| tokio::spawn(called("many sessions", "tempdb"))).collect();
        for c in some {
            all.push(c.await.unwrap());
        }
    }
    let a = s.activity().await.unwrap();
    let mine = a.sessions.iter().filter(|x| x.program == "many sessions").count();
    drop(all);
    assert_eq!(mine, 60);

    let mut c = Connection::connect(&options("msdb"), &Cancel::default(), |_| {}).await.unwrap();
    let name = format!("meta_long_{}", std::process::id());
    let make = format!(
        "DECLARE @id uniqueidentifier; EXEC dbo.sp_add_job @job_name = N'{name}', @job_id = @id OUTPUT; EXEC dbo.sp_add_jobserver @job_id = @id; \
         INSERT dbo.sysjobhistory (job_id, step_id, step_name, sql_message_id, sql_severity, message, run_status, run_date, run_time, run_duration, \
             operator_id_emailed, operator_id_netsent, operator_id_paged, retries_attempted, server) \
         SELECT TOP (6000) @id, 0, N'(Job outcome)', 0, 0, N'The job succeeded.', 1, 20260101, 0, 5, 0, 0, 0, 0, @@SERVERNAME FROM sys.all_columns a CROSS JOIN sys.all_columns b"
    );
    c.run_quietly(&make, &Cancel::default()).await.unwrap();
    let id = s.jobs().await.unwrap().1.into_iter().find(|j| j.name == name).map(|j| j.id);
    let details = s.job_details(&id.unwrap_or_default()).await;
    c.run_quietly(&format!("EXEC dbo.sp_delete_job @job_name = N'{name}'"), &Cancel::default()).await.unwrap();
    let d = details.unwrap();
    assert_eq!((d.history.len(), d.cut), (5000, true));
}

#[tokio::test]
async fn a_row_of_another_database_leads_on_there() {
    let (mut here, mut there) = (Db::new().await, Db::new().await);
    there
        .run("CREATE TABLE dbo.People (Id int PRIMARY KEY); CREATE TABLE dbo.Pets (Id int PRIMARY KEY, OwnerId int REFERENCES dbo.People)")
        .await;
    // The same names here must not get in the way.
    here.run("CREATE TABLE dbo.Pets (Id int, OwnerId int)").await;
    let s = Server::new(options(""), None);
    let script = format!("SELECT * FROM {}.dbo.Pets", there.name);
    let found = s.jumps(&here.name, &script, &["Id".to_string(), "OwnerId".into()]).await.unwrap().unwrap();
    let want = (there.name.clone(), "dbo.People".to_string(), true);
    here.drop().await;
    there.drop().await;
    assert_eq!(found.iter().map(|j| (j.database.clone(), j.title(), j.outward)).collect::<Vec<_>>(), [want]);
}

/// Makes and removes a LocalDB instance of its own, because a user without a login
/// needs a setting of the whole server.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "makes its own LocalDB instance, about 20 seconds"]
async fn a_user_without_a_login_can_work() {
    let instance = format!("SqlStudioTest{}", std::process::id());
    let local = |words: &[&str]| std::process::Command::new("sqllocaldb").args(words).output().unwrap().status.success();
    assert!(local(&["create", &instance, "-s"]));
    let server = format!(r"(localdb)\{instance}");
    let folder = std::env::temp_dir().join(&instance);
    std::fs::create_dir_all(&folder).unwrap();
    let work = tokio::spawn(async move {
        let mut c = Connection::connect(&Options { server: server.clone(), ..options("master") }, &Cancel::default(), |_| {}).await?;
        for sql in [
            "EXEC sp_configure 'contained database authentication', 1; RECONFIGURE".to_string(),
            format!("CREATE DATABASE own CONTAINMENT = PARTIAL ON (NAME = own, FILENAME = '{}')", folder.join("own.mdf").display()),
            "USE own; CREATE TABLE dbo.T (Id int PRIMARY KEY); CREATE USER somebody WITH PASSWORD = N'aA1!xyz987'; ALTER ROLE db_owner ADD MEMBER somebody".into(),
        ] {
            c.run_quietly(&sql, &Cancel::default()).await?;
        }
        let auth = tds::Auth::Sql { user: "somebody".into(), password: "aA1!xyz987".into() };
        let s = Server::new(Options { server, auth, ..options("own") }, None);
        let (names, system, users) = (s.catalog("own", None).await?, s.system().await?, s.principals(Some("own")).await?);
        // What belongs to the server is not for them.
        Ok::<_, tds::Error>((names, system, users, s.principals(None).await.is_err()))
    })
    .await;
    // Whatever happened, the instance goes away again.
    local(&["stop", &instance, "-k"]);
    let gone = local(&["delete", &instance]);
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join(&instance));
    if let Some(p) = std::env::var_os("LOCALAPPDATA") {
        let _ =
            std::fs::remove_dir_all(std::path::Path::new(&p).join(r"Microsoft\Microsoft SQL Server Local DB\Instances").join(&instance));
    }
    let (names, system, users, refused) = work.unwrap().unwrap();
    assert!(gone && refused);
    assert_eq!(names.objects().iter().map(|o| o.title()).collect::<Vec<_>>(), ["dbo.T"]);
    assert!(system.objects().iter().any(|o| o.title() == "sys.dm_exec_requests"));
    let user = users.iter().find(|p| p.name == "somebody").unwrap();
    assert_eq!((user.kind.as_str(), user.orphan), ("user with password", false));
}

/// Two small jobs of its own, which only touch `tempdb`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server with a running Agent, see TEST_SQL_SERVER"]
async fn a_job_really_runs() {
    let mut c = Connection::connect(&options("msdb"), &Cancel::default(), |_| {}).await.unwrap();
    let (good, bad) = (format!("meta_test_{}", std::process::id()), format!("meta_test_{} fails", std::process::id()));
    let make = |name: &str, first: &str, second: &str| {
        format!(
            "DECLARE @id uniqueidentifier; EXEC dbo.sp_add_job @job_name = N'{name}', @job_id = @id OUTPUT; \
             EXEC dbo.sp_add_jobstep @job_id = @id, @step_name = N'look', @subsystem = N'TSQL', @command = N'{first}', @database_name = N'tempdb', @on_success_action = 3; \
             EXEC dbo.sp_add_jobstep @job_id = @id, @step_name = N'wait', @subsystem = N'TSQL', @command = N'{second}', @database_name = N'tempdb'; \
             EXEC dbo.sp_add_jobserver @job_id = @id;"
        )
    };
    let s = Server::new(options(""), None);
    // Nothing in here may panic, because the jobs have to go away again.
    let odd = |what: String| tds::Error::Connection(what);
    let refusal = |r: Result<(), tds::Error>| r.err().map_or("it was allowed".to_string(), |e| e.to_string());
    let got = async {
        c.run_quietly(&make(&good, "SELECT 1", "WAITFOR DELAY ''00:00:06''"), &Cancel::default()).await?;
        c.run_quietly(&make(&bad, "SELECT * FROM dbo.is_not_there", "SELECT 1"), &Cancel::default()).await?;
        // Waits until a job is as wanted, and says what it was like all the way.
        let until = async |name: &str, wanted: &dyn Fn(&meta::Job) -> bool| {
            let mut seen: Vec<String> = vec![];
            for _ in 0..150 {
                let (agent, jobs) = s.jobs().await?;
                let j = jobs.into_iter().find(|j| j.name == name).filter(|_| agent == meta::Agent::Runs);
                let j = j.ok_or_else(|| odd(format!("{name} is not there, or the Agent is not: {agent:?}")))?;
                let now = format!("{:?} {:?}", j.doing, j.last);
                if seen.last() != Some(&now) {
                    seen.push(now);
                }
                if wanted(&j) {
                    return Ok::<_, tds::Error>((j, seen));
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            Err(odd(format!("{name}: {seen:?}")))
        };
        let new = until(&good, &|_| true).await?.0;
        // Stopped in the second step.
        s.start_job(&new.id).await?;
        let running = until(&good, &|j| j.doing.as_ref().is_some_and(|d| d.contains("step 2"))).await?;
        let again = refusal(s.start_job(&new.id).await);
        s.stop_job(&new.id).await?;
        let stopped = until(&good, &|j| j.doing.is_none() && j.last_run.is_some()).await?;
        // To its end.
        s.start_job(&new.id).await?;
        let ended = until(&good, &|j| j.doing.is_none() && j.last == JobOutcome::Succeeded).await?;
        let details = s.job_details(&new.id).await?;
        // One that fails.
        let other = until(&bad, &|_| true).await?.0;
        s.start_job(&other.id).await?;
        let failed = until(&bad, &|j| j.doing.is_none() && j.last_run.is_some()).await?;
        let why = s.job_details(&other.id).await?;
        let idle = refusal(s.stop_job(&other.id).await);
        Ok::<_, tds::Error>((new, running, again, stopped, ended, details, failed, why, idle))
    }
    .await;
    // The history goes with the job.
    for name in [&good, &bad] {
        let sql = format!("IF EXISTS (SELECT 1 FROM dbo.sysjobs WHERE name = N'{name}') EXEC dbo.sp_delete_job @job_name = N'{name}';");
        c.run_quietly(&sql, &Cancel::default()).await.unwrap();
    }
    let (new, running, again, stopped, ended, details, failed, why, idle) = got.unwrap();
    println!(
        "{:?}\n{:?}\n{:?}\n{:?}\n{again}\n{idle}\n{:#?}\n{:#?}",
        running.1, stopped.1, ended.1, failed.1, details.history, why.history
    );
    assert_eq!((new.doing, new.last, new.last_run), (None, JobOutcome::Unknown, None));
    assert_eq!(running.0.doing.as_deref(), Some("Running, step 2 (wait)"));
    assert!(again.contains("already") && idle.contains("not currently running"), "{again}\n{idle}");
    assert_eq!((stopped.0.last, failed.0.last), (JobOutcome::Stopped, JobOutcome::Failed));
    let line = |r: &meta::JobRun| (r.step.as_ref().map(|s| s.0), r.outcome);
    use JobOutcome::{Failed, Stopped, Succeeded};
    assert_eq!(
        details.history.iter().map(line).collect::<Vec<_>>(),
        [(None, Succeeded), (Some(1), Succeeded), (Some(2), Succeeded), (None, Stopped), (Some(1), Succeeded), (Some(2), Stopped)]
    );
    assert!((5..=9).contains(&details.history[0].seconds), "{:?}", details.history[0]);
    assert_eq!(why.history.iter().map(line).collect::<Vec<_>>(), [(None, Failed), (Some(1), Failed)]);
    assert!(why.history[1].message.contains("is_not_there"), "{:?}", why.history[1]);
}

/// One small file in the backup folder of the server, which is removed again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an edition that compresses, which LocalDB does not, see TEST_SQL_SERVER"]
async fn a_compressed_backup_is_smaller_and_comes_back() {
    let mut db = Db::new().await;
    let s = Server::new(options("master"), None);
    db.run("CREATE TABLE dbo.T (Id int IDENTITY PRIMARY KEY, Text char(4000) NOT NULL DEFAULT 'the same again'); INSERT dbo.T (Text) SELECT TOP 2000 'x' FROM sys.all_columns;").await;
    let facts = s.backup_facts(&db.name).await.unwrap();
    let folder = facts.folder.clone().expect("the server names no folder for backups");
    let file = format!("{}\\{}.bak", folder.trim_end_matches('\\'), db.name);
    let copy = format!("{}_copy", db.name);
    let got = async {
        let b =
            Backup { database: db.name.clone(), file: file.clone(), compress: true, verify: true, copy_only: true, ..Default::default() };
        s.back_up(&b, &Work::default()).await?;
        let sets = s.backups_in(&file).await?;
        let files = s.files_in(&file, 1).await?;
        let places = s.places_for(&copy, &files).await?;
        let r = Restore { file: file.clone(), sets: vec![(1, false)], database: copy.clone(), files: places, ..Default::default() };
        s.restore(&r, &Work::default()).await?;
        Ok::<_, tds::Error>(sets)
    }
    .await;
    let rows = match &got {
        Ok(_) => db.rows(&format!("SELECT COUNT(*) AS n FROM {copy}.dbo.T")).await,
        Err(_) => vec![],
    };
    let sizes = db
        .rows(&format!("SELECT CONVERT(int, backup_size / 1024) AS whole, CONVERT(int, compressed_backup_size / 1024) AS small FROM msdb.dbo.backupset WHERE database_name = N'{}' ORDER BY backup_set_id", db.name))
        .await;
    let away = format!(
        "USE master; IF DB_ID(N'{copy}') IS NOT NULL BEGIN ALTER DATABASE {copy} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE {copy} END; \
         EXEC msdb.dbo.sp_delete_database_backuphistory @database_name = N'{0}'; EXEC msdb.dbo.sp_delete_database_backuphistory @database_name = N'{copy}'; \
         EXEC master.sys.xp_delete_files N'{1}';",
        db.name,
        file.replace('\'', "''")
    );
    let clean = db.c.run_quietly(&away, &Cancel::default()).await.map(|_| ());
    let left = db.rows(&format!("SELECT CONVERT(int, file_exists) AS n FROM sys.dm_os_file_exists(N'{}')", file.replace('\'', "''"))).await;
    db.drop().await;
    println!("{file}: {sizes:?}; {:?}", facts);
    assert!(clean.is_ok() && left[0][0].1.as_deref() == Some("0"), "{file} is still on the server: {clean:?}");
    assert!(facts.can_compress);
    let sets = got.unwrap();
    assert_eq!((sets.len(), rows[0][0].1.as_deref()), (1, Some("2000")));
    let kilobytes: Vec<i64> = sizes[0].iter().map(|c| c.1.as_ref().unwrap().parse().unwrap()).collect();
    assert!(kilobytes[1] * 2 < kilobytes[0], "{kilobytes:?}");
}

/// Keys for Always Encrypted that open nothing. The server cannot tell.
const KEYS: &str = "CREATE COLUMN MASTER KEY [My master] WITH (KEY_STORE_PROVIDER_NAME = N'MSSQL_CERTIFICATE_STORE', KEY_PATH = N'CurrentUser/My/it''s');\nGO\n\
    CREATE COLUMN ENCRYPTION KEY [My ]]key] WITH VALUES (COLUMN_MASTER_KEY = [My master], ALGORITHM = 'RSA_OAEP', ENCRYPTED_VALUE = 0x01020304);\nGO\n";
const ENCRYPTED: &str =
    "ENCRYPTED WITH (COLUMN_ENCRYPTION_KEY = [My ]]key], ENCRYPTION_TYPE = RANDOMIZED, ALGORITHM = 'AEAD_AES_256_CBC_HMAC_SHA_256')";

/// A script that forgot what these are would make ordinary tables of them, and the
/// encrypted column would be there for everybody to read.
#[tokio::test(flavor = "multi_thread")]
async fn encrypted_graph_and_ledger_tables_stay_what_they_are() {
    let (mut a, mut b) = (Db::new().await, Db::new().await);
    if a.major < 16 {
        println!("SKIPPED: this server has no ledger tables. What it has is in another test");
        a.drop().await;
        b.drop().await;
        return;
    }
    a.run(&format!(
        "{KEYS}CREATE TABLE dbo.People (Id int NOT NULL CONSTRAINT PK_People PRIMARY KEY, Name nvarchar(20) NULL, \
             Ssn char(11) COLLATE Latin1_General_BIN2 {ENCRYPTED} NULL, Pay int {} NULL);\nGO\nINSERT dbo.People (Id, Name) VALUES (1, N'a');\nGO\n\
         CREATE TABLE dbo.Town (Id int NOT NULL CONSTRAINT PK_Town PRIMARY KEY, Name nvarchar(20) NULL) AS NODE;\nGO\n\
         CREATE INDEX IX_Name ON dbo.Town (Name);\nGO\nINSERT dbo.Town VALUES (1, N'x'), (2, N'y');\nGO\n\
         CREATE TABLE dbo.Road AS EDGE;\nGO\nCREATE TABLE dbo.Rail (Km int NULL) AS EDGE;\nGO\n\
         INSERT dbo.Rail ($from_id, $to_id, Km) SELECT a.$node_id, b.$node_id, 5 FROM dbo.Town a, dbo.Town b;\nGO\n\
         CREATE TABLE dbo.Log (Id int NOT NULL, V int NULL) WITH (LEDGER = ON (LEDGER_VIEW = dbo.LogView, APPEND_ONLY = ON));\nGO\nINSERT dbo.Log VALUES (1, 2);\nGO\n\
         CREATE TABLE dbo.Money (Id int NOT NULL PRIMARY KEY, V int NULL) WITH (SYSTEM_VERSIONING = ON, LEDGER = ON);\nGO\n\
         CREATE TABLE dbo.Both (Id int NOT NULL PRIMARY KEY, S datetime2 GENERATED ALWAYS AS ROW START NOT NULL, E datetime2 GENERATED ALWAYS AS ROW END NOT NULL, \
             PERIOD FOR SYSTEM_TIME (S, E)) WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = dbo.BothOld), LEDGER = ON);",
        ENCRYPTED.replace("RANDOMIZED", "DETERMINISTIC")
    ))
    .await;
    let (script, left) = bring_nearer(&a, &mut b).await;
    assert!(left.is_empty() && !script.contains("not scripted"), "{}\n\n{script}", left.join("\n"));
    let sql = "SELECT t.name, CONCAT(t.is_node, t.is_edge, t.ledger_type, t.temporal_type, ' ', OBJECT_NAME(t.ledger_view_id)) AS what, \
        (SELECT STRING_AGG(CONCAT(c.name COLLATE Latin1_General_BIN2, ' ', c.encryption_type_desc COLLATE Latin1_General_BIN2) COLLATE Latin1_General_BIN2, ',') FROM sys.columns c WHERE c.object_id = t.object_id AND c.encryption_type > 0) AS e \
        FROM sys.tables t WHERE t.ledger_type <> 1 ORDER BY t.name";
    let was = values(a.rows(sql).await);
    assert_eq!(was.iter().find(|r| r[0] == "People").unwrap()[2], "Ssn RANDOMIZED,Pay DETERMINISTIC");
    assert_eq!(was, values(b.rows(sql).await));

    // With their rows, as far as they mean something elsewhere, and over what is there.
    let s = Server::new(options("master"), None);
    let all = generate(&s, &a.name, Generate { drop: true, data: true }).await;
    for note in ["the values of Ssn, because they are encrypted", "the rows of the edges [dbo].[Rail]"] {
        assert!(all.contains(note), "{note} is not in\n{all}");
    }
    let all = all.replace(&a.name, &b.name);
    b.run(&all).await;
    let old = all.replace("ledger_type", "not_known");
    assert!(old.contains("not_known"));
    // Servers without ledgers have to understand it, too. Only the first part, which drops.
    b.run(&old.split("\n-- table").next().unwrap().replace("[dbo]", "[nowhere]")).await;
    b.run(&all).await;
    assert_eq!(was, values(b.rows(&sql.replace("WHERE", "WHERE t.is_dropped_ledger_table = 0 AND")).await));
    let count = "SELECT CONCAT((SELECT COUNT(*) FROM dbo.People), (SELECT COUNT(*) FROM dbo.Town), (SELECT COUNT(*) FROM dbo.Log)) AS n";
    assert_eq!(values(b.rows(count).await), [["121"]]);

    // The key has to be there for one table alone, and says so.
    let c = s.catalog(&a.name, None).await.unwrap();
    let find = |name: &str| c.objects().iter().find(|o| &*o.name == name && o.kind == Kind::Table).unwrap().clone();
    let one = s.script(&a.name, &find("People"), How::Create).await.unwrap();
    assert!(one.contains("-- not scripted: column encryption key [My ]]key], which the database must have"), "{one}");
    // What stands ready to be filled in works, and the names are those that people use.
    for t in ["Town", "Rail", "People", "Money"] {
        let d = s.details(&a.name, find(t).id).await.unwrap();
        a.run(&d.select_top(5)).await;
    }
    let names = |t: &str| c.columns(find(t).id).map(|c| c.name.to_string()).collect::<Vec<_>>();
    assert_eq!(
        (names("Town"), names("Rail")),
        (vec!["$node_id".into(), "Id".into(), "Name".into()], ["$edge_id", "$from_id", "$to_id", "Km"].map(String::from).to_vec())
    );

    // Nobody without the key can convert it, or fill it.
    let d = s.details(&a.name, find("People").id).await.unwrap();
    let mut design = Design::of(&d);
    design.fields[2].type_name = "char(20)".into();
    assert_eq!(design.changes(&d).unwrap_err(), ["Ssn is encrypted. Only a program that has its key can convert it."]);
    let columns = s.import_columns(&a.name, "dbo", "People").await.unwrap().unwrap();
    assert_eq!(columns.iter().map(|c| c.encrypted).collect::<Vec<_>>(), [false, false, true, true]);
    assert_eq!(s.import_columns(&a.name, "dbo", "Town").await.unwrap().unwrap().len(), 2);
    a.drop().await;
    b.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_encryption_is_named_and_left_alone() {
    let (mut a, mut b) = (Db::new().await, Db::new().await);
    let (graph, ledger) = (a.major >= 14, a.major >= 16);
    a.run(&format!("{KEYS}CREATE TABLE dbo.T (Id int NOT NULL, Ssn char(11) COLLATE Latin1_General_BIN2 {ENCRYPTED} NULL, Pay int {ENCRYPTED} NULL);\nGO\n\
        CREATE TABLE dbo.G (Id int NULL){};\nGO\nCREATE TABLE dbo.L (Id int NULL){};",
        if graph { " AS NODE" } else { "" }, if ledger { " WITH (LEDGER = ON (APPEND_ONLY = ON))" } else { "" })).await;
    b.run("CREATE TABLE dbo.T (Id int NOT NULL, Ssn char(20) COLLATE Latin1_General_BIN2 NULL);\nGO\nCREATE TABLE dbo.G (Id int NULL);\nGO\nCREATE TABLE dbo.L (Id int NULL);").await;
    let (script, _) = bring_nearer(&a, &mut b).await;
    for want in ["In the table dbo.T: Ssn stays char(20), because it is encrypted", "In the table dbo.T: Ssn has another encryption"] {
        assert!(script.contains(want), "{want} is not in\n{script}");
    }
    assert_eq!(script.contains("In the table dbo.G: only one of them is a table of a graph"), graph, "{script}");
    assert_eq!(script.contains("In the table dbo.L: its ledger is kept in another way"), ledger, "{script}");
    // A column that is new brings its key along.
    let pay = values(b.rows("SELECT encryption_type_desc AS e FROM sys.columns WHERE name = 'Pay'").await);
    assert_eq!(pay, [["RANDOMIZED"]], "{script}");
    a.drop().await;
    b.drop().await;
}

/// Runs `encrypted.ps1`, which has a real key, and gives back what it wrote.
fn with_the_key(database: &str, what: &str) -> Vec<String> {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/encrypted.ps1");
    let key = std::env::temp_dir().join(format!("{database}.key"));
    let mut c = std::process::Command::new("powershell");
    let o = c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script, database]).arg(&key).arg(what).output().unwrap();
    assert!(o.status.success() && o.stderr.is_empty(), "{}", String::from_utf8_lossy(&o.stderr));
    if what == "read" {
        std::fs::remove_file(&key).unwrap();
    }
    String::from_utf8_lossy(&o.stdout).lines().map(|l| l.chars().take(60).collect()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn really_encrypted_values_survive_the_designer_and_stay_out_of_scripts() {
    let (mut a, mut b) = (Db::new().await, Db::new().await);
    with_the_key(&a.name, "make");
    let s = Server::new(options("master"), None);
    // One of the columns needs a value that the script cannot know, so no row can come along.
    let all = generate(&s, &a.name, Generate { drop: false, data: true }).await;
    assert!(
        all.contains("-- not scripted: the rows of [dbo].[Secret], because Ssn needs a value and is encrypted") && !all.contains("INSERT"),
        "{all}"
    );
    b.run(&all.replace(&a.name, &b.name)).await;
    // The locked key goes along unharmed, so whoever can open it can use the copy, too.
    let keys = "SELECT CONVERT(varchar(max), encrypted_value, 1) AS v FROM sys.column_encryption_key_values";
    assert_eq!(values(a.rows(keys).await), values(b.rows(keys).await));
    let c = s.catalog(&a.name, None).await.unwrap();
    let id = c.objects().iter().find(|o| &*o.name == "Secret").unwrap().id;
    let old = s.details(&a.name, id).await.unwrap();
    let mut d = Design::of(&old);
    let mut set = |name: &str, f: &dyn Fn(&mut Field)| f(d.fields.iter_mut().find(|x| x.name == name).unwrap());
    set("Name", &|f| f.type_name = "nvarchar(50)".into());
    set("Pay", &|f| f.name = "Wage".into());
    set("Id", &|f| f.type_name = "bigint".into());
    d.indexes.push(meta::IndexPart { name: "IX_Ssn".into(), columns: "Ssn".into(), included: "Wage".into(), ..Default::default() });
    let mut steps = d.changes(&old).unwrap();
    s.check_design(&a.name, id, &old, &mut steps).await.unwrap();
    assert!(steps.notes.iter().all(|n| !n.loses), "{:#?}", steps.notes);
    s.apply_design(&a.name, Some((id, &old)), &steps).await.unwrap();
    a.run("EXEC sp_rename 'dbo.Secret.Wage', 'Pay', 'COLUMN'").await;
    let read = with_the_key(&a.name, "read");
    assert_eq!((read[0].as_str(), read[2].as_str()), ("1|Ann|111-11-1111|1234.50|first", "3|Cid|111-11-1111|0.00|NULL"));
    assert!(read[1].starts_with("2|Bob|222-22-2222|NULL|long long"), "{read:?}");
    a.drop().await;
    b.drop().await;
}

/// Whoever may only read a table does not see how its rules are written. What is
/// missing has to be said: without it another table would come out of the script.
#[tokio::test(flavor = "multi_thread")]
async fn a_reader_is_told_what_stays_hidden() {
    let mut db = Db::new().await;
    db.run(
        "CREATE TYPE dbo.Phone FROM varchar(20);\nGO\nCREATE TABLE dbo.Far (Id int PRIMARY KEY);\nGO\n\
         CREATE XML SCHEMA COLLECTION dbo.Rules AS N'<xsd:schema xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\"><xsd:element name=\"a\" type=\"xsd:string\"/></xsd:schema>';\nGO\n\
         CREATE TABLE dbo.T (Id int NOT NULL CONSTRAINT PK_T PRIMARY KEY, Name nvarchar(20) NULL CONSTRAINT DF_Name DEFAULT N'x', Twice AS (Id * 2), Call dbo.Phone NULL, \
             Doc xml(dbo.Rules) NULL, FarId int NULL CONSTRAINT FK_Far REFERENCES dbo.Far, S datetime2 GENERATED ALWAYS AS ROW START NOT NULL, E datetime2 GENERATED ALWAYS AS ROW END NOT NULL, \
             PERIOD FOR SYSTEM_TIME (S, E), CONSTRAINT CK_Id CHECK (Id > 0)) WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = dbo.Old));\nGO\n\
         CREATE INDEX IX_Some ON dbo.T (Name) WHERE Name > N'b';\nGO\nINSERT dbo.T (Id, Call) VALUES (1, '12');\nGO\n\
         CREATE TABLE dbo.Plain (Id int NOT NULL PRIMARY KEY, Name nvarchar(20) NULL);\nGO\n\
         CREATE PROCEDURE dbo.P @call dbo.Phone, @n int AS SELECT @n AS n;\nGO\nALTER DATABASE CURRENT SET QUERY_STORE = ON;",
    )
    .await;
    let rights = format!(
        "USE {}; CREATE USER {{}} FOR LOGIN {{}}; GRANT SELECT, INSERT ON dbo.T TO {{}}; GRANT SELECT ON dbo.Plain TO {{}}; GRANT EXECUTE ON dbo.P TO {{}}; USE master",
        db.name
    );
    let g = Guest::new("reader", &[&rights]).await;
    let (s, all) = (Server::new(g.options("master"), None), Server::new(options("master"), None));

    // No column and no parameter is missing, only because its type is hidden.
    let c = s.catalog(&db.name, None).await.unwrap();
    assert!(!c.complete);
    let find = |name: &str| c.objects().iter().find(|o| &*o.name == name).unwrap_or_else(|| panic!("{name} is missing")).clone();
    let columns: Vec<String> = c.columns(find("T").id).map(|c| format!("{} {}", c.name, c.type_name)).collect();
    let want = ["Id int", "Name nvarchar(20)", "Twice int", "Call varchar(20)", "Doc xml", "FarId int", "S datetime2(7)", "E datetime2(7)"];
    assert_eq!(columns, want);
    assert_eq!(c.parameters(find("P").id).map(|p| p.name.to_string()).collect::<Vec<_>>(), ["@call", "@n"]);
    let run = s.execute(&db.name, &find("P")).await.unwrap();
    assert!(run.contains("@call = /* varchar(20) */"), "{run}");
    let into = s.import_columns(&db.name, "dbo", "T").await.unwrap().unwrap();
    assert_eq!(into.iter().map(|c| c.ty.as_str()).collect::<Vec<_>>(), ["int", "nvarchar(20)", "varchar(20)", "xml", "int"]);

    let one = s.script(&db.name, &find("T"), How::Create).await.unwrap();
    for hidden in [
        "the formula of Twice",
        "the default of Name",
        "the own type of Call",
        "the XML schema of Doc",
        "the check CK_Id",
        "the index IX_Some, because of its filter",
        "the foreign key FK_Far, because of the other table",
        "the table with the history",
    ] {
        assert!(one.contains(&format!("-- not scripted: {hidden} (dbo.T), which this login may not see")), "{hidden} is not in\n{one}");
    }
    assert!(!one.contains("CHECK ;") && !one.contains("[Twice] int"), "{one}");
    // Nothing is made of what is only half known, and what is known is as before.
    let old = s.details(&db.name, find("T").id).await.unwrap();
    let mut d = Design::of(&old);
    d.fields[1].name = "Other".into();
    let e = d.changes(&old).unwrap_err();
    assert!(e.len() == 1 && e[0].contains("VIEW DEFINITION") && e[0].contains("the default of Name"), "{e:?}");
    let plain = find("Plain");
    assert_eq!(s.script(&db.name, &plain, How::Create).await.unwrap(), all.script(&db.name, &plain, How::Create).await.unwrap());
    assert!(all.details(&db.name, find("T").id).await.unwrap().unseen.is_empty());
    {
        use meta::schemas::{Place, compare_schemas};
        let mut other = Db::new().await;
        other.run("CREATE TABLE dbo.T (Id int NOT NULL)").await;
        let (first, second) =
            (Place { server: s.clone(), database: db.name.clone() }, Place { server: all.clone(), database: other.name.clone() });
        let found = compare_schemas(&first, &second, &Progress::default()).await.unwrap().unwrap();
        assert!(!found.complete);
        let script = found.script(&first, &second).await.unwrap();
        assert!(
            script.contains("In the table dbo.T: a login may not see the default of Name") && !script.contains("ALTER TABLE [dbo].[T]"),
            "{script}"
        );
        other.drop().await;
    }

    // What the server refuses says which permission is missing.
    let mut own = Connection::connect(&g.options("tempdb"), &Cancel::default(), |_| {}).await.unwrap();
    own.run_quietly("SELECT 1 AS mine", &Cancel::default()).await.unwrap();
    assert!(s.activity().await.unwrap().sessions.is_empty(), "the server keeps even one's own other sessions back");
    let me = all.activity().await.unwrap().sessions.into_iter().find(|x| x.user == g.name).unwrap();
    for e in [s.session_text(&me).await.unwrap_err(), s.live_plan(&me).await.unwrap_err(), s.top_queries(&db.name, 24).await.unwrap_err()] {
        assert!(e.to_string().contains("permission") && e.to_string().contains("STATE"), "{e}");
    }
    assert!(s.jobs().await.unwrap_err().to_string().contains("permission was denied"));
    let b =
        Backup { database: db.name.clone(), kind: BackupKind::Full, file: "x.bak".into(), copy_only: true, compress: false, verify: false };
    let e = s.back_up(&b, &Work::default()).await.unwrap_err().to_string();
    assert!(e.contains("BACKUP DATABASE permission denied"), "{e}");
    let (path, i) = import(&db.name, "New", b"a,b\n1,2\n");
    let e = format!("{:?}", s.import(&i, &Work::default()).await.unwrap_err());
    assert!(e.contains("permission denied"), "{e}");
    std::fs::remove_file(path).unwrap();
    drop((s, own));
    db.drop().await;
    g.drop().await;
}

/// Whoever may change tables may still not read what needs what, which the server only
/// shows to those who may read everything.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_can_be_changed_without_the_right_to_read_everything() {
    let mut db = Db::new().await;
    db.run(
        "CREATE TABLE dbo.Z (Id int NOT NULL CONSTRAINT PK_Z PRIMARY KEY, Name nvarchar(20) NULL CONSTRAINT DF_Z DEFAULT N'x', CONSTRAINT CK_Z CHECK (Id > 0));\nGO\n\
         CREATE VIEW dbo.Y AS SELECT Id, Name FROM dbo.Z;\nGO\nCREATE VIEW dbo.A AS SELECT Id FROM dbo.Y;\nGO\nCREATE VIEW dbo.B WITH SCHEMABINDING AS SELECT Id FROM dbo.Z;",
    )
    .await;
    let rights = format!("USE {}; CREATE USER {{}} FOR LOGIN {{}}; ALTER ROLE db_ddladmin ADD MEMBER {{}}; USE master", db.name);
    let g = Guest::new("ddl", &[&rights]).await;
    let (s, all) = (Server::new(g.options("master"), None), Server::new(options("master"), None));
    let script = generate(&s, &db.name, Generate::default()).await;
    let place = |what: &str| script.find(what).unwrap_or_else(|| panic!("{what} is not in\n{script}"));
    assert!(place("-- table dbo.Z") < place("-- view dbo.Y") && place("-- view dbo.Y") < place("-- view dbo.A"), "{script}");
    assert!(
        script.contains("its place is wrong") && script.contains("DEFAULT (N'x')") && !script.contains("which this login may not see"),
        "{script}"
    );
    assert!(!generate(&all, &db.name, Generate::default()).await.contains("its place is wrong"));

    let id = s.catalog(&db.name, None).await.unwrap().objects().iter().find(|o| &*o.name == "Z").unwrap().id;
    let old = s.details(&db.name, id).await.unwrap();
    assert!(old.unseen.is_empty(), "{:?}", old.unseen);
    let mut d = Design::of(&old);
    d.fields[1].name = "Title".into();
    let mut steps = d.changes(&old).unwrap();
    s.check_design(&db.name, id, &old, &mut steps).await.unwrap();
    assert!(steps.notes.iter().any(|n| n.text.contains("dbo.Y") && n.text.contains("may not see everything")), "{:#?}", steps.notes);
    s.apply_design(&db.name, Some((id, &old)), &steps).await.unwrap();

    // A comparison writes its script, too, and leaves alone what a view holds on to.
    use meta::schemas::{Place, compare_schemas};
    let mut wanted = Db::new().await;
    wanted.run("CREATE TABLE dbo.Z (Id bigint NOT NULL CONSTRAINT PK_Z PRIMARY KEY, Title nvarchar(20) NULL CONSTRAINT DF_Z DEFAULT N'x', New int NULL, CONSTRAINT CK_Z CHECK (Id > 0));").await;
    let (first, second) = (Place { server: all, database: wanted.name.clone() }, Place { server: s.clone(), database: db.name.clone() });
    let script = compare_schemas(&first, &second, &Progress::default()).await.unwrap().unwrap().script(&first, &second).await.unwrap();
    assert!(script.contains("ADD [New] int NULL") && script.contains("Id stays int NOT NULL, because B needs it as it is"), "{script}");
    drop((s, first, second));
    db.drop().await;
    wanted.drop().await;
    g.drop().await;
}

/// "Access is denied" sounds as if it were about whoever reads it.
#[cfg(windows)]
#[tokio::test]
async fn a_folder_that_the_server_may_not_use_is_explained() {
    let mut db = Db::new().await;
    let s = Server::new(options("master"), None);
    let folder = std::env::temp_dir().join(format!("{} locked", db.name));
    std::fs::create_dir(&folder).unwrap();
    // LocalDB runs as whoever runs the tests. Nobody may make files in there now.
    let icacls = |what: &str, who: &str| {
        let o = std::process::Command::new("icacls").arg(&folder).args([what, who]).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    icacls("/deny", "*S-1-1-0:(WD,AD)");
    let mut said = vec![];
    for f in [folder.join("x.bak"), folder.join("nowhere").join("x.bak")] {
        let b = Backup { database: db.name.clone(), file: f.to_string_lossy().into(), copy_only: true, ..Default::default() };
        said.push(s.back_up(&b, &Work::default()).await.map_err(|e| e.to_string()));
    }
    icacls("/remove:d", "*S-1-1-0");
    std::fs::remove_dir(&folder).unwrap();
    // A server on another computer knows neither of them.
    if std::env::var("TEST_SQL_SERVER").is_err() {
        assert!(said[0].as_ref().unwrap_err().contains("the account the SQL Server runs under"), "{said:?}");
    }
    assert!(said[1].as_ref().unwrap_err().contains("on the computer of the server"), "{said:?}");
    db.run("SELECT 1").await;
    db.drop().await;
}

/// More than a few objects are read side by side. The script has to be the one that
/// reading them one by one gives.
#[tokio::test(flavor = "multi_thread")]
async fn many_objects_keep_their_order_in_a_script() {
    let mut db = Db::new().await;
    // Each table needs the one before, and each view the table and the view before.
    let mut make =
        String::from("CREATE TABLE dbo.T0 (Id int NOT NULL PRIMARY KEY);\nGO\nCREATE VIEW dbo.V0 AS SELECT Id FROM dbo.T0;\nGO\n");
    for i in 1..90 {
        let p = i - 1;
        make += &format!(
            "CREATE TABLE dbo.T{i} (Id int NOT NULL PRIMARY KEY, Up int NULL REFERENCES dbo.T{p});\nGO\nINSERT dbo.T{i} (Id) VALUES ({i});\nGO\n"
        );
        make += &format!("CREATE VIEW dbo.V{i} AS SELECT v.Id FROM dbo.V{p} v JOIN dbo.T{i} t ON t.Id = v.Id;\nGO\n");
        if i % 10 == 0 {
            make += &format!("CREATE TRIGGER dbo.R{i} ON dbo.T{i} AFTER INSERT AS SET NOCOUNT ON;\nGO\n");
        }
    }
    db.run(&make).await;
    let s = Server::new(options("master"), None);
    let all = generate(&s, &db.name, Generate { drop: false, data: true }).await;
    let place = |what: String| all.find(&what).unwrap_or_else(|| panic!("{what} is missing"));
    for i in 1..90 {
        assert!(place(format!("-- view dbo.V{}\n", i - 1)) < place(format!("-- view dbo.V{i}\n")), "{i}");
        let (table, rows) = (place(format!("-- table dbo.T{i}\n")), place(format!("INSERT INTO [dbo].[T{i}] ")));
        assert!(table < rows && !all[table + 1..rows].contains("-- table "), "the rows of T{i} come right after it");
    }
    assert_eq!((all.matches("\n-- table ").count(), all.matches("\n-- trigger ").count()), (90, 8));
    // It runs, and gives the same again.
    let mut copy = Db::new().await;
    copy.run(&all.replace(&db.name, &copy.name)).await;
    let again = generate(&s, &copy.name, Generate { drop: false, data: true }).await;
    assert_eq!(again.replace(&copy.name, &db.name), all);
    // Stopping it says so.
    let c = s.catalog(&db.name, None).await.unwrap();
    let p = Progress::default();
    p.stop.store(true, Ordering::Relaxed);
    let e = s.generate(&db.name, &c, c.objects(), Generate::default(), &mut vec![], &p).await;
    assert!(matches!(e, Err(tds::Error::Cancelled)));
    copy.drop().await;
    db.drop().await;
}

/// The same as above without ledgers, for the servers that do not have them yet.
#[tokio::test(flavor = "multi_thread")]
async fn encrypted_and_graph_tables_stay_what_they_are_on_older_servers() {
    let (mut a, mut b) = (Db::new().await, Db::new().await);
    a.run(&format!(
        "{KEYS}CREATE TABLE dbo.People (Id int NOT NULL CONSTRAINT PK_People PRIMARY KEY, Name nvarchar(20) NULL, Ssn char(11) COLLATE Latin1_General_BIN2 {ENCRYPTED} NULL);\nGO\n\
         INSERT dbo.People (Id, Name) VALUES (1, N'a');\nGO\n\
         CREATE TABLE dbo.Timed (Id int NOT NULL PRIMARY KEY, S datetime2 GENERATED ALWAYS AS ROW START NOT NULL, E datetime2 GENERATED ALWAYS AS ROW END NOT NULL, \
             PERIOD FOR SYSTEM_TIME (S, E)) WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = dbo.TimedOld));"
    ))
    .await;
    if a.major >= 14 {
        a.run(
            "CREATE TABLE dbo.Town (Id int NOT NULL CONSTRAINT PK_Town PRIMARY KEY, Name nvarchar(20) NULL) AS NODE;\nGO\nINSERT dbo.Town VALUES (1, N'x'), (2, N'y');\nGO\n\
             CREATE TABLE dbo.Rail (Km int NULL) AS EDGE;\nGO\nINSERT dbo.Rail ($from_id, $to_id, Km) SELECT a.$node_id, b.$node_id, 5 FROM dbo.Town a, dbo.Town b;",
        )
        .await;
    }
    let (script, left) = bring_nearer(&a, &mut b).await;
    assert!(left.is_empty() && !script.contains("not scripted"), "{}\n\n{script}", left.join("\n"));
    let s = Server::new(options("master"), None);
    let all = generate(&s, &a.name, Generate { drop: true, data: true }).await.replace(&a.name, &b.name);
    b.run(&all).await;
    let again = generate(&s, &b.name, Generate { drop: true, data: true }).await;
    assert_eq!(again, all);
    assert!(all.contains("ENCRYPTED WITH") && all.contains("SYSTEM_VERSIONING = ON"), "{all}");
    assert_eq!((all.contains("AS NODE"), all.contains("AS EDGE")), (a.major >= 14, a.major >= 14));
    a.drop().await;
    b.drop().await;
}

/// What the program believes about each version is what the server really has.
#[tokio::test]
async fn it_is_known_which_version_added_what() {
    let mut db = Db::new().await;
    let sql = "SELECT o.name + '.' + c.name AS n FROM sys.all_columns c JOIN sys.all_objects o ON o.object_id = c.object_id WHERE o.schema_id = 4 AND o.type = 'V' \
        UNION ALL SELECT name FROM sys.all_objects WHERE schema_id = 4 AND type IN ('V', 'IF', 'TF')";
    let there: std::collections::HashSet<String> = values(db.rows(sql).await).into_iter().map(|mut r| r.remove(0)).collect();
    let wrong: Vec<_> = meta::ADDED.iter().filter(|(name, since)| there.contains(*name) != (u32::from(db.major) >= *since)).collect();
    assert!(wrong.is_empty(), "SQL Server {}: {wrong:?}", db.major);
    db.drop().await;
}

/// From one version to another, up or down: `TEST_SQL_OTHER` is the server that gets what this one has.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_moves_to_another_version() {
    use meta::schemas::{Place, compare_schemas};
    let Ok(other) = std::env::var("TEST_SQL_OTHER") else {
        println!("SKIPPED: TEST_SQL_OTHER names no second server");
        return;
    };
    let there = |database: &str| Options { server: other.clone(), auth: tds::Auth::Windows, ..options(database) };
    let mut b = Db::on(there("master")).await;
    let mut a = everything_since(b.major).await;
    b.run("ALTER DATABASE CURRENT ADD FILEGROUP Extra").await;
    b.add_file().await;
    let (s, t) = (Server::new(options("master"), None), Server::new(there("master"), None));
    let all = generate(&s, &a.name, Generate { data: true, drop: false }).await;
    b.run(&all.replace(&a.name, &b.name)).await;
    let (first, second) = (Place { server: s.clone(), database: a.name.clone() }, Place { server: t.clone(), database: b.name.clone() });
    let left = |found: meta::schemas::Schemas| -> Vec<String> {
        // A sequence goes on where it was, and the server calls that its start.
        let other = found.differences.iter().filter(|d| d.object.title() != "sales.Numbers");
        other.map(|d| format!("{:?} {}\n{}\n---\n{}", d.how, d.object.title(), d.first, d.second)).collect()
    };
    let compare = async || compare_schemas(&first, &second, &Progress::default()).await.unwrap().unwrap();
    let found = left(compare().await);
    assert!(found.is_empty(), "the copy is not the same:\n{}", found.join("\n=====\n"));
    // What changes later comes over as well.
    a.run("ALTER TABLE sales.Customers ADD Later int NULL CONSTRAINT DF_Later DEFAULT 5;\nGO\nCREATE VIEW dbo.New AS SELECT 1 AS a;\nGO\nCREATE TABLE dbo.Fresh (Id int NOT NULL PRIMARY KEY, D datetime2 NULL);").await;
    let script = compare().await.script(&first, &second).await.unwrap();
    b.run(&script).await;
    let found = left(compare().await);
    assert!(found.is_empty(), "after the script:\n{}\n{script}", found.join("\n=====\n"));
    drop((s, t, first, second));
    a.drop().await;
    b.drop().await;
}

const IN_MEMORY: &str = "DECLARE @f nvarchar(400) = (SELECT REPLACE(physical_name, '.mdf', '_memory') FROM sys.database_files WHERE file_id = 1); \
    ALTER DATABASE CURRENT ADD FILEGROUP InMemory CONTAINS MEMORY_OPTIMIZED_DATA; \
    EXEC(N'ALTER DATABASE CURRENT ADD FILE (NAME = memory, FILENAME = ''' + @f + N''') TO FILEGROUP InMemory');";

/// Scripts make the same tables again, an import fills one, and what would need a
/// transaction is refused before anything happens.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs memory-optimized tables, which LocalDB cannot make, see TEST_SQL_SERVER"]
async fn memory_optimized_tables_stay_what_they_are() {
    let (mut a, mut b) = (Db::new().await, Db::new().await);
    a.run(IN_MEMORY).await;
    b.run(IN_MEMORY).await;
    a.run(
        "CREATE TABLE dbo.Fast (Id int IDENTITY(1, 1) NOT NULL CONSTRAINT PK_Fast PRIMARY KEY NONCLUSTERED, \
             Code varchar(20) COLLATE Latin1_General_BIN2 NOT NULL, Amount decimal(9, 2) NOT NULL CONSTRAINT DF_Amount DEFAULT 0, \
             INDEX IX_Code UNIQUE NONCLUSTERED HASH (Code) WITH (BUCKET_COUNT = 1024), INDEX IX_Amount NONCLUSTERED (Amount DESC, Id), \
             CONSTRAINT CK_Amount CHECK (Amount >= 0)) WITH (MEMORY_OPTIMIZED = ON, DURABILITY = SCHEMA_AND_DATA);\nGO\n\
         CREATE TABLE dbo.Part (Id int NOT NULL PRIMARY KEY NONCLUSTERED HASH WITH (BUCKET_COUNT = 64), Fast int NOT NULL \
             CONSTRAINT FK_Fast FOREIGN KEY REFERENCES dbo.Fast (Id)) WITH (MEMORY_OPTIMIZED = ON);\nGO\n\
         CREATE TABLE dbo.Gone (Id int NOT NULL PRIMARY KEY NONCLUSTERED) WITH (MEMORY_OPTIMIZED = ON, DURABILITY = SCHEMA_ONLY);\nGO\n\
         CREATE TABLE dbo.Store (Id int NOT NULL PRIMARY KEY NONCLUSTERED, Price money, INDEX CCI CLUSTERED COLUMNSTORE) WITH (MEMORY_OPTIMIZED = ON);\nGO\n\
         CREATE TABLE dbo.Kept (Id int NOT NULL PRIMARY KEY NONCLUSTERED, Since datetime2 GENERATED ALWAYS AS ROW START NOT NULL, \
             Until datetime2 GENERATED ALWAYS AS ROW END NOT NULL, PERIOD FOR SYSTEM_TIME (Since, Until)) \
             WITH (MEMORY_OPTIMIZED = ON, DURABILITY = SCHEMA_AND_DATA, SYSTEM_VERSIONING = ON (HISTORY_TABLE = dbo.OldKept));\nGO\n\
         CREATE TYPE dbo.List AS TABLE (Id int NOT NULL, INDEX IX_Id NONCLUSTERED HASH (Id) WITH (BUCKET_COUNT = 256)) WITH (MEMORY_OPTIMIZED = ON);\nGO\n\
         CREATE TYPE dbo.Ordinary AS TABLE (Id int NOT NULL PRIMARY KEY);\nGO\n\
         CREATE PROCEDURE dbo.Count_Fast WITH NATIVE_COMPILATION, SCHEMABINDING AS BEGIN ATOMIC WITH (TRANSACTION ISOLATION LEVEL = SNAPSHOT, LANGUAGE = N'English') \
             SELECT COUNT(*) AS n FROM dbo.Fast END;\nGO\n\
         INSERT dbo.Fast (Code, Amount) VALUES ('a', 1), ('b', 2.5); INSERT dbo.Part VALUES (1, 1);",
    )
    .await;
    let s = Server::new(options("master"), None);
    let with_data = Generate { data: true, ..Default::default() };
    let script = generate(&s, &a.name, with_data).await;
    println!("{script}");
    assert!(!script.contains("_LOCKS = OFF"), "these indexes have no locks");
    b.run(&script.replace(&a.name, &b.name)).await;
    assert_eq!(generate(&s, &b.name, with_data).await.replace(&b.name, &a.name), script);
    // Names of the server and of types have different collations.
    let facts = "SELECT CONCAT(t.name, ' ', t.is_memory_optimized, ' ', t.durability_desc, ' ', t.temporal_type) COLLATE Latin1_General_BIN2 AS t FROM sys.tables t \
        UNION ALL SELECT CONCAT(name, ' ', is_memory_optimized) COLLATE Latin1_General_BIN2 FROM sys.table_types \
        UNION ALL SELECT CONCAT(OBJECT_NAME(h.object_id), ' ', h.name, ' ', h.bucket_count) COLLATE Latin1_General_BIN2 FROM sys.hash_indexes h JOIN sys.tables t ON t.object_id = h.object_id WHERE h.is_primary_key = 0 \
        UNION ALL SELECT CONCAT(Id, Code, Amount) COLLATE Latin1_General_BIN2 FROM dbo.Fast ORDER BY t";
    let (was, is) = (values(a.rows(facts).await), values(b.rows(facts).await));
    assert_eq!(was, is);

    // An import of more rows, all of them or none.
    let (path, mut i) = import(&a.name, "Fast", b"Code,Amount\nc,7.5\nd,8\n");
    i.create = false;
    let columns = s.import_columns(&a.name, "dbo", "Fast").await.unwrap().unwrap();
    let one =
        |c: &meta::TableColumn| Some(ImportColumn { name: c.name.clone(), ty: c.ty.clone(), nullable: c.nullable, identity: c.identity });
    i.columns = columns.iter().filter(|c| c.name != "Id").map(one).collect();
    let filled = s.import(&i, &Work::default()).await.map_err(|e| e.to_string());
    std::fs::remove_file(path).unwrap();
    let (path, mut j) = import(&a.name, "Fast", b"Code,Amount\ne,1\na,2\n");
    (j.create, j.columns) = (false, i.columns.clone());
    let twice = s.import(&j, &Work::default()).await.map_err(|e| e.to_string());
    std::fs::remove_file(path).unwrap();
    let count = values(a.rows("SELECT COUNT(*) AS n FROM dbo.Fast").await);

    // The designer opens it, and says why it changes nothing.
    let id: i32 = a.rows("SELECT OBJECT_ID('dbo.Fast') AS id").await[0][0].1.as_ref().unwrap().parse().unwrap();
    let old = s.details(&a.name, id).await.unwrap();
    let mut d = Design::of(&old);
    assert_eq!(d.changes(&old).unwrap().script, "");
    d.fields.push(Field { name: "Note".into(), type_name: "nvarchar(50)".into(), nullable: true, ..Default::default() });
    let refused = d.changes(&old).unwrap_err().join(" ");
    assert!(old.unsupported.is_empty(), "{:?}", old.unsupported);
    // So does a comparison.
    b.run("ALTER TABLE dbo.Fast ADD Note nvarchar(50) NULL").await;
    let (near, left) = bring_nearer(&a, &mut b).await;
    println!("{near}\n{left:?}");
    let still = values(b.rows("SELECT COUNT(*) AS n FROM sys.columns WHERE object_id = OBJECT_ID('dbo.Fast') AND name = 'Note'").await);
    a.drop().await;
    b.drop().await;
    assert_eq!(filled, Ok(2));
    assert!(twice.is_err(), "{twice:?}");
    assert_eq!(count, [["4"]]);
    assert!(refused.contains("memory-optimized"), "{refused}");
    assert!(near.contains("memory-optimized") && !near.contains("BEGIN TRANSACTION"), "{near}");
    assert_eq!((left.len(), still), (1, vec![vec!["1".to_string()]]), "{left:?}");
}

/// A job that one server sends to another: `TEST_SQL_SERVER` is the master, and
/// `TEST_SQL_TARGET` has been enlisted there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a master server and a target, see TEST_SQL_TARGET"]
async fn a_job_runs_on_another_server() {
    let there = std::env::var("TEST_SQL_TARGET").expect("TEST_SQL_TARGET names the target");
    let mut o = options("msdb");
    o.server.clone_from(&there);
    let (master, target) = (Server::new(options(""), None), Server::new(o.clone(), None));
    let mut c = Connection::connect(&options("msdb"), &Cancel::default(), |_| {}).await.unwrap();
    let mut t = Connection::connect(&o, &Cancel::default(), |_| {}).await.unwrap();
    let text = async |c: &mut Connection| {
        let e = c.run_quietly("SELECT CONVERT(nvarchar(128), SERVERPROPERTY('ServerName'))", &Cancel::default()).await.unwrap();
        let Some(Event::Results(s)) = e.into_iter().find(|e| matches!(e, Event::Results(_))) else { panic!("no name") };
        s.full_text(0, 0).unwrap().unwrap()
    };
    let (me, other) = (text(&mut c).await, text(&mut t).await);
    let name = format!("meta_test_{}", std::process::id());
    let make = format!(
        "DECLARE @id uniqueidentifier; EXEC dbo.sp_add_job @job_name = N'{name}', @job_id = @id OUTPUT; \
         EXEC dbo.sp_add_jobstep @job_id = @id, @step_name = N'look', @subsystem = N'TSQL', @command = N'SELECT 1', @database_name = N'tempdb'; \
         EXEC dbo.sp_add_jobserver @job_id = @id, @server_name = N'{other}';"
    );
    c.run_quietly(&make, &Cancel::default()).await.unwrap();
    // The target asks for its orders once a minute.
    let hurry =
        async |t: &mut Connection| t.run_quietly("EXEC dbo.sp_sqlagent_notify @op_type = N'P';", &Cancel::default()).await.map(|_| ());
    let until = async |s: &Server, t: &mut Connection, good: &dyn Fn(&meta::Job, &meta::JobDetails) -> bool| {
        for n in 0..90 {
            if let Some(j) = s.jobs().await.unwrap().1.into_iter().find(|j| j.name == name) {
                let d = s.job_details(&j.id).await.unwrap();
                if good(&j, &d) {
                    return Some((j, d));
                }
            }
            if n % 10 == 0 {
                let _ = hurry(t).await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        None
    };
    let new = until(&master, &mut t, &|_, _| true).await;
    let arrived = until(&target, &mut t, &|_, _| true).await;
    let started = match &new {
        Some((j, _)) => master.start_job(&j.id).await.map_err(|e| e.to_string()),
        None => Err("no job".into()),
    };
    let ran = until(&target, &mut t, &|j, _| j.last_run.is_some()).await;
    let told = until(&master, &mut t, &|_, d| d.targets.iter().any(|t| t.last_run.is_some())).await;
    let gone = c.run_quietly(&format!("EXEC dbo.sp_delete_job @job_name = N'{name}';"), &Cancel::default()).await.map(|_| ());
    println!("master {me}, target {other}\n{new:#?}\n{arrived:#?}\n{started:?}\n{ran:#?}\n{told:#?}\n{gone:?}");
    let (new, arrived, ran, told) = (new.unwrap(), arrived.unwrap(), ran.unwrap(), told.unwrap());
    assert_eq!((new.0.sent_out, new.0.master.as_deref(), new.1.targets.len()), (true, None, 1));
    assert!(new.1.targets[0].server.eq_ignore_ascii_case(&other) && new.1.targets[0].last_run.is_none());
    assert!(!arrived.0.sent_out && arrived.1.targets.is_empty());
    assert!(arrived.0.master.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&me)), "{:?}", arrived.0.master);
    started.unwrap();
    assert_eq!((ran.0.last, told.1.targets[0].last), (JobOutcome::Succeeded, JobOutcome::Succeeded));
}
