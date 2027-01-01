//! Runs against a real server: `TEST_SQL_SERVER`, or the project's LocalDB.
use edit::{Change, Changes, Failure, Rows, Script, Table, Values, check};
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

/// A database that goes away with the test, and somebody else who uses it.
struct Db {
    name: String,
    other: Connection,
}

impl Db {
    async fn new(script: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
        let name = format!("meta_test_{now}_9{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let mut other = Connection::connect(&options("master"), &Cancel::default(), |_| {}).await.unwrap();
        create(&mut other, &new_database(&name, "COLLATE Latin1_General_CI_AS")).await;
        other.run_quietly(&format!("USE {name}"), &Cancel::default()).await.unwrap();
        let mut db = Self { name, other };
        db.run(script).await;
        db
    }
    async fn run(&mut self, script: &str) {
        for b in tsql::batches(script, &tsql::lex(script)) {
            let sql = &script[b.text];
            if let Err(e) = self.other.run_quietly(sql, &Cancel::default()).await {
                panic!("{e}\nin: {}", sql.trim());
            }
        }
    }
    /// The first column of every row, as text.
    async fn list(&mut self, sql: &str) -> Vec<String> {
        let e = self.other.run_quietly(sql, &Cancel::default()).await.unwrap_or_else(|e| panic!("{e}\nin: {sql}"));
        let Some(Event::Results(s)) = e.into_iter().find(|e| matches!(e, Event::Results(_))) else { panic!("no rows: {sql}") };
        (0..s.rows()).map(|r| s.full_text(r, 0).unwrap().unwrap_or("NULL".into())).collect()
    }
    async fn open(&mut self, table: &str) -> Editor {
        let id: i32 = self.list(&format!("SELECT OBJECT_ID('{table}')")).await[0].parse().unwrap();
        let (table, rows) = Table::load(&options("master"), &self.name, id, "", 1000, &Cancel::default()).await.unwrap();
        let table = Arc::new(table);
        Editor { database: self.name.clone(), table, rows, changes: Changes::default() }
    }
    async fn drop(mut self) {
        let sql = format!("USE master; ALTER DATABASE {0} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE {0}", self.name);
        self.other.run_quietly(&sql, &Cancel::default()).await.unwrap();
    }
}

/// Does what the grid does.
struct Editor {
    database: String,
    table: Arc<Table>,
    rows: Rows,
    changes: Changes,
}

impl Editor {
    fn column(&self, name: &str) -> usize {
        self.table.fields.iter().position(|f| f.name == name).unwrap()
    }
    fn checked(&self, column: usize, text: Option<&str>) -> Option<String> {
        text.map(|t| check(&self.rows.set.columns()[column], t).unwrap_or_else(|e| panic!("{}: {e}", self.table.fields[column].name)))
    }
    fn set(&mut self, row: u64, column: &str, text: Option<&str>) {
        let c = self.column(column);
        let value = self.checked(c, text);
        self.changes.set(row, c, value, &self.rows.set.full_text(row, c).unwrap());
    }
    fn add(&mut self, values: &[(&str, Option<&str>)]) {
        let v: Values = values.iter().map(|(n, t)| (self.column(n), self.checked(self.column(n), *t))).collect();
        self.changes.added.push(v);
    }
    fn script(&self) -> Script {
        Script::new(self.table.clone(), self.rows.set.clone(), &self.changes).unwrap_or_else(|e| panic!("{e:?}")).hurried()
    }
    async fn apply(&self) -> Result<(), Failure> {
        self.script().apply(&options("master"), &self.database).await
    }
    /// Applies, and says what went wrong.
    async fn refused(&self) -> String {
        match self.apply().await {
            Ok(()) => panic!("it was written"),
            Err(Failure::Conflicts(c)) => {
                let one = |c: &edit::Conflict| match &c.columns {
                    None => format!("row {} gone", c.row),
                    Some(all) => format!("row {} {}", c.row, all.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(",")),
                };
                format!("conflict: {}", c.iter().map(one).collect::<Vec<_>>().join("; "))
            }
            Err(Failure::Refused { change, text, .. }) => format!("{change:?}: {text}"),
            Err(Failure::Failed(t)) => format!("failed: {t}"),
            Err(Failure::Unknown(t)) => format!("unknown: {t}"),
            Err(Failure::Partly(t)) => format!("partly: {t}"),
        }
    }
}

const TYPES: &[(&str, &str, &str)] = &[
    ("bit", "1", "0"),
    ("tinyint", "1", "255"),
    ("smallint", "1", "-32768"),
    ("int", "1", "-2147483648"),
    ("bigint", "1", "9223372036854775807"),
    ("decimal(38, 10)", "1", "-1234567890123456789012345678.0123456789"),
    ("numeric(5, 0)", "1", "99999"),
    ("money", "1", "-922337203685477.5808"),
    ("smallmoney", "1", "214748.3647"),
    ("float", "1", "0.30000000000000004"),
    ("real", "1", "1.1754944E-38"),
    ("date", "'2000-01-01'", "0001-02-03"),
    ("time(7)", "'00:00'", "23:59:59.9999999"),
    ("datetime", "'2000-01-01'", "1753-02-03 04:05:06.997"),
    ("smalldatetime", "'2000-01-01'", "2079-06-05 23:59:00"),
    ("datetime2(7)", "'2000-01-01'", "9999-12-31 23:59:59.9999999"),
    ("datetimeoffset(7)", "'2000-01-01'", "2026-02-03 04:05:06.1234567 -03:30"),
    ("char(5)", "'a'", "b'c  "),
    ("varchar(20)", "'a'", " it's; -- "),
    ("varchar(max)", "'a'", "line\r\nline"),
    ("text", "'a'", "old"),
    ("nchar(3)", "N'a'", "سلا"),
    ("nvarchar(20)", "N'a'", "🙂 日本"),
    ("nvarchar(max)", "N'a'", ""),
    ("ntext", "N'a'", "ß"),
    ("binary(3)", "0x01", "0x0A0B0C"),
    ("varbinary(5)", "0x01", "0xFF"),
    ("varbinary(max)", "0x01", "0x"),
    ("image", "0x01", "0xABCD"),
    ("uniqueidentifier", "'00000000-0000-0000-0000-000000000001'", "01234567-89AB-CDEF-0123-456789ABCDEF"),
    ("xml", "'<a/>'", "<b c=\"1\">x</b>"),
    ("dbo.Phone", "N'1'", "+1 23"),
];

#[tokio::test]
async fn every_type_is_written_exactly() {
    let columns: Vec<String> = TYPES.iter().enumerate().map(|(i, t)| format!("c{i} {} NULL", t.0)).collect();
    let first: Vec<&str> = TYPES.iter().map(|t| t.1).collect();
    let mut db = Db::new(&format!(
        "CREATE TYPE dbo.Phone FROM nvarchar(20);\nGO\nCREATE TABLE dbo.T (Id int PRIMARY KEY, {});\nINSERT dbo.T VALUES (1, {1}), (2, {1}), (3, {1});",
        columns.join(", "),
        first.join(", ")
    ))
    .await;
    let mut e = db.open("dbo.T").await;
    let names: Vec<String> = (0..TYPES.len()).map(|i| format!("c{i}")).collect();
    for (i, t) in TYPES.iter().enumerate() {
        e.set(0, &names[i], Some(t.2)); // row 1: new values
        e.set(1, &names[i], None); // row 2: NULL everywhere
    }
    let mut new: Vec<(&str, Option<&str>)> = names.iter().zip(TYPES).map(|(n, t)| (n.as_str(), Some(t.2))).collect();
    new.push(("Id", Some("4")));
    e.add(&new);
    e.apply().await.unwrap();
    let after = db.open("dbo.T").await;
    let text = |r, c| after.rows.set.full_text(r, c).unwrap();
    for (i, t) in TYPES.iter().enumerate() {
        assert_eq!(text(0, i + 1).as_deref(), Some(t.2), "changed {}", t.0);
        assert_eq!(text(1, i + 1), None, "{}", t.0);
        assert_eq!(text(2, i + 1), e.rows.set.full_text(2, i + 1).unwrap(), "untouched {}", t.0);
        assert_eq!(text(3, i + 1).as_deref(), Some(t.2), "added {}", t.0);
    }
    // The server's own view of a few, not through our reading.
    let sure = "SELECT COUNT(*) FROM dbo.T WHERE Id IN (1, 4) AND c9 = 0.1E0 + 0.2E0 AND c13 = '17530203 04:05:06.997' AND DATALENGTH(c17) = 5 AND c18 = ' it''s; -- ' \
        AND UNICODE(c21) = 1587 AND DATALENGTH(c23) = 0 AND c16 = '2026-02-03T07:35:06.1234567Z'";
    assert_eq!(db.list(sure).await, ["2"]);
    db.drop().await;
}

#[tokio::test]
async fn keys_of_every_kind_find_their_row() {
    let mut db = Db::new("CREATE TABLE dbo.Seed (x int)").await;
    for (i, (ty, a, b)) in [
        ("varchar(20)", "'a'", "'it''s'"),
        ("nvarchar(20)", "N'a'", "N'سلام'"),
        ("float", "0.1E0", "0.30000000000000004E0"),
        ("real", "0.1", "0.2"),
        ("datetime", "'20260101 10:00:00.003'", "'20260101 10:00:00.007'"),
        ("datetime2(7)", "'2026-01-01 10:00:00.0000001'", "'2026-01-01'"),
        ("datetimeoffset", "'2026-01-01 10:00 +01:00'", "'2026-01-01 10:00 +02:00'"),
        ("date", "'2026-01-02'", "'2026-02-01'"),
        ("time", "'10:00'", "'10:00:00.0000001'"),
        ("uniqueidentifier", "NEWID()", "NEWID()"),
        ("varbinary(8)", "0x01", "0x"),
        ("decimal(20, 5)", "1.00001", "-1"),
        ("money", "0.0001", "0.0002"),
        ("bit", "0", "1"),
        ("hierarchyid", "'/1/'", "'/2/'"),
        ("char(4)", "'a'", "'b'"),
    ]
    .into_iter()
    .enumerate()
    {
        db.run(&format!("CREATE TABLE dbo.K{i} (k {ty} NOT NULL PRIMARY KEY, v int); INSERT dbo.K{i} VALUES ({a}, 1), ({b}, 2);")).await;
        let mut e = db.open(&format!("dbo.K{i}")).await;
        let two = (0..2).find(|r| e.rows.set.full_text(*r, 1).unwrap().as_deref() == Some("2")).unwrap();
        e.set(two, "v", Some("20"));
        e.changes.deleted.insert(1 - two);
        e.apply().await.unwrap_or_else(|x| panic!("{ty}: {x:?}\n{}", e.script().text()));
        assert_eq!(db.list(&format!("SELECT v FROM dbo.K{i}")).await, ["20"], "{ty}");
    }
    db.drop().await;
}

#[tokio::test]
async fn composite_and_unique_keys_work_and_tables_without_are_read_only() {
    let mut db = Db::new(
        "CREATE TABLE dbo.Lines (OrderId int NOT NULL, LineNumber int NOT NULL, Qty int NULL, PRIMARY KEY (OrderId, LineNumber));
         INSERT dbo.Lines VALUES (1, 1, 10), (1, 2, 20), (2, 1, 30);
         CREATE TABLE dbo.Uniques (a int NOT NULL, b int NOT NULL, c int NULL, d int NOT NULL, CONSTRAINT U1 UNIQUE (a, b), INDEX U2 UNIQUE (c), INDEX U3 UNIQUE (d) WHERE d > 5);
         INSERT dbo.Uniques VALUES (1, 1, 1, 1), (1, 2, 2, 1);
         CREATE TABLE dbo.Heap (a int NOT NULL, b int NULL UNIQUE); INSERT dbo.Heap VALUES (1, 1);
         CREATE TABLE dbo.[odd ]] 'x'] ([from] int NOT NULL PRIMARY KEY, [a]]b 'c'] int NULL); INSERT dbo.[odd ]] 'x'] VALUES (1, 1);",
    )
    .await;
    let mut e = db.open("dbo.Lines").await;
    assert_eq!(e.table.key, [0, 1]);
    e.set(1, "Qty", Some("21"));
    // The key itself can change too, even to one that becomes free.
    e.set(2, "OrderId", Some("1"));
    e.changes.deleted.insert(0);
    e.apply().await.unwrap();
    assert_eq!(db.list("SELECT CONCAT(OrderId, '-', LineNumber, ' ', Qty) FROM dbo.Lines ORDER BY 1").await, ["1-1 30", "1-2 21"]);
    let mut e = db.open("dbo.Uniques").await;
    assert_eq!(e.table.key, [0, 1], "not the one with NULLs or a filter");
    e.set(1, "d", Some("9"));
    e.apply().await.unwrap();
    assert_eq!(db.list("SELECT d FROM dbo.Uniques ORDER BY b").await, ["1", "9"]);
    let mut e = db.open("dbo.Heap").await;
    assert!(e.table.read_only().is_some());
    e.set(0, "a", Some("2"));
    assert!(Script::new(e.table.clone(), e.rows.set.clone(), &e.changes).is_err());
    let mut e = db.open("dbo.[odd ]] ''x'']").await;
    e.set(0, "a]b 'c'", Some("5"));
    e.apply().await.unwrap();
    assert_eq!(db.list("SELECT [a]]b 'c'] FROM dbo.[odd ]] 'x']").await, ["5"]);
    db.drop().await;
}

