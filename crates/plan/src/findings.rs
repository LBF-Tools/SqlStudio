//! What is worth looking at in a plan.
//!
//! SQL Server's own warnings are read in `read.rs`; these are worked out. The
//! choice of rules and most limits come from Performance Studio, Copyright (c)
//! 2026 Erik Darling, Darling Data LLC, MIT License (`PlanAnalyzer.*.cs`).

use crate::{Actual, Finding, Node, Severity, Statement};

pub(crate) fn find(s: &mut Statement) {
    let own = statement(s);
    s.findings.extend(own);
    let found: Vec<Vec<Finding>> = (0..s.nodes.len()).map(|i| node(s, i)).collect();
    let whole = s.time.map_or(0.0, |t| t.elapsed);
    for (n, mut f) in s.nodes.iter_mut().zip(found) {
        n.findings.append(&mut f);
        // A spill matters as much as the time it took.
        let share = if whole > 0.0 { n.share } else { 0.0 };
        for f in n.findings.iter_mut().filter(|f| f.title == crate::time::SPILL && share >= 0.5) {
            f.severity = Severity::Critical;
        }
        n.findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
    }
}

fn finding(severity: Severity, title: &str, text: String) -> Finding {
    Finding { severity, title: title.into(), text }
}

/// `1,234,567`, or a few digits for small numbers.
pub fn count(n: f64) -> String {
    if n != n.trunc() && n.abs() < 10.0 {
        return format!("{n:.1}");
    }
    let digits = format!("{:.0}", n.abs());
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0.0 { format!("-{out}") } else { out }
}

fn times(n: f64, what: &str) -> String {
    format!("{} {what}{}", count(n), if count(n) == "1" { "" } else { "s" })
}

fn statement(s: &Statement) -> Vec<Finding> {
    let mut out = vec![];
    let mut add = |severity, title: &str, text: String| out.push(finding(severity, title, text));
    use Severity::{Critical, Info, Warning};
    if s.abort_reason == "MemoryLimitExceeded" {
        add(Critical, "Too complex to optimize", "SQL Server ran out of memory while looking for a plan and took the best so far. Split the query, for example with a temp table.".into());
    } else if s.abort_reason == "TimeOut" && s.cost >= 5.0 {
        add(
            Info,
            "Optimizer gave up early",
            "SQL Server stopped looking for a better plan after its limit. Large queries often do better in parts.".into(),
        );
    }
    if s.compile_cpu_ms >= 1000.0 {
        let severity = if s.compile_cpu_ms >= 5000.0 { Critical } else { Warning };
        add(severity, "Slow to compile", format!("Making the plan took {} ms of CPU before anything was read.", count(s.compile_cpu_ms)));
    }
    if let Some(m) = s.memory {
        const LARGE: f64 = 1_048_576.0; // 1 GB
        if m.waited_ms > 0.0 {
            let severity = if m.waited_ms >= 5000.0 { Critical } else { Warning };
            add(
                severity,
                "Waited for memory",
                format!("The query waited {} ms before it could start, because other queries held the memory.", count(m.waited_ms)),
            );
        }
        if m.granted >= LARGE && m.used.is_some_and(|u| u * 10.0 <= m.granted) {
            let used = m.used.unwrap_or(0.0) / 1024.0;
            add(
                Warning,
                "Too much memory granted",
                format!(
                    "{} MB were reserved and {} MB used. Other queries may have had to wait for it.",
                    count(m.granted / 1024.0),
                    count(used.round())
                ),
            );
        }
    }
    if let Some(t) = s.time.filter(|t| t.functions > 0.0) {
        let severity = if t.functions >= 1000.0 { Critical } else { Warning };
        add(
            severity,
            "Time in scalar functions",
            format!("{} of {} ms were spent in scalar functions, which run once for each row.", count(t.functions), count(t.elapsed)),
        );
    }
    let expensive = s.cost >= 5.0;
    if expensive && !s.serial_reason.is_empty() {
        let why = match s.serial_reason.as_str() {
            "MaxDOPSetToOne" => "MAXDOP is 1 in the query, the database or the server",
            "TSQLUserDefinedFunctionsNotParallelizable" => "a scalar function in the query does not allow it",
            "TableVariableTransactionsDoNotSupportParallelNestedTransaction" => {
                "the query changes a table variable. A temp table would allow it"
            }
            "CLRUserDefinedFunctionRequiresDataAccess" => "a CLR function reads data",
            "NonParallelizableIntrinsicFunction" => "a built-in function in the query does not allow it",
            "EstimatedDOPIsOne" => "the server allows only one thread",
            "NoParallelFastForwardCursor" | "NoParallelDynamicCursor" | "NoParallelCreateIndexInNonEnterpriseEdition" => {
                "this kind of statement does not support it"
            }
            other => other,
        };
        let severity = if s.serial_reason == "EstimatedDOPIsOne" { Info } else { Warning };
        add(severity, "Runs on one thread", format!("An expensive query without parallelism: {why}."));
    }
    // Without a value at compile time the optimizer uses averages.
    let unknown: Vec<&str> = s.parameters.iter().filter(|p| p.compiled.is_none()).map(|p| p.name.as_str()).collect();
    let upper = s.text.to_uppercase();
    if s.cost >= 1.0 && !unknown.is_empty() && !upper.contains("RECOMPILE") {
        add(
            Warning,
            "Values not known",
            format!(
                "SQL Server estimated with averages, because it did not know {} when it made the plan. That is so for local variables; OPTION (RECOMPILE) lets it look.",
                unknown.join(", ")
            ),
        );
    }
    let differs = |p: &&crate::Parameter| p.compiled.is_some() && p.runtime.is_some() && p.compiled != p.runtime;
    let sniffed: Vec<String> = s
        .parameters
        .iter()
        .filter(differs)
        .map(|p| format!("{} was {}, now {}", p.name, p.compiled.as_deref().unwrap_or(""), p.runtime.as_deref().unwrap_or("")))
        .collect();
    if !sniffed.is_empty() {
        add(
            Info,
            "Plan made for other values",
            format!("The plan was made for other parameters than it ran with: {}.", sniffed.join("; ")),
        );
    }
    if s.nodes.iter().any(|n| n.object.as_ref().is_some_and(|o| o.table.starts_with('@') && !o.table.starts_with("@@"))) && expensive {
        add(Warning, "Table variable", "Table variables have no statistics, so row counts are guesses. A temp table has them.".into());
    }
    out
}

