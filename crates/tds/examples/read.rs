//! Reads a query into the real result store and times it.
//! usage: cargo run --release -p tds --example read -- <server> <sql> [budget MB]
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tds::{Cancel, Connection, Encryption, Event, Options};

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().collect();
    let mut o = Options::new(&a[1]);
    o.encryption = Encryption::Optional;
    let set = Arc::new(Mutex::new(None));
    let s = set.clone();
    let mut c = Connection::connect(&o, &Cancel::default(), move |e| {
        if let Event::Results(r) = e {
            *s.lock().unwrap() = Some(r)
        }
    })
    .await?;
    let storage = Arc::new(results::Storage::new(a.get(3).map_or(Ok(256), |m| m.parse::<usize>())? << 20));
    let t = Instant::now();
    c.run(&a[2], &Cancel::default(), &storage).await?;
    let took = t.elapsed();
    let set = set.lock().unwrap().take().ok_or("no results")?;
    let (mut text, t, mut worst) = (String::new(), Instant::now(), 0.0f64);
    for i in 0..500 {
        let one = Instant::now();
        for c in 0..set.columns().len() {
            set.text(set.rows() * i / 500, c, 200, &mut text);
        }
        worst = worst.max(one.elapsed().as_secs_f64() * 1e3);
    }
    println!(
        "rows={} read={} ms memory={} MB disk={} MB; random row: avg {:.3} ms, worst {worst:.2} ms",
        set.rows(),
        took.as_millis(),
        storage.memory_used() >> 20,
        storage.disk_used() >> 20,
        t.elapsed().as_secs_f64() * 2.0
    );
    Ok(())
}
