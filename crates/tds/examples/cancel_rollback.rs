//! Is the connection still in step after a cancel? Stops work that is slow to stop, then checks
//! that the next answers on the same connection are the right ones.
//! usage: cancel_rollback <server>
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tds::{Cancel, Connection, Encryption, Event, Options};

#[tokio::main(worker_threads = 3)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut o = Options::new(std::env::args().nth(1).unwrap());
    o.encryption = Encryption::Optional;
    let storage = Arc::new(results::Storage::new(1 << 20));
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let l = log.clone();
    let mut c = Connection::connect(&o, &Cancel::default(), move |e| {
        if let Event::Message(m) = e {
            l.lock().unwrap().push(m.text)
        }
    })
    .await?;
    let never = Cancel::default();
    c.run(
        "SELECT TOP (3000000) a.object_id i, CAST('x' AS char(60)) t INTO #big FROM sys.all_columns a CROSS JOIN sys.all_columns b",
        &never,
        &storage,
    )
    .await?;
    for after in [0, 300, 900, 1500, 2500, 4000] {
        let cancel = Cancel::default();
        let stop = cancel.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(after));
            stop.cancel();
            Instant::now()
        });
        let r = c.run("UPDATE #big SET t = CAST(NEWID() AS char(60))", &cancel, &storage).await;
        let took = t.join().unwrap().elapsed();
        if c.is_dead() {
            println!("cancel after {after} ms: {r:?} in {took:?}, CONNECTION LOST");
            return Ok(());
        }
        // A stray confirmation would show up in one of these.
        let mut wrong = 0;
        for n in 0..50 {
            log.lock().unwrap().clear();
            let r = c.run(&format!("PRINT 'answer {n}'"), &never, &storage).await;
            wrong += u32::from(r.is_err() || *log.lock().unwrap() != [format!("answer {n}")]);
        }
        println!("cancel after {after} ms: stopped in {took:?}, {} wrong answers of 50, dead {}", wrong, c.is_dead());
    }
    Ok(())
}