#[tokio::test]
async fn whoever_was_faster_is_not_overwritten() {
    let mut db = Db::new(
        "CREATE TABLE dbo.T (Id int PRIMARY KEY, Name nvarchar(20) NULL, Doc xml NULL, Size float NULL, Other int NULL);
         INSERT dbo.T VALUES (1, N'abc', '<a/>', 0.1, 1), (2, N'abc', '<a/>', 0.1, 1), (3, N'abc', '<a/>', 0.1, 1), (4, N'abc', '<a/>', 0.1, 1), (5, N'x', NULL, NULL, 1);
         CREATE TABLE dbo.V (Id int PRIMARY KEY, a int NULL, b int NULL, Version rowversion); INSERT dbo.V (Id, a, b) VALUES (1, 1, 1);",
    )
    .await;
    let mut e = db.open("dbo.T").await;
    for r in 0..5 {
        e.set(r, "Other", Some("2"));
    }
    // Differences that `=` would not see: case, a space at the end, XML.
    db.run("UPDATE dbo.T SET Name = N'ABC' WHERE Id = 1; UPDATE dbo.T SET Name = N'abc ' WHERE Id = 2; UPDATE dbo.T SET Doc = '<b/>' WHERE Id = 3; DELETE dbo.T WHERE Id = 4").await;
    assert_eq!(e.refused().await, "conflict: row 0 Name; row 1 Name; row 2 Doc; row 3 gone");
    assert_eq!(db.list("SELECT DISTINCT Other FROM dbo.T").await, ["1"], "nothing was written, not even the row without a conflict");
    // Deleting is no different.
    let mut e = db.open("dbo.T").await;
    e.changes.deleted.insert(0);
    db.run("UPDATE dbo.T SET Size = 0.10000000000000002 WHERE Id = 1").await;
    assert_eq!(e.refused().await, "conflict: row 0 Size");
    // A rowversion also tells about a change that came back to the same values.
    let mut e = db.open("dbo.V").await;
    e.set(0, "a", Some("5"));
    db.run("UPDATE dbo.V SET b = b").await;
    assert_eq!(e.refused().await, "conflict: row 0 Version");
    // The changes can be taken along to what is there now.
    let now = db.open("dbo.V").await;
    let (changes, lost) = e.changes.moved(&e.rows.set, &now.rows.set, &e.table.key);
    assert_eq!((&changes, lost), (&e.changes, 0));
    let e = Editor { changes, ..now };
    e.apply().await.unwrap();
    assert_eq!(db.list("SELECT a FROM dbo.V").await, ["5"]);
    db.drop().await;
}

