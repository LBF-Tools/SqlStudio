//! Watching what a server is asked, as it happens, with Extended Events.
//!
//! The server keeps the last events in a little memory of its own, and we ask for
//! them again and again. Each has a number, so what was lost can be counted.
//!
//! A trace lives on the server and would outlive us. So it carries the name of the
//! connection it belongs to, and every new one first removes those whose
//! connection is gone.

use crate::rows::{Table, query, quote, text_literal};
use crate::server::Server;
use results::{Column, ResultSet, Storage, Type, Writer};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tds::{Cancel, Connection, Error};

/// The names of all our traces begin with it.
const PREFIX: &str = "MsSqlDevClient trace ";
/// What the server keeps. One reading of it takes 20 to 40 ms.
const KEPT: usize = 1000;
const PAUSE: Duration = Duration::from_secs(1);
/// While so much happens that the next events could push out unread ones.
const HURRY: Duration = Duration::from_millis(100);

/// What to watch. Empty texts mean everything; others only have to be in there.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TraceFilter {
    pub database: String,
    pub application: String,
    pub login: String,
    /// Only queries that took at least so long, in milliseconds.
    pub at_least: u32,
    pub queries: bool,
    /// Errors, and queries that somebody gave up on.
    pub errors: bool,
    pub deadlocks: bool,
}

