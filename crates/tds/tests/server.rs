//! Runs against a real server: `TEST_SQL_SERVER`, or the project's LocalDB.
use results::{Cell, ResultSet, Storage};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tds::{Auth, Cancel, Connection, Encryption, Error, Event, Options};

struct Db {
    c: Connection,
    log: Arc<Mutex<Vec<(Instant, Event)>>>,
    storage: Arc<Storage>,
}

fn options() -> Options {
    let mut o = Options::new(std::env::var("TEST_SQL_SERVER").unwrap_or(r"(localdb)\SqlStudioDev".into()));
    // Another server may want a login. It is never written down here.
    if let (Ok(user), Ok(password)) = (std::env::var("TEST_SQL_USER"), std::env::var("TEST_SQL_PASSWORD")) {
        o.auth = tds::Auth::Sql { user, password };
    }
    o.database = "tempdb".into();
    o.encryption = Encryption::Optional;
    o.connect_timeout = 60;
    o
}

impl Db {
    async fn open() -> Self {
        let log = Arc::new(Mutex::new(vec![]));
        let l = log.clone();
        let (o, cancel) = (options(), Cancel::default());
        let c = Connection::connect(&o, &cancel, move |e| l.lock().unwrap().push((Instant::now(), e)));
        Self { c: c.await.expect("test server"), log, storage: Arc::new(Storage::new(64 << 20)) }
    }
    async fn events(&mut self, sql: &str) -> Vec<Event> {
        self.log.lock().unwrap().clear();
        self.c.run(sql, &Cancel::default(), &self.storage).await.unwrap();
        self.log.lock().unwrap().drain(..).map(|e| e.1).collect()
    }
    /// One line per event, for comparing whole conversations.
    async fn talk(&mut self, sql: &str) -> Vec<String> {
        self.events(sql).await.iter().map(show).collect()
    }
    async fn rows(&mut self, sql: &str) -> Vec<Vec<String>> {
        let e = self.events(sql).await;
        let Some(Event::Results(s)) = e.iter().find(|e| matches!(e, Event::Results(_))) else { panic!("no results: {e:?}") };
        table(s)
    }
}

fn table(s: &ResultSet) -> Vec<Vec<String>> {
    let mut t = String::new();
    let mut cell = |r, c| if s.text(r, c, 10_000, &mut t) == Cell::Null { "NULL".into() } else { t.clone() };
    (0..s.rows()).map(|r| (0..s.columns().len()).map(|c| cell(r, c)).collect()).collect()
}

fn show(e: &Event) -> String {
    match e {
        Event::Results(s) => format!("rows {:?}", table(s)),
        Event::RowsAffected(n) => format!("({n} affected)"),
        Event::Message(m) => {
            format!(
                "{} {} line {:?}{}: {}",
                if m.is_error() { "error" } else { "info" },
                m.number,
                m.line.unwrap_or(0),
                m.procedure.as_deref().map(|p| format!(" in {p}")).unwrap_or_default(),
                m.text
            )
        }
    }
}

#[tokio::test]
async fn everything_arrives_in_order() {
    let mut db = Db::open().await;
    let got = db.talk("SELECT 1 AS a;\nPRINT 'hello';\nRAISERROR('boom',16,1);\nSELECT 2 AS b;\nSELECT 1/0;\nCREATE TABLE #t (i int);\nINSERT #t VALUES (1),(2);").await;
    assert_eq!(
        got,
        [
            "rows [[\"1\"]]",
            "(1 affected)",
            "info 0 line 2: hello",
            "error 50000 line 3: boom",
            "rows [[\"2\"]]",
            "(1 affected)",
            "rows []",
            "error 8134 line 5: Divide by zero error encountered.",
            "(2 affected)",
        ]
    );
    assert_eq!(db.talk("SET NOCOUNT ON; SELECT 1; SET NOCOUNT OFF").await, ["rows [[\"1\"]]"], "no counts under NOCOUNT");
    assert_eq!(db.talk("SELECT * FROM dbo.missing_table").await, ["error 208 line 1: Invalid object name 'dbo.missing_table'."]);
    assert_eq!(db.talk("SELEC 1\nFROM").await.len(), 1, "syntax errors are events too");
    assert_eq!(db.talk("SELECT 3").await[0], "rows [[\"3\"]]", "the connection still works");
}

