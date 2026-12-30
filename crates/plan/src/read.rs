//! From XML to statements and operators.

use crate::time::{EXCHANGE_SPILL, SPILL};
use crate::{Finding, Memory, MissingIndex, Node, Object, Parameter, Plan, Severity, Statement, Thread, Time, Wait};
use markup::{Document, Element};
use std::sync::Arc;

/// A detail as it is in the file, with a readable name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Property {
    pub name: String,
    pub value: String,
    pub children: Vec<Property>,
}

const NO_CONDITION: &str = "No join condition";

/// Deeper than any plan, and safe for the stack.
const DEEPEST: usize = 1_000;

/// What the elements inside belong to.
#[derive(Clone, Copy, Default)]
struct Owner {
    statement: Option<usize>,
    node: Option<usize>,
    depth: usize,
}

pub(crate) fn read(text: &str) -> Result<Plan, String> {
    let d = Document::read(text);
    let Some(root) = d.elements.iter().position(|e| e.name == "ShowPlanXML") else {
        return Err("This is not an execution plan.".into());
    };
    let mut plan = Plan {
        source: Arc::from(text),
        build: d.get(root, "Build").unwrap_or_default().into_owned(),
        broken: d.broken,
        ..Default::default()
    };
    let mut owners: Vec<Owner> = Vec::with_capacity(d.elements.len());
    for (e, x) in d.elements.iter().enumerate() {
        let mut o = x.parent.map(|p| owners[p as usize]).unwrap_or_default();
        let parent = x.parent.map_or("", |p| d.elements[p as usize].name);
        match x.name {
            // Each kind of statement has its own element: StmtSimple, StmtCond, StmtCursor...
            // While one runs, SQL Server 2016 leaves out its number, its kind and its text.
            n if n.starts_with("Stmt") && (d.get(e, "StatementId").is_some() || d.get(e, "StatementSubTreeCost").is_some()) => {
                plan.statements.push(statement(&d, e, x));
                o = Owner { statement: Some(plan.statements.len() - 1), ..Default::default() };
            }
            "QueryPlan" => {
                // A cursor has one plan for filling it and one for reading it.
                if let Some(s) = o.statement
                    && plan.statements[s].plan_at.is_some()
                {
                    let old = &plan.statements[s];
                    let twin = Statement {
                        text: old.text.clone(),
                        kind: old.kind.clone(),
                        cost: old.cost,
                        rows: old.rows,
                        at: old.at,
                        ..Default::default()
                    };
                    plan.statements.push(twin);
                    o.statement = Some(plan.statements.len() - 1);
                }
                if let Some(s) = o.statement {
                    query_plan(&d, e, x, &mut plan.statements[s]);
                }
            }
            "RelOp" => {
                let Some(s) = o.statement else {
                    owners.push(o);
                    continue;
                };
                if o.depth >= DEEPEST {
                    plan.broken = true;
                    owners.push(o);
                    continue;
                }
                let nodes = &mut plan.statements[s].nodes;
                let me = nodes.len();
                if let Some(p) = o.node {
                    nodes[p].children.push(me);
                }
                nodes.push(Node { parent: o.node, ..node(&d, e, x) });
                o = Owner { node: Some(me), depth: o.depth + 1, ..o };
            }
            _ => {
                if let Some(s) = o.statement.map(|s| &mut plan.statements[s]) {
                    match o.node {
                        Some(n) => inside_node(&d, e, x, parent, s.memory.map(|m| m.granted), &mut s.nodes[n]),
                        None => inside_statement(&d, e, x, parent, s),
                    }
                }
            }
        }
        owners.push(o);
    }
    for s in &mut plan.statements {
        s.waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
        s.missing.sort_by(|a, b| b.impact.total_cmp(&a.impact));
        s.actual = s.time.is_some() || s.nodes.iter().any(|n| n.actual.is_some());
        s.nodes.iter_mut().for_each(finish);
    }
    Ok(plan)
}

fn number(d: &Document, e: usize, name: &str) -> Option<f64> {
    d.get(e, name)?.trim().parse().ok().filter(|n: &f64| n.is_finite())
}

