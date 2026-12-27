//! Spike A: does mssql-tds behave well enough for a query window?
//! usage: driver <server> checks | driver <server> read <sql> [text]
use mssql_tds::connection::client_context::{ClientContext, TdsAuthenticationMethod};
use mssql_tds::connection::tds_client::{BatchErrorMode, ExecuteOptions, InfoListener, ResultSet, StatementResult, TdsClient};
use mssql_tds::connection_provider::tds_connection_provider::TdsConnectionProvider;
use mssql_tds::core::{CancelHandle, EncryptionSetting};
use mssql_tds::datatypes::{decoder::DecimalParts, row_writer::RowWriter, sql_json::SqlJson, sql_string::EncodingType, sql_vector::SqlVector};
use mssql_tds::datatypes::column_values::*;
use mssql_tds::error::Error;
use std::{borrow::Cow, time::{Duration, Instant}};

type Any = Box<dyn std::error::Error>;

async fn connect(server: &str) -> Result<TdsClient, Any> {
    let mut c = ClientContext::default();
    c.tds_authentication_method = TdsAuthenticationMethod::SSPI;
    c.database = "tempdb".into();
    c.application_name = "driver-spike".into();
    c.connect_timeout = 60;
    c.connect_retry_count = 0;
    c.encryption_options.mode = EncryptionSetting::PreferOff;
    c.encryption_options.trust_server_certificate = true;
    Ok(TdsConnectionProvider {}.create_client(c, server, None).await?)
}

/// Runs a batch the way a query window would and lists events in arrival order.
async fn run(c: &mut TdsClient, sql: &str, cancel: Option<&CancelHandle>) -> Vec<(u128, String)> {
    let t = Instant::now();
    let mut ev = vec![];
    let mut r = c.execute(sql.into(), ExecuteOptions { cancel, on_error: BatchErrorMode::Continue, ..Default::default() }).await;
    loop {
        for m in c.take_info_messages() { ev.push((t.elapsed().as_millis(), format!("info[{} line {:?}] {}", m.number, m.line_number, m.message))); }
        match r {
            Ok(StatementResult::Rows) => {
                let mut n = 0;
                loop { match c.next_row().await {
                    Ok(Some(row)) => { n += 1; if n <= 2 { ev.push((t.elapsed().as_millis(), format!("row {row:?}"))) } }
                    Ok(None) => { ev.push((t.elapsed().as_millis(), format!("rows={n}"))); break }
                    Err(e) => { ev.push((t.elapsed().as_millis(), format!("rows={n} then {}", show(&e)))); break }
                } }
            }
            Ok(StatementResult::NoRows { rows_affected }) => ev.push((t.elapsed().as_millis(), format!("affected={rows_affected:?}"))),
            Ok(StatementResult::End) => break,
            Err(e) => { ev.push((t.elapsed().as_millis(), show(&e))); if !c.has_open_batch() { break } }
        }
        r = c.advance().await;
    }
    for m in c.take_info_messages() { ev.push((t.elapsed().as_millis(), format!("late info {}", m.message))); }
    ev
}
fn show(e: &Error) -> String {
    match e {
        Error::SqlServerError { diagnostics } => diagnostics.errors.iter().map(|x| format!("error[{} class {} line {:?} proc {:?}] {}", x.number, x.class, x.line_number, x.proc_name, x.message)).collect::<Vec<_>>().join(" | "),
        e => format!("{e:?}").chars().take(200).collect(),
    }
}
fn print(title: &str, ev: &[(u128, String)]) { println!("\n## {title}"); for (ms, e) in ev { println!("{ms:>6} ms  {e}"); } }

const TYPES: &str = "SELECT CAST('99999999999999999999999999999999999.999' AS decimal(38,3)) d38, CAST(-922337203685477.5808 AS money) m, CAST(1.1 AS float) f, CAST(0.1 AS real) r,
 CAST('2026-12-22T23:59:59.997' AS datetime) dt, CAST('2026-12-22T23:59:59.1234567' AS datetime2(7)) dt2, CAST('2026-12-22T23:59:59.1234567+05:30' AS datetimeoffset(7)) dto, CAST('0001-01-01' AS date) da, CAST('23:59:59.12' AS time(2)) ti,
 NEWID() g, 0x00FF bin, N'سلام 😀' n, CAST('caf\u{e9}' AS varchar(20)) v, CAST('<a b=\"1\"/>' AS xml) x, CAST(NULL AS int) nul, CAST(CAST(5 AS bigint) AS sql_variant) sv, hierarchyid::Parse('/1/2/') h, geography::Point(35.7, 51.4, 4326) geo";
