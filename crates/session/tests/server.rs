//! Runs against `TEST_SQL_SERVER`, or the project's LocalDB.
use session::{Engine, Mode, Outcome, Script, Session, Update};
use std::time::Duration;
use tds::{Encryption, Options};
use tokio::sync::mpsc::UnboundedReceiver;

fn options() -> Options {
    let mut o = Options::new(std::env::var("TEST_SQL_SERVER").unwrap_or(r"(localdb)\SqlStudioDev".into()));
    o.database = "tempdb".into();
    o.encryption = Encryption::Optional;
    o.connect_timeout = 60;
    o
}

fn next(rx: &mut UnboundedReceiver<Update>) -> Update {
    rx.blocking_recv().expect("session ended")
}

fn open(e: &Engine) -> (Session, UnboundedReceiver<Update>) {
    let (s, mut rx) = e.open(options(), 64 << 20);
    assert!(matches!(next(&mut rx), Update::Connected(_)));
    assert!(matches!(next(&mut rx), Update::State { .. }));
    (s, rx)
}

/// Runs a script to its end and returns a line per interesting update.
fn talk(s: &Session, rx: &mut UnboundedReceiver<Update>, text: &str, first_line: u32) -> (Vec<String>, Outcome) {
    assert!(s.run(Script { text: text.into(), first_line: Some(first_line), mode: Mode::Run }));
    listen(rx)
}

fn talk_as(mode: Mode, s: &Session, rx: &mut UnboundedReceiver<Update>, text: &str) -> (Vec<String>, Outcome) {
    assert!(s.run(Script { text: text.into(), first_line: Some(0), mode }));
    listen(rx)
}

fn listen(rx: &mut UnboundedReceiver<Update>) -> (Vec<String>, Outcome) {
    let mut out = vec![];
    loop {
        match next(rx) {
            Update::Plan(xml) => {
                let p = plan::Plan::parse(&xml).unwrap();
                assert!(!p.broken);
                let one = |s: &plan::Statement| {
                    format!("{}{}", s.nodes.first().map_or("nothing", |n| &n.physical), if s.actual { "!" } else { "" })
                };
                out.push(format!("plan {}", p.statements.iter().map(one).collect::<Vec<_>>().join(", ")));
            }
            Update::Results(r) => out.push(format!("results {}", r.columns()[0].name)),
            Update::Message(n) => out.push(n.heading().unwrap_or(n.message.text)),
            Update::Finished { outcome, .. } => return (out, outcome),
            // Noticed before the next script was sent.
            Update::WentAway => return (out, Outcome::Lost),
            _ => {}
        }
    }
}

#[test]
fn batches_run_in_order_with_editor_lines() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    let script = "SELECT 1 AS a\nGO\n\nSELECT 1/0 AS b\nGO 2\nPRINT 'end'";
    let (got, outcome) = talk(&s, &mut rx, script, 0);
    let error = "Msg 8134, Level 16, State 1, Line 4";
    assert_eq!(got, ["results a", "results b", error, "results b", error, "end"]);
    assert_eq!(outcome, Outcome::Errors);
    // The same text run as a selection that starts on editor line 11.
    assert_eq!(talk(&s, &mut rx, script, 10).0[2], "Msg 8134, Level 16, State 1, Line 14");
    // Temp tables live across batches and runs, because the session is the same.
    assert_eq!(talk(&s, &mut rx, "CREATE TABLE #k (i int)\nGO\nINSERT #k VALUES (1)", 0).1, Outcome::Completed);
    assert_eq!(talk(&s, &mut rx, "SELECT i FROM #k", 0), (vec!["results i".into()], Outcome::Completed));
}

#[test]
fn errors_inside_procedures_keep_their_own_line() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    let (got, _) = talk(&s, &mut rx, "CREATE PROCEDURE #p AS\nSELECT 1/0 AS x\nGO\nEXEC #p", 0);
    assert_eq!(got, ["results x", "Msg 8134, Level 16, State 1, Procedure #p, Line 2 [Batch Start Line 4]"]);
}

#[test]
fn cancel_stops_the_whole_script_and_only_that_script() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    assert!(s.run(Script { text: "WAITFOR DELAY '00:00:20'\nGO\nPRINT 'must not run'".into(), ..Default::default() }));
    assert!(!s.run(Script { text: "SELECT 1".into(), ..Default::default() }), "one script at a time");
    std::thread::sleep(Duration::from_millis(200));
    s.cancel();
    loop {
        match next(&mut rx) {
            Update::Message(n) => panic!("{n:?}"),
            Update::Finished { outcome, elapsed } => {
                assert_eq!(outcome, Outcome::Cancelled);
                assert!(elapsed < Duration::from_secs(1));
                break;
            }
            _ => {}
        }
    }
    s.cancel(); // pressing it again must not hurt the next query
    assert_eq!(talk(&s, &mut rx, "PRINT 'fine'", 0), (vec!["fine".into()], Outcome::Completed));
}