fn text(d: &Document, e: usize, name: &str) -> String {
    d.get(e, name).unwrap_or_default().into_owned()
}

fn flag(d: &Document, e: usize, name: &str) -> bool {
    d.get(e, name).is_some_and(|v| v == "1" || v == "true")
}

fn statement(d: &Document, e: usize, x: &Element) -> Statement {
    Statement {
        text: text(d, e, "StatementText"),
        kind: d.get(e, "StatementType").map_or_else(|| "Query".into(), |k| k.into_owned()),
        cost: number(d, e, "StatementSubTreeCost").unwrap_or(0.0),
        rows: number(d, e, "StatementEstRows").unwrap_or(0.0),
        abort_reason: text(d, e, "StatementOptmEarlyAbortReason"),
        at: x.start,
        ..Default::default()
    }
}

fn query_plan(d: &Document, e: usize, x: &Element, s: &mut Statement) {
    s.plan_at = Some(x.start);
    s.dop = number(d, e, "DegreeOfParallelism").unwrap_or(0.0) as u32;
    s.serial_reason = text(d, e, "NonParallelPlanReason");
    s.compile_ms = number(d, e, "CompileTime").unwrap_or(0.0);
    s.compile_cpu_ms = number(d, e, "CompileCPU").unwrap_or(0.0);
}

fn inside_statement(d: &Document, e: usize, x: &Element, parent: &str, s: &mut Statement) {
    match x.name {
        "QueryTimeStats" => {
            let n = |name| number(d, e, name).unwrap_or(0.0);
            s.time = Some(Time { elapsed: n("ElapsedTime"), cpu: n("CpuTime"), functions: n("UdfElapsedTime") });
        }
        "MemoryGrantInfo" => {
            if let Some(granted) = number(d, e, "GrantedMemory").filter(|g| *g > 0.0) {
                s.memory =
                    Some(Memory { granted, used: number(d, e, "MaxUsedMemory"), waited_ms: number(d, e, "GrantWaitTime").unwrap_or(0.0) });
            }
        }
        "Wait" if parent == "WaitStats" => s.waits.push(Wait {
            name: text(d, e, "WaitType"),
            ms: number(d, e, "WaitTimeMs").unwrap_or(0.0),
            count: number(d, e, "WaitCount").unwrap_or(0.0),
        }),
        "ColumnReference" if parent == "ParameterList" => s.parameters.push(Parameter {
            name: text(d, e, "Column"),
            type_name: text(d, e, "ParameterDataType"),
            compiled: d.get(e, "ParameterCompiledValue").map(|v| v.into_owned()),
            runtime: d.get(e, "ParameterRuntimeValue").map(|v| v.into_owned()),
        }),
        "MissingIndexGroup" => s.missing.push(MissingIndex { impact: number(d, e, "Impact").unwrap_or(0.0), ..Default::default() }),
        "MissingIndex" => {
            if let Some(m) = s.missing.last_mut() {
                (m.database, m.schema, m.table) =
                    (text(d, e, "Database"), text(d, e, "Schema"), format!("[{}]", unquote(&text(d, e, "Table"))));
            }
        }
        "Column" if parent == "ColumnGroup" => {
            let usage = x.parent.and_then(|p| d.get(p as usize, "Usage"));
            if let (Some(m), Some(usage)) = (s.missing.last_mut(), usage) {
                let list = match &*usage {
                    "EQUALITY" => &mut m.equal,
                    "INEQUALITY" => &mut m.unequal,
                    _ => &mut m.include,
                };
                list.push(text(d, e, "Name"));
            }
        }
        "Warnings" => s.findings.extend(warning_flags(d, e)),
        _ if parent == "Warnings" => s.findings.push(warning(d, e, x, None)),
        _ => {}
    }
}