fn node(s: &Statement, i: usize) -> Vec<Finding> {
    use Severity::{Critical, Info, Warning};
    let n = &s.nodes[i];
    let mut out = vec![];
    let mut add = |severity, title: &str, text: String| out.push(finding(severity, title, text));
    let actual = n.actual.as_ref();
    let ran = actual.is_none_or(|a| a.executions > 0.0);
    let statement_ms = s.time.map_or(0.0, |t| t.elapsed);

    if n.logical == "Eager Spool" && n.physical.contains("Index") {
        add(
            Critical,
            "Builds an index every time",
            "SQL Server makes a temporary index while the query runs, because there is none that fits. A permanent one saves that.".into(),
        );
    }
    if let Some((estimated, rows, factor)) = misestimate(s, i) {
        let severity = if factor >= 100.0 { Critical } else { Warning };
        let direction = if rows > estimated { "more" } else { "fewer" };
        add(
            severity,
            "Wrong row estimate",
            format!("Expected {}, got {}: {} times {direction}.", times(estimated, "row"), count(rows), count(factor.round())),
        );
    }
    // Say it where it begins, not at everything above.
    if !n.children.iter().any(|c| skew(&s.nodes[*c]).is_some())
        && let Some(text) = skew(n)
    {
        add(Warning, "Uneven threads", text);
    }
    let scan = n.physical.contains("Scan") && !n.physical.contains("Constant") && n.object.is_some();
    if scan && ran && !n.predicate.is_empty() {
        let read = actual.map_or(n.estimated_read.or(n.table_rows), |a| Some(a.rows_read).filter(|r| *r > 0.0)).unwrap_or(0.0);
        let kept = actual.map_or(n.estimated_rows, |a| a.rows);
        // Small tables and short moments are not worth a word.
        let matters = read >= 10_000.0 && (actual.is_none() || statement_ms == 0.0 || n.share >= 0.1);
        if matters {
            let amount = format!("Reads {} to keep {}.", times(read, "row"), count(kept));
            match unsearchable(&n.predicate) {
                Some(why) => add(Warning, "Condition cannot use an index", format!("{amount} {why}")),
                None if read >= kept.max(1.0) * 10.0 => {
                    let severity = if actual.is_some() && n.share >= 0.9 { Critical } else { Warning };
                    add(
                        severity,
                        "Reads far more than it needs",
                        format!("{amount} An index on the columns of the condition would find them directly."),
                    );
                }
                None => {}
            }
        }
    }
    let lookups = actual.map_or(n.estimated_total(), |a| a.executions);
    if n.physical.contains("Lookup") && lookups >= 10_000.0 && (statement_ms == 0.0 || n.share >= 0.1) {
        let severity = if n.share >= 0.5 { Critical } else { Warning };
        add(
            severity,
            "Many lookups",
            format!(
                "Goes back to the table {} for columns that the index lacks. INCLUDE those columns in the index.",
                times(lookups, "time")
            ),
        );
    }
    if n.many_to_many && n.physical == "Merge Join" {
        add(
            Info,
            "Merge with duplicates on both sides",
            "Neither side is known to be unique, so rows go through a worktable. A unique index or DISTINCT on one side avoids that."
                .into(),
        );
    }
    if n.logical == "Lazy Spool" && !n.physical.contains("Index") {
        let (rebinds, rewinds) = actual.map_or((n.estimated_rebinds, n.estimated_rewinds), |a| (a.rebinds, a.rewinds));
        if rebinds > 100.0 && rewinds < rebinds * 5.0 {
            let severity = if rewinds < rebinds { Critical } else { Warning };
            add(
                severity,
                "Cache that does not help",
                format!("The spool kept rows for reuse {}, but was asked again only {}.", times(rebinds, "time"), times(rewinds, "time")),
            );
        }
    }
    if n.physical == "Row Count Spool" && actual.map_or(n.estimated_rewinds, |a| a.rewinds) > 10_000.0 {
        add(
            Warning,
            "NOT IN with NULLs",
            "This usually comes from NOT IN on a column that may be NULL. NOT EXISTS, or a column that is NOT NULL, avoids it.".into(),
        );
    }
    if n.is_loop()
        && !n.adaptive
        && let Some(inner) = n.children.get(1).and_then(|c| first_with_counters(&s.nodes, *c))
        && inner.executions > 100_000.0
    {
        let severity = if inner.executions > 1_000_000.0 { Critical } else { Warning };
        add(
            severity,
            "Loop runs very often",
            format!("The lower side ran {}. A hash or merge join is usually better for that many rows.", times(inner.executions, "time")),
        );
    }
    if n.body == "TableValuedFunction" && n.object.as_ref().is_some_and(|o| !o.schema.eq_ignore_ascii_case("sys")) {
        add(Warning, "Function returns a table", "SQL Server cannot see into a function with several statements, so its row count is a guess. An inline function (RETURNS TABLE AS RETURN) has no such limit.".into());
    }
    if n.mismatched {
        add(Warning, "Types do not match", "A column is compared with a value of another type, so SQL Server works out the range while running. Use the type of the column.".into());
    }
    out
}

