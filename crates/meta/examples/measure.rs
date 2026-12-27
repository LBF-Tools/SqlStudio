//! Times the catalog of a database. The seed example makes a large one.
//! usage: cargo run --release -p meta --example measure -- <server> <database> [a long script]
use meta::{Generate, Kind, Progress, Server, World, suggest};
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
    // Suggestions, in a short script and at the end of a long one.
    let world = World {
        current: Some(std::sync::Arc::new(c.clone())),
        system: Some(std::sync::Arc::new(s.system().await.unwrap())),
        ..Default::default()
    };
    lap("SQL Server's own objects");
    let long = std::env::args().nth(3).map(|f| std::fs::read_to_string(f).unwrap()).unwrap_or_default();
    for (what, before) in [("", String::new()), (" after a long script", format!("{long}\nGO\n"))] {
        for text in [
            "SELECT * FROM ",
            "SELECT * FROM Ord",
            "SELECT o. FROM dbo.OrderCustomer10 o",
            "SELECT cust",
            "SELECT * FROM dbo.OrderCustomer10 o WHERE am",
        ] {
            let at = before.len() + text.find("o. ").map_or(text.len(), |i| i + 2);
            let script = format!("{before}{text}");
            let mut times: Vec<f64> = (0..15)
                .map(|_| {
                    let t = Instant::now();
                    std::hint::black_box(suggest(&script, at, &world, false));
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            times.sort_by(f64::total_cmp);
            println!("suggest \"{text}|\"{what}: {:.1} ms, worst {:.1} ms", times[7], times[14]);
        }
    }
    lap("all suggestions");
    for (what, sql) in [("short", "SELECT * FROM dbo.OrderCustomer10 WHERE Id = 1"), ("long", long.as_str())] {
        let mut times = vec![];
        for _ in 0..8 {
            let t = Instant::now();
            let n = s.check(db, sql).await.unwrap().len();
            times.push(format!("{:.1}", t.elapsed().as_secs_f64() * 1e3));
            assert_eq!(n, 0);
        }
        println!("syntax check of a {what} script: {} ms", times.join(" "));
    }
    let tables: Vec<_> = c.objects()[c.of_kind(Kind::Table)].iter().take(500).cloned().collect();
    let mut out = vec![];
    s.generate(db, &c, &tables, Generate::default(), &mut out, &Progress::default()).await.unwrap();
    lap(&format!("script {} tables, {} KB", tables.len(), out.len() >> 10));
    std::fs::remove_dir_all(folder).unwrap();
}