impl Default for TraceFilter {
    fn default() -> Self {
        Self {
            database: String::new(),
            application: String::new(),
            login: String::new(),
            at_least: 0,
            queries: true,
            errors: true,
            deadlocks: true,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct TraceEvent {
    /// Such as `Batch` or `Error`.
    pub kind: &'static str,
    /// When it was over, by the clock of the server: 100 ns since the year 1.
    pub at: i64,
    pub milliseconds: Option<f64>,
    pub cpu: Option<f64>,
    pub reads: Option<i64>,
    pub writes: Option<i64>,
    pub rows: Option<i64>,
    /// The graph of a deadlock is XML.
    pub sql: String,
    pub message: String,
    pub database: String,
    pub login: String,
    pub program: String,
    pub computer: String,
    pub session: Option<i64>,
}

/// A trace that is running. End it with [`Trace::run`], or it stays on the server
/// until the next one starts.
pub struct Trace {
    c: Connection,
    name: String,
    /// The number of the last event that was read.
    seen: u64,
    /// From UTC to the clock of the server.
    offset: i64,
}

const TICKS: i64 = 10_000_000;

impl Server {
    pub async fn start_trace(&self, f: &TraceFilter) -> Result<Trace, Error> {
        let mut c = Connection::connect(self.options(), &Cancel::default(), |_| {}).await?;
        let t = query(&mut c, &BEFORE.replace("$prefix", PREFIX)).await?;
        let first = t.first().and_then(Table::first).map(|r| (r.text("name"), r.number("minutes")));
        let (name, minutes) = first.ok_or_else(|| Error::Connection("The server did not answer.".into()))?;
        query(&mut c, &create(&name, f)).await?;
        let mut trace = Trace { c, name, seen: 0, offset: minutes * 60 * TICKS };
        if let Err(e) = query(&mut trace.c, &format!("ALTER EVENT SESSION {} ON SERVER STATE = START;", quote(&trace.name))).await {
            trace.remove().await;
            return Err(e);
        }
        Ok(trace)
    }
}

impl Trace {
    /// Passes events on until `stop`, and then removes the trace from the server.
    /// `tell` gets the new events, and how many were lost before them.
    pub async fn run(mut self, stop: Cancel, tell: impl Fn(Vec<TraceEvent>, u64)) -> Result<(), Error> {
        let done = loop {
            let last = stop.is_cancelled();
            let (events, lost) = match self.read().await {
                Ok(e) => e,
                Err(e) => break Err(e),
            };
            let pause = if events.len() + lost as usize > KEPT / 4 { HURRY } else { PAUSE };
            if !events.is_empty() {
                tell(events, lost);
            }
            if last {
                break Ok(());
            }
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                () = stop.cancelled() => {}
            }
        };
        self.remove().await;
        done
    }

    async fn read(&mut self) -> Result<(Vec<TraceEvent>, u64), Error> {
        let t = query(&mut self.c, &READ.replace("$name", &text_literal(&self.name))).await?;
        let Some(xml) = t.first().and_then(Table::first).and_then(|r| r.maybe("events")) else {
            return Err(Error::Connection("Somebody ended the trace on the server.".into()));
        };
        Ok(new_events(&xml, &mut self.seen, self.offset))
    }

    async fn remove(mut self) {
        // If the connection is gone, the next trace does it.
        let _ = query(&mut self.c, &format!("DROP EVENT SESSION {} ON SERVER;", quote(&self.name))).await;
        self.c.close().await;
    }
}

fn create(name: &str, f: &TraceFilter) -> String {
    const WHO: &str = "package0.event_sequence, sqlserver.session_id, sqlserver.database_name, sqlserver.client_app_name, \
        sqlserver.client_hostname, sqlserver.server_principal_name";
    let mut only = "sqlserver.is_system = 0 AND sqlserver.session_id <> @@SPID".to_string();
    for (field, part) in [("database_name", &f.database), ("client_app_name", &f.application), ("server_principal_name", &f.login)] {
        if !part.trim().is_empty() {
            let mut pattern = String::from("%");
            for c in part.trim().chars() {
                match c {
                    '%' | '_' | '[' => pattern.extend(['[', c, ']']),
                    c => pattern.push(c),
                }
            }
            pattern.push('%');
            only += &format!(" AND sqlserver.like_i_sql_unicode_string(sqlserver.{field}, {})", text_literal(&pattern));
        }
    }
    let long = if f.at_least > 0 { format!(" AND duration >= {}", u64::from(f.at_least) * 1000) } else { String::new() };
    let mut events = vec![];
    if f.queries {
        events.push(format!("ADD EVENT sqlserver.sql_batch_completed(ACTION({WHO}) WHERE {only}{long})"));
        events.push(format!("ADD EVENT sqlserver.rpc_completed(ACTION({WHO}) WHERE {only}{long})"));
    }
    if f.errors {
        events.push(format!("ADD EVENT sqlserver.error_reported(ACTION({WHO}, sqlserver.sql_text) WHERE {only} AND severity > 10)"));
        events.push(format!("ADD EVENT sqlserver.attention(ACTION({WHO}, sqlserver.sql_text) WHERE {only})"));
    }
    if f.deadlocks {
        // It belongs to no session, so nothing can be left out.
        events.push("ADD EVENT sqlserver.xml_deadlock_report(ACTION(package0.event_sequence))".into());
    }
    // A session number cannot be a variable there.
    let text = format!(
        "CREATE EVENT SESSION {} ON SERVER {} ADD TARGET package0.ring_buffer(SET max_memory = 2048, max_events_limit = {KEPT}) \
         WITH (MAX_MEMORY = 4 MB, MAX_DISPATCH_LATENCY = 1 SECONDS, EVENT_RETENTION_MODE = ALLOW_SINGLE_EVENT_LOSS, STARTUP_STATE = OFF);",
        quote(name),
        events.join(", ")
    );
    format!("DECLARE @s nvarchar(max) = REPLACE({}, N'@@SPID', @@SPID); EXEC (@s);", text_literal(&text))
}

/// The events after the last one that was seen, and how many are missing.
fn new_events(xml: &str, seen: &mut u64, offset: i64) -> (Vec<TraceEvent>, u64) {
    let (mut out, mut lost) = (vec![], 0);
    for raw in parse(xml) {
        let Some(n) = raw.get("event_sequence").and_then(|n| n.parse::<u64>().ok()).filter(|n| *n > *seen) else { continue };
        lost += n - *seen - 1;
        *seen = n;
        out.push(event(&raw, offset));
    }
    (out, lost)
}

fn event(raw: &Raw, offset: i64) -> TraceEvent {
    let text = |n: &str| raw.get(n).unwrap_or_default().to_string();
    let number = |n: &str| raw.get(n).and_then(|t| t.parse::<i64>().ok());
    let time = |n: &str| number(n).map(|t| t as f64 / 1000.0);
    let kind = match raw.name {
        "sql_batch_completed" => "Batch",
        "rpc_completed" => "Call",
        "error_reported" => "Error",
        "attention" => "Given up",
        "xml_deadlock_report" => "Deadlock",
        _ => "",
    };
    let sql = ["batch_text", "statement", "xml_report", "sql_text"].iter().find_map(|n| raw.get(n)).unwrap_or_default().to_string();
    let message = match kind {
        "Error" => {
            let n = |n: &str| number(n).unwrap_or(0);
            format!("Msg {}, Level {}, State {}: {}", n("error_number"), n("severity"), n("state"), text("message"))
        }
        // For a query that went well there is nothing to say.
        _ => raw.get("result.text").filter(|t| *t != "OK").unwrap_or_default().to_string(),
    };
    TraceEvent {
        kind,
        at: ticks(raw.timestamp).map_or(0, |t| t + offset),
        // What is counted there is how long giving up took.
        milliseconds: time("duration").filter(|_| kind != "Given up"),
        cpu: time("cpu_time"),
        reads: number("logical_reads"),
        writes: number("writes"),
        rows: number("row_count"),
        sql,
        message,
        database: text("database_name"),
        login: text("server_principal_name"),
        program: text("client_app_name"),
        computer: text("client_hostname"),
        session: number("session_id"),
    }
}

/// `2026-12-28T07:41:08.722Z` in 100 ns since the year 1.
fn ticks(t: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    // The year begins in March, so that the extra day comes last.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + d - 1 - 306;
    let part = t.get(20..).map(|r| r.trim_end_matches('Z')).unwrap_or_default();
    let part = format!("{part:0<7}").get(..7)?.parse::<i64>().ok()?;
    Some((((days * 24 + n(11..13)?) * 60 + n(14..16)?) * 60 + n(17..19)?) * TICKS + part)
}

/// An event as the server writes it down.
struct Raw<'a> {
    name: &'a str,
    timestamp: &'a str,
    fields: HashMap<String, Cow<'a, str>>,
}

impl Raw<'_> {
    fn get(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(Cow::as_ref)
    }
}