const NEW_TYPES: &str = "SELECT CAST('{\"a\":1}' AS json) j, CAST('[0.1,0.2,0.3]' AS vector(3)) vec, REGEXP_REPLACE('the cat','cat','dog') re";

async fn checks(server: &str) -> Result<(), Any> {
    let t = Instant::now();
    let mut c = connect(server).await?;
    println!("connected in {} ms, version {:?}, encrypted {}", t.elapsed().as_millis(), c.server_version(), c.is_encrypted());
    print("error between results", &run(&mut c, "SELECT 1 AS a;\nRAISERROR('boom',16,1);\nSELECT 2 AS b;\nPRINT 'done';\nSELECT 1/0;\nSELECT 3", None).await);
    print("create proc", &run(&mut c, "CREATE OR ALTER PROCEDURE #slow AS\nBEGIN\n SET NOCOUNT ON;\n RAISERROR('step 1',0,1) WITH NOWAIT;\n WAITFOR DELAY '00:00:02';\n RAISERROR('step 2',0,1) WITH NOWAIT;\n WAITFOR DELAY '00:00:02';\nEND", None).await);
    print("NOWAIT inside NOCOUNT proc (live would be ~0 and ~2000 ms)", &run(&mut c, "EXEC #slow", None).await);
    print("NOWAIT in plain batch", &run(&mut c, "RAISERROR('now',0,1) WITH NOWAIT; WAITFOR DELAY '00:00:02'; SELECT 1", None).await);
    print("error in proc line", &run(&mut c, "EXEC('CREATE PROCEDURE #bad AS\nSELECT 1;\nSELECT 1/0;'); EXEC #bad;", None).await);
    print("transaction and USE", &run(&mut c, "USE master; BEGIN TRAN; SELECT @@TRANCOUNT t", None).await);
    println!("database={} active_tran={}", c.database(), c.has_active_transaction());
    run(&mut c, "ROLLBACK; USE tempdb", None).await;
    for (name, sql) in [("cancel WAITFOR", "WAITFOR DELAY '00:00:30'"), ("cancel CPU scan", "SELECT COUNT_BIG(*) FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns d")] {
        let h = CancelHandle::new();
        let t = Instant::now();
        let ((), ev) = tokio::join!(async { tokio::time::sleep(Duration::from_millis(500)).await; h.cancel(); }, run(&mut c, sql, Some(&h)));
        println!("\n## {name}\nreturned {} ms after cancel, dead={}: {}", t.elapsed().as_millis() - 500, c.is_connection_dead(), ev.last().map(|e| e.1.as_str()).unwrap_or("-"));
        if c.is_connection_dead() { c = connect(server).await?; println!("RECONNECTED: connection was lost"); } else { print("reuse after cancel", &run(&mut c, "SELECT 'alive' s", None).await); }
    }
    // Cancel while rows are streaming.
    let h = CancelHandle::new();
    let t = Instant::now();
    let ((), ev) = tokio::join!(async { tokio::time::sleep(Duration::from_millis(500)).await; h.cancel(); }, run(&mut c, "SELECT a.name FROM sys.all_columns a CROSS JOIN sys.all_columns b", Some(&h)));
    println!("\n## cancel while streaming\nreturned {} ms after cancel, dead={}: {}", t.elapsed().as_millis() - 500, c.is_connection_dead(), ev.last().unwrap().1);
    if c.is_connection_dead() { c = connect(server).await?; println!("RECONNECTED: connection was lost"); }
    print("all types", &run(&mut c, TYPES, None).await);
    print("2025 types", &run(&mut c, NEW_TYPES, None).await);
    print("showplan", &run(&mut c, "SET STATISTICS XML ON", None).await);
    print("showplan result", &run(&mut c, "SELECT TOP 1 name FROM sys.objects", None).await.into_iter().map(|(m, s)| (m, s.chars().take(160).collect())).collect::<Vec<_>>());
    Ok(())
}

