//! One result set from many, for a query that ran in several places.

use crate::page::{Data, Page, Values};
use crate::spill::Storage;
use crate::store::ResultSet;
use crate::value::{Column, Type};
use std::io;
use std::sync::Arc;

/// Puts results below each other, with the name of each in a first column called
/// `heading`. They have to fit, see [`fits`], and share this storage, because long
/// values stay where they are in it.
pub fn join(heading: &str, parts: &[(String, Arc<ResultSet>)], storage: &Arc<Storage>) -> io::Result<Arc<ResultSet>> {
    let mut columns = vec![Column { name: heading.into(), type_name: "nvarchar(128)".into(), ty: Type::Text, nullable: false }];
    if let Some((_, first)) = parts.first() {
        columns.extend(first.columns().iter().cloned());
    }
    let (set, writer) = ResultSet::new(columns, storage.clone());
    for (name, part) in parts {
        for n in 0..part.page_count() {
            let (_, page) = part.page(n)?;
            let names =
                Values::Bytes { ends: (1..=page.rows).map(|r| (r * name.len()) as u32).collect(), data: name.as_bytes().repeat(page.rows) };
            let mut joined = Page { rows: page.rows, columns: vec![Data { nulls: vec![], values: names, long: vec![] }] };
            joined.columns.extend(page.columns.iter().cloned());
            writer.add_page(joined)?;
        }
    }
    drop(writer);
    Ok(set)
}

/// Whether two results have the same columns. Only the length of a text may differ.
pub fn fits(a: &ResultSet, b: &ResultSet) -> bool {
    let (a, b) = (a.columns(), b.columns());
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.name == b.name && a.ty == b.ty)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(storage: &Arc<Storage>, from: i64, rows: i64, long: usize) -> Arc<ResultSet> {
        let column = |name: &str, ty| Column { name: name.into(), type_name: "x".into(), ty, nullable: true };
        let (s, mut w) = ResultSet::new(vec![column("id", Type::Integer), column("text", Type::Text)], storage.clone());
        for i in from..from + rows {
            w.i64(0, i);
            if i % 3 == 0 {
                w.null(1)
            } else {
                w.str(1, &format!("{i}{}", "é".repeat(long)))
            }
            w.end_row().unwrap();
        }
        s
    }

    #[test]
    fn rows_follow_each_other_with_their_name() {
        // In memory, and with everything in the temp file.
        for (limit, long) in [(usize::MAX, 0), (0, 0), (0, 50_000)] {
            let storage = Arc::new(Storage::new(limit));
            let count = if long > 0 { 7 } else { 5000 };
            let parts = [
                ("one".to_string(), set(&storage, 0, count, long)),
                ("nobody".into(), set(&storage, 0, 0, long)),
                ("zwölf".into(), set(&storage, 100, 5, long)),
            ];
            assert!(fits(&parts[0].1, &parts[2].1));
            let all = join("Server", &parts, &storage).unwrap();
            assert!(all.is_finished());
            drop(parts);
            assert_eq!(all.rows(), count as u64 + 5);
            assert_eq!(all.columns().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Server", "id", "text"]);
            let cell = |r, c| all.full_text(r, c).unwrap();
            assert_eq!((cell(4, 0).unwrap(), cell(4, 1).unwrap()), ("one".into(), "4".into()));
            assert_eq!(cell(4, 2).unwrap(), format!("4{}", "é".repeat(long)));
            assert_eq!(cell(3, 2), None);
            let last = count as u64 + 4;
            assert_eq!((cell(last, 0).unwrap(), cell(last, 1).unwrap()), ("zwölf".into(), "104".into()));
            assert_eq!(cell(last, 2).unwrap(), format!("104{}", "é".repeat(long)));
        }
    }

    #[test]
    fn other_columns_do_not_fit() {
        let storage = Arc::new(Storage::new(usize::MAX));
        let (other, _) = ResultSet::new(
            vec![Column { name: "id".into(), type_name: "int".into(), ty: Type::Integer, nullable: false }],
            storage.clone(),
        );
        assert!(!fits(&set(&storage, 0, 1, 0), &other));
        assert_eq!(join("Server", &[], &storage).unwrap().rows(), 0);
    }
}
