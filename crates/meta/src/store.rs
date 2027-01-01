//! What Query Store remembers: which queries took how long, and with which plans.

use crate::rows::{Row, Table};
use crate::server::Server;
use results::{Column, ResultSet, Storage, Type};
use std::sync::Arc;
use tds::Error;

/// Whether a database keeps such a record.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum StoreState {
    /// The server is older than SQL Server 2016.
    #[default]
    Unknown,
    Off,
    On,
    /// It has a record and adds nothing to it, for example because it is full.
    ReadOnly,
}

/// A query with all its runs in a period. Times are in milliseconds.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct TopQuery {
    pub id: i64,
    /// The beginning of its text, on one line.
    pub text: String,
    /// The procedure, function or trigger it is in.
    pub module: String,
    pub runs: i64,
    pub total: f64,
    /// Percent of the time of all queries in the period, also of those not in the list.
    pub share: f64,
    pub average: f64,
    pub longest: f64,
    pub cpu: f64,
    /// Pages of 8 kB, on average.
    pub reads: f64,
    pub rows: f64,
    pub plans: i64,
    pub last_run: String,
    /// How many queries there were in the period. The list stops at 500.
    pub of: i64,
}

/// One of the plans of a query.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct StoredPlan {
    pub id: i64,
    pub runs: i64,
    pub average: f64,
    /// Somebody has told the server to always use this one.
    pub forced: bool,
    /// Showplan XML.
    pub text: String,
}

impl Server {
    /// The queries that took the most time altogether in the last hours.
    pub async fn top_queries(&self, database: &str, hours: u32) -> Result<(StoreState, Vec<TopQuery>), Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query(STATE).await?;
        let state = match t.first().and_then(Table::first).map(|r| r.number("state")) {
            Some(1) => StoreState::ReadOnly,
            Some(2) => StoreState::On,
            Some(_) => StoreState::Off,
            None => StoreState::Unknown,
        };
        if matches!(state, StoreState::Unknown | StoreState::Off) {
            return Ok((state, vec![]));
        }
        let t = lease.query(&TOP.replace("$hours", &hours.to_string())).await?;
        Ok((state, t.first().map(|t| t.rows().map(top_query).collect()).unwrap_or_default()))
    }

    /// The whole text of a query. `None` if it is not remembered any more.
    pub async fn stored_text(&self, database: &str, query: i64) -> Result<Option<String>, Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query(&TEXT.replace("$query", &query.to_string())).await?;
        Ok(t.first().and_then(Table::first).and_then(|r| r.maybe("text")))
    }

    /// The plans of a query in a period, the slowest first.
    pub async fn stored_plans(&self, database: &str, query: i64, hours: u32) -> Result<Vec<StoredPlan>, Error> {
        let mut lease = self.lease(database).await?;
        let t = lease.query(&PLANS.replace("$query", &query.to_string()).replace("$hours", &hours.to_string())).await?;
        let one = |r: Row<'_>| StoredPlan {
            id: r.number("plan_id"),
            runs: r.number("runs"),
            average: decimal(r, "average"),
            forced: r.flag("is_forced_plan"),
            text: r.text("query_plan"),
        };
        Ok(t.first().map(|t| t.rows().map(one).filter(|p| !p.text.is_empty()).collect()).unwrap_or_default())
    }
}

fn decimal(r: Row<'_>, name: &str) -> f64 {
    r.maybe(name).and_then(|t| t.parse().ok()).unwrap_or(0.0)
}

fn top_query(r: Row<'_>) -> TopQuery {
    TopQuery {
        id: r.number("query_id"),
        text: without_parameters(&r.text("text")).split_whitespace().collect::<Vec<_>>().join(" "),
        module: r.text("module"),
        runs: r.number("runs"),
        total: decimal(r, "total"),
        share: decimal(r, "share"),
        average: decimal(r, "average"),
        longest: decimal(r, "longest"),
        cpu: decimal(r, "cpu"),
        reads: decimal(r, "reads"),
        rows: decimal(r, "result_rows"),
        plans: r.number("plans"),
        last_run: r.text("last_run"),
        of: r.number("all_queries"),
    }
}

/// `(@1 int, @2 decimal(5,2))SELECT ...` without what is in front.
fn without_parameters(text: &str) -> &str {
    if !text.starts_with("(@") {
        return text;
    }
    let mut open = 0;
    for (i, c) in text.char_indices() {
        match c {
            '(' => open += 1,
            ')' if open == 1 => return &text[i + 1..],
            ')' => open -= 1,
            _ => {}
        }
    }
    text
}