#[test]
fn an_idle_connection_that_goes_away_is_noticed() {
    let e = Engine::new().unwrap();
    let ((a, mut rx_a), (b, mut rx_b)) = (open(&e), open(&e));
    a.run(Script { text: "SELECT @@SPID AS id".into(), first_line: None, mode: Mode::Run });
    let mut id = String::new();
    loop {
        match next(&mut rx_a) {
            Update::Results(r) => {
                while !r.is_finished() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                id = r.full_text(0, 0).unwrap().unwrap();
            }
            Update::Finished { .. } => break,
            _ => {}
        }
    }
    talk(&b, &mut rx_b, &format!("KILL {id}"), 0);
    // Nothing is asked of it.
    assert!(matches!(next(&mut rx_a), Update::WentAway));
    assert!(rx_a.blocking_recv().is_none());
    // The other one was idle for longer than it takes to look, and still works.
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(talk(&b, &mut rx_b, "PRINT 'here'", 0), (vec!["here".into()], Outcome::Completed));
}

#[test]
fn a_lost_connection_ends_only_its_own_session() {
    let e = Engine::new().unwrap();
    let ((a, mut rx_a), (b, mut rx_b)) = (open(&e), open(&e));
    assert!(a.run(Script { text: "SELECT @@SPID AS id".into(), ..Default::default() }));
    let id = loop {
        if let Update::Results(r) = next(&mut rx_a) {
            while !r.is_finished() {
                std::thread::yield_now();
            }
            let mut t = String::new();
            r.text(0, 0, 20, &mut t);
            break t;
        }
    };
    while !matches!(next(&mut rx_a), Update::Finished { .. }) {}
    talk(&b, &mut rx_b, &format!("KILL {id}"), 0);
    let (got, outcome) = talk(&a, &mut rx_a, "SELECT 1", 0);
    // An error if it was sent, and none if the loss was noticed before.
    assert!(got.len() <= 1 && outcome == Outcome::Lost, "{got:?} {outcome:?}");
    assert!(!a.run(Script { text: "SELECT 1".into(), ..Default::default() }) || rx_a.blocking_recv().is_none());
    assert_eq!(talk(&b, &mut rx_b, "SELECT 1 AS ok", 0).0, ["results ok"]);
}

#[test]
fn disconnecting_does_not_wait_for_the_server() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    assert!(s.run(Script { text: "WAITFOR DELAY '00:00:20'".into(), ..Default::default() }));
    std::thread::sleep(Duration::from_millis(100));
    s.disconnect();
    loop {
        if let Update::Finished { outcome, elapsed } = next(&mut rx) {
            assert_eq!(outcome, Outcome::Lost);
            assert!(elapsed < Duration::from_secs(1));
            break;
        }
    }
    assert!(rx.blocking_recv().is_none(), "the session is over");
}

#[test]
fn closing_a_tab_disconnects() {
    let e = Engine::new().unwrap();
    let ((a, _rx), (b, mut rx_b)) = (open(&e), open(&e));
    a.run(Script { text: "WAITFOR DELAY '00:00:20' -- closing-test".into(), ..Default::default() });
    std::thread::sleep(Duration::from_millis(200));
    drop(a);
    std::thread::sleep(Duration::from_millis(400));
    let q = "IF EXISTS (SELECT 1 FROM sys.dm_exec_requests r CROSS APPLY sys.dm_exec_sql_text(r.sql_handle) t WHERE r.session_id <> @@SPID AND t.text LIKE '%closing-test%') PRINT 'still running' ELSE PRINT 'gone'";
    assert_eq!(talk(&b, &mut rx_b, q, 0).0, ["gone"]);
}

#[test]
fn checking_the_syntax_runs_nothing() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    talk(&s, &mut rx, "CREATE TABLE #t (a int)", 0);
    let mut check = |text: &str| {
        assert!(s.run(Script { text: text.into(), first_line: Some(0), mode: Mode::Check }));
        let mut out = vec![];
        loop {
            match next(&mut rx) {
                Update::Message(n) => out.push(n.heading().unwrap_or(n.message.text)),
                Update::Results(_) => panic!("it ran"),
                Update::Finished { outcome, .. } => return (out, outcome),
                // Noticed before the next script was sent.
                Update::WentAway => return (out, Outcome::Lost),
                _ => {}
            }
        }
    };
    assert_eq!(check("INSERT #t VALUES (1)\nGO 5\nSELECT * FROM no_such_table"), (vec![], Outcome::Completed));
    let (errors, outcome) = check("SELECT 1\nGO\nSELEC 2 FROM\nGO\nINSERT #t VALUES (2)");
    assert_eq!((errors.len(), outcome), (1, Outcome::Errors), "{errors:?}");
    assert!(errors[0].ends_with("Line 3"), "{errors:?}");
    assert_eq!(check("SET PARSEONLY OFF\nINSERT #t VALUES (3)").1, Outcome::Errors);
    // Nothing went in, and the session runs things again.
    assert_eq!(talk(&s, &mut rx, "IF EXISTS (SELECT 1 FROM #t) PRINT 'it ran' ELSE PRINT 'empty'", 0).0, ["empty"]);
}

