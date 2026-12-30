//! Runs against `TEST_SQL_SERVER`, or the project's LocalDB.
use results::ResultSet;
use session::{Engine, Mode, Outcome, Script, Session, Step, Update};
use std::sync::Arc;
use std::time::Duration;
use tds::{Encryption, Options};
use tokio::sync::mpsc::UnboundedReceiver;
use tsql::sqlcmd;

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
    assert!(s.run(Script { text: text.into(), first_line: Some(first_line), ..Default::default() }));
    listen(rx)
}

fn talk_as(mode: Mode, s: &Session, rx: &mut UnboundedReceiver<Update>, text: &str) -> (Vec<String>, Outcome) {
    assert!(s.run(Script { text: text.into(), first_line: Some(0), mode, ..Default::default() }));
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

/// Servers before 2019 say `#p____...____0000001A`.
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
    a.run(Script { text: "SELECT @@SPID AS id".into(), ..Default::default() });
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
        assert!(s.run(Script { text: text.into(), first_line: Some(0), mode: Mode::Check, ..Default::default() }));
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
    assert!(s.run(Script {
        text: "SELECT a FROM #t; WAITFOR DELAY '00:00:20'".into(),
        first_line: Some(0),
        mode: Mode::RunWithPlan,
        ..Default::default()
    }));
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

/// Works out a script for `sqlcmd`. Every server it names is ours, in `master`.
fn steps(text: &str) -> Script {
    let file = |name: &str, _: Option<&str>| match name {
        "b.sql" => Ok(("b.sql".into(), "PRINT 'b'\nSELECT 1/0 AS b".into())),
        _ => Err("No.".to_string()),
    };
    let steps = sqlcmd::read(text, 0, "", &sqlcmd::Outside { variable: &|_| None, file: &file }).unwrap();
    let step = |s| match s {
        sqlcmd::Step::Run(p) => Step::Run(p),
        sqlcmd::Step::OnError { exit } => Step::OnError { exit },
        sqlcmd::Step::Connect { server, at, .. } => {
            let mut o = Options { database: "master".into(), connect_timeout: 5, ..options() };
            if server == "nowhere" {
                o.database = "no_such_database".into();
            }
            Step::Connect { name: server, options: Box::new(o), at }
        }
    };
    Script { text: text.into(), first_line: Some(0), steps: Some(steps.into_iter().map(step).collect()), ..Default::default() }
}

#[test]
fn steps_go_to_other_servers_and_come_back() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    let mut run = |script: Script| {
        assert!(s.run(script));
        listen(&mut rx)
    };
    let text = "PRINT DB_NAME()\nGO\n:connect web\nPRINT DB_NAME()\nGO\nSELECT 1/0 AS x\nGO\nBEGIN TRAN\nGO\n:connect two\nPRINT DB_NAME()";
    let (got, outcome) = run(steps(text));
    let want = [
        "tempdb",
        "Connecting to web...",
        "master",
        "results x",
        "Msg 8134, Level 16, State 1, Line 6",
        "The script left a transaction open on web. The server undoes it.",
        "Connecting to two...",
        "master",
    ];
    assert_eq!((got, outcome), (want.map(String::from).into(), Outcome::Errors));
    // The tab is still where it was.
    assert_eq!(run(steps("PRINT DB_NAME()")).0, ["tempdb"]);
    // A server that cannot be reached ends the script, not the session.
    let (got, outcome) = run(steps("PRINT 1\nGO\n\n:connect nowhere\nPRINT 2"));
    assert_eq!((&got[..3], outcome), (["1", "Connecting to nowhere...", "Line 4"].map(String::from).as_slice(), Outcome::Errors));
    assert_eq!(run(steps("PRINT DB_NAME()")), (vec!["tempdb".into()], Outcome::Completed));
    // One that goes away in the middle also only ends the script.
    let (_, outcome) = run(steps(":connect web\nRAISERROR('gone', 20, 1) WITH LOG\nGO\nPRINT 'not here'"));
    assert_eq!(outcome, Outcome::Errors);
    assert_eq!(run(steps("PRINT DB_NAME()")), (vec!["tempdb".into()], Outcome::Completed));
    // Nothing of it runs when only the plan is asked for.
    let (got, _) = run(Script { mode: Mode::Estimate, ..steps(":connect web\nCREATE TABLE dbo.must_not_exist (a int)\nGO\nSELECT 1") });
    assert_eq!(got, ["Connecting to web...", "plan nothing", "plan nothing"]);
    assert_eq!(run(steps(":connect web\nPRINT ISNULL(OBJECT_ID('dbo.must_not_exist'), 0)")).0[1], "0");
}

