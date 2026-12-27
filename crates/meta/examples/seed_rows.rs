//! Makes a test database with a table of 5 million rows, `dbo.Big`, and one with
//! every data type at its limits, `dbo.EveryType`.
//! Run with `cargo xtask seed`, or
//! `cargo run --release -p meta --example seed_rows -- <server> <database> [again]`,
//! where `again` drops the database from an earlier run first.
use std::time::Instant;
use tds::{Cancel, Connection, Encryption, Options};

/// A type, its smallest value and its largest.
type Limits = (&'static str, &'static str, &'static str);
const TYPES: &[Limits] = &[
    ("bit", "0", "1"),
    ("tinyint", "0", "255"),
    ("smallint", "-32768", "32767"),
    ("int", "-2147483648", "2147483647"),
    ("bigint", "-9223372036854775808", "9223372036854775807"),
    ("decimal(38, 0)", "-99999999999999999999999999999999999999", "99999999999999999999999999999999999999"),
    ("decimal(38, 38)", "-0.99999999999999999999999999999999999999", "0.99999999999999999999999999999999999999"),
    ("numeric(5, 2)", "-999.99", "999.99"),
    ("money", "-922337203685477.5808", "922337203685477.5807"),
    ("smallmoney", "-214748.3648", "214748.3647"),
    ("float", "-1.7976931348623157E+308", "1.7976931348623157E+308"),
    ("real", "-3.4028234E+38", "3.4028234E+38"),
    ("date", "'0001-01-01'", "'9999-12-31'"),
    ("time(0)", "'00:00:00'", "'23:59:59'"),
    ("time(7)", "'00:00:00.0000001'", "'23:59:59.9999999'"),
    ("smalldatetime", "'19000101 00:00'", "'20790606 23:59'"),
    ("datetime", "'17530101 00:00:00.003'", "'99991231 23:59:59.997'"),
    ("datetime2(0)", "'0001-01-01T00:00:00'", "'9999-12-31T23:59:59'"),
    ("datetime2(7)", "'0001-01-01T00:00:00'", "'9999-12-31T23:59:59.9999999'"),
    ("datetimeoffset(7)", "'0001-01-01T00:00:00+00:00'", "'9999-12-31T23:59:59.9999999+00:00'"),
    ("char(10)", "''", "'abcdefghij'"),
    ("varchar(8000)", "''", "REPLICATE('x', 8000)"),
    ("varchar(max)", "''", "REPLICATE(CAST('long ' AS varchar(max)), 40000)"),
    ("text", "''", "'old text'"),
    ("nchar(10)", "N''", "N'سلام 日本 🙂'"),
    ("nvarchar(4000)", "N''", "REPLICATE(N'é', 4000)"),
    ("nvarchar(max)", "N''", "REPLICATE(CAST(N'日本 🙂 ' AS nvarchar(max)), 20000)"),
    ("ntext", "N''", "N'ß'"),
    ("binary(8)", "0x", "0xFFFFFFFFFFFFFFFF"),
    ("varbinary(8000)", "0x", "CAST(REPLICATE('x', 8000) AS varbinary(8000))"),
    ("varbinary(max)", "0x", "CAST(REPLICATE(CAST('x' AS varchar(max)), 200000) AS varbinary(max))"),
    ("image", "0x", "0xABCD"),
    ("uniqueidentifier", "'00000000-0000-0000-0000-000000000000'", "'FFFFFFFF-FFFF-FFFF-FFFF-FFFFFFFFFFFF'"),
    ("xml", "''", "N'<a b=\"1\"><c>text</c></a>'"),
    ("sql_variant", "CAST(0 AS tinyint)", "CAST(N'a variant' AS nvarchar(20))"),
    ("hierarchyid", "'/'", "'/1/2.5/3/'"),
    ("geometry", "'POINT EMPTY'", "'LINESTRING (0 0, 10 10)'"),
    ("geography", "'POINT EMPTY'", "'POINT (51.39 35.69)'"),
];
/// The same for types that came with SQL Server 2025.
const NEW: &[Limits] = &[("json", "'{}'", "'{\"a\":[1,2,{\"b\":null}]}'"), ("vector(3)", "'[0,0,0]'", "'[1.5,-2.25,3]'")];

#[tokio::main(worker_threads = 2)]
async fn main() {
    const ROWS: usize = 5_000_000;
    let a: Vec<String> = std::env::args().collect();
    let (Some(server), Some(name)) = (a.get(1), a.get(2)) else { panic!("usage: seed_rows <server> <database> [again]") };
    assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'), "a plain name for the database");
    let mut o = Options::new(server);
    (o.encryption, o.connect_timeout) = (Encryption::Optional, 60);
    let start = Instant::now();
    let mut c = Connection::connect(&o, &Cancel::default(), |_| {}).await.unwrap();
    if a.get(3).map(String::as_str) == Some("again") {
        c.run_quietly(&format!("DROP DATABASE IF EXISTS {name}"), &Cancel::default()).await.unwrap();
    }
    let make = format!(
        "IF DB_ID('{name}') IS NULL BEGIN CREATE DATABASE {name}; \
         ALTER DATABASE {name} SET RECOVERY SIMPLE, DELAYED_DURABILITY = FORCED END ELSE THROW 50000, 'exists already', 1;"
    );
    if let Err(e) = c.run_quietly(&make, &Cancel::default()).await {
        let text = e.to_string();
        assert!(text.contains("exists already"), "{text}");
        return println!("{name} exists already and stays as it is. Say \"again\" to make it anew.");
    }
    let mut run = async |sql: String| {
        if let Err(e) = c.run_quietly(&sql, &Cancel::default()).await {
            panic!("{e}\nin: {}", sql.chars().take(400).collect::<String>());
        }
    };
    run(format!("USE {name}")).await;
    for (table, types) in [("EveryType", TYPES), ("NewTypes", NEW)] {
        let list = |f: &dyn Fn(&Limits) -> String| -> String { types.iter().map(f).collect::<Vec<_>>().join(", ") };
        // The name of a column says what is in it.
        let column = |t: &str| t.replace(['(', ')', ',', ' '], "_").replace("__", "_").trim_end_matches('_').to_string();
        let sql = format!(
            "CREATE TABLE dbo.{table} (Id int NOT NULL PRIMARY KEY, What varchar(10) NOT NULL, {}); \
             INSERT dbo.{table} VALUES (1, 'smallest', {}), (2, 'largest', {}), (3, 'nothing', {});",
            list(&|t| format!("c_{} {} NULL", column(t.0), t.0)),
            list(&|t| format!("CAST({} AS {})", t.1, t.0)),
            list(&|t| format!("CAST({} AS {})", t.2, t.0)),
            list(&|_| "NULL".into()),
        );
        // An older server would not even read the names of the new types.
        let since = if table == "NewTypes" { 17 } else { 0 };
        let version = "CAST(SERVERPROPERTY('ProductMajorVersion') AS int)";
        run(format!("IF {version} >= {since} EXEC(N'{}')", sql.replace('\'', "''"))).await;
    }
    // The same rows as the measurements in docs/M0_RESULTS.md read.
    run("CREATE TABLE dbo.Big (Id int NULL, Ref bigint NULL, Ratio float NULL, Amount decimal(18, 4) NULL, Created datetime2(3) NULL, \
         Name nvarchar(26) NOT NULL, Note varchar(17) NULL, Active bit NULL)"
        .into())
    .await;
    run(format!(
        "WITH d AS (SELECT 1 x FROM (VALUES (1),(1),(1),(1),(1),(1),(1),(1),(1),(1)) v(x)), \
         n AS (SELECT TOP {ROWS} CAST(ROW_NUMBER() OVER (ORDER BY (SELECT 1)) AS int) n FROM d a, d b, d c, d e, d f, d g, d h) \
         INSERT dbo.Big WITH (TABLOCK) SELECT n, CAST(n AS bigint) * 7919, n * 1.37E0, n % 100000 / 7.0, DATEADD(second, n, CAST('2000-01-01' AS datetime2(3))), \
         CONCAT(N'Customer name ', n % 100000), IIF(n % 5 = 0, NULL, CONCAT('note-', n)), n % 2 FROM n"
    ))
    .await;
    println!("{name}: {ROWS} rows and {} types in {:?}", TYPES.len() + NEW.len(), start.elapsed());
}
