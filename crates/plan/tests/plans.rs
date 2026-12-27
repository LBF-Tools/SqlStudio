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
    ("parallel-skew", "6 | Clustered Index Scan 53% | Uneven threads, Reads far more than it needs, Wrong row estimate, Uneven threads"),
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
