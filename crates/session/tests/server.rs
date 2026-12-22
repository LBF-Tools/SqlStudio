//! Runs against `TEST_SQL_SERVER`, or the project's LocalDB.
use session::{Engine, Outcome, Script, Session, Update};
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
    assert!(s.run(Script { text: text.into(), first_line }));
    let mut out = vec![];
    loop {
        match next(rx) {
            Update::Results(r) => out.push(format!("results {}", r.columns()[0].name)),
            Update::Message(n) => out.push(n.heading().unwrap_or(n.message.text)),
            Update::Finished { outcome, .. } => return (out, outcome),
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
    assert_eq!(got, ["results x", "Msg 8134, Level 16, State 1, Procedure #p, Line 2 [Batch Start Line 3]"]);
}

#[test]
fn cancel_stops_the_whole_script_and_only_that_script() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    assert!(s.run(Script { text: "WAITFOR DELAY '00:00:20'\nGO\nPRINT 'must not run'".into(), first_line: 0 }));
    assert!(!s.run(Script { text: "SELECT 1".into(), first_line: 0 }), "one script at a time");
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
fn a_lost_connection_ends_only_its_own_session() {
    let e = Engine::new().unwrap();
    let ((a, mut rx_a), (b, mut rx_b)) = (open(&e), open(&e));
    assert!(a.run(Script { text: "SELECT @@SPID AS id".into(), first_line: 0 }));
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
    assert_eq!((got.len(), outcome), (1, Outcome::Lost));
    assert!(!a.run(Script { text: "SELECT 1".into(), first_line: 0 }) || rx_a.blocking_recv().is_none());
    assert_eq!(talk(&b, &mut rx_b, "SELECT 1 AS ok", 0).0, ["results ok"]);
}

#[test]
fn disconnecting_does_not_wait_for_the_server() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    assert!(s.run(Script { text: "WAITFOR DELAY '00:00:20'".into(), first_line: 0 }));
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
    a.run(Script { text: "WAITFOR DELAY '00:00:20' -- closing-test".into(), first_line: 0 });
    std::thread::sleep(Duration::from_millis(200));
    drop(a);
    std::thread::sleep(Duration::from_millis(400));
    let q = "IF EXISTS (SELECT 1 FROM sys.dm_exec_requests r CROSS APPLY sys.dm_exec_sql_text(r.sql_handle) t WHERE r.session_id <> @@SPID AND t.text LIKE '%closing-test%') PRINT 'still running' ELSE PRINT 'gone'";
    assert_eq!(talk(&b, &mut rx_b, q, 0).0, ["gone"]);
}