const CDATA: &str = "<![CDATA[";

/// Where an element ends that begins at `at`, without being fooled by what is
/// quoted in it. `at` is behind its first tag.
fn close(xml: &str, at: usize, name: &str) -> Option<usize> {
    let (open, end) = (format!("<{name}"), format!("</{name}>"));
    let (mut i, mut deep) = (at, 0);
    loop {
        i += xml[i..].find('<')?;
        let rest = &xml[i..];
        if rest.starts_with(CDATA) {
            i += rest.find("]]>")? + 3;
        } else if rest.starts_with(&end) {
            if deep == 0 {
                return Some(i);
            }
            deep -= 1;
            i += end.len();
        } else {
            let gt = rest.find('>')?;
            let same = rest.starts_with(&open) && rest[open.len()..].starts_with([' ', '>', '/']);
            deep += usize::from(same && !rest[..gt].ends_with('/'));
            i += gt + 1;
        }
    }
}

/// The value of an attribute of the tag that starts here.
fn attribute<'a>(tag: &'a str, name: &str) -> &'a str {
    let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
    let key = format!(" {name}=\"");
    tag.find(&key).and_then(|i| tag[i + key.len()..].split('"').next()).unwrap_or_default()
}

/// Everything of the kind in a piece of XML, as the first tag and the inside.
fn elements<'a>(xml: &'a str, name: &'static str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let mut i = 0;
    std::iter::from_fn(move || {
        loop {
            i += xml[i..].find('<')?;
            let rest = &xml[i..];
            if rest.starts_with(CDATA) {
                i += rest.find("]]>")? + 3;
                continue;
            }
            let inside = i + rest.find('>')? + 1;
            let is_it = rest[1..].strip_prefix(name).is_some_and(|r| r.starts_with([' ', '>']));
            if !is_it {
                i = inside;
                continue;
            }
            let end = close(xml, inside, name)?;
            i = end;
            return Some((rest, &xml[inside..end]));
        }
    })
}

/// The text of a value. One that is XML itself stays as it is.
fn value(raw: &str) -> Cow<'_, str> {
    let raw = raw.trim();
    if raw.starts_with('<') && !raw.starts_with(CDATA) {
        return raw.into();
    }
    if !raw.contains(['<', '&']) {
        return raw.into();
    }
    let (mut out, mut rest) = (String::with_capacity(raw.len()), raw);
    let plain = |t: &str| t.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&");
    while let Some(i) = rest.find(CDATA) {
        out += &plain(&rest[..i]);
        rest = &rest[i + CDATA.len()..];
        let end = rest.find("]]>").unwrap_or(rest.len());
        out += &rest[..end];
        rest = rest.get(end + 3..).unwrap_or_default();
    }
    (out + &plain(rest)).into()
}