fn node(d: &Document, e: usize, x: &Element) -> Node {
    let n = |name| number(d, e, name);
    let (rebinds, rewinds) = (n("EstimateRebinds").unwrap_or(0.0), n("EstimateRewinds").unwrap_or(0.0));
    Node {
        id: n("NodeId").map_or(-1, |i| i as i32),
        physical: text(d, e, "PhysicalOp"),
        logical: text(d, e, "LogicalOp"),
        batch_mode: d.get(e, "EstimatedExecutionMode").is_some_and(|m| m == "Batch"),
        parallel: flag(d, e, "Parallel"),
        estimated_rows: n("EstimateRows").unwrap_or(0.0),
        estimated_executions: 1.0 + rebinds + rewinds,
        estimated_rebinds: rebinds,
        estimated_rewinds: rewinds,
        estimated_read: n("EstimatedRowsRead"),
        table_rows: n("TableCardinality"),
        total_cost: n("EstimatedTotalSubtreeCost").unwrap_or(0.0),
        at: x.start,
        ..Default::default()
    }
}

/// An element below an operator, but not below one of its children.
fn inside_node(d: &Document, e: usize, x: &Element, parent: &str, granted: Option<f64>, n: &mut Node) {
    const NOT_THE_BODY: &[&str] =
        &["OutputList", "Warnings", "MemoryFractions", "RunTimeInformation", "RunTimePartitionSummary", "InternalInfo"];
    match x.name {
        "RunTimeCountersPerThread" => counters(d, e, n),
        "Object" if n.object.is_none() => {
            let name = |a: &str| unquote(&text(d, e, a));
            n.object = Some(Object {
                database: name("Database"),
                schema: name("Schema"),
                table: name("Table"),
                index: name("Index"),
                alias: name("Alias"),
            });
        }
        // `Predicate` of a scan or filter, `Residual` of a join.
        "ScalarOperator" if n.predicate.is_empty() && matches!(parent, "Predicate" | "ProbeResidual" | "Residual" | "BuildResidual") => {
            n.predicate = text(d, e, "ScalarString");
        }
        "ScalarOperator"
            if d.get(e, "ScalarString")
                .is_some_and(|s| s.contains("GetRangeWithMismatchedTypes") || s.contains("GetRangeThroughConvert")) =>
        {
            n.mismatched = true;
        }
        "Prefix" | "StartRange" | "EndRange" | "IsNotNull" => {
            let part = seek_part(d, e, x.name);
            if !part.is_empty() {
                n.seek = if n.seek.is_empty() { part } else { format!("{} AND {part}", n.seek) };
            }
        }
        "Warnings" => n.findings.extend(warning_flags(d, e)),
        _ if parent == "Warnings" => n.findings.push(warning(d, e, x, granted)),
        _ if parent == "RelOp" && !NOT_THE_BODY.contains(&x.name) => {
            n.body = x.name.into();
            n.many_to_many = flag(d, e, "ManyToMany");
            n.adaptive = x.name == "AdaptiveJoin";
            n.broadcast = d.get(e, "PartitioningType").is_some_and(|p| p == "Broadcast");
            // SSMS shows a lookup under its own name too.
            if flag(d, e, "Lookup") {
                n.physical = "Key Lookup".into();
            } else if d.get(e, "Storage").is_some_and(|s| s == "ColumnStore") {
                n.physical = n.physical.replace("Clustered Index", "Columnstore Index");
            }
        }
        _ => {}
    }
}

fn counters(d: &Document, e: usize, n: &mut Node) {
    let v = |name| number(d, e, name);
    let a = n.actual.get_or_insert_default();
    if let Some(mode) = d.get(e, "ActualExecutionMode") {
        n.batch_mode = mode == "Batch";
    }
    let t = Thread {
        id: v("Thread").unwrap_or(0.0) as u32,
        rows: v("ActualRows").unwrap_or(0.0),
        executions: v("ActualExecutions").unwrap_or(0.0),
        elapsed: v("ActualElapsedms").unwrap_or(0.0),
        cpu: v("ActualCPUms").unwrap_or(0.0),
    };
    a.has_time |= v("ActualElapsedms").is_some();
    a.rows += t.rows;
    a.rows_read += v("ActualRowsRead").unwrap_or(0.0);
    a.executions += t.executions;
    a.rebinds += v("ActualRebinds").unwrap_or(0.0);
    a.rewinds += v("ActualRewinds").unwrap_or(0.0);
    a.logical_reads += v("ActualLogicalReads").unwrap_or(0.0) + v("ActualLobLogicalReads").unwrap_or(0.0);
    a.physical_reads += v("ActualPhysicalReads").unwrap_or(0.0) + v("ActualReadAheads").unwrap_or(0.0);
    // Threads run side by side, so the slowest one says how long it took.
    a.elapsed = a.elapsed.max(t.elapsed);
    a.cpu += t.cpu;
    a.threads.push(t);
}