#[test]
fn our_own_requests_do_not_disturb_the_session() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    s.run_quietly("USE master".into());
    assert!(matches!(next(&mut rx), Update::State { database, .. } if database == "master"));
    s.run_quietly("USE no_such_database".into());
    assert!(matches!(next(&mut rx), Update::State { database, .. } if database == "master"));
    assert!(matches!(next(&mut rx), Update::Refused(t) if t.contains("no_such_database")));
    assert_eq!(s.has_transaction().blocking_recv(), Ok(false));
    talk(&s, &mut rx, "BEGIN TRAN", 0);
    assert_eq!(s.has_transaction().blocking_recv(), Ok(true));
    // Nobody executes a query now, so only the driver knows.
    talk(&s, &mut rx, "SET NOEXEC ON", 0);
    assert_eq!(s.has_transaction().blocking_recv(), Ok(true));
}

#[test]
fn an_estimated_plan_runs_nothing() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    talk(&s, &mut rx, "CREATE TABLE #t (a int)", 0);
    let mut estimate = |text: &str| talk_as(Mode::Estimate, &s, &mut rx, text);
    // Temp tables of the session are known.
    assert_eq!(
        estimate("INSERT #t VALUES (1)\nGO 5\nSELECT * FROM #t; DELETE #t"),
        (vec!["plan Table Insert".into(), "plan Table Scan, Table Delete".into()], Outcome::Completed)
    );
    let (got, outcome) = estimate("SELECT * FROM #t\nGO\n\nSELECT * FROM no_such_table");
    assert_eq!((got[0].as_str(), got[1].as_str(), outcome), ("plan Table Scan", "Msg 208, Level 16, State 1, Line 4", Outcome::Errors));
    // Turning it off inside of the script would run the rest.
    for word in ["SHOWPLAN_XML", "showplan_all", "SHOWPLAN_TEXT"] {
        let (got, outcome) = estimate(&format!("SELECT 1\nGO\nSET {word} OFF\nGO\nINSERT #t VALUES (3)"));
        assert_eq!((got.len(), outcome), (1, Outcome::Errors), "{got:?}");
    }
    // As in SSMS, USE is not followed.
    assert_eq!(estimate("USE master\nGO\nSELECT * FROM dbo.spt_values").1, Outcome::Errors);
    // Nothing went in, and the session runs things again.
    assert_eq!(
        talk(&s, &mut rx, "IF EXISTS (SELECT 1 FROM #t) PRINT 'it ran' ELSE PRINT 'empty'\nPRINT DB_NAME()", 0).0,
        ["empty", "tempdb"]
    );
}

#[test]
fn an_actual_plan_comes_with_the_results() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    let (got, outcome) = talk_as(
        Mode::RunWithPlan,
        &s,
        &mut rx,
        "CREATE TABLE #t (a int)\nINSERT #t VALUES (1), (2)\nGO\nSELECT a FROM #t\nPRINT 'end'\nSELECT 1/a AS b FROM #t",
    );
    assert_eq!(
        (got, outcome),
        (
            vec![
                "plan Table Insert!".into(),
                "results a".into(),
                "plan Table Scan!".into(),
                "end".into(),
                "results b".into(),
                "plan Compute Scalar!".into()
            ],
            Outcome::Completed
        )
    );
    // It is off again: after an error, and after a cancel in the middle.
    let nothing = |s: &Session, rx: &mut UnboundedReceiver<Update>| {
        assert_eq!(talk(s, rx, "SELECT a FROM #t", 0), (vec!["results a".into()], Outcome::Completed))
    };
    nothing(&s, &mut rx);
    assert_eq!(talk_as(Mode::RunWithPlan, &s, &mut rx, "SELECT 1/0 AS x").1, Outcome::Errors);
    nothing(&s, &mut rx);
    assert!(s.run(Script { text: "SELECT a FROM #t; WAITFOR DELAY '00:00:20'".into(), first_line: Some(0), mode: Mode::RunWithPlan }));
    std::thread::sleep(Duration::from_millis(500));
    s.cancel();
    assert_eq!(listen(&mut rx).1, Outcome::Cancelled);
    nothing(&s, &mut rx);
    // A script may also ask for plans itself.
    assert_eq!(
        talk(&s, &mut rx, "SET STATISTICS XML ON\nGO\nSELECT a FROM #t\nGO\nSET STATISTICS XML OFF", 0).0,
        ["results a", "plan Table Scan!"]
    );
}

#[test]
fn a_loop_does_not_bury_us_in_plans() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    let (got, _) = talk_as(
        Mode::RunWithPlan,
        &s,
        &mut rx,
        "DECLARE @i int = 0, @n int; WHILE @i < 1000 BEGIN SELECT @n = COUNT(*) FROM sys.schemas; SET @i += 1 END",
    );
    let plans = got.iter().filter(|l| l.starts_with("plan ")).count();
    assert_eq!(plans, 200);
    assert!(got.last().unwrap().contains("more execution plans were left out"), "{:?}", got.last());
}