#[test]
fn an_error_can_end_the_steps() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    let mut run = |script: Script| {
        assert!(s.run(script));
        listen(&mut rx)
    };
    let (got, outcome) = run(steps(":on error exit\nPRINT 'a'\n\n:r b.sql\nPRINT 'end of the batch'\nGO\nPRINT 'must not run'"));
    let want = [
        "a",
        "b",
        "results b",
        "Msg 8134, Level 16, State 1, Line 2 of b.sql",
        "end of the batch",
        "The script ends here, because it says :on error exit.",
    ];
    assert_eq!((got, outcome), (want.map(String::from).into(), Outcome::Errors));
    let (got, _) = run(steps(":on error exit\n:on error ignore\nSELECT 1/0 AS x\nGO\nPRINT 'goes on'"));
    assert_eq!(got.last().unwrap(), "goes on");
}

/// Everything a run on many servers says, and its results as text.
fn many(e: &Engine, targets: Vec<(String, Options)>, text: &str) -> (Vec<String>, Vec<Vec<String>>, Outcome) {
    let (_many, mut rx) = e.run_on_many(targets, Script { text: text.into(), first_line: Some(0), ..Default::default() }, 64 << 20);
    let (mut said, mut results) = (vec![], vec![]);
    let row = |r: &Arc<ResultSet>, n| {
        (0..r.columns().len()).map(|c| r.full_text(n, c).unwrap().unwrap_or("NULL".into())).collect::<Vec<_>>().join("|")
    };
    loop {
        match next(&mut rx) {
            Update::Message(n) => {
                said.extend(n.heading());
                said.push(n.message.text);
            }
            Update::RowsAffected(n) => said.push(format!("{n} rows")),
            Update::Results(r) => {
                assert!(r.is_finished());
                let mut all = vec![r.columns().iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join("|")];
                all.extend((0..r.rows()).map(|n| row(&r, n)));
                results.push(all);
            }
            Update::Finished { outcome, .. } => return (said, results, outcome),
            _ => {}
        }
    }
}

#[test]
fn many_servers_answer_together() {
    let e = Engine::new().unwrap();
    let on = |name: &str, database: &str| (name.to_string(), Options { database: database.into(), ..options() });
    let three = || vec![on("a", "tempdb"), on("b", "master"), on("c", "msdb")];
    let (said, results, outcome) =
        many(&e, three(), "SELECT DB_NAME() AS d, CAST(NULL AS int) AS n\nPRINT 'x'\nSELECT TOP 2 1 AS one FROM sys.objects");
    assert_eq!(outcome, Outcome::Completed, "{said:?}");
    assert_eq!(
        results,
        [vec!["Server|d|n", "a|tempdb|NULL", "b|master|NULL", "c|msdb|NULL"], vec!["Server|one", "a|1", "a|1", "b|1", "b|1", "c|1", "c|1"]]
    );
    // What one server said stays together.
    for name in ["a", "b", "c"] {
        let at = said.iter().position(|l| l.starts_with(&format!("{name}: done after"))).unwrap();
        assert_eq!(said[at + 1..at + 4], ["1 rows", "x", "2 rows"], "{said:?}");
    }
    // Other columns on one of them, an error on another, and one that is not there.
    let mut four = three();
    four.push(on("d", "no_such_database"));
    let text = "IF DB_NAME() = 'master' SELECT 1 AS other ELSE SELECT 2 AS usual\nIF DB_NAME() = 'msdb' SELECT 1/0 AS x";
    let (said, results, outcome) = many(&e, four, text);
    assert_eq!(outcome, Outcome::Errors);
    assert_eq!(results, [vec!["Server|usual", "a|2", "c|2"], vec!["Server|other", "b|1"], vec!["Server|x"]]);
    assert!(said.contains(&"Msg 8134, Level 16, State 1, Line 2".into()), "{said:?}");
    assert!(said.iter().any(|l| l.starts_with("d: ") && l.contains("no_such_database")), "{said:?}");
    assert!(said.contains(&"Result 1 has other columns on b, so it is shown apart.".into()), "{said:?}");
    // An error on one of them does not put what comes later beside something else.
    let text = "IF DB_NAME() = 'master' THROW 50000, 'no', 1; SELECT 1 AS first\nGO\nSELECT 2 AS second\nGO 2\nSELECT 3 AS third";
    let (said, results, _) = many(&e, three(), text);
    let all = |name: &str, v: u32| vec![format!("Server|{name}"), format!("a|{v}"), format!("b|{v}"), format!("c|{v}")];
    let first = ["Server|first", "a|1", "c|1"].map(String::from).to_vec();
    assert_eq!(results, [first, all("second", 2), all("second", 2), all("third", 3)], "{said:?}");
    assert!(!said.iter().any(|l| l.contains("shown apart")), "{said:?}");
    // More than are asked at once.
    let (_, results, _) = many(&e, (0..20).map(|n| on(&format!("s{n:02}"), "tempdb")).collect(), "SELECT 1 AS a");
    assert_eq!((results[0].len(), results[0][1].as_str(), results[0][20].as_str()), (21, "s00|1", "s19|1"));
    // Nothing is left behind.
    let (said, ..) = many(&e, vec![on("a", "tempdb")], "BEGIN TRAN");
    assert!(said.contains(&"The script left a transaction open on a. The server undoes it.".into()), "{said:?}");
}