/// `[o].[CustomerId] = [@id]`, from the columns and values of a seek.
fn seek_part(d: &Document, e: usize, name: &str) -> String {
    let sign = match d.get(e, "ScanType").as_deref() {
        Some("GT") => ">",
        Some("GE") => ">=",
        Some("LT") => "<",
        Some("LE") => "<=",
        Some("NE") => "<>",
        _ => "=",
    };
    let below = |group: &str, item: &str| -> Vec<usize> {
        d.child(e, group).map(|g| d.children(g).filter(|c| d.elements[*c].name == item).collect()).unwrap_or_default()
    };
    if name == "IsNotNull" {
        return d.child(e, "ColumnReference").map(|c| format!("{} IS NOT NULL", column(d, c))).unwrap_or_default();
    }
    let columns = below("RangeColumns", "ColumnReference");
    let values = below("RangeExpressions", "ScalarOperator");
    let one = |(c, v): (&usize, &usize)| format!("{} {sign} {}", column(d, *c), text(d, *v, "ScalarString"));
    columns.iter().zip(&values).map(one).collect::<Vec<_>>().join(" AND ")
}

/// `[o].[Total]`, or the name of an expression.
fn column(d: &Document, e: usize) -> String {
    let (table, column) = (d.get(e, "Alias").or_else(|| d.get(e, "Table")), text(d, e, "Column"));
    let quoted = |t: &str| if t.starts_with('[') { t.to_string() } else { format!("[{t}]") };
    match table {
        Some(t) if !t.is_empty() => format!("{}.{}", quoted(&t), quoted(&column)),
        _ => column,
    }
}

fn unquote(t: &str) -> String {
    let t = t.strip_prefix('[').and_then(|t| t.strip_suffix(']')).map_or_else(|| t.into(), |t| t.replace("]]", "]"));
    // The server pads the names of temp tables and numbers them.
    if t.starts_with('#')
        && let Some((name, _)) = t.split_once("______")
    {
        return name.into();
    }
    t
}

fn finding(severity: Severity, title: &str, text: impl Into<String>) -> Finding {
    Finding { severity, title: title.into(), text: text.into() }
}

fn warning_flags(d: &Document, e: usize) -> Vec<Finding> {
    let mut out = vec![];
    if flag(d, e, "NoJoinPredicate") {
        out.push(finding(
            Severity::Critical,
            NO_CONDITION,
            "Every row of one side is combined with every row of the other. Look for a missing ON or WHERE condition.",
        ));
    }
    if flag(d, e, "SpatialGuess") {
        out.push(finding(Severity::Info, "Guess for a spatial index", "SQL Server could not estimate how selective the spatial index is."));
    }
    if flag(d, e, "UnmatchedIndexes") {
        out.push(finding(
            Severity::Warning,
            "Filtered index not used",
            "A filtered index could not be used because the value of a parameter was not known. OPTION (RECOMPILE) may help.",
        ));
    }
    if flag(d, e, "FullUpdateForOnlineIndexBuild") {
        out.push(finding(Severity::Info, "Wide update", "An index was being built online, so every index is updated in full."));
    }
    out
}