#[tokio::test]
async fn changes_find_their_rows_after_reading_again() {
    let mut db = Db::new("CREATE TABLE dbo.T (Id int PRIMARY KEY, a int); INSERT dbo.T VALUES (1, 1), (2, 2), (3, 3), (4, 4)").await;
    let mut e = db.open("dbo.T").await;
    e.set(1, "a", Some("20"));
    e.set(2, "a", Some("30"));
    e.changes.deleted.insert(3);
    e.add(&[("Id", Some("9"))]);
    db.run("DELETE dbo.T WHERE Id IN (1, 3); INSERT dbo.T VALUES (0, 0)").await;
    let now = db.open("dbo.T").await;
    let (c, lost) = e.changes.moved(&e.rows.set, &now.rows.set, &e.table.key);
    assert_eq!(
        (lost, c.updated.keys().copied().collect::<Vec<_>>(), c.deleted.iter().copied().collect::<Vec<_>>(), c.added.len()),
        (1, vec![1], vec![2], 1)
    );
    Editor { changes: c, ..now }.apply().await.unwrap();
    assert_eq!(db.list("SELECT CONCAT(Id, ':', a) FROM dbo.T ORDER BY Id").await, ["0:0", "2:20", "9:"]);
    db.drop().await;
}

#[tokio::test]
async fn all_or_nothing() {
    let mut db = Db::new(
        "CREATE TABLE dbo.P (Id int PRIMARY KEY); INSERT dbo.P VALUES (1);
         CREATE TABLE dbo.T (Id int PRIMARY KEY, a int NOT NULL CHECK (a < 100), p int NULL REFERENCES dbo.P (Id), s varchar(5) COLLATE Latin1_General_CI_AS NULL);
         INSERT dbo.T VALUES (1, 1, NULL, 'x'), (2, 2, NULL, 'x'), (3, 3, NULL, 'x')",
    )
    .await;
    let untouched = ["1 1", "2 2", "3 3"];
    let all = "SELECT CONCAT(Id, ' ', a) FROM dbo.T ORDER BY Id";
    // The first two would work.
    let mut e = db.open("dbo.T").await;
    e.changes.deleted.insert(0);
    e.set(1, "a", Some("50"));
    e.set(2, "a", Some("500"));
    let why = e.refused().await;
    assert!(why.starts_with("Update(2): ") && why.contains("CHECK constraint"), "{why}");
    assert_eq!(db.list(all).await, untouched);
    e.changes.updated.remove(&2);
    e.add(&[("Id", Some("2")), ("a", Some("1"))]);
    assert!(e.refused().await.starts_with("Insert(0): Violation of PRIMARY KEY"));
    e.changes.added.clear();
    e.set(1, "p", Some("7"));
    assert!(e.refused().await.contains("FOREIGN KEY"));
    assert_eq!(db.list(all).await, untouched);
    // Missing values are found before anything is sent.
    e.changes = Changes::default();
    e.add(&[("Id", Some("5"))]);
    let r = Script::new(e.table.clone(), e.rows.set.clone(), &e.changes).err().unwrap();
    assert_eq!(r, (Some(Change::Insert(0)), "a needs a value.".into()));
    e.changes = Changes::default();
    e.changes.set(0, 1, None, &Some("1".into()));
    assert!(Script::new(e.table.clone(), e.rows.set.clone(), &e.changes).is_err());
    // Letters that would become question marks.
    e.changes = Changes::default();
    e.set(0, "s", Some("سلام"));
    assert!(e.refused().await.contains("question marks"));
    e.set(0, "s", Some("é"));
    e.apply().await.unwrap();
    assert_eq!(db.list("SELECT s FROM dbo.T WHERE Id = 1").await, ["é"]);
    // Somebody holds the row and does not let go.
    let mut e = db.open("dbo.T").await;
    e.set(0, "a", Some("9"));
    db.run("BEGIN TRAN; UPDATE dbo.T SET a = 8 WHERE Id = 1").await;
    assert!(e.refused().await.contains("locked the row"));
    db.run("ROLLBACK").await;
    e.apply().await.unwrap();
    db.drop().await;
}

