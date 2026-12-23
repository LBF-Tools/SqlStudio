//! Times the catalog of a database. The seed example makes a large one.
//! usage: cargo run --release -p meta --example measure -- <server> <database>
use meta::{Generate, Kind, Progress, Server};
use std::time::Instant;
use tds::{Encryption, Options};

#[tokio::main(worker_threads = 3)]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut o = Options::new(&a[1]);
    o.encryption = Encryption::Optional;
    let folder = std::env::temp_dir().join(format!("measure-{}", std::process::id()));
    let (s, db) = (Server::new(o, Some(folder.clone())), a[2].as_str());
    let mut t = Instant::now();
    let mut lap = |what: &str| {
        println!("{what:44} {:8.1} ms", t.elapsed().as_secs_f64() * 1e3);
        t = Instant::now();
    };
    s.databases().await.unwrap();
    lap("connect and list databases");
    let mut c = s.names(db, None).await.unwrap();
    lap(&format!("{} names", c.objects().len()));
    s.add_columns(db, &mut c, None).await.unwrap();
    lap(&format!("{} columns, saved to disk", c.objects().iter().map(|o| c.columns(o.id).len()).sum::<usize>()));
    let kept = s.remembered(db).unwrap();
    lap("read back from disk");
    s.catalog(db, Some(&kept)).await.unwrap();
    lap("refresh, nothing changed");
    for text in ["o", "custom", "dbo.order", "code4", "nothing at all"] {
        let n = c.search(text, None, true, 500).len();
        lap(&format!("search \"{text}\": {n} shown"));
    }
    let tables: Vec<_> = c.objects()[c.of_kind(Kind::Table)].iter().take(500).cloned().collect();
    let mut out = vec![];
    s.generate(db, &c, &tables, Generate::default(), &mut out, &Progress::default()).await.unwrap();
    lap(&format!("script {} tables, {} KB", tables.len(), out.len() >> 10));
    std::fs::remove_dir_all(folder).unwrap();
}