fn parse(xml: &str) -> impl Iterator<Item = Raw<'_>> {
    elements(xml, "event").map(|(tag, inside)| {
        let mut fields = HashMap::new();
        for (tag, inside) in elements(inside, "data").chain(elements(inside, "action")) {
            let name = attribute(tag, "name");
            if let Some((_, v)) = elements(inside, "value").next() {
                fields.insert(name.to_string(), value(v));
            }
            if let Some((_, v)) = elements(inside, "text").next() {
                fields.insert(format!("{name}.text"), value(v));
            }
        }
        Raw { name: attribute(tag, "name"), timestamp: attribute(tag, "timestamp"), fields }
    })
}

/// Where the events of a trace are collected. Long ones go to the disk.
pub fn trace_rows() -> (Arc<ResultSet>, Writer) {
    const COLUMNS: [(&str, Type); 14] = [
        ("Time", Type::DateTime2 { scale: 3 }),
        // Long enough for "Deadlock", which hardly ever comes first.
        ("What happened", Type::Text),
        ("ms", Type::Float),
        ("SQL", Type::Text),
        ("Message", Type::Text),
        ("Database", Type::Text),
        ("Login", Type::Text),
        ("Program", Type::Text),
        ("CPU ms", Type::Float),
        ("Reads", Type::Integer),
        ("Writes", Type::Integer),
        ("Rows", Type::Integer),
        ("Session", Type::Integer),
        ("Computer", Type::Text),
    ];
    let column = |(n, ty): (&str, Type)| Column { name: n.into(), type_name: String::new(), ty, nullable: true };
    ResultSet::new(COLUMNS.map(column).into(), Arc::new(Storage::new(64 << 20)))
}

/// Which column of these has the SQL.
pub const TRACE_SQL: usize = 3;

/// Adds events and shows them. Fails only when the disk is full.
pub fn write_events(w: &mut Writer, events: &[TraceEvent]) -> std::io::Result<()> {
    for e in events {
        w.i64(0, e.at);
        w.str(1, e.kind);
        for (c, v) in [(2, e.milliseconds), (8, e.cpu)] {
            match v {
                Some(v) => w.f64(c, v),
                None => w.null(c),
            }
        }
        for (c, v) in [(9, e.reads), (10, e.writes), (11, e.rows), (12, e.session)] {
            match v {
                Some(v) => w.i64(c, v),
                None => w.null(c),
            }
        }
        for (c, t) in [(TRACE_SQL, &e.sql), (4, &e.message), (5, &e.database), (6, &e.login), (7, &e.program), (13, &e.computer)] {
            w.str(c, t);
        }
        w.end_row()?;
    }
    w.publish()
}

/// Removes what others left behind, and gives this one its name. Whoever cannot
/// see all sessions must not decide which ones are gone.
///
/// This connection has no trace yet. One with its name is left from a connection that had
/// the same number within the same tick of the clock.
const BEFORE: &str = "\
IF ISNULL(HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW SERVER STATE'), 0) = 0 AND ISNULL(HAS_PERMS_BY_NAME(NULL, NULL, 'VIEW SERVER PERFORMANCE STATE'), 0) = 0
    THROW 50000, 'A trace needs the permissions ALTER ANY EVENT SESSION and VIEW SERVER STATE.', 1;
DECLARE @p nvarchar(50) = N'$prefix', @s nvarchar(max) = N'';
SELECT @s += N'DROP EVENT SESSION ' + QUOTENAME(e.name) + N' ON SERVER;' FROM sys.server_event_sessions e
WHERE LEFT(e.name, LEN(@p + N'x') - 1) = @p AND NOT EXISTS (SELECT 1 FROM sys.dm_exec_sessions s
    WHERE s.session_id <> @@SPID AND e.name = @p + CONVERT(nvarchar(10), s.session_id) + N' ' + CONVERT(nvarchar(23), s.login_time, 126));
EXEC (@s);
SELECT @p + CONVERT(nvarchar(10), session_id) + N' ' + CONVERT(nvarchar(23), login_time, 126) AS name,
    DATEDIFF(minute, GETUTCDATE(), GETDATE()) AS minutes FROM sys.dm_exec_sessions WHERE session_id = @@SPID;";

