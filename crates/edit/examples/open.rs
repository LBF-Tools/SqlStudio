//! Times opening a table for editing, first and again.
//! usage: cargo run --release -p edit --example open -- <server> <database> <table>
use edit::Table;
use meta::Server;
use std::time::Instant;
use tds::{Cancel, Encryption, Options};
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Options::new(&a[0]);
    o.encryption = Encryption::Optional;
    let s = Server::new(o.clone(), None);
    let id = s.names(&a[1], None).await.unwrap().objects().iter().find(|x| *x.name == *a[2]).unwrap().id;
    for round in 1..=3 {
        let t = Instant::now();
        let (_, rows) = Table::load(&o, &a[1], id, "", 1000, &Cancel::default()).await.unwrap();
        println!("{round}: {} rows in {:?}", rows.set.rows(), t.elapsed());
    }
}
