//! Times comparing two results of 5 million generated rows, and says how much memory
//! it takes. Run with `cargo run --release -p results --example compare`.
use results::*;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// Private memory of this program now and at its highest, in MB.
fn memory() -> (u64, u64) {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        faults: u32,
        rest: [usize; 7],
        peak: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(process: *mut std::ffi::c_void, out: *mut Counters, size: u32) -> i32;
    }
    let mut c = Counters { size: size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY: the structure is as large as it says, and lives as long as the call.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.size) };
    // Peak working set, working set, four about pools, page file, its peak.
    ((c.rest[6] >> 20) as u64, (c.peak >> 20) as u64)
}

fn main() {
    const ROWS: i64 = 5_000_000;
    let column = |n: &str, ty| Column { name: n.into(), type_name: String::new(), ty, nullable: true };
    let make = |second: bool| {
        let columns = vec![
            column("Id", Type::Integer),
            column("Name", Type::Text),
            column("Price", Type::Decimal { scale: 2 }),
            column("City", Type::Text),
        ];
        // The same budget as the app, so that part of the rows are on disk.
        let (set, mut w) = ResultSet::new(columns, Arc::new(Storage::new(256 << 20)));
        for r in 0..ROWS {
            // The second one in quite another order, with some rows changed and some gone.
            let id = if second { r.wrapping_mul(2_654_435_761) % ROWS } else { r };
            if second && id % 100_000 == 99 {
                continue;
            }
            w.i64(0, id);
            w.str(1, &format!("Customer {id:07}"));
            w.i128(2, i128::from(id % 100_000) + i128::from(second && id % 10_000 == 5));
            w.str(3, ["London", "Paris", "Tehran", "Oslo", "Zürich"][(id % 5) as usize]);
            w.end_row().unwrap();
        }
        set
    };
    let (a, b) = (make(false), make(true));
    let before = memory();
    println!("{ROWS} rows on each side, {} MB of memory", before.0);
    let (pairs, go) = (pair_columns(a.columns(), b.columns()), AtomicBool::new(false));
    let t = Instant::now();
    let key = guess_key(&a, &b, &pairs, &go).unwrap();
    println!("find the key       {:6} ms  {key:?}", t.elapsed().as_millis());
    for (what, key) in [("by the key", key), ("whole rows", vec![])] {
        let t = Instant::now();
        let c = compare((&a, "a"), (&b, "b"), &pairs, &key, &go).unwrap();
        println!(
            "compare {what} {:6} ms  {} the same, {} changed, {} and {} only on one side",
            t.elapsed().as_millis(),
            c.same,
            c.changed,
            c.only_first,
            c.only_second
        );
    }
    println!("at most {} MB more than before", memory().1.saturating_sub(before.0));
}
