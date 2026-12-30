//! Times what goes through a whole database: a script with its rows, or a file.
//! usage: cargo run --release -p meta --example large -- <server> <database> script|structure|rows <seconds> [keep it here]
use meta::dac::{Dac, DacProgress};
use meta::{Generate, Progress, Server};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use tds::{Encryption, Options};

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut o = Options::new(&a[1]);
    o.encryption = Encryption::Optional;
    let (database, what, most) = (a[2].clone(), a[3].as_str(), Duration::from_secs(a[4].parse().unwrap()));
    let file: PathBuf =
        std::env::temp_dir().join(format!("large-{}.{}", std::process::id(), if what == "rows" { "bacpac" } else { "dacpac" }));
    let start = Instant::now();
    let done = if what == "script" {
        let progress = Arc::new(Progress::default());
        let p = progress.clone();
        tokio::spawn(async move {
            // What comes before the first object is told apart from the rest.
            while p.done.load(Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            println!("first object after {:.1?}", start.elapsed());
            tokio::time::sleep(most).await;
            p.stop.store(true, Relaxed);
        });
        let s = Server::new(o, None);
        let c = s.catalog(&database, None).await.unwrap();
        println!("catalog after {:.1?}", start.elapsed());
        let mut out = std::io::BufWriter::new(std::fs::File::create(&file).unwrap());
        let r = s.generate(&database, &c, c.objects(), Generate { drop: false, data: true }, &mut out, &progress).await;
        println!("{} of {} objects", progress.done.load(Relaxed), progress.total.load(Relaxed));
        format!("{:?}", r.map_err(|e| e.to_string()))
    } else {
        let progress = Arc::new(DacProgress::default());
        let p = progress.clone();
        std::thread::spawn(move || {
            std::thread::sleep(most);
            p.stop.store(true, Relaxed);
        });
        let d =
            if what == "rows" { Dac::WithRows { database, file: file.clone() } } else { Dac::Structure { database, file: file.clone() } };
        let r = d.run(&PathBuf::from("target/tools/sqlpackage/SqlPackage.exe"), &o, &progress);
        println!("last said: {}", progress.line.lock().unwrap());
        format!("{r:?}")
    };
    println!("{what}: {done} after {:.1?}, {} MB", start.elapsed(), std::fs::metadata(&file).map_or(0, |m| m.len() >> 20));
    let _ = match a.get(5) {
        Some(to) => std::fs::rename(&file, to),
        None => std::fs::remove_file(&file),
    };
}
