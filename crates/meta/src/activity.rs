//! Who is connected to a server, what they are doing, and who waits for whom.

use crate::rows::{Row, Table};
use crate::server::Server;
use results::{Column, ResultSet, Storage, Type};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tds::Error;

/// A connection of somebody, without those of SQL Server itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub id: i32,
    /// When it connected. Numbers are used again, so both together say which
    /// session it is.
    pub since: String,
    /// The session it waits for, 0 for none. Below 0 it is no session: see
    /// [`Session::waits_for`].
    pub blocked_by: i32,
    /// How many wait for it, also through others.
    pub blocks: usize,
    /// `running`, `suspended`, `sleeping` and so on.
    pub status: String,
    pub user: String,
    pub program: String,
    pub computer: String,
    pub database: String,
    /// Such as `SELECT` or `KILLED/ROLLBACK`. Empty when it does nothing.
    pub command: String,
    pub wait: String,
    pub resource: String,
    /// Of the request that runs now.
    pub elapsed_ms: Option<i64>,
    pub open_transactions: i64,
    pub cpu_ms: i64,
    pub reads: i64,
    pub writes: i64,
    /// The beginning of the statement that runs, or that ran last.
    pub statement: String,
}

impl Session {
    pub fn is_active(&self) -> bool {
        self.elapsed_ms.is_some() || self.blocks > 0
    }

    /// The session or whatever else it waits for.
    pub fn waits_for(&self) -> Option<String> {
        Some(match self.blocked_by {
            0 => return None,
            -2 => "an abandoned distributed transaction".into(),
            -3 => "a transaction that is being recovered".into(),
            -5 | -4 => "a latch of an unknown owner".into(),
            n => n.to_string(),
        })
    }

    /// `anna, Report on PC-7`, without what is not known.
    pub fn who(&self) -> String {
        let place = match (self.program.as_str(), self.computer.as_str()) {
            ("", "") => String::new(),
            (p, "") => format!(", {p}"),
            ("", c) => format!(", on {c}"),
            (p, c) => format!(", {p} on {c}"),
        };
        format!("{}{place}", self.user)
    }
}

/// What a server was doing at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    /// Those that others wait for come first, each followed by who waits for it.
    pub sessions: Vec<Session>,
    /// Without this right the server shows only one's own.
    pub sees_all: bool,
    pub may_end: bool,
}

/// More about one session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionText {
    /// The whole batch or module. The server writes `@1` for the values of a
    /// simple statement.
    pub text: String,
    /// What the program sent, if that is something else: the values, or the call
    /// of a procedure. From SQL Server 2016 on.
    pub sent: Option<String>,
    /// The statement in it that runs now, if one does.
    pub statement: Option<std::ops::Range<usize>>,
    /// More than this was sent, and is not here.
    pub cut: bool,
    /// Since when its oldest transaction is open.
    pub transaction_since: Option<String>,
}

impl Server {
    pub async fn activity(&self) -> Result<Activity, Error> {
        let mut lease = self.lease(&self.options().database).await?;
        let rights = lease.query(RIGHTS).await?;
        let (sees_all, may_end) = {
            let r = rights.first().and_then(Table::first);
            r.map(|r| (r.flag("sees_all"), r.flag("may_end"))).unwrap_or_default()
        };
        drop(rights);
        // What says the text is refused without the right, even for one's own.
        let (texts, join) = if sees_all { (TEXT, TEXT_FROM) } else { ("N''", "") };
        let t = lease.query(&SESSIONS.replace("$text", texts).replace("$from", join)).await?;
        let sessions = t.first().map(|t| t.rows().map(session).collect()).unwrap_or_default();
        Ok(Activity { sessions: ordered(sessions), sees_all, may_end })
    }