/// Stores values by column, like the planned result store.
#[derive(Default)]
struct Pages { ints: Vec<i64>, floats: Vec<f64>, wide: Vec<u128>, text: Vec<u8>, ends: Vec<u64>, nulls: u64, rows: u64 }
impl Pages { fn bytes(&mut self, b: &[u8]) { self.text.extend_from_slice(b); self.ends.push(self.text.len() as u64) } }
impl RowWriter for Pages {
    fn write_null(&mut self, _: usize) { self.nulls += 1 }
    fn write_bool(&mut self, _: usize, v: bool) { self.ints.push(v as i64) }
    fn write_u8(&mut self, _: usize, v: u8) { self.ints.push(v as i64) }
    fn write_i16(&mut self, _: usize, v: i16) { self.ints.push(v as i64) }
    fn write_i32(&mut self, _: usize, v: i32) { self.ints.push(v as i64) }
    fn write_i64(&mut self, _: usize, v: i64) { self.ints.push(v) }
    fn write_f32(&mut self, _: usize, v: f32) { self.floats.push(v as f64) }
    fn write_f64(&mut self, _: usize, v: f64) { self.floats.push(v) }
    fn write_string(&mut self, _: usize, b: Cow<'_, [u8]>, _: EncodingType) { self.bytes(&b) }
    fn write_bytes(&mut self, _: usize, b: Cow<'_, [u8]>) { self.bytes(&b) }
    fn write_decimal(&mut self, _: usize, v: DecimalParts) { self.wide.push(v.scale as u128) }
    fn write_numeric(&mut self, _: usize, v: DecimalParts) { self.wide.push(v.scale as u128) }
    fn write_date(&mut self, _: usize, v: SqlDate) { std::hint::black_box(&v); self.ints.push(0) }
    fn write_time(&mut self, _: usize, v: SqlTime) { std::hint::black_box(&v); self.ints.push(0) }
    fn write_datetime(&mut self, _: usize, v: SqlDateTime) { std::hint::black_box(&v); self.ints.push(0) }
    fn write_smalldatetime(&mut self, _: usize, v: SqlSmallDateTime) { std::hint::black_box(&v); self.ints.push(0) }
    fn write_datetime2(&mut self, _: usize, v: SqlDateTime2) { std::hint::black_box(&v); self.ints.push(0) }
    fn write_datetimeoffset(&mut self, _: usize, v: SqlDateTimeOffset) { std::hint::black_box(&v); self.ints.push(0) }
    fn write_money(&mut self, _: usize, v: SqlMoney) { std::hint::black_box(&v); self.ints.push(0) }
    fn write_smallmoney(&mut self, _: usize, v: SqlSmallMoney) { std::hint::black_box(&v); self.ints.push(0) }
    fn write_uuid(&mut self, _: usize, v: uuid::Uuid) { self.wide.push(v.as_u128()) }
    fn write_xml(&mut self, _: usize, v: SqlXml) { self.bytes(&v.bytes) }
    fn write_json(&mut self, _: usize, v: SqlJson) { self.bytes(&v.bytes) }
    fn write_vector(&mut self, _: usize, v: SqlVector) { std::hint::black_box(&v); }
    fn end_row(&mut self) { self.rows += 1 }
}

async fn read(server: &str, sql: &str) -> Result<(), Any> {
    let mut c = connect(server).await?;
    let mut p = Pages::default();
    let t = Instant::now();
    c.execute(sql.into(), ()).await?;
    let mut first = None;
    while c.next_row_into(&mut p).await? { first.get_or_insert_with(|| t.elapsed()); }
    println!("mssql-tds rows={} first={:.1} ms total={:.0} ms text={} MB nulls={}", p.rows, first.unwrap_or_default().as_secs_f64() * 1e3, t.elapsed().as_secs_f64() * 1e3, p.text.len() >> 20, p.nulls);
    Ok(())
}

/// Messages through the patched listener, with their real arrival time.
async fn live(server: &str) -> Result<(), Any> {
    let mut c = connect(server).await?;
    run(&mut c, "CREATE PROCEDURE #slow AS SET NOCOUNT ON; RAISERROR('step 1',0,1) WITH NOWAIT; WAITFOR DELAY '00:00:02'; RAISERROR('step 2',0,1) WITH NOWAIT; WAITFOR DELAY '00:00:02';", None).await;
    let t = Instant::now();
    c.set_info_listener(Some(InfoListener::new(move |m| println!("{:>6} ms  live {}", t.elapsed().as_millis(), m.message))));
    let ev = run(&mut c, "EXEC #slow", None).await;
    print("same messages, buffered as before", &ev);
    Ok(())
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Any> {
    let a: Vec<String> = std::env::args().collect();
    match a.get(2).map(String::as_str) { Some("checks") => checks(&a[1]).await, Some("read") => read(&a[1], &a[3]).await, Some("live") => live(&a[1]).await, _ => Err("usage".into()) }
}