#[tokio::test]
async fn messages_are_live() {
    let mut db = Db::open().await;
    db.events("CREATE PROCEDURE #slow AS SET NOCOUNT ON; RAISERROR('one',0,1) WITH NOWAIT; WAITFOR DELAY '00:00:01'; RAISERROR('two',0,1) WITH NOWAIT; WAITFOR DELAY '00:00:01';").await;
    let t = Instant::now();
    db.c.run("EXEC #slow", &Cancel::default(), &db.storage).await.unwrap();
    let at: Vec<Duration> = db.log.lock().unwrap().iter().filter(|e| matches!(e.1, Event::Message(_))).map(|e| e.0 - t).collect();
    assert_eq!(at.len(), 2);
    assert!(at[0] < Duration::from_millis(400) && at[1] < Duration::from_millis(1500), "{at:?}");
}

#[tokio::test]
async fn cancel_keeps_the_connection() {
    let mut db = Db::open().await;
    for sql in [
        "WAITFOR DELAY '00:00:30'",
        "SELECT COUNT_BIG(*) FROM sys.all_columns a, sys.all_columns b, sys.all_columns c",
        "SELECT a.name FROM sys.all_columns a, sys.all_columns b",
    ] {
        let cancel = Cancel::default();
        let c = cancel.clone();
        let stopper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            c.cancel();
            Instant::now()
        });
        let r = db.c.run(sql, &cancel, &db.storage).await;
        let took = stopper.await.unwrap().elapsed();
        assert!(matches!(r, Err(Error::Cancelled)), "{sql}: {r:?}");
        assert!(took < Duration::from_millis(250), "{sql}: {took:?}");
        assert!(!db.c.is_dead());
        assert_eq!(db.rows("SELECT 'alive'").await, [["alive"]]);
    }
}

/// Both used to lose the connection: the driver when the cancel met the query on
/// its way out, the server when the cancel came before it had begun.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_at_any_moment_keeps_the_connection() {
    // Four connections at once, because every early cancel waits a moment.
    // Returns how many cancels came too early after all. A server that needs
    // more than 250 ms to begin ignores them. That is rare, and the connection
    // must survive it.
    let work = |part: u64| async move {
        let mut db = Db::open().await;
        let mut ignored = 0;
        for i in (part..120).step_by(4) {
            let cancel = Cancel::default();
            let c = cancel.clone();
            let stopper = std::thread::spawn(move || {
                let start = Instant::now();
                while start.elapsed() < Duration::from_micros(i * 13 % 1500) {
                    std::hint::spin_loop();
                }
                c.cancel();
                Instant::now()
            });
            let r = db.c.run("WAITFOR DELAY '00:00:08'", &cancel, &db.storage).await;
            let took = stopper.join().unwrap().elapsed();
            assert!(matches!(r, Err(Error::Cancelled)) && !db.c.is_dead(), "round {i}: {r:?}");
            ignored += u32::from(took > Duration::from_secs(2));
        }
        assert_eq!(db.rows("SELECT 'alive'").await, [["alive"]]);
        ignored
    };
    let all: Vec<_> = (0..4).map(|part| tokio::spawn(work(part))).collect();
    let mut ignored = 0;
    for t in all {
        ignored += t.await.unwrap();
    }
    assert!(ignored <= 2, "{ignored} of 120 cancels were ignored");
}

