//! Cancels a query at many different moments and counts lost connections.
//! usage: cargo run --release -p tds --example cancel -- <server> [rounds] [microseconds,...]
use std::sync::Arc;
use std::time::{Duration, Instant};
use tds::{Cancel, Connection, Encryption, Error, Options};

#[tokio::main(worker_threads = 3)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().collect();
    let mut o = Options::new(&a[1]);
    o.encryption = Encryption::Optional;
    let rounds: u32 = a.get(2).map_or(Ok(40), |n| n.parse())?;
    let storage = Arc::new(results::Storage::new(1 << 20));
    let delays: Vec<u64> = a.get(3).map_or("0,200,1000,5000", |d| d).split(',').filter_map(|d| d.parse().ok()).collect();
    for delay in delays {
        let (mut lost, mut worst, mut other) = (0, Duration::ZERO, 0);
        let mut c = Connection::connect(&o, &Cancel::default(), |_| {}).await?;
        for _ in 0..rounds {
            let cancel = Cancel::default();
            let stop = cancel.clone();
            // A plain thread, like a key press: unrelated to the network task.
            let t = std::thread::spawn(move || {
                let s = Instant::now();
                while s.elapsed() < Duration::from_micros(delay) {
                    std::hint::spin_loop();
                }
                stop.cancel();
                Instant::now()
            });
            let r = c.run("WAITFOR DELAY '00:00:10'", &cancel, &storage).await;
            worst = worst.max(t.join().unwrap().elapsed());
            other += u32::from(!matches!(r, Err(Error::Cancelled)));
            if c.is_dead() {
                lost += 1;
                c = Connection::connect(&o, &Cancel::default(), |_| {}).await?;
            }
            if lost >= 3 {
                break; // each one costs seconds
            }
        }
        println!("cancel after {delay:>5} us: lost {lost}, other results {other}, slowest {worst:?}");
    }
    Ok(())
}