fn first_with_counters(nodes: &[Node], mut i: usize) -> Option<&Actual> {
    loop {
        if let Some(a) = nodes[i].actual.as_ref().filter(|a| a.executions > 0.0) {
            return Some(a);
        }
        i = *nodes[i].children.first()?;
    }
}

/// Estimated rows, actual rows and how far apart they are, if that is far
/// enough to have led to a bad choice, and if the error begins here.
fn misestimate(s: &Statement, i: usize) -> Option<(f64, f64, f64)> {
    let below = |c: &usize| {
        // A Compute Scalar counts nothing, so look below it.
        let mut c = *c;
        while s.nodes[c].actual.is_none() {
            c = *s.nodes[c].children.first()?;
        }
        difference(s, c)
    };
    let here = difference(s, i)?;
    (!s.nodes[i].children.iter().any(|c| below(c).is_some())).then_some(here)
}

fn difference(s: &Statement, i: usize) -> Option<(f64, f64, f64)> {
    let n = &s.nodes[i];
    let a = n.actual.as_ref().filter(|a| a.executions > 0.0)?;
    // A lookup is always one row, exchanges repeat what is below them, and two
    // stop early on purpose. The one for hash tables, up to SQL Server 2012, never
    // says how many rows it had, and what changes a table need not pass them on.
    let expected_to_differ = n.physical.contains("Lookup")
        || n.is_exchange()
        || matches!(n.physical.as_str(), "Row Count Spool" | "Top" | "Batch Hash Table Build")
        || matches!(n.logical.as_str(), "Insert" | "Update" | "Delete" | "Merge");
    if expected_to_differ || n.estimated_rows <= 0.0 {
        return None;
    }
    // The estimate is for one execution.
    let estimated = n.estimated_rows * s.runs(i);
    // Rows that every thread got are counted once for each of them.
    let copies =
        s.sources(i).find(|n| n.broadcast).and_then(|n| n.actual.as_ref()).map_or(1, |a| a.threads.iter().filter(|t| t.id > 0).count());
    let rows = a.rows / copies.max(1) as f64;
    // What a bitmap takes away is only known when it runs, so fewer is no surprise.
    if rows < estimated && s.sources(i).any(|n| n.predicate.contains("PROBE(")) {
        return None;
    }
    let factor = estimated.max(rows) / estimated.min(rows).max(1.0);
    // Few rows are never a problem, whatever the factor.
    (factor >= 10.0 && estimated.max(rows) >= 1_000.0).then_some((estimated, rows, factor))
}