#[tokio::test]
async fn the_server_fills_in_its_own_columns() {
    let mut db = Db::new(
        "CREATE TABLE dbo.T (Id int IDENTITY(10, 5) PRIMARY KEY, a int NOT NULL DEFAULT 7, twice AS (a * 2), v rowversion, made datetime2 NOT NULL DEFAULT SYSDATETIME(), n int NULL);
         INSERT dbo.T DEFAULT VALUES;
         CREATE TABLE dbo.Child (Id int PRIMARY KEY, t int NULL REFERENCES dbo.T (Id) ON DELETE CASCADE); INSERT dbo.Child VALUES (1, 10);",
    )
    .await;
    let mut e = db.open("dbo.T").await;
    let locked: Vec<&str> = e
        .table
        .fields
        .iter()
        .enumerate()
        .filter(|(i, _)| e.table.locked(*i, &e.rows.set.columns()[*i]).is_some())
        .map(|f| f.1.name.as_str())
        .collect();
    assert_eq!(locked, ["Id", "twice", "v"]);
    assert_eq!(e.table.cascades, ["dbo.Child"]);
    e.add(&[]);
    e.add(&[("a", Some("1")), ("n", None)]);
    e.set(0, "a", Some("8"));
    e.apply().await.unwrap();
    assert_eq!(db.list("SELECT CONCAT(Id, ' ', a, ' ', twice, ' ', n) FROM dbo.T ORDER BY Id").await, ["10 8 16 ", "15 7 14 ", "20 1 2 "]);
    // Nothing gets a locked column into a statement.
    e.changes = Changes::default();
    e.changes.set(0, 2, Some("5".into()), &None);
    assert!(Script::new(e.table.clone(), e.rows.set.clone(), &e.changes).is_err());
    // Nor text that was not checked.
    e.changes = Changes::default();
    e.changes.set(0, 1, Some("1; DROP TABLE dbo.Child".into()), &None);
    assert!(Script::new(e.table.clone(), e.rows.set.clone(), &e.changes).is_err());
    db.drop().await;
}

