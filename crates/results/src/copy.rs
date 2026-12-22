//! Text for the clipboard.

use crate::store::{Cell, ResultSet};
use std::ops::RangeInclusive;

/// A rectangle of cells.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Area {
    pub rows: RangeInclusive<u64>,
    pub columns: RangeInclusive<usize>,
}

/// Tab-separated text, as SSMS copies it: NULL is spelled out, and line breaks
/// inside values become spaces so rows stay rows. Values are complete, never cut.
pub fn tab_separated(set: &ResultSet, area: &Area, headers: bool) -> std::io::Result<String> {
    let mut out = String::new();
    if headers {
        let names: Vec<&str> = area.columns.clone().map(|c| set.columns()[c].name.as_str()).collect();
        out.push_str(&names.join("\t"));
    }
    let mut cell = String::new();
    for r in area.rows.clone() {
        if headers || r != *area.rows.start() {
            out.push_str("\r\n");
        }
        for c in area.columns.clone() {
            if c != *area.columns.start() {
                out.push('\t');
            }
            match set.text(r, c, usize::MAX, &mut cell) {
                Cell::Value => {}
                Cell::Null => cell.push_str("NULL"),
                Cell::Cut(_) => cell = set.full_text(r, c)?.unwrap_or_default(),
                Cell::Unreadable => return Err(std::io::ErrorKind::InvalidData.into()),
            }
            if cell.contains(['\t', '\r', '\n']) {
                cell = cell.replace("\r\n", " ").replace(['\t', '\r', '\n'], " ");
            }
            out.push_str(&cell);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Column, Storage, Type};
    use std::sync::Arc;

    #[test]
    fn copies_like_ssms() {
        let col = |n: &str, ty| Column { name: n.into(), type_name: String::new(), ty, nullable: true };
        let (s, mut w) = ResultSet::new(vec![col("Id", Type::Integer), col("Note", Type::Text)], Arc::new(Storage::new(usize::MAX)));
        w.i64(0, 1);
        w.str(1, "two\r\nlines\there");
        w.end_row().unwrap();
        w.i64(0, 2);
        w.null(1);
        w.end_row().unwrap();
        drop(w);
        let all = Area { rows: 0..=1, columns: 0..=1 };
        assert_eq!(tab_separated(&s, &all, true).unwrap(), "Id\tNote\r\n1\ttwo lines here\r\n2\tNULL");
        assert_eq!(tab_separated(&s, &Area { rows: 1..=1, columns: 0..=0 }, false).unwrap(), "2");
    }
}