/// Undoing work takes the server a while. The next answers must still be the
/// right ones.
#[tokio::test]
async fn cancelling_a_big_change_keeps_answers_in_step() {
    let mut db = Db::open().await;
    db.events("SELECT TOP (600000) a.object_id i, CAST('x' AS char(60)) t INTO #big FROM sys.all_columns a CROSS JOIN sys.all_columns b")
        .await;
    for after in [60, 250, 500] {
        let cancel = Cancel::default();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(after)).await;
            c.cancel();
        });
        let _ =
            db.c.run("UPDATE #big SET t = CAST(NEWID() AS char(60)); UPDATE #big SET t = CAST(NEWID() AS char(60))", &cancel, &db.storage)
                .await;
        for n in 0..10 {
            assert_eq!(db.talk(&format!("PRINT 'answer {n}'")).await, [format!("info 0 line 1: answer {n}")]);
        }
    }
}

/// The server writes the same value as text, and we compare.
#[tokio::test]
async fn values_match_the_servers_own_text() {
    let mut db = Db::open().await;
    let cases: &[(&str, &str, &[&str])] = &[
        ("decimal(38,3)", "0", &["'99999999999999999999999999999999999.999'", "-0.001", "0"]),
        ("decimal(38,38)", "0", &["'0.12345678901234567890123456789012345678'", "'-0.00000000000000000000000000000000000001'"]),
        ("decimal(9,0)", "0", &["999999999", "-1"]),
        ("money", "2", &["922337203685477.5807", "-922337203685477.5808", "-0.0001", "1.5"]),
        ("smallmoney", "2", &["214748.3647", "-214748.3648"]),
        ("bigint", "0", &["9223372036854775807", "-9223372036854775808"]),
        ("tinyint", "0", &["0", "255"]),
        ("bit", "0", &["0", "1"]),
        ("date", "23", &["'0001-01-01'", "'9999-12-31'", "'2024-02-29'", "'1900-03-01'", "'2000-12-31'"]),
        ("datetime", "121", &["'1753-01-01'", "'9999-12-31T23:59:59.997'", "'2026-12-22T01:02:03.003'", "'1899-12-31T12:00:00.007'"]),
        ("smalldatetime", "120", &["'1900-01-01'", "'2079-06-06T23:59:00'"]),
        ("datetime2(7)", "121", &["'0001-01-01'", "'9999-12-31T23:59:59.9999999'", "'2026-12-22T00:00:00.0000001'"]),
        ("datetime2(3)", "121", &["'2026-12-22T13:14:15.678'"]),
        ("datetime2(0)", "121", &["'2026-12-22T13:14:15'"]),
        ("time(7)", "121", &["'00:00:00.0000001'", "'23:59:59.9999999'"]),
        ("time(0)", "121", &["'12:34:56'"]),
        (
            "datetimeoffset(7)",
            "121",
            &[
                "'2026-12-22T23:59:59.1234567+05:30'",
                "'0001-01-01T00:00:00-14:00'",
                "'9999-12-31T23:59:59+14:00'",
                "'2026-01-01T00:00:00-00:30'",
            ],
        ),
        ("datetimeoffset(2)", "121", &["'2026-12-22T23:59:59.12-08:00'"]),
        ("uniqueidentifier", "0", &["'6F9619FF-8B86-D011-B42D-00C04FC964FF'", "'00000000-0000-0000-0000-000000000001'"]),
        ("varbinary(10)", "1", &["0x", "0x00FF10"]),
        ("nvarchar(20)", "0", &["N'سلام 😀'", "N''", "N'日本語'"]),
        ("varchar(20) COLLATE Cyrillic_General_CI_AS", "0", &["N'Привет'"]),
        ("varchar(20) COLLATE Latin1_General_100_CI_AS_SC_UTF8", "0", &["N'é😀'"]),
        ("char(5)", "0", &["'ab'"]),
    ];
    let utf8 = db.c.server_version().unwrap().0 >= 15;
    for (ty, style, values) in cases.iter().filter(|c| utf8 || !c.0.ends_with("UTF8")) {
        let (base, collate) = ty.split_once(" COLLATE ").map_or((*ty, String::new()), |(b, c)| (b, format!("COLLATE {c}")));
        for v in *values {
            let value = if collate.is_empty() { format!("CAST({v} AS {base})") } else { format!("CAST({v} {collate} AS {base})") };
            let r = db.rows(&format!("SELECT x, CONVERT(nvarchar(100), x, {style}), CAST(NULL AS {base}) FROM (SELECT {value} x) t")).await;
            assert_eq!(r[0][0], r[0][1], "{ty} {v}");
            assert_eq!(r[0][2], "NULL");
        }
    }
}