#[tokio::test]
async fn triggers_run_and_may_refuse() {
    let mut db = Db::new(
        "CREATE TABLE dbo.Log (n int IDENTITY, what varchar(20));
         CREATE TABLE dbo.T (Id int IDENTITY PRIMARY KEY, a int);
         INSERT dbo.T VALUES (1), (2), (3);
GO
         -- Says how many rows it changed itself, and shows a result.
         CREATE TRIGGER dbo.Chatty ON dbo.T AFTER INSERT, UPDATE, DELETE AS
             SET NOCOUNT OFF; INSERT dbo.Log VALUES ('a'), ('b'), ('c'); UPDATE dbo.Log SET what = what; SELECT 1 AS surprise; PRINT 'hello';",
    )
    .await;
    let mut e = db.open("dbo.T").await;
    assert_eq!(e.table.triggers, ["Chatty"]);
    e.set(0, "a", Some("10"));
    e.changes.deleted.insert(1);
    e.add(&[("a", Some("4"))]);
    e.apply().await.unwrap();
    let all = "SELECT a FROM dbo.T ORDER BY Id";
    assert_eq!(db.list(all).await, ["10", "3", "4"]);
    assert_eq!(db.list("SELECT COUNT(*) FROM dbo.Log").await, ["9"]);
    // Each of these must leave everything as it was.
    for (body, want) in [
        ("IF EXISTS (SELECT 1 FROM inserted WHERE a = 30) ROLLBACK", "The transaction ended in the trigger"),
        ("IF EXISTS (SELECT 1 FROM inserted WHERE a = 30) BEGIN ROLLBACK; RAISERROR('not today', 16, 1) END", ""),
        ("IF EXISTS (SELECT 1 FROM inserted WHERE a = 30) RAISERROR('not today', 16, 1)", "not today"),
        ("IF EXISTS (SELECT 1 FROM inserted WHERE a = 30) THROW 50001, 'not today', 1", "not today"),
        ("IF EXISTS (SELECT 1 FROM inserted WHERE a = 30) COMMIT", "transaction ended in the trigger"),
    ] {
        db.run(&format!("CREATE OR ALTER TRIGGER dbo.Chatty ON dbo.T AFTER INSERT, UPDATE, DELETE AS {body}")).await;
        let mut e = db.open("dbo.T").await;
        e.set(0, "a", Some("20"));
        e.set(1, "a", Some("30"));
        e.set(2, "a", Some("40"));
        let why = e.refused().await;
        println!("{body}\n    {why}");
        assert!(why.contains(want), "{body}: {why}");
        // A COMMIT inside of a trigger is the one thing nobody can undo, so at
        // least it has to be said.
        let left: &[&str] = if body.ends_with("COMMIT") { &["20", "30", "4"] } else { &["10", "3", "4"] };
        assert_eq!(
            (why.starts_with("partly: "), db.list(all).await),
            (body.ends_with("COMMIT"), left.iter().map(ToString::to_string).collect()),
            "{body}"
        );
    }
    // Instead of the change, the trigger does nothing, or what it likes.
    db.run("DROP TRIGGER dbo.Chatty; UPDATE dbo.T SET a = 0\nGO\nCREATE TRIGGER dbo.Instead ON dbo.T INSTEAD OF UPDATE AS UPDATE t SET a = i.a * 2 FROM dbo.T t JOIN inserted i ON i.Id = t.Id").await;
    let mut e = db.open("dbo.T").await;
    e.set(0, "a", Some("5"));
    e.apply().await.unwrap();
    assert_eq!(db.list(all).await, ["10", "0", "0"]);
    db.drop().await;
}