fn skew(n: &Node) -> Option<String> {
    let a = n.actual.as_ref().filter(|_| n.parallel)?;
    let workers: Vec<_> = a.threads.iter().filter(|t| t.id > 0).collect();
    let total: f64 = workers.iter().map(|t| t.rows).sum();
    if workers.len() < 2 || total < workers.len() as f64 * 1000.0 {
        return None;
    }
    // A sort in batch mode hands everything to one thread by design.
    if n.batch_mode && n.physical == "Sort" {
        return None;
    }
    let most = workers.iter().max_by(|a, b| a.rows.total_cmp(&b.rows))?;
    let part = most.rows / total;
    // With two threads 60 to 40 is normal.
    let limit = if workers.len() == 2 { 0.8 } else { 0.5 };
    (part >= limit).then(|| {
        format!(
            "Thread {} had {:.0}% of the rows ({} of {}), so the other {} did little.",
            most.id,
            part * 100.0,
            count(most.rows),
            count(total),
            workers.len() - 1
        )
    })
}

/// Why an index cannot be searched for a condition, if that is so.
fn unsearchable(predicate: &str) -> Option<&'static str> {
    if predicate.contains("CONVERT_IMPLICIT(")
        && predicate.split("CONVERT_IMPLICIT(").skip(1).any(|p| p.split(')').next().unwrap_or("").contains("].["))
    {
        return Some("The type of the column differs from the value it is compared with. Give the value the type of the column.");
    }
    if predicate.contains(" like N'%") || predicate.contains(" like '%") {
        return Some("A pattern that starts with % can be anywhere in the text, so every row has to be read.");
    }
    const FUNCTIONS: &[&str] = &[
        "datepart(",
        "datediff(",
        "dateadd(",
        "isnull(",
        "coalesce(",
        "upper(",
        "lower(",
        "ltrim(",
        "rtrim(",
        "trim(",
        "substring(",
        "left(",
        "right(",
        "replace(",
        "len(",
        "abs(",
        "CONVERT(",
    ];
    let lower = predicate.to_lowercase();
    let around_a_column = |f: &&&str| {
        let f = f.to_lowercase();
        lower.match_indices(&f).any(|(i, _)| {
            // Not CONVERT_IMPLICIT, and a column directly inside.
            let inside = &lower[i + f.len()..];
            inside[..inside.find(')').unwrap_or(inside.len())].contains("].[")
        })
    };
    if FUNCTIONS.iter().any(|f| around_a_column(&f)) {
        return Some("The column is inside a function. Compare the column itself, for example with a range of dates.");
    }
    None
}
