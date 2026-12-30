//! Real plans, and texts that are hardly plans.
use plan::{Plan, Severity};
use std::path::{Path, PathBuf};

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plans")
}

fn text(file: &str) -> String {
    let bytes = std::fs::read(folder().join(format!("{file}.sqlplan"))).unwrap();
    match bytes.strip_prefix(&[0xFF, 0xFE]) {
        Some(b) => String::from_utf16(&b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()).unwrap(),
        None => String::from_utf8(bytes).unwrap(),
    }
}

/// `operators | slowest operator and its share | titles of the findings`.
fn summary(p: &Plan) -> String {
    let s = &p.statements[0];
    let top = s.slowest(1).first().map(|i| &s.nodes[*i]).map(|n| format!("{} {:.0}%", n.physical, n.share * 100.0)).unwrap_or_default();
    let mut titles: Vec<String> = s.all_findings().iter().map(|(_, f)| f.title.clone()).collect();
    titles.dedup();
    format!("{} | {top} | {}", p.statements.iter().map(|s| s.nodes.len()).sum::<usize>(), titles.join(", "))
}

#[test]
fn real_plans_are_understood() {
    let mut bad = vec![];
    for (file, want) in EXPECTED {
        let p = Plan::parse(&text(file)).unwrap();
        let got = summary(&p);
        if got != *want || p.broken {
            bad.push(format!("\n    (\"{file}\", \"{got}\"),"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.concat());
    let files =
        std::fs::read_dir(folder()).unwrap().filter(|f| f.as_ref().unwrap().path().extension().is_some_and(|e| e == "sqlplan")).count();
    assert_eq!(files, EXPECTED.len(), "every file is listed");
}

const EXPECTED: &[(&str, &str)] = &[
    ("spill_plan", "14 | Sort 93% | Spill to tempdb, Wrong row estimate"),
    ("parallel-skew", "6 | Clustered Index Scan 53% | Wrong row estimate, Uneven threads, Reads far more than it needs, Uneven threads"),
    ("row-count-spool-slow", "16 | Table Scan 100% | Loop runs very often, Spill to tempdb, NOT IN with NULLs"),
    ("excellent-parallel-spill", "12 | Parallelism 51% | Exchange spill, Wrong row estimate, Exchange spill"),
    ("udf_plan", "11 | Compute Scalar 79% | Time in scalar functions, Runs on one thread, Wrong row estimate"),
    ("key_lookup_plan", "3 | Key Lookup 99% | "),
    (
        "convert_implicit_plan",
        "3 | Index Scan 100% | Type conversion, Wrong row estimate, Reads far more than it needs, Slow to compile, Values not known",
    ),
    ("mismatched_data_type_plan", "5 | Index Seek 80% | Types do not match"),
    ("missing-join-predicate", "4 | Clustered Index Scan 100% | No join condition, Reads far more than it needs"),
    ("many_to_many_merge_plan", "6 | Sort 54% | Wrong row estimate, Runs on one thread, Merge with duplicates on both sides"),
    ("lazy_spool_plan", "6 | Index Spool 49% | Loop runs very often, Builds an index every time, Runs on one thread, Memory grant"),
    ("eager_index_spool_plan", "7 | Index Spool 100% | Builds an index every time, Uneven threads"),
    ("adaptive_join_nested_loops_plan", "7 | Clustered Index Scan 97% | Reads far more than it needs, Wrong row estimate, Memory grant"),
    (
        "param-sniffing-posttypeid2",
        "14 | Sort 86% | Spill to tempdb, Loop runs very often, Wrong row estimate, No join condition, NOT IN with NULLs, Plan made for other values",
    ),
    ("pspo-example", "4 | Key Lookup 25% | Many lookups"),
    ("tvf_plan", "3 | Table Scan 99% | Function returns a table"),
    ("compile_memory_exceeded_plan", "14 | Clustered Index Seek 50% | Too complex to optimize"),
    ("exchange_spill_plan", "3 | Sort 81% | Exchange spill"),
    ("leading_wildcard_like_plan", "2 | Clustered Index Scan 100% | Condition cannot use an index"),
    ("isnull_plan", "3 | Clustered Index Scan 100% | Runs on one thread, Condition cannot use an index"),
    ("parallel_row_over_batch_plan", "5 | Hash Match 90% | Wrong row estimate"),
    ("multi_index_update_plan", "5 | Clustered Index Update 100% | "),
    ("exec_stored_procedure_plan", "12 |  | "),
    // From other versions of SQL Server.
    ("sql2008r2_broadcast", "16 | Clustered Index Scan 96% | Wrong row estimate"),
    ("sql2012_window_spool", "11 | Sort 38% | "),
    (
        "sql2016_bitmaps",
        "14 | Clustered Index Scan 98% | Wrong row estimate, Reads far more than it needs, Waited, Memory grant, Too much memory granted, Plan made for other values",
    ),
    ("sql2016_running", "23 | Nested Loops 51% | Wrong row estimate, No join condition, Runs on one thread, Wrong row estimate"),
    ("sql2016_cursor", "5 |  | "),
    ("sql2017_insert", "4 | Sort 64% | Spill to tempdb, No statistics"),
    ("sql2019_missing_indexes", "24 | Table Scan 42% | Reads far more than it needs"),
];

/// Wherever a file stops, what came before is there and nothing breaks.
#[test]
fn a_plan_may_stop_anywhere() {
    for file in ["spill_plan", "pspo-example"] {
        let whole = text(file);
        let mut most = 0;
        for end in (0..whole.len()).step_by(97).filter(|e| whole.is_char_boundary(*e)) {
            let Ok(p) = Plan::parse(&whole[..end]) else { continue };
            assert!(p.broken);
            let n: usize = p.statements.iter().map(|s| s.nodes.len()).sum();
            assert!(n >= most, "it never knows less");
            most = n;
            for s in &p.statements {
                let l = s.layout();
                assert_eq!(l.cells.len(), s.nodes.len());
            }
        }
        assert_eq!(most, Plan::parse(&whole).unwrap().statements.iter().map(|s| s.nodes.len()).sum::<usize>());
    }
}

fn operator(id: usize, body: &str) -> String {
    format!(
        "<RelOp NodeId=\"{id}\" PhysicalOp=\"Hash Match\" LogicalOp=\"Inner Join\" EstimateRows=\"1\" EstimatedTotalSubtreeCost=\"1\"><Hash>{body}</Hash></RelOp>"
    )
}

fn plan_of(body: &str) -> String {
    format!(
        "<ShowPlanXML xmlns=\"http://schemas.microsoft.com/sqlserver/2004/07/showplan\" Build=\"99.0\"><BatchSequence><Batch><Statements><StmtSimple StatementId=\"1\" StatementText=\"x\"><QueryPlan>{body}</QueryPlan></StmtSimple></Statements></Batch></BatchSequence></ShowPlanXML>"
    )
}

/// An operator with its rows and executions on every thread.
fn counted(id: usize, what: &str, estimated: u32, threads: &[(u32, u32)], attributes: &str, body: &str) -> String {
    let (physical, logical) = what.split_once('/').unwrap_or((what, what));
    let threads: String = threads
        .iter()
        .enumerate()
        .map(|(i, (rows, runs))| {
            format!("<RunTimeCountersPerThread Thread=\"{}\" ActualRows=\"{rows}\" ActualExecutions=\"{runs}\"/>", i + 1)
        })
        .collect();
    let element = physical.replace(' ', "");
    format!(
        "<RelOp NodeId=\"{id}\" PhysicalOp=\"{physical}\" LogicalOp=\"{logical}\" EstimateRows=\"{estimated}\" Parallel=\"1\">\
         <RunTimeInformation>{threads}</RunTimeInformation><{element} {attributes}>{body}</{element}></RelOp>"
    )
}

/// The operators with a wrong estimate, and what is said about them.
fn wrong_estimates(body: &str) -> Vec<(i32, String)> {
    let p = Plan::parse(&plan_of(body)).unwrap();
    let all = p.statements[0].nodes.iter();
    all.flat_map(|n| n.findings.iter().filter(|f| f.title == "Wrong row estimate").map(|f| (n.id, f.text.clone()))).collect()
}

#[test]
fn estimates_are_compared_with_what_really_ran() {
    let outer = counted(1, "Table Scan", 1, &[(1, 1), (0, 1)], "", "");
    let under_loop =
        |inner: &str| counted(0, "Nested Loops/Inner Join", 100_000, &[(50_000, 1), (50_000, 1)], "", &format!("{outer}{inner}"));
    // Twelve threads share one scan below an exchange: 120,000 rows, as expected.
    let part = [(10_000, 1); 12];
    let scan = counted(3, "Clustered Index Scan", 120_000, &part, "", "");
    let shared = counted(2, "Parallelism/Repartition Streams", 120_000, &part, "", &scan);
    assert_eq!(wrong_estimates(&under_loop(&shared)), []);
    // Without the exchange each of the 20 runs is one of its own.
    let seek = counted(2, "Index Seek", 5_000, &[(50_000, 10), (50_000, 10)], "", "");
    assert_eq!(wrong_estimates(&under_loop(&seek)), []);
    let seek = counted(2, "Index Seek", 5_000, &[(500, 10), (500, 10)], "", "");
    let found = wrong_estimates(&under_loop(&seek));
    assert!(found.iter().any(|f| f.0 == 2 && f.1.contains("Expected 100,000 rows, got 1,000")), "{found:?}");
    // Every thread got all 1,000 rows.
    let few = counted(2, "Index Scan", 1_000, &[(1_000, 1)], "", "");
    let copies: Vec<(u32, u32)> = vec![(1_000, 1); 12];
    let sent = counted(1, "Parallelism/Distribute Streams", 1_000, &copies, "PartitioningType=\"Broadcast\"", &few);
    assert_eq!(wrong_estimates(&counted(0, "Bitmap/Bitmap Create", 1_000, &copies, "", &sent)), []);
    let hashed = sent.replace("Broadcast", "Hash");
    assert_eq!(wrong_estimates(&counted(0, "Bitmap/Bitmap Create", 1_000, &copies, "", &hashed)).len(), 1);
    // A bitmap takes rows away that nobody could count before. More is still wrong.
    let probe = "<Predicate><ScalarOperator ScalarString=\"PROBE([Bitmap1005],[t].[id])\"/></Predicate>";
    assert_eq!(wrong_estimates(&counted(0, "Table Scan", 1_000_000, &[(10, 1)], "", probe)), []);
    assert_eq!(wrong_estimates(&counted(0, "Table Scan", 10, &[(1_000_000, 1)], "", probe)).len(), 1);
    // What writes rows need not pass them on.
    let rows = counted(1, "Table Scan", 1_000_000, &[(1_000_000, 1)], "", "");
    assert_eq!(wrong_estimates(&counted(0, "Index Insert/Insert", 1_000_000, &[(0, 1)], "", &rows)), []);
}

#[test]
fn two_plans_are_compared_by_what_they_do() {
    let scan = "<Object Schema=\"[dbo]\" Table=\"[T]\"/>";
    let seek = "<Object Schema=\"[dbo]\" Table=\"[T]\" Index=\"[IX]\"/>";
    let plan = |physical: &str, object: &str, sorts: usize| {
        let sort = counted(2, "Sort", 1, &[], "", "").repeat(sorts);
        Plan::parse(&plan_of(&counted(0, "Stream Aggregate", 1, &[], "", &format!("{}{sort}", counted(1, physical, 1, &[], "", object)))))
            .unwrap()
    };
    let (a, b) = (plan("Table Scan", scan, 2), plan("Index Seek", seek, 1));
    let d = plan::Difference::of(&a.statements[0], &b.statements[0]);
    assert_eq!(d.only_first, ["Table Scan on dbo.T", "Sort"], "one of the two sorts is in both");
    assert_eq!(d.only_second, ["Index Seek on dbo.T.IX"]);
    assert_eq!(plan::Difference::of(&a.statements[0], &a.statements[0]), plan::Difference::default());
}

#[test]
fn a_running_query_is_not_judged() {
    let scan = counted(0, "Table Scan", 1_000_000, &[(250_000, 1), (0, 1)], "", "");
    let p = Plan::parse(&plan_of(&scan.replace("250000", "2500"))).unwrap();
    assert!(!p.statements[0].nodes[0].findings.is_empty(), "afterwards that would be far too few");
    let p = Plan::parse(&plan_of(&scan)).unwrap().while_running();
    assert!(p.statements[0].all_findings().is_empty());
    assert_eq!(p.statements[0].nodes[0].progress(), Some(0.25));
    let more = Plan::parse(&plan_of(&counted(0, "Table Scan", 10, &[(50, 1)], "", ""))).unwrap();
    assert_eq!(more.statements[0].nodes[0].progress(), Some(1.0));
    let none = Plan::parse(&plan_of("<RelOp NodeId=\"0\" PhysicalOp=\"Top\" EstimateRows=\"5\"><Top/></RelOp>")).unwrap();
    assert_eq!(none.statements[0].nodes[0].progress(), None);
}

#[test]
fn what_is_not_known_is_kept() {
    let p = Plan::parse(&plan_of("<Marvel Size=\"3\"/><RelOp NodeId=\"0\" NewThing=\"yes\" EstimateRows=\"many\"><Warnings><BrandNewWarning HowBad=\"very\"/></Warnings><QuantumJoin Speed=\"9\"><Deep><Deeper A=\"1\"/></Deep></QuantumJoin></RelOp>")).unwrap();
    let n = &p.statements[0].nodes[0];
    assert_eq!((n.physical.as_str(), n.estimated_rows), ("Quantum join", 0.0));
    assert_eq!(
        (n.findings[0].title.as_str(), n.findings[0].text.as_str(), n.findings[0].severity),
        ("Brand new warning", "How bad: very", Severity::Info)
    );
    let all = format!("{:?}", p.properties(0, 0));
    for want in ["New thing", "yes", "Speed", "Deeper"] {
        assert!(all.contains(want), "{want} in {all}");
    }
    assert!(format!("{:?}", p.statement_properties(0)).contains("Marvel"));
}

#[test]
fn texts_that_are_no_plans_are_refused() {
    for t in ["", "hello", "<a/>", "<ShowPlan", "SELECT '<ShowPlanXML>'"] {
        assert!(Plan::parse(t).is_err() || Plan::parse(t).unwrap().statements.is_empty(), "{t}");
    }
}

#[test]
fn enormous_plans_are_no_problem() {
    // Wide, and far deeper than the stack.
    let wide: String = (1..5_000).map(|i| operator(i, "")).collect();
    let p = Plan::parse(&plan_of(&operator(0, &wide))).unwrap();
    let l = p.statements[0].layout();
    assert_eq!((l.columns, l.rows), (2, 4_999));
    let mut deep = String::new();
    for i in 0..50_000 {
        deep += &format!("<RelOp NodeId=\"{i}\" PhysicalOp=\"Filter\"><Filter>");
    }
    let p = Plan::parse(&plan_of(&deep)).unwrap();
    assert!(p.broken && p.statements[0].nodes.len() == 1_000);
}

#[test]
fn operators_never_share_a_cell() {
    for (file, _) in EXPECTED {
        for s in Plan::parse(&text(file)).unwrap().statements {
            let l = s.layout();
            let mut cells = l.cells.clone();
            cells.sort_unstable();
            cells.dedup();
            assert_eq!(cells.len(), s.nodes.len());
            for (i, n) in s.nodes.iter().enumerate() {
                if let Some(p) = n.parent {
                    assert_eq!(l.cells[i].0, l.cells[p].0 + 1);
                    assert!(l.cells[i].1 >= l.cells[p].1);
                }
            }
        }
    }
}

#[test]
fn a_missing_index_becomes_a_script() {
    let p = Plan::parse(&text("row-count-spool-slow")).unwrap();
    let script = p.statements[0].missing[0].script();
    assert!(script.contains("CREATE INDEX [IX__OldUsers__UserId_]") || script.contains("CREATE INDEX [IX__OldUsers_UserId]"), "{script}");
    assert!(script.contains("ON [dbo].[#OldUsers] ([UserId]);"), "{script}");
}

#[test]
fn a_file_is_as_ssms_writes_it() {
    let source = text("spill_plan");
    let file = Plan::parse(&source).unwrap().to_file();
    assert!(file.starts_with("<?xml version=\"1.0\" encoding=\"utf-16\"?>\r\n<ShowPlanXML"));
    assert_eq!(file.matches("<?xml").count(), 1);
    assert_eq!(summary(&Plan::parse(&file).unwrap()), summary(&Plan::parse(&source).unwrap()));
}
