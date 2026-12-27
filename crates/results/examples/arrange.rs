//! Times sorting, filtering, totals and exports on 5 million generated rows.
//! Run with `cargo run --release -p results --example arrange`.
use results::*;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn main() {
    const ROWS: i64 = 5_000_000;
    let column = |n: &str, ty| Column { name: n.into(), type_name: String::new(), ty, nullable: true };
    let columns = vec![
        column("Id", Type::Integer),
        column("Name", Type::Text),
        column("Price", Type::Decimal { scale: 2 }),
        column("City", Type::Text),
    ];
    // The same budget as the app, so that part of the rows are on disk.
    let storage = Arc::new(Storage::new(128 << 20));
    let (set, mut w) = ResultSet::new(columns, storage.clone());
    for r in 0..ROWS {
        let mixed = r.wrapping_mul(2_654_435_761) % ROWS;
        w.i64(0, mixed);
        w.str(1, &format!("Customer {mixed:07}"));
        w.i128(2, i128::from(mixed % 100_000));
        w.str(3, ["London", "Paris", "Tehran", "Oslo", "Zürich"][(r % 5) as usize]);
        w.end_row().unwrap();
    }
    drop(w);
    println!("{ROWS} rows, {} MB in memory, {} MB on disk", storage.memory_used() >> 20, storage.disk_used() >> 20);
    let time = |what: &str, f: &mut dyn FnMut() -> String| {
        let t = Instant::now();
        let r = f();
        println!("{what:32} {:6} ms  {r}", t.elapsed().as_millis());
    };
    let go = AtomicBool::new(false);
    let sort = |column| Some(Sort { column, descending: false });
    time("sort by number", &mut || arrange(&set, &[], sort(0), &go).unwrap().len().to_string());
    let mut order = vec![];
    time("sort by text", &mut || {
        order = arrange(&set, &[], sort(1), &go).unwrap();
        order.len().to_string()
    });
    let find = Filter { column: None, test: Test::Contains("omer 00001".into()) };
    time("find in every column", &mut || arrange(&set, std::slice::from_ref(&find), None, &go).unwrap().len().to_string());
    let (plain, sorted) = (View::new(set.clone()), View::arranged(set.clone(), Arc::new(order)));
    let area = Area { rows: 0..=ROWS as u64 - 1, columns: 0..=0 };
    time("add up a column", &mut || summarize(&plain, &area, &go).unwrap().numbers.unwrap().sum.unwrap());
    for (name, view) in [("as it came", &plain), ("sorted", &sorted)] {
        let path = std::env::temp_dir().join(format!("arrange-example-{}.tmp", std::process::id()));
        let all = Area::all(view).unwrap();
        let file = || std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&path).unwrap());
        let size = || format!("{} MB", std::fs::metadata(&path).unwrap().len() >> 20);
        time(&format!("CSV {name}"), &mut || {
            write(view, &all, Format::Csv, true, &mut file(), &Job::default()).unwrap();
            size()
        });
        time(&format!("Excel {name}"), &mut || {
            let n = write_excel(view, &all, file(), &Job::default()).unwrap();
            format!("{}, {} sheets", size(), n.sheets)
        });
        std::fs::remove_file(&path).unwrap();
    }
}