#[test]
fn many_servers_can_be_stopped() {
    let e = Engine::new().unwrap();
    let targets: Vec<_> = (0..10).map(|n| (n.to_string(), options())).collect();
    let script = || Script { text: "PRINT 'began'; WAITFOR DELAY '00:00:20'".into(), ..Default::default() };
    let finish = |rx: &mut UnboundedReceiver<Update>| {
        let mut began = 0;
        loop {
            match next(rx) {
                Update::Message(n) => began += u32::from(n.message.text == "began"),
                Update::Finished { outcome, elapsed } => return (outcome, elapsed, began),
                _ => {}
            }
        }
    };
    for hard in [false, true] {
        let (many, mut rx) = e.run_on_many(targets.clone(), script(), 1 << 20);
        std::thread::sleep(Duration::from_millis(1500));
        if hard {
            many.disconnect()
        } else {
            many.cancel()
        }
        let (outcome, elapsed, began) = finish(&mut rx);
        assert_eq!(outcome, Outcome::Cancelled);
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
        // The last two waited for a place and never began.
        assert!(hard || began == 8, "{began}");
    }
}

#[test]
fn a_run_is_measured() {
    let e = Engine::new().unwrap();
    let (s, mut rx) = open(&e);
    let mut measure = |text: &str| {
        assert!(s.run(Script { text: text.into(), ..Default::default() }));
        let mut work = None;
        loop {
            match next(&mut rx) {
                Update::Statistics(w) => work = Some(w),
                Update::Finished { elapsed, .. } => return (work.unwrap(), elapsed),
                _ => {}
            }
        }
    };
    let (w, elapsed) =
        measure("CREATE TABLE #t (a int)\nINSERT #t VALUES (1), (2), (3)\nGO\nSELECT * FROM #t\nWAITFOR DELAY '00:00:00.300'");
    assert_eq!((w.requests, w.rows, w.changed, w.packets_sent, w.packets_received), (2, 3, 3, 2, 2));
    assert!(w.waited >= Duration::from_millis(290) && w.waited <= elapsed, "{w:?} {elapsed:?}");
    // Every row has 1,000 letters of two bytes.
    let (w, _) = measure("SELECT TOP 1000 REPLICATE(CAST(N'x' AS nvarchar(max)), 1000) AS t FROM sys.all_objects");
    assert_eq!((w.requests, w.rows, w.changed), (1, 1000, 0));
    assert!((2_000_000..2_100_000).contains(&w.bytes_received), "{w:?}");
    assert!(w.packets_received > 100 && w.bytes_sent > 100 && w.bytes_sent < 1000, "{w:?}");
}

/// Two versions of SQL Server in one run: `TEST_SQL_OTHER` is the second.
#[test]
fn different_servers_answer_together() {
    let Ok(other) = std::env::var("TEST_SQL_OTHER") else {
        println!("SKIPPED: TEST_SQL_OTHER names no second server");
        return;
    };
    let e = Engine::new().unwrap();
    let there = Options { server: other, auth: tds::Auth::Windows, ..options() };
    let two = || vec![("here".to_string(), options()), ("there".to_string(), there.clone())];
    let version = "SELECT CAST(SERVERPROPERTY('ProductMajorVersion') AS int) AS v";
    let (_, results, outcome) = many(&e, two(), version);
    assert_eq!((outcome, results.len(), results[0].len()), (Outcome::Completed, 1, 3));
    let of = |row: &str| row.split_once('|').unwrap().1.parse::<u32>().unwrap();
    let (here, elsewhere) = (of(&results[0][1]), of(&results[0][2]));
    assert_ne!(here, elsewhere, "two servers of the same version show nothing");
    // Newer ones have more columns in their own views. Those are not mixed with others.
    let (said, results, outcome) = many(&e, two(), "SELECT * FROM sys.databases WHERE name = 'master'");
    assert_eq!((outcome, results.len()), (Outcome::Completed, 2), "{said:?}");
    assert!(said.iter().any(|l| l.contains("has other columns on there, so it is shown apart")), "{said:?}");
    // What only one of them understands is an error of the other, and stops nobody.
    let (said, results, outcome) = many(&e, two(), "SELECT GREATEST(1, 2) AS g\nGO\nSELECT 1 AS a");
    let knows = |v: u32| usize::from(v >= 16);
    let greatest = results.iter().find(|r| r[0] == "Server|g").map_or(0, |r| r.len() - 1);
    assert_eq!(greatest, knows(here) + knows(elsewhere), "{said:?}");
    assert_eq!(results.last().unwrap(), &["Server|a", "here|1", "there|1"], "{said:?}");
    assert_eq!(outcome == Outcome::Errors, greatest < 2);
}