#[tokio::test]
async fn the_filter_only_reads_and_the_preview_can_be_run() {
    let mut db = Db::new("CREATE TABLE dbo.T (Id int PRIMARY KEY, Name nvarchar(20), d datetime2(0)); INSERT dbo.T VALUES (1, N'a', '2026-01-01'), (2, N'b', NULL), (3, N'c', NULL)").await;
    let e = db.open("dbo.T").await;
    let (o, never) = (options("master"), Cancel::default());
    let read = async |filter: &str, most| {
        e.table.read(&o, &e.database, filter, most, &never).await.map(|r| (r.set.rows(), r.full)).map_err(|e| e.to_string())
    };
    assert_eq!(read("Name >= N'b' -- the later ones", 10).await, Ok((2, false)));
    assert_eq!(read("", 2).await, Ok((2, true)));
    assert!(read("Nmae = 1", 2).await.unwrap_err().contains("Nmae"));
    assert!(read("1 = 1); DELETE FROM dbo.T; --", 2).await.is_err());
    assert_eq!(db.list("SELECT COUNT(*) FROM dbo.T").await, ["3"]);
    // What is shown is a complete script, and does the same when run by hand.
    let mut e = db.open("dbo.T").await;
    e.set(0, "Name", Some("it's"));
    e.set(0, "d", None);
    e.changes.deleted.insert(1);
    e.add(&[("Id", Some("4")), ("d", Some("2026-12-31 10:00"))]);
    let text = e.script().text();
    println!("{text}");
    db.run(&text).await;
    assert_eq!(
        db.list("SELECT CONCAT(Id, ' ', Name, ' ', CONVERT(char(16), d, 126)) FROM dbo.T ORDER BY Id").await,
        ["1 it's ", "3 c ", "4  2026-12-31T10:00"]
    );
    db.drop().await;
}