/// The warnings that SQL Server puts into the plan itself.
fn warning(d: &Document, e: usize, x: &Element, granted: Option<f64>) -> Finding {
    let n = |name| number(d, e, name).unwrap_or(0.0);
    let columns =
        || d.children(e).filter(|c| d.elements[*c].name == "ColumnReference").map(|c| column(d, c)).collect::<Vec<_>>().join(", ");
    let megabytes = |pages: f64| pages * 8.0 / 1024.0;
    match x.name {
        "ColumnsWithNoStatistics" => finding(
            Severity::Warning,
            "No statistics",
            format!("SQL Server had to guess about {}, because the columns have no statistics.", columns()),
        ),
        "ColumnsWithStaleStatistics" => {
            finding(Severity::Warning, "Old statistics", format!("The statistics of {} are out of date.", columns()))
        }
        "SpillOccurred" => finding(Severity::Warning, SPILL, "There was too little memory, so rows were written to tempdb and read again."),
        "SpillToTempDb" => {
            let threads = n("SpilledThreadCount");
            let threads = if threads > 1.0 { format!(" on {threads} threads") } else { String::new() };
            finding(
                Severity::Warning,
                SPILL,
                format!("There was too little memory, so rows were written to tempdb and read again (level {}{threads}).", n("SpillLevel")),
            )
        }
        "SortSpillDetails" | "HashSpillDetails" => {
            let mut text = format!(
                "Wrote {:.1} MB to tempdb and read {:.1} MB back.",
                megabytes(n("WritesToTempDb")),
                megabytes(n("ReadsFromTempDb"))
            );
            // Some versions of SQL Server 2017 write another unit here, which
            // makes it more than the whole statement had.
            let (own, used) = (n("GrantedMemoryKb"), n("UsedMemoryKb"));
            if granted.is_none_or(|g| own <= g * 1.05) {
                text += &format!(" Memory granted: {:.1} MB, used: {:.1} MB.", own / 1024.0, used / 1024.0);
            }
            finding(Severity::Warning, SPILL, text)
        }
        "ExchangeSpillDetails" => finding(
            Severity::Critical,
            EXCHANGE_SPILL,
            format!("Threads waited for each other until rows had to go to tempdb: {:.2} MB written.", megabytes(n("WritesToTempDb"))),
        ),
        "PlanAffectingConvert" => {
            let (issue, expression) = (text(d, e, "ConvertIssue"), text(d, e, "Expression"));
            // An index that could have been searched is worse than a bad estimate.
            let (severity, effect) = if issue == "Seek Plan" {
                (Severity::Critical, "keep an index from being searched")
            } else {
                (Severity::Warning, "make the row estimate worse")
            };
            finding(severity, "Type conversion", format!("Converting types may {effect}: {expression}"))
        }
        "Wait" => finding(Severity::Warning, "Waited", format!("Waited {:.0} s for {}.", n("WaitTime"), text(d, e, "WaitType"))),
        "MemoryGrantWarning" => {
            let what = match &*text(d, e, "GrantWarningKind") {
                "Excessive Grant" => "Far more memory was granted than used",
                "Used More Than Granted" => "More memory was used than granted",
                "Grant Increase" => "The memory grant had to grow while running",
                _ => "The memory grant did not fit",
            };
            let mb = |name| n(name) / 1024.0;
            // SQL Server says this about the smallest grants too.
            let severity = if n("GrantedMemory") >= 102_400.0 { Severity::Warning } else { Severity::Info };
            finding(
                severity,
                "Memory grant",
                format!(
                    "{what}: requested {:.0} MB, granted {:.0} MB, used {:.0} MB.",
                    mb("RequestedMemory"),
                    mb("GrantedMemory"),
                    mb("MaxUsedMemory")
                ),
            )
        }
        // A new kind in a newer version is still worth showing.
        other => {
            let details: Vec<String> = d.attributes(e).map(|(k, v)| format!("{}: {v}", words(k))).collect();
            finding(Severity::Info, &words(other), details.join(", "))
        }
    }
}