    /// The SQL of a session. `None` when it is gone.
    pub async fn session_text(&self, s: &Session) -> Result<Option<SessionText>, Error> {
        let mut lease = self.lease(&self.options().database).await?;
        let t = lease.query(&ONE.replace("$which", &which(s))).await?;
        let Some(r) = t.first().and_then(Table::first) else { return Ok(None) };
        let text = r.text("text");
        // The server counts bytes of UTF-16.
        let place = |n: i64| byte_of(&text, usize::try_from(n / 2).unwrap_or(0));
        let (from, to) = (r.number("starts"), r.number("ends"));
        let statement = r.flag("runs").then(|| place(from)..if to < 0 { text.len() } else { place(to + 2) });
        let statement = statement.filter(|s| s.start < s.end && *s != (0..text.len()));
        let sent = r.maybe("sent").filter(|s| !s.trim().is_empty() && s.trim() != text.trim());
        Ok(Some(SessionText { statement, sent, cut: r.flag("cut"), transaction_since: r.maybe("transaction_since"), text }))
    }

    /// The plan of what a session runs now, with the rows counted so far. `None`
    /// when it runs nothing that has a plan, or the server is older than 2016.
    pub async fn live_plan(&self, s: &Session) -> Result<Option<String>, Error> {
        self.live_plan_where(&which(s)).await
    }

    /// The same for one of our own sessions, which is there for sure.
    pub async fn live_plan_of(&self, number: i32) -> Result<Option<String>, Error> {
        self.live_plan_where(&format!("s.session_id = {number}")).await
    }

    async fn live_plan_where(&self, which: &str) -> Result<Option<String>, Error> {
        let mut lease = self.lease(&self.options().database).await?;
        let t = lease.query(&LIVE_PLAN.replace("$which", which)).await?;
        Ok(t.first().and_then(Table::first).and_then(|r| r.maybe("query_plan")))
    }

    /// Ends a session. Its open transaction is rolled back, which goes on after
    /// this returns. If the number belongs to somebody else by now, nothing
    /// happens and that is the error.
    pub async fn end_session(&self, s: &Session) -> Result<(), Error> {
        let mut lease = self.lease(&self.options().database).await?;
        let sql = format!(
            "IF NOT EXISTS (SELECT 1 FROM sys.dm_exec_sessions s WHERE {}) THROW 50000, 'Session {} is not there any more. Nothing was ended.', 1; KILL {};",
            which(s),
            s.id,
            s.id
        );
        lease.query(&sql).await.map(|_| ())
    }
}

/// The condition for exactly this session.
fn which(s: &Session) -> String {
    // Only digits and signs can be in it, wherever it came from.
    let since: String = s.since.chars().filter(|c| c.is_ascii_digit() || "-: .".contains(*c)).collect();
    format!("s.session_id = {} AND s.login_time = CONVERT(datetime, '{since}', 121)", s.id)
}

/// Where the n-th unit of UTF-16 is.
fn byte_of(text: &str, n: usize) -> usize {
    let mut units = 0;
    text.char_indices()
        .find(|(_, c)| {
            let here = units >= n;
            units += c.len_utf16();
            here
        })
        .map_or(text.len(), |c| c.0)
}

