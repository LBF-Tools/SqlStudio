//! Makes the test database `SqlStudioMany` with 50,000 objects.
//! Run with `cargo run --release -p meta --example seed -- <server> [again]`,
//! where `again` drops the database from an earlier run first.
use std::sync::Arc;
use std::time::Instant;
use tds::{Cancel, Connection, Encryption, Options};

#[tokio::main(worker_threads = 4)]
async fn main() {
    const TABLES: usize = 30_000;
    const PROCEDURES: usize = 15_000;
    const VIEWS: usize = 5_000;
    let mut o = Options::new(std::env::args().nth(1).expect("a server"));
    o.encryption = Encryption::Optional;
    let start = Instant::now();
    let mut c = Connection::connect(&o, &Cancel::default(), |_| {}).await.unwrap();
    if std::env::args().nth(2).as_deref() == Some("again") {
        c.run_quietly("DROP DATABASE IF EXISTS SqlStudioMany", &Cancel::default()).await.unwrap();
    }
    let make = "IF DB_ID('SqlStudioMany') IS NOT NULL THROW 50000, 'SqlStudioMany exists already. Drop it first.', 1; \
        CREATE DATABASE SqlStudioMany; ALTER DATABASE SqlStudioMany SET RECOVERY SIMPLE, DELAYED_DURABILITY = FORCED;";
    c.run_quietly(make, &Cancel::default()).await.unwrap();
    o.database = "SqlStudioMany".into();
    let words = ["Order", "Customer", "Invoice", "Product", "Stock", "Payment", "Ledger", "Shipment", "Contract", "Employee"];
    let one = Arc::new(move |i: usize| {
        let (a, b) = (words[i % 10], words[i / 10 % 10]);
        if i < TABLES {
            format!(
                "CREATE TABLE dbo.{a}{b}{i} ({a}Id int NOT NULL PRIMARY KEY, {b}RefId int NULL, Name nvarchar(100) NOT NULL, \
                 Amount decimal(18, 2) NULL, CreatedAt datetime2(3) NOT NULL, Notes nvarchar(max) NULL, IsActive bit NOT NULL, Code{} varchar(20) NULL)",
                i % 50
            )
        } else if i < TABLES + PROCEDURES {
            format!("CREATE PROCEDURE dbo.Get{a}{b}{i} @Id int, @Name nvarchar(50) = NULL AS SELECT @Id AS Id, @Name AS Name")
        } else {
            format!("CREATE VIEW dbo.v{a}{b}{i} AS SELECT 1 AS Id, N'x' AS Name")
        }
    });
    let mut all = vec![];
    for part in 0..4 {
        let (o, one) = (o.clone(), one.clone());
        all.push(tokio::spawn(async move {
            let mut c = Connection::connect(&o, &Cancel::default(), |_| {}).await.unwrap();
            let mine: Vec<usize> = (part..TABLES + PROCEDURES + VIEWS).step_by(4).collect();
            for many in mine.chunks(100) {
                // Each needs a batch of its own, which EXEC gives it.
                let sql: String = many.iter().map(|i| format!("EXEC(N'{}');", one(*i).replace('\'', "''"))).collect();
                c.run_quietly(&format!("BEGIN TRAN; {sql} COMMIT"), &Cancel::default()).await.unwrap();
            }
        }));
    }
    for t in all {
        t.await.unwrap();
    }
    println!("{} objects in {:?}", TABLES + PROCEDURES + VIEWS, start.elapsed());
}