fn finish(n: &mut Node) {
    // In EXISTS, IN and NOT IN that is how it has to be.
    if n.logical.contains("Semi Join") {
        n.findings.retain(|f| f.title != NO_CONDITION);
    }
    if n.physical.is_empty() {
        n.physical = if n.logical.is_empty() { words(&n.body) } else { n.logical.clone() };
    }
    if n.physical.is_empty() {
        n.physical = "Unknown operator".into();
    }
    // A spill comes as a warning and again with its sizes. The sizes say more.
    let sized = n.findings.iter().any(|f| f.title == SPILL && f.text.starts_with("Wrote") || f.title == EXCHANGE_SPILL);
    if sized {
        n.findings.retain(|f| f.title != SPILL || f.text.starts_with("Wrote"));
    }
    let mut seen = vec![];
    n.findings.retain(|f| {
        !seen.contains(f) && {
            seen.push(f.clone());
            true
        }
    });
}

/// `EstimatedRowsRead` as people write it: `Estimated rows read`.
fn words(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let letters: Vec<char> = name.chars().collect();
    for (i, c) in letters.iter().enumerate() {
        let next_is_lower = letters.get(i + 1).is_some_and(|n| n.is_lowercase());
        let starts = c.is_uppercase() && i > 0 && (letters[i - 1].is_lowercase() || next_is_lower && letters[i - 1].is_uppercase());
        if starts {
            out.push(' ');
        }
        if starts && next_is_lower { out.extend(c.to_lowercase()) } else { out.push(*c) }
    }
    out
}

/// All details of the element at `at`, except those of the operators below it.
pub(crate) fn properties(source: &str, at: usize) -> Vec<Property> {
    let d = Document::read_from(source, at);
    if d.elements.is_empty() { vec![] } else { details(&d, 0, 0) }
}

fn details(d: &Document, e: usize, depth: usize) -> Vec<Property> {
    let mut out: Vec<Property> = d
        .attributes(e)
        .filter(|(k, _)| *k != "xmlns")
        .map(|(k, v)| Property { name: words(k), value: v.into_owned(), children: vec![] })
        .collect();
    if depth > 30 {
        return out;
    }
    let is_columns = |c: usize| d.children(c).next().is_some() && d.children(c).all(|x| d.elements[x].name == "ColumnReference");
    for c in d.children(e) {
        let x = &d.elements[c];
        if x.name == "RelOp" || x.name == "Statements" || x.name.starts_with("Stmt") {
            continue;
        }
        let p = |value: String, children| Property { name: words(x.name), value, children };
        out.push(match x.name {
            "ColumnReference" if d.child(c, "ScalarOperator").is_none() => p(column(d, c), vec![]),
            "ScalarOperator" if d.get(c, "ScalarString").is_some() => p(text(d, c, "ScalarString"), vec![]),
            "Object" => p(
                ["Database", "Schema", "Table", "Index", "Alias"].iter().filter_map(|a| d.get(c, a)).collect::<Vec<_>>().join("."),
                details(d, c, depth + 1),
            ),
            "RunTimeCountersPerThread" => {
                Property { name: format!("Thread {}", text(d, c, "Thread")), value: String::new(), children: details(d, c, depth + 1) }
            }
            _ if is_columns(c) && d.attributes(c).next().is_none() => {
                p(d.children(c).map(|r| column(d, r)).collect::<Vec<_>>().join(", "), vec![])
            }
            _ => {
                let mut below = details(d, c, depth + 1);
                // `Predicate > Scalar operator > text` is one line.
                if below.len() == 1 && below[0].children.is_empty() && d.attributes(c).next().is_none() {
                    p(below.remove(0).value, vec![])
                } else {
                    p(x.text.into(), below)
                }
            }
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_words() {
        for (name, want) in [
            ("EstimatedRowsRead", "Estimated rows read"),
            ("EstimateIO", "Estimate IO"),
            ("CompileCPU", "Compile CPU"),
            ("DOPFeedbackAdjusted", "DOP feedback adjusted"),
            ("ActualElapsedms", "Actual elapsedms"),
            ("ANSI_NULLS", "ANSI_NULLS"),
            ("", ""),
        ] {
            assert_eq!(words(name), want);
        }
    }
}