#[tokio::test]
async fn floats_read_back_exactly() {
    let mut db = Db::open().await;
    for v in ["1.1", "0.1", "1e300", "-2.5e-300", "123456789012345680", "0", "3.0000000000000004"] {
        let ours = db
            .rows(
                &format!("SELECT CAST({v}e0 AS float)", v = if v.contains('e') { v.trim_end_matches("e0") } else { v })
                    .replace("e300e0", "e300")
                    .replace("e-300e0", "e-300"),
            )
            .await[0][0]
            .clone();
        let same =
            db.rows(&format!("SELECT CASE WHEN CAST('{ours}' AS float) = CAST('{v}' AS float) THEN 'same' ELSE 'different' END")).await;
        assert_eq!(same[0][0], "same", "{v} shown as {ours}");
    }
}

#[tokio::test]
async fn type_names_and_special_types() {
    let mut db = Db::open().await;
    let e = db.events("SELECT CAST(1 AS int) a, CAST('x' AS varchar(7)) b, CAST('x' AS nvarchar(max)) c, CAST(1 AS decimal(5,2)) d, CAST(0x AS varbinary(max)) e, CAST('<a/>' AS xml) f, CAST(CAST('2026-01-02' AS date) AS sql_variant) g, CAST(N'é' AS sql_variant) h, hierarchyid::Parse('/1/') i, CAST(1 AS smallint) j, CAST(1 AS real) k, CAST(GETDATE() AS smalldatetime) l").await;
    let Event::Results(s) = &e[0] else { panic!() };
    let names: Vec<&str> = s.columns().iter().map(|c| c.type_name.as_str()).collect();
    assert_eq!(
        names,
        [
            "int",
            "varchar(7)",
            "nvarchar(max)",
            "decimal(5,2)",
            "varbinary(max)",
            "xml",
            "sql_variant",
            "sql_variant",
            "hierarchyid",
            "smallint",
            "real",
            "smalldatetime"
        ]
    );
    assert_eq!(table(s)[0][5..9], ["<a/>", "2026-01-02", "é", "0x58"]);
}

#[tokio::test]
async fn long_values_survive() {
    let mut db = Db::open().await;
    let e = db.events("SELECT REPLICATE(CAST(N'abcdé' AS nvarchar(max)), 100000) a, REPLICATE(CAST('x' AS varchar(max)), 65536) b").await;
    let Event::Results(s) = &e[0] else { panic!() };
    assert_eq!(s.full_text(0, 0).unwrap().unwrap(), "abcdé".repeat(100_000));
    assert_eq!(s.full_text(0, 1).unwrap().unwrap().len(), 65_536);
}

#[tokio::test]
async fn session_state_and_settings() {
    let mut db = Db::open().await;
    assert_eq!(db.c.database(), "tempdb");
    assert_eq!(db.talk("USE master").await, Vec::<String>::new(), "the context message is hidden");
    assert_eq!(db.c.database(), "master");
    db.events("BEGIN TRAN").await;
    assert!(db.c.in_transaction());
    db.events("ROLLBACK").await;
    assert!(!db.c.in_transaction());
    assert_eq!(
        db.rows("SELECT SESSIONPROPERTY('ARITHABORT'), SESSIONPROPERTY('QUOTED_IDENTIFIER'), SESSIONPROPERTY('ANSI_NULLS')").await,
        [["1", "1", "1"]]
    );
}