const READ: &str = "SELECT CONVERT(nvarchar(max), t.target_data) AS events FROM sys.dm_xe_sessions s \
    JOIN sys.dm_xe_session_targets t ON t.event_session_address = s.address WHERE s.name = $name AND t.target_name = 'ring_buffer';";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_counted_from_the_year_1() {
        assert_eq!(ticks("0001-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(ticks("0001-03-01T00:00:01.5Z"), Some((59 * 86_400 + 1) * TICKS + TICKS / 2));
        let show = |t: &str| {
            let mut s = String::new();
            Type::DateTime2 { scale: 3 }.write_i64(ticks(t).unwrap(), &mut s);
            s
        };
        for t in ["2026-12-28 07:41:08.722", "2024-02-29 23:59:59.999", "2000-03-01 00:00:00.000", "1900-02-28 12:00:00.001"] {
            assert_eq!(show(&(t.replace(' ', "T") + "Z")), t);
        }
        assert_eq!(ticks("soon"), None);
    }

    #[test]
    fn events_are_read_whatever_is_in_them() {
        let event = |n: u32, sql: &str| {
            format!(
                "<event name=\"sql_batch_completed\" package=\"sqlserver\" timestamp=\"2026-12-28T07:00:00.000Z\"><data name=\"duration\"><type name=\"uint64\" package=\"package0\"></type><value>1500</value></data><data name=\"result\"><value>2</value><text><![CDATA[Abort]]></text></data><data name=\"batch_text\"><type name=\"x\"></type><value>{sql}</value></data><action name=\"event_sequence\" package=\"package0\"><value>{n}</value></action></event>"
            )
        };
        let odd = "<![CDATA[SELECT ']]]]><![CDATA[> </value></data></event> <event name=\"x\"> &lt;']]>";
        let xml = format!(
            "<RingBufferTarget truncated=\"0\">{}{}{}</RingBufferTarget>",
            event(1, odd),
            event(2, "a &lt;&amp;lt; b"),
            event(5, "")
        );
        let mut seen = 0;
        let (got, lost) = new_events(&xml, &mut seen, 60 * 60 * TICKS);
        assert_eq!((got.len(), lost, seen), (3, 2, 5));
        assert_eq!(got[0].sql, "SELECT ']]> </value></data></event> <event name=\"x\"> &lt;'");
        assert_eq!((got[1].sql.as_str(), got[2].sql.as_str()), ("a <&lt; b", ""));
        assert_eq!((got[0].milliseconds, got[0].message.as_str(), got[0].kind), (Some(1.5), "Abort", "Batch"));
        assert_eq!(got[0].at, ticks("2026-12-28T08:00:00.000Z").unwrap());
        // The same again has nothing new.
        assert_eq!(new_events(&xml, &mut seen, 0), (vec![], 0));
        // XML in it stays XML, also with a value of its own.
        let deadlock = "<event name=\"xml_deadlock_report\" timestamp=\"2026-12-28T07:00:00Z\"><data name=\"xml_report\"><value><deadlock><value>1</value><value/></deadlock></value></data><action name=\"event_sequence\"><value>9</value></action></event>";
        let (got, _) = new_events(deadlock, &mut seen, 0);
        assert_eq!((got[0].kind, got[0].sql.as_str()), ("Deadlock", "<deadlock><value>1</value><value/></deadlock>"));
        // Cut off in the middle, it is no reason to fail.
        for i in (0..xml.len()).filter(|i| xml.is_char_boundary(*i)) {
            assert!(new_events(&xml[..i], &mut 0, 0).0.len() <= 3);
        }
    }

    #[test]
    fn what_is_looked_for_is_only_text() {
        let f = TraceFilter { database: "50%_[x]'".into(), at_least: 20, errors: false, deadlocks: false, ..Default::default() };
        let sql = create("n]", &f);
        // Twice in quotes: in the statement, and in the text that has the statement.
        assert!(sql.contains("N''%50[%][_][[]x]''''%''"), "{sql}");
        assert!(sql.contains("duration >= 20000") && sql.contains("[n]]]") && !sql.contains("error_reported") && !sql.contains("deadlock"));
    }
}
