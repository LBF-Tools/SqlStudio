//! Writes a small workbook with every kind of value, to open in Excel.
//! Run with `cargo run -p results --example workbook -- <file.xlsx>`.
use results::*;
use std::sync::Arc;

fn main() {
    let path = std::env::args().nth(1).expect("a file name");
    let column = |(n, ty): (&str, Type)| Column { name: n.into(), type_name: String::new(), ty, nullable: true };
    let columns = [
        ("Id", Type::Integer),
        ("Text & <tags>", Type::Text),
        ("Amount", Type::Decimal { scale: 2 }),
        ("Day", Type::Date),
        ("Moment", Type::DateTime2 { scale: 7 }),
        ("Time", Type::Time { scale: 3 }),
        ("Bytes", Type::Binary),
    ];
    let (set, mut w) = ResultSet::new(columns.map(column).into(), Arc::new(Storage::new(1 << 20)));
    const DAY: i64 = 864_000_000_000;
    // Days from 0001-01-01 to 2026-12-22.
    const TODAY: i64 = 739_971;
    for r in 0..50 {
        w.i64(0, r + 1);
        w.str(1, ["plain", "سلام دنیا", "日本語 😀", "two\r\nlines", " <a href=\"x\">&amp;</a> "][(r % 5) as usize]);
        w.i128(2, i128::from(r) * 12_345 - 100_000);
        w.i64(3, TODAY + r);
        if r % 7 == 0 {
            w.null(4)
        } else {
            w.i64(4, (TODAY + r) * DAY + DAY / 3 + r)
        }
        w.i64(5, r * 10_000_000 * 1_000);
        w.bytes(6, &[r as u8, 0xFF]);
        w.end_row().unwrap();
    }
    drop(w);
    let view = View::new(set);
    let notes = write_excel(&view, &Area::all(&view).unwrap(), std::fs::File::create(path).unwrap(), &Job::default()).unwrap();
    println!("{notes:?}");
}