fn session(r: Row<'_>) -> Session {
    let id = r.number("session_id") as i32;
    let blocked_by = r.number("blocked_by") as i32;
    Session {
        id,
        since: r.text("since"),
        // The threads of one query also wait for each other.
        blocked_by: if blocked_by == id { 0 } else { blocked_by },
        blocks: 0,
        status: r.text("status"),
        user: r.text("login_name"),
        program: r.text("program_name").trim().into(),
        computer: r.text("host_name"),
        database: r.text("database_name"),
        command: r.text("command"),
        wait: r.text("wait_type"),
        resource: r.text("wait_resource").trim().into(),
        elapsed_ms: r.maybe("elapsed_ms").and_then(|t| t.parse().ok()),
        open_transactions: r.number("open_transactions"),
        cpu_ms: r.number("cpu_ms"),
        reads: r.number("reads"),
        writes: r.number("writes"),
        statement: r.text("statement").split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

/// Whoever holds up others first, followed by those who wait for them; then what
/// runs, the longest first; then the rest.
fn ordered(mut all: Vec<Session>) -> Vec<Session> {
    let at: HashMap<i32, usize> = all.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    let mut waiting: Vec<Vec<usize>> = vec![vec![]; all.len()];
    for (i, s) in all.iter().enumerate() {
        if let Some(by) = at.get(&s.blocked_by) {
            waiting[*by].push(i);
        }
    }
    // Everybody behind one, in the order they wait. Two that wait for each other
    // are a deadlock, which the server ends soon; until then nobody counts twice.
    let behind = |first: usize| {
        let (mut seen, mut out, mut next) = (HashSet::from([first]), vec![], waiting[first].iter().rev().copied().collect::<Vec<_>>());
        while let Some(i) = next.pop() {
            if seen.insert(i) {
                out.push(i);
                next.extend(waiting[i].iter().rev());
            }
        }
        out
    };
    let chains: Vec<Vec<usize>> = (0..all.len()).map(behind).collect();
    for (s, c) in all.iter_mut().zip(&chains) {
        s.blocks = c.len();
    }
    let mut order: Vec<usize> = (0..all.len()).collect();
    let free = |i: usize| !at.contains_key(&all[i].blocked_by);
    order.sort_by_key(|i| {
        let s = &all[*i];
        // Waiting for nobody we know comes before those in a circle.
        (std::cmp::Reverse(s.blocks > 0 && free(*i)), std::cmp::Reverse(s.blocks), s.elapsed_ms.is_none(), -s.elapsed_ms.unwrap_or(0), s.id)
    });
    let (mut done, mut out) = (HashSet::new(), Vec::with_capacity(all.len()));
    for i in order {
        for i in std::iter::once(i).chain(chains[i].iter().copied()) {
            if done.insert(i) {
                out.push(all[i].clone());
            }
        }
    }
    out
}

/// Which sessions to show.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Show {
    All,
    /// What runs, waits, holds up others or has an open transaction.
    #[default]
    Busy,
    /// Only who waits, and for whom.
    Blocked,
}

impl Activity {
    pub fn shown(&self, show: Show) -> Vec<Session> {
        let wanted = |s: &&Session| match show {
            Show::All => true,
            Show::Busy => s.is_active() || s.open_transactions > 0,
            Show::Blocked => s.blocks > 0 || s.blocked_by != 0,
        };
        self.sessions.iter().filter(wanted).cloned().collect()
    }

    /// Whoever holds up others and waits for nobody.
    pub fn blockers(&self) -> impl Iterator<Item = &Session> {
        self.sessions.iter().filter(|s| s.blocks > 0 && s.blocked_by == 0)
    }
}

/// Sessions as rows for a grid, in the same order.
pub fn session_rows(sessions: &[Session]) -> Arc<ResultSet> {
    const COLUMNS: &[(&str, Type)] = &[
        ("Session", Type::Integer),
        ("Waits for", Type::Text),
        ("Holds up", Type::Integer),
        ("Status", Type::Text),
        ("Seconds", Type::Float),
        ("Statement", Type::Text),
        ("User", Type::Text),
        ("Database", Type::Text),
        ("Wait", Type::Text),
        ("Resource", Type::Text),
        ("Transactions", Type::Integer),
        ("Program", Type::Text),
        ("Computer", Type::Text),
        ("CPU ms", Type::Integer),
        ("Reads", Type::Integer),
        ("Writes", Type::Integer),
        ("Connected", Type::Text),
    ];
    let columns = COLUMNS.iter().map(|(n, ty)| Column { name: (*n).into(), type_name: String::new(), ty: *ty, nullable: true });
    let (set, mut w) = ResultSet::new(columns.collect(), Arc::new(Storage::new(64 << 20)));
    for s in sessions {
        let number = |w: &mut results::Writer, c, n: i64| if n == 0 { w.null(c) } else { w.i64(c, n) };
        let text = |w: &mut results::Writer, c, t: &str| if t.is_empty() { w.null(c) } else { w.str(c, t) };
        w.i64(0, s.id.into());
        text(&mut w, 1, &s.waits_for().unwrap_or_default());
        number(&mut w, 2, s.blocks as i64);
        // While it is rolled back, the command says more.
        text(&mut w, 3, if s.command == "KILLED/ROLLBACK" { "rolling back" } else { &s.status });
        match s.elapsed_ms {
            Some(ms) => w.f64(4, ms as f64 / 1000.0),
            None => w.null(4),
        }
        text(&mut w, 5, &s.statement);
        text(&mut w, 6, &s.user);
        text(&mut w, 7, &s.database);
        text(&mut w, 8, &s.wait);
        text(&mut w, 9, &s.resource);
        number(&mut w, 10, s.open_transactions);
        text(&mut w, 11, &s.program);
        text(&mut w, 12, &s.computer);
        w.i64(13, s.cpu_ms);
        w.i64(14, s.reads);
        w.i64(15, s.writes);
        text(&mut w, 16, s.since.split('.').next().unwrap_or(""));
        // Far too little for the disk.
        let _ = w.end_row();
    }
    drop(w);
    set
}

/// A right that a server does not know is NULL.
const RIGHTS: &str = "SELECT CASE WHEN HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW SERVER STATE') = 1 \
    OR HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW SERVER PERFORMANCE STATE') = 1 THEN 1 ELSE 0 END AS sees_all, \
    ISNULL(HAS_PERMS_BY_NAME(NULL, NULL, 'ALTER ANY CONNECTION'), 0) AS may_end;";

/// Only the beginning: the list is read every few seconds.
const TEXT: &str = "SUBSTRING(t.text, ISNULL(r.statement_start_offset, 0) / 2 + 1, \
    CASE WHEN r.statement_end_offset > 0 AND (r.statement_end_offset - r.statement_start_offset) / 2 < 400 \
    THEN (r.statement_end_offset - r.statement_start_offset) / 2 + 1 ELSE 400 END)";
const TEXT_FROM: &str = "OUTER APPLY (SELECT TOP 1 c.most_recent_sql_handle FROM sys.dm_exec_connections c \
    WHERE c.session_id = s.session_id ORDER BY c.connect_time) c \
    OUTER APPLY sys.dm_exec_sql_text(ISNULL(r.sql_handle, c.most_recent_sql_handle)) t";

/// Every session of a user but this one, with the request that matters most if
/// it has several. One that is still signing in has no name yet.
const SESSIONS: &str = "\
SELECT s.session_id, CONVERT(char(23), s.login_time, 121) AS since, ISNULL(r.status, s.status) AS status, s.login_name, s.host_name, s.program_name, \
    DB_NAME(ISNULL(r.database_id, s.database_id)) AS database_name, s.open_transaction_count AS open_transactions, \
    r.blocking_session_id AS blocked_by, r.command, r.wait_type, r.wait_resource, r.total_elapsed_time AS elapsed_ms, \
    s.cpu_time + ISNULL(r.cpu_time, 0) AS cpu_ms, s.logical_reads + ISNULL(r.logical_reads, 0) AS reads, s.writes + ISNULL(r.writes, 0) AS writes, \
    $text AS statement
FROM sys.dm_exec_sessions s
OUTER APPLY (SELECT TOP 1 * FROM sys.dm_exec_requests q WHERE q.session_id = s.session_id \
    ORDER BY CASE WHEN q.blocking_session_id <> 0 THEN 0 ELSE 1 END, q.start_time) r
$from
WHERE s.is_user_process = 1 AND s.session_id <> @@SPID AND s.login_name <> '';";

const LIVE_PLAN: &str = "{?dm_exec_query_statistics_xml|SELECT CONVERT(nvarchar(max), p.query_plan) AS query_plan \
    FROM sys.dm_exec_sessions s CROSS APPLY sys.dm_exec_query_statistics_xml(s.session_id) p WHERE $which AND p.query_plan IS NOT NULL|\
    SELECT CONVERT(nvarchar(max), NULL) AS query_plan};";

/// Millions of characters would only make the window slow.
const ONE: &str = "\
SELECT LEFT(t.text, 1000000) AS text, {?dm_exec_input_buffer|(SELECT LEFT(i.event_info, 10000) FROM sys.dm_exec_input_buffer(s.session_id, NULL) i)|NULL} AS sent, CASE WHEN LEN(t.text) > 1000000 THEN 1 ELSE 0 END AS cut, \
    CASE WHEN r.session_id IS NULL THEN 0 ELSE 1 END AS runs, ISNULL(r.statement_start_offset, 0) AS starts, ISNULL(r.statement_end_offset, -1) AS ends, \
    (SELECT CONVERT(char(19), MIN(a.transaction_begin_time), 120) FROM sys.dm_tran_session_transactions x \
        JOIN sys.dm_tran_active_transactions a ON a.transaction_id = x.transaction_id \
        WHERE x.session_id = s.session_id AND x.is_user_transaction = 1) AS transaction_since
FROM sys.dm_exec_sessions s
OUTER APPLY (SELECT TOP 1 * FROM sys.dm_exec_requests q WHERE q.session_id = s.session_id \
    ORDER BY CASE WHEN q.blocking_session_id <> 0 THEN 0 ELSE 1 END, q.start_time) r
OUTER APPLY (SELECT TOP 1 c.most_recent_sql_handle FROM sys.dm_exec_connections c WHERE c.session_id = s.session_id ORDER BY c.connect_time) c
OUTER APPLY sys.dm_exec_sql_text(ISNULL(r.sql_handle, c.most_recent_sql_handle)) t
WHERE $which;";

#[cfg(test)]
mod tests {
    use super::*;

    /// Number, whom it waits for, and for how long it has been running.
    fn sessions(all: &[(i32, i32, Option<i64>)]) -> Vec<Session> {
        all.iter().map(|(id, by, ms)| Session { id: *id, blocked_by: *by, elapsed_ms: *ms, ..Default::default() }).collect()
    }
    fn order(all: &[(i32, i32, Option<i64>)]) -> Vec<(i32, usize)> {
        ordered(sessions(all)).iter().map(|s| (s.id, s.blocks)).collect()
    }

    #[test]
    fn whoever_holds_up_others_comes_first() {
        // 60 sleeps with a transaction; 61 and 63 wait for it, 62 waits for 61.
        let all =
            [(50, 0, None), (51, 0, Some(10)), (52, 0, Some(900)), (60, 0, None), (61, 60, Some(5)), (62, 61, Some(4)), (63, 60, Some(3))];
        assert_eq!(order(&all), [(60, 3), (61, 1), (62, 0), (63, 0), (52, 0), (51, 0), (50, 0)]);
        // Whom they wait for may be gone, or no session at all.
        assert_eq!(order(&[(50, 99, Some(1)), (51, -2, Some(2))]), [(51, 0), (50, 0)]);
        assert_eq!(order(&[]), []);
    }

    #[test]
    fn a_deadlock_is_no_endless_circle() {
        assert_eq!(order(&[(1, 2, Some(1)), (2, 1, Some(1)), (3, 1, Some(1))]), [(1, 2), (2, 2), (3, 0)]);
        let long: Vec<(i32, i32, Option<i64>)> = (1..=5_000).map(|i| (i, i - 1, Some(1))).collect();
        let done = order(&long);
        assert_eq!((done.len(), done[0]), (5_000, (1, 4_999)));
    }

    #[test]
    fn sessions_can_be_picked() {
        let mut s = sessions(&[(1, 0, None), (2, 1, Some(5)), (3, 0, Some(5)), (4, 0, None), (5, 0, None)]);
        s[3].open_transactions = 1;
        let a = Activity { sessions: ordered(s), ..Default::default() };
        let ids = |show| a.shown(show).iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!((ids(Show::All), ids(Show::Busy), ids(Show::Blocked)), (vec![1, 2, 3, 4, 5], vec![1, 2, 3, 4], vec![1, 2]));
        assert_eq!(a.blockers().map(|s| s.id).collect::<Vec<_>>(), [1]);
        let rows = session_rows(&a.shown(Show::Blocked));
        let cell = |r, c| rows.full_text(r, c).unwrap();
        assert_eq!((cell(0, 0), cell(0, 1), cell(0, 2)), (Some("1".into()), None, Some("1".into())));
        assert_eq!((cell(1, 0), cell(1, 1), cell(1, 2)), (Some("2".into()), Some("1".into()), None));
    }

    #[test]
    fn places_are_counted_in_utf_16() {
        assert_eq!((byte_of("aé🙂b", 0), byte_of("aé🙂b", 2), byte_of("aé🙂b", 4), byte_of("ab", 9)), (0, 3, 7, 2));
        let s = Session { id: 7, since: "2026-12-27 10:00:00.123'; DROP".into(), ..Default::default() };
        assert_eq!(which(&s), "s.session_id = 7 AND s.login_time = CONVERT(datetime, '2026-12-27 10:00:00.123 ', 121)");
    }
}