/// Queries as rows for a grid, in the same order.
pub fn query_rows(queries: &[TopQuery]) -> Arc<ResultSet> {
    const COLUMNS: &[(&str, Type)] = &[
        ("Total ms", Type::Float),
        ("Share %", Type::Float),
        ("Runs", Type::Integer),
        ("Average ms", Type::Float),
        ("Longest ms", Type::Float),
        ("CPU ms", Type::Float),
        ("Reads", Type::Float),
        ("Rows", Type::Float),
        ("Plans", Type::Integer),
        ("Query", Type::Text),
        ("In", Type::Text),
        ("Last run", Type::Text),
    ];
    let columns = COLUMNS.iter().map(|(n, ty)| Column { name: (*n).into(), type_name: String::new(), ty: *ty, nullable: true });
    let (set, mut w) = ResultSet::new(columns.collect(), Arc::new(Storage::new(64 << 20)));
    // More places would only pretend to be exact.
    let short = |n: f64| if n.abs() >= 100.0 { n.round() } else { (n * 100.0).round() / 100.0 };
    for q in queries {
        w.f64(0, short(q.total));
        // Among thousands of queries, even the first ones may have less than a tenth.
        w.f64(1, short(q.share));
        w.i64(2, q.runs);
        w.f64(3, short(q.average));
        w.f64(4, short(q.longest));
        w.f64(5, short(q.cpu));
        w.f64(6, short(q.reads));
        w.f64(7, short(q.rows));
        w.i64(8, q.plans);
        w.str(9, &q.text);
        if q.module.is_empty() {
            w.null(10)
        } else {
            w.str(10, &q.module)
        }
        w.str(11, &q.last_run);
        // Far too little for the disk.
        let _ = w.end_row();
    }
    drop(w);
    set
}

/// No row at all on a server that does not know it.
const STATE: &str =
    "{?database_query_store_options|SELECT actual_state AS state FROM sys.database_query_store_options|SELECT 0 AS state WHERE 1 = 0};";

/// What Query Store does for itself is left out. Averages are weighted by runs.
const TOP: &str = "\
WITH s AS (SELECT p.query_id, SUM(r.count_executions) AS runs, SUM(r.avg_duration * r.count_executions) / 1000.0 AS total, \
        MAX(r.max_duration) / 1000.0 AS longest, SUM(r.avg_cpu_time * r.count_executions) / 1000.0 AS cpu, \
        SUM(r.avg_logical_io_reads * r.count_executions) AS reads, SUM(r.avg_rowcount * r.count_executions) AS result_rows, \
        COUNT(DISTINCT p.plan_id) AS plans, MAX(r.last_execution_time) AS last_run \
    FROM sys.query_store_runtime_stats r JOIN sys.query_store_plan p ON p.plan_id = r.plan_id \
    WHERE r.last_execution_time >= DATEADD(hour, -$hours, SYSDATETIMEOFFSET()) GROUP BY p.query_id)
SELECT TOP (500) s.query_id, LEFT(t.query_sql_text, 2000) AS text, \
    ISNULL(OBJECT_SCHEMA_NAME(NULLIF(q.object_id, 0)) + '.' + OBJECT_NAME(NULLIF(q.object_id, 0)), '') AS module, s.runs, s.total, \
    s.total / NULLIF(s.runs, 0) AS average, s.longest, s.cpu / NULLIF(s.runs, 0) AS cpu, s.reads / NULLIF(s.runs, 0) AS reads, \
    s.result_rows / NULLIF(s.runs, 0) AS result_rows, s.plans, \
    CONVERT(char(19), SWITCHOFFSET(s.last_run, DATENAME(TzOffset, SYSDATETIMEOFFSET())), 120) AS last_run, \
    ISNULL(s.total * 100.0 / NULLIF(SUM(s.total) OVER (), 0), 0) AS share, COUNT(*) OVER () AS all_queries
FROM s JOIN sys.query_store_query q ON q.query_id = s.query_id JOIN sys.query_store_query_text t ON t.query_text_id = q.query_text_id
WHERE q.is_internal_query = 0 ORDER BY s.total DESC;";

const TEXT: &str = "SELECT t.query_sql_text AS text FROM sys.query_store_query q \
    JOIN sys.query_store_query_text t ON t.query_text_id = q.query_text_id WHERE q.query_id = $query;";

const PLANS: &str = "\
SELECT TOP (20) p.plan_id, p.is_forced_plan, s.runs, s.average, p.query_plan FROM sys.query_store_plan p JOIN \
    (SELECT r.plan_id, SUM(r.count_executions) AS runs, SUM(r.avg_duration * r.count_executions) / 1000.0 / NULLIF(SUM(r.count_executions), 0) AS average \
     FROM sys.query_store_runtime_stats r WHERE r.last_execution_time >= DATEADD(hour, -$hours, SYSDATETIMEOFFSET()) GROUP BY r.plan_id) s ON s.plan_id = p.plan_id
WHERE p.query_id = $query ORDER BY s.average DESC;";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_in_front_are_left_out() {
        assert_eq!(without_parameters("(@1 tinyint,@2 decimal(5,2))SELECT (1)"), "SELECT (1)");
        for same in ["SELECT 1", "(SELECT 1)", "(@1 int", ""] {
            assert_eq!(without_parameters(same), same);
        }
    }

    #[test]
    fn small_shares_are_not_rounded_away() {
        let q = |total: f64, share: f64| TopQuery {
            total,
            share,
            runs: 2,
            average: total / 2.0,
            text: "SELECT 1".into(),
            ..Default::default()
        };
        let rows = query_rows(&[q(750.0, 74.996), q(250.0, 0.0312), q(0.0, 0.0)]);
        let cell = |r, c| rows.full_text(r, c).unwrap().unwrap_or_default();
        assert_eq!([cell(0, 1), cell(1, 1), cell(2, 1), cell(0, 3)], ["75", "0.03", "0", "375"]);
    }
}