#[tokio::test]
async fn encrypted_and_graph_tables_can_be_edited_where_that_makes_sense() {
    let e = "ENCRYPTED WITH (COLUMN_ENCRYPTION_KEY = K, ENCRYPTION_TYPE = DETERMINISTIC, ALGORITHM = 'AEAD_AES_256_CBC_HMAC_SHA_256')";
    let mut db = Db::new(&format!(
        "CREATE COLUMN MASTER KEY M WITH (KEY_STORE_PROVIDER_NAME = N'MSSQL_CERTIFICATE_STORE', KEY_PATH = N'CurrentUser/My/0');\nGO\n\
         CREATE COLUMN ENCRYPTION KEY K WITH VALUES (COLUMN_MASTER_KEY = M, ALGORITHM = 'RSA_OAEP', ENCRYPTED_VALUE = 0x0102);\nGO\n\
         CREATE TABLE dbo.People (Id int PRIMARY KEY, Name nvarchar(20) NULL, Ssn char(11) COLLATE Latin1_General_BIN2 {e} NULL);\nGO\n\
         INSERT dbo.People (Id, Name) VALUES (1, N'a');\nGO\n\
         CREATE TABLE dbo.Secret (Ssn char(11) COLLATE Latin1_General_BIN2 {e} NOT NULL PRIMARY KEY, Id int NOT NULL UNIQUE);\nGO\n\
         CREATE TABLE dbo.Hidden (Ssn char(11) COLLATE Latin1_General_BIN2 {e} NOT NULL PRIMARY KEY);"
    ))
    .await;
    let mut t = db.open("dbo.People").await;
    let ssn = t.column("Ssn");
    assert!(t.table.locked(ssn, &t.rows.set.columns()[ssn]).unwrap().contains("encrypted"));
    t.set(0, "Name", Some("b"));
    t.add(&[("Id", Some("2")), ("Name", Some("c"))]);
    t.apply().await.unwrap();
    assert_eq!(db.list("SELECT Name FROM dbo.People ORDER BY Id").await, ["b", "c"]);
    // Another key finds the row, because a comparison with an encrypted one is refused.
    let mut t = db.open("dbo.Secret").await;
    assert_eq!(t.table.key, [1]);
    t.add(&[("Id", Some("2"))]);
    let e = Script::new(t.table.clone(), t.rows.set.clone(), &t.changes).err().unwrap();
    assert_eq!(e, (Some(Change::Insert(0)), "Ssn needs a value, and only a program that has its key can give it one.".into()));
    assert!(db.open("dbo.Hidden").await.table.read_only().is_some());
    // Servers that do not know these columns answer as well.
    let old = Table::query().replace("encryption_type", "not_known").replace("graph_type", "not_known_either");
    assert!(old.contains("not_known_either"));
    let id = &db.list("SELECT OBJECT_ID('dbo.People')").await[0];
    assert_eq!(db.list(&old.replace("@id", id)).await, ["dbo"]);
    // Of a graph, only what people put into it. They came with SQL Server 2017.
    if db.other.server_version().unwrap().0 < 14 {
        return db.drop().await;
    }
    db.run(
        "CREATE TABLE dbo.Town (Name nvarchar(20) NULL, Id int PRIMARY KEY) AS NODE;\nGO\nINSERT dbo.Town VALUES (N'x', 1);\nGO\n\
         CREATE TABLE dbo.Loose (Name nvarchar(20) NULL) AS NODE;",
    )
    .await;
    let mut t = db.open("dbo.Town").await;
    assert_eq!(t.table.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Name", "Id"]);
    t.set(0, "Name", Some("y"));
    t.apply().await.unwrap();
    assert_eq!(db.list("SELECT Name FROM dbo.Town").await, ["y"]);
    assert!(db.open("dbo.Loose").await.table.read_only().is_some());
    db.drop().await;
}

/// Runs `encrypted.ps1`, which has a real key, and gives back what it wrote.
fn with_the_key(database: &str, what: &str) -> Vec<String> {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../meta/tests/encrypted.ps1");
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
async fn rows_with_really_encrypted_values_keep_them() {
    let mut db = Db::new("SELECT 1").await;
    with_the_key(&db.name, "make");
    let mut t = db.open("dbo.Secret").await;
    let (ssn, pay, note) = (t.column("Ssn"), t.column("Pay"), t.column("Note"));
    let text = |t: &Editor, r, c| t.rows.set.full_text(r, c).unwrap();
    // Without the key there is only what the server keeps. The same number twice looks the same here.
    assert!(text(&t, 0, ssn).unwrap().starts_with("0x01"));
    assert_eq!(text(&t, 0, ssn), text(&t, 2, ssn));
    assert_ne!(text(&t, 0, ssn), text(&t, 1, ssn));
    assert_eq!((text(&t, 1, pay), text(&t, 2, note)), (None, None));
    assert!(text(&t, 1, note).unwrap().len() > 100_000);
    for c in [ssn, pay, note] {
        assert!(t.table.locked(c, &t.rows.set.columns()[c]).unwrap().contains("encrypted"));
    }
    t.set(0, "Name", Some("Eve"));
    t.set(1, "Name", None);
    t.changes.deleted.insert(2);
    t.apply().await.unwrap();
    // Somebody else changed an encrypted value: that is noticed, too.
    let mut t = db.open("dbo.Secret").await;
    db.run("UPDATE a SET Pay = NULL FROM dbo.Secret a WHERE Id = 1").await;
    t.set(0, "Name", Some("late"));
    let Err(Failure::Conflicts(c)) = t.apply().await else { panic!("no conflict") };
    assert_eq!(c[0].columns.as_ref().unwrap().iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["Pay"]);
    let read = with_the_key(&db.name, "read");
    assert_eq!(read[0], "1|Eve|111-11-1111|NULL|first");
    assert!(read[1].starts_with("2|NULL|222-22-2222|NULL|long long"), "{read:?}");
    assert_eq!(read.len(), 2);
    db.drop().await;
}

/// Only what is forbidden is missing or locked, and the names may be as odd as they like.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_with_few_rights_edits_what_it_may() {
    let user = format!("meta_guest_edit_{}", std::process::id());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let password = format!("aA1!{now:x}");
    let mut db = Db::new(&format!(
        "CREATE LOGIN {user} WITH PASSWORD = '{password}';\nGO\nCREATE USER {user} FOR LOGIN {user};\nGO\nCREATE SCHEMA [a.b ]]c];\nGO\n\
         CREATE TABLE [a.b ]]c].[T it's.x] (Id int NOT NULL PRIMARY KEY, [Odd ]]n'ame] nvarchar(20) NULL, Free int NULL, Pay money NULL);\nGO\n\
         INSERT [a.b ]]c].[T it's.x] VALUES (1, N'a', 1, 5), (2, N'b', 2, 6);\nGO\n\
         GRANT SELECT, INSERT, UPDATE ON SCHEMA::[a.b ]]c] TO {user}; DENY SELECT, UPDATE ON [a.b ]]c].[T it's.x] (Pay) TO {user}; DENY UPDATE ON [a.b ]]c].[T it's.x] (Free) TO {user};\nGO\n\
         CREATE TABLE dbo.Look (Id int NOT NULL PRIMARY KEY, V int NULL);\nGO\nGRANT SELECT ON dbo.Look TO {user};\nGO\n\
         CREATE TABLE dbo.NoKey (Id int NOT NULL PRIMARY KEY, V int NULL);\nGO\nGRANT SELECT, UPDATE ON dbo.NoKey TO {user}; DENY SELECT ON dbo.NoKey (Id) TO {user};"
    ))
    .await;
    let few = Options { auth: tds::Auth::Sql { user: user.clone(), password }, ..options("master") };
    let name = db.name.clone();
    let mut open = async |table: &str| {
        let id: i32 = db.list(&format!("SELECT OBJECT_ID('{}')", table.replace('\'', "''"))).await[0].parse().unwrap();
        Table::load(&few, &name, id, "", 1000, &Cancel::default()).await.unwrap()
    };
    let (t, rows) = open("[a.b ]]c].[T it's.x]").await;
    assert_eq!((t.unreadable.as_slice(), t.may_insert, t.may_delete, t.read_only()), (&["Pay".to_string()][..], true, false, None));
    let may: Vec<(&str, bool)> = t.fields.iter().enumerate().map(|(i, f)| (f.name.as_str(), t.forbidden(i, false).is_none())).collect();
    assert_eq!(may, [("Id", true), ("Odd ]n'ame", true), ("Free", false)]);
    assert!((0..3).all(|c| t.forbidden(c, true).is_none()), "a new row may have a value everywhere");
    let mut changes = Changes::default();
    changes.set(0, 1, Some("new".into()), &Some("a".into()));
    changes.added.push([(0, Some("3".to_string())), (2, Some("7".to_string()))].into());
    Script::new(Arc::new(t), rows.set.clone(), &changes).unwrap().apply(&few, &name).await.unwrap();
    let (t, _) = open("dbo.Look").await;
    assert_eq!(t.read_only(), Some("This login may read this table, and change nothing in it."));
    let (t, rows) = open("dbo.NoKey").await;
    assert!(t.read_only().unwrap().contains("cannot be told apart") && rows.set.columns().len() == 1);
    let all = "SELECT CONCAT(Id, ' ', [Odd ]]n'ame], ' ', Free, ' ', Pay) FROM [a.b ]]c].[T it's.x] ORDER BY Id";
    assert_eq!(db.list(all).await, ["1 new 1 5.00", "2 b 2 6.00", "3  7 "]);
    // For everybody else nothing is different.
    let t = db.open("[a.b ]]c].[T it''s.x]").await.table;
    assert!(t.unreadable.is_empty() && t.may_insert && t.may_delete && (0..4).all(|c| t.forbidden(c, false).is_none()));
    for _ in 0..100 {
        if db.other.run_quietly(&format!("DROP LOGIN {user}"), &Cancel::default()).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(db.list(&format!("SELECT COUNT(*) FROM sys.server_principals WHERE name = '{user}'")).await, ["0"]);
    db.drop().await;
}

/// The server locks no rows of these, and wants to be told in a transaction how they are read.
#[tokio::test]
#[ignore = "needs memory-optimized tables, which LocalDB cannot make, see TEST_SQL_SERVER"]
async fn rows_of_a_memory_optimized_table_are_edited() {
    let mut db = Db::new(
        "DECLARE @f nvarchar(400) = (SELECT REPLACE(physical_name, '.mdf', '_memory') FROM sys.database_files WHERE file_id = 1); \
         ALTER DATABASE CURRENT ADD FILEGROUP InMemory CONTAINS MEMORY_OPTIMIZED_DATA; \
         EXEC(N'ALTER DATABASE CURRENT ADD FILE (NAME = memory, FILENAME = ''' + @f + N''') TO FILEGROUP InMemory');\nGO\n\
         CREATE TABLE dbo.Fast (Id int NOT NULL PRIMARY KEY NONCLUSTERED HASH WITH (BUCKET_COUNT = 64), Name nvarchar(50) NULL) WITH (MEMORY_OPTIMIZED = ON);\nGO\n\
         INSERT dbo.Fast VALUES (1, N'one'), (2, N'two'), (3, N'three');",
    )
    .await;
    let all = "SELECT CONCAT(Id, ' ', Name) FROM dbo.Fast ORDER BY Id";
    let mut e = db.open("dbo.Fast").await;
    assert!(e.table.in_memory);
    e.set(0, "Name", Some("first"));
    e.changes.deleted.insert(1);
    e.add(&[("Id", Some("4")), ("Name", Some("four"))]);
    e.apply().await.unwrap();
    assert_eq!(db.list(all).await, ["1 first", "3 three", "4 four"]);
    // The script works by itself as well.
    let mut e = db.open("dbo.Fast").await;
    e.set(0, "Name", Some("again"));
    let text = e.script().text();
    db.run(&text).await;
    assert_eq!(db.list(all).await[0], "1 again");
    // Somebody was faster.
    let mut e = db.open("dbo.Fast").await;
    e.set(0, "Name", Some("mine"));
    db.run("UPDATE dbo.Fast SET Name = N'theirs' WHERE Id = 1").await;
    assert!(matches!(e.apply().await, Err(Failure::Conflicts(c)) if c.len() == 1));
    // Somebody is at it just now. There is no lock to wait for.
    let mut e = db.open("dbo.Fast").await;
    e.set(0, "Name", Some("mine"));
    db.run("BEGIN TRANSACTION; UPDATE dbo.Fast WITH (SNAPSHOT) SET Name = N'not yet' WHERE Id = 1").await;
    let refused = e.refused().await;
    db.run("ROLLBACK").await;
    assert!(refused.contains("at the same moment"), "{refused}");
    assert_eq!(db.list(all).await, ["1 theirs", "3 three", "4 four"]);
    db.drop().await;
}