#[tokio::test]
async fn failures_are_explained() {
    let mut o = options();
    o.auth = Auth::Sql { user: "nobody".into(), password: "wrong-secret".into() };
    let e = Connection::connect(&o, &Cancel::default(), |_| {}).await.err().unwrap();
    assert!(matches!(&e, Error::Server(m) if m[0].number == 18456 || m[0].number == 18452), "{e:?}");
    assert!(!format!("{e:?} {e}").contains("wrong-secret"));
    let mut o = options();
    o.server = r"(localdb)\DoesNotExist".into();
    assert!(Connection::connect(&o, &Cancel::default(), |_| {}).await.is_err());
}

#[tokio::test]
async fn losing_the_connection_is_noticed() {
    let (mut victim, mut other) = (Db::open().await, Db::open().await);
    let id = victim.rows("SELECT @@SPID").await[0][0].clone();
    other.events(&format!("KILL {id}")).await;
    let r = victim.c.run("SELECT 1", &Cancel::default(), &victim.storage).await;
    assert!(r.is_err() && victim.c.is_dead(), "{r:?}");
}

#[tokio::test]
async fn quiet_requests_leave_no_trace() {
    let mut d = Db::open().await;
    d.log.lock().unwrap().clear();
    let e = d.c.run_quietly("PRINT 'x'; SELECT @@TRANCOUNT", &Cancel::default()).await.unwrap();
    assert!(e.iter().any(|e| matches!(e, Event::Results(s) if table(s) == [["0"]])), "{e:?}");
    let e = d.c.run_quietly("USE no_such_database", &Cancel::default()).await.unwrap_err();
    assert!(e.to_string().contains("no_such_database"), "{e}");
    d.c.run_quietly("USE master", &Cancel::default()).await.unwrap();
    assert_eq!(d.c.database(), "master");
    assert!(d.log.lock().unwrap().is_empty());
    assert_eq!(d.talk("PRINT 'y'").await, ["info 0 line 1: y"]);
}

#[tokio::test]
async fn can_use_the_settings_of_an_application() {
    for like_application in [false, true] {
        let mut o = options();
        o.like_application = like_application;
        let mut c = Connection::connect(&o, &Cancel::default(), |_| {}).await.unwrap();
        let sql = "SELECT arithabort, ansi_warnings FROM sys.dm_exec_sessions WHERE session_id = @@SPID";
        let e = c.run_quietly(sql, &Cancel::default()).await.unwrap();
        let Some(Event::Results(s)) = e.first() else { panic!("{e:?}") };
        assert_eq!(table(s), [[if like_application { "0" } else { "1" }, "1"]]);
    }
}

/// The server ignores a cancel that comes right behind the batch. A large batch
/// or a slow network takes a while to send, so the time has to count from then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_during_a_slow_send_still_works() {
    let mut db = Db::open().await;
    let sql = format!("WAITFOR DELAY '00:00:30' --{}", "x".repeat(30_000_000));
    for i in 0..2 {
        let cancel = Cancel::default();
        cancel.cancel_later(Duration::from_millis(1));
        let start = Instant::now();
        let r = db.c.run(&sql, &cancel, &db.storage).await;
        assert!(matches!(r, Err(Error::Cancelled)), "round {i}: {r:?}");
        // An ignored cancel takes at least the whole delay.
        assert!(start.elapsed() < Duration::from_secs(30), "round {i}: {:?}", start.elapsed());
        assert_eq!(db.rows("SELECT 'alive'").await, [["alive"]]);
    }
}

trait Later {
    fn cancel_later(&self, after: Duration);
}

impl Later for Cancel {
    fn cancel_later(&self, after: Duration) {
        let c = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(after);
            c.cancel();
        });
    }
}

/// So that an administrator can find out what a session belongs to.
#[tokio::test]
async fn the_server_knows_which_process_a_session_belongs_to() {
    let mut a = Db::open().await;
    let rows = a.rows("SELECT host_process_id FROM sys.dm_exec_sessions WHERE session_id = @@SPID").await;
    assert_eq!(rows, [[std::process::id().to_string()]]);
}
