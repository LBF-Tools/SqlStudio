//! Totals for selected cells.

use crate::copy::Area;
use crate::page::{Page, Values};
use crate::value::{Column, Type, write_scaled};
use crate::view::View;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Summary {
    pub cells: u64,
    pub nulls: u64,
    /// Totals of the numeric cells, if there are any.
    pub numbers: Option<Numbers>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Numbers {
    pub count: u64,
    /// `None` when the total does not fit in 38 digits.
    pub sum: Option<String>,
    pub average: Option<String>,
    pub min: String,
    pub max: String,
}

fn scale(c: &Column) -> Option<u8> {
    match c.ty {
        Type::Integer => Some(0),
        Type::Money => Some(4),
        Type::Decimal { scale } => Some(scale),
        _ => None,
    }
}

/// Decimals add up exactly. A selection that includes `float` or `real` adds up
/// as floating point, because its values are not exact either.
pub fn summarize(view: &View, area: &Area, stop: &AtomicBool) -> io::Result<Summary> {
    let columns: Vec<(usize, &Column)> = area.columns.clone().map(|c| (c, &view.columns()[c])).collect();
    let floating = columns.iter().any(|c| matches!(c.1.ty, Type::Real | Type::Float));
    let common = columns.iter().filter_map(|c| scale(c.1)).max().unwrap_or(0);
    let mut s = Summary::default();
    let (mut count, mut exact, mut float) = (0u64, Some(0i128), 0.0f64);
    let (mut low, mut high) = (Some(i128::MAX), i128::MIN);
    let (mut float_low, mut float_high) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut page: Option<(u64, Arc<Page>)> = None;
    for shown in area.rows.clone() {
        let row = view.row(shown);
        if shown % 4096 == 0 && stop.load(Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let near = page.as_ref().is_some_and(|(first, p)| row >= *first && row - first < p.rows as u64);
        if !near {
            let (p, r) = view.set().page_at(row).ok_or(io::ErrorKind::NotFound)?;
            page = Some((row - r as u64, p));
        }
        let Some((first, p)) = &page else { continue };
        let r = (row - first) as usize;
        for (c, column) in &columns {
            let data = &p.columns[*c];
            s.cells += 1;
            if data.is_null(r) {
                s.nulls += 1;
                continue;
            }
            let (value, scale) = match (&data.values, scale(column)) {
                (Values::F64(v), _) => {
                    count += 1;
                    float += v[r];
                    float_low = float_low.min(v[r]);
                    float_high = float_high.max(v[r]);
                    continue;
                }
                (Values::I64(v), Some(s)) => (i128::from(v[r]), s),
                (Values::I128(v), Some(s)) => (v[r], s),
                _ => continue,
            };
            count += 1;
            if floating {
                let v = value as f64 / 10f64.powi(i32::from(scale));
                float += v;
                float_low = float_low.min(v);
                float_high = float_high.max(v);
                continue;
            }
            let value = 10i128.checked_pow(u32::from(common - scale)).and_then(|m| value.checked_mul(m));
            exact = exact.zip(value).and_then(|(a, b)| a.checked_add(b));
            low = low.zip(value).map(|(a, b)| a.min(b));
            high = high.max(value.unwrap_or(high));
        }
    }
    if count == 0 {
        return Ok(s);
    }
    let decimal = |v: i128, scale: u8| {
        let mut out = String::new();
        write_scaled(v, scale, &mut out);
        out
    };
    let number = |v: f64| {
        let mut out = String::new();
        Type::Float.write_f64(v, &mut out);
        out
    };
    s.numbers = Some(if floating {
        Numbers {
            count,
            sum: Some(number(float)),
            average: Some(number(float / count as f64)),
            min: number(float_low),
            max: number(float_high),
        }
    } else {
        // A few more digits than the values have, without trailing zeros.
        let more = 6u8.min(38 - common.min(38));
        let average = exact.and_then(|e| e.checked_mul(10i128.pow(u32::from(more)))).map(|e| {
            let text = decimal(e / i128::from(count), common + more);
            if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text }
        });
        let shown = |v: Option<i128>| v.map_or_else(|| "too large".into(), |v| decimal(v, common));
        Numbers { count, sum: exact.map(|e| decimal(e, common)), average, min: shown(low), max: shown(low.map(|_| high)) }
    });
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ResultSet, Storage};

    fn view(types: &[Type], rows: &[&[Option<f64>]]) -> View {
        let columns = types.iter().map(|ty| Column { name: "c".into(), type_name: String::new(), ty: *ty, nullable: true }).collect();
        let (s, mut w) = ResultSet::new(columns, Arc::new(Storage::new(usize::MAX)));
        for r in rows {
            for (c, v) in r.iter().enumerate() {
                match (v, types[c]) {
                    (None, _) => w.null(c),
                    (Some(v), Type::Float) => w.f64(c, *v),
                    (Some(v), Type::Decimal { .. }) => w.i128(c, *v as i128),
                    (Some(v), Type::Text) => w.str(c, &v.to_string()),
                    (Some(v), _) => w.i64(c, *v as i64),
                }
            }
            w.end_row().unwrap();
        }
        drop(w);
        View::new(s)
    }
    fn all(v: &View) -> Summary {
        summarize(v, &Area { rows: 0..=v.rows() - 1, columns: 0..=v.columns().len() - 1 }, &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn adds_decimals_exactly_across_scales() {
        let v = view(
            &[Type::Integer, Type::Decimal { scale: 2 }, Type::Text],
            &[&[Some(1.0), Some(10.0), Some(5.0)], &[Some(2.0), Some(20.0), None], &[None, Some(-5.0), None]],
        );
        let s = all(&v);
        assert_eq!((s.cells, s.nulls), (9, 3));
        let n = s.numbers.unwrap();
        assert_eq!((n.count, n.sum.as_deref(), n.average.as_deref()), (5, Some("3.25"), Some("0.65")));
        assert_eq!((n.min.as_str(), n.max.as_str()), ("-0.05", "2.00"));
    }

    #[test]
    fn floats_and_text() {
        let n = all(&view(&[Type::Float, Type::Integer], &[&[Some(0.5), Some(2.0)]])).numbers.unwrap();
        assert_eq!((n.sum.as_deref(), n.average.as_deref(), n.min.as_str()), (Some("2.5"), Some("1.25"), "0.5"));
        assert_eq!(all(&view(&[Type::Text], &[&[Some(1.0)]])).numbers, None);
    }

    #[test]
    fn a_total_that_does_not_fit_is_not_shown() {
        let big = 1.6e38;
        let n = all(&view(&[Type::Decimal { scale: 0 }], &[&[Some(big)], &[Some(big)]])).numbers.unwrap();
        assert_eq!((n.sum, n.average), (None, None));
    }
}
