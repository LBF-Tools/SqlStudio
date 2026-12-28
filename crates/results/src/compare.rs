//! What is different between two result sets.
//!
//! Every row becomes two numbers, one for its key and one for all of it. Finding
//! the pairs needs only those, so the rows may be on disk. Only the rows that
//! differ are read again.

use crate::page::Page;
use crate::spill::Storage;
use crate::store::ResultSet;
use crate::value::{Column, Type};
use crate::view::scan;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hasher};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

#[derive(Debug)]
pub struct Comparison {
    /// Rows that are the same on both sides.
    pub same: u64,
    pub changed: u64,
    pub only_first: u64,
    pub only_second: u64,
    /// The rows that differ. A value that changed is written as `old → new`.
    pub rows: Arc<ResultSet>,
}

/// Columns with the same name on both sides. Without any, the first belongs to the
/// first and so on, if there are as many.
pub fn pair_columns(a: &[Column], b: &[Column]) -> Vec<(usize, usize)> {
    let mut used = vec![false; b.len()];
    let mut out = vec![];
    for (i, c) in a.iter().enumerate().filter(|c| !c.1.name.is_empty()) {
        let same = |exact: bool| {
            let fits = |o: &Column| if exact { o.name == c.name } else { o.name.to_lowercase() == c.name.to_lowercase() };
            b.iter().enumerate().position(|(n, o)| !used[n] && fits(o))
        };
        if let Some(n) = same(true).or_else(|| same(false)) {
            used[n] = true;
            out.push((i, n));
        }
    }
    if out.is_empty() && a.len() == b.len() { (0..a.len()).map(|i| (i, i)).collect() } else { out }
}

/// Puts a value into a number for its row. NULL is not the text `NULL`.
fn add(h: &mut DefaultHasher, value: Option<&str>) {
    match value {
        Some(v) => {
            h.write_u8(1);
            h.write_usize(v.len());
            h.write(v.as_bytes());
        }
        None => h.write_u8(0),
    }
}

/// A number for these columns of every row, in order.
fn numbers(set: &ResultSet, columns: &[usize], stop: &AtomicBool) -> io::Result<Vec<u64>> {
    let of_page = |_, page: &Page| {
        let mut text = String::new();
        let one = |r| {
            let mut h = DefaultHasher::new();
            for c in columns {
                let there = set.whole(page, r, *c, &mut text)?;
                add(&mut h, there.then_some(text.as_str()));
            }
            io::Result::Ok(h.finish())
        };
        (0..page.rows).map(one).collect::<io::Result<Vec<u64>>>()
    };
    Ok(scan(set, stop, of_page)?.concat())
}

fn are_unique(set: &ResultSet, columns: &[usize], stop: &AtomicBool) -> io::Result<bool> {
    // Most columns repeat a value soon, so a look at the beginning saves the rest.
    const SOME: u64 = 1000;
    let mut seen = HashSet::new();
    for r in 0..set.rows().min(SOME) {
        let mut h = DefaultHasher::new();
        for c in columns {
            add(&mut h, set.full_text(r, *c)?.as_deref());
        }
        if !seen.insert(h.finish()) {
            return Ok(false);
        }
    }
    if set.rows() <= SOME {
        return Ok(true);
    }
    let mut all = numbers(set, columns, stop)?;
    all.sort_unstable();
    Ok(all.windows(2).all(|w| w[0] != w[1]))
}

/// The columns that tell rows apart: the first one that never repeats, or else the
/// first few together. Returns places in `pairs`, and nothing if only whole rows
/// can be compared.
pub fn guess_key(a: &ResultSet, b: &ResultSet, pairs: &[(usize, usize)], stop: &AtomicBool) -> io::Result<Vec<usize>> {
    const ALONE: usize = 12;
    const TOGETHER: usize = 5;
    let unique = |of: &[usize]| {
        let (x, y): (Vec<usize>, Vec<usize>) = of.iter().map(|i| pairs[*i]).unzip();
        io::Result::Ok(are_unique(a, &x, stop)? && are_unique(b, &y, stop)?)
    };
    for i in 0..pairs.len().min(ALONE) {
        if unique(&[i])? {
            return Ok(vec![i]);
        }
    }
    for n in 2..=pairs.len().min(TOGETHER) {
        let first: Vec<usize> = (0..n).collect();
        if unique(&first)? {
            return Ok(first);
        }
    }
    Ok(vec![])
}

/// Compares two finished results. `key` has places in `pairs`; without any, a row
/// is either there or not. Rows with the same key are paired in their order.
pub fn compare(
    (a, first): (&ResultSet, &str),
    (b, second): (&ResultSet, &str),
    pairs: &[(usize, usize)],
    key: &[usize],
    stop: &AtomicBool,
) -> io::Result<Comparison> {
    if u32::try_from(a.rows().max(b.rows())).is_err() {
        return Err(io::Error::other("More than 4 billion rows cannot be compared here."));
    }
    // Key, whole row, and where it is. In this order, so that those that belong
    // together lie together.
    let side = |set: &ResultSet, column: fn(&(usize, usize)) -> usize| {
        let all: Vec<usize> = pairs.iter().map(column).collect();
        let whole = numbers(set, &all, stop)?;
        let keys =
            if key.is_empty() { whole.clone() } else { numbers(set, &key.iter().map(|i| column(&pairs[*i])).collect::<Vec<_>>(), stop)? };
        let mut out: Vec<(u64, u64, u32)> = keys.into_iter().zip(whole).enumerate().map(|(i, (k, w))| (k, w, i as u32)).collect();
        out.sort_unstable();
        io::Result::Ok(out)
    };
    let (x, y) = (side(a, |p| p.0)?, side(b, |p| p.1)?);
    let (mut i, mut j, mut same) = (0, 0, 0);
    let mut found: Vec<(Option<u32>, Option<u32>)> = vec![];
    while i < x.len() || j < y.len() {
        let k = match (x.get(i), y.get(j)) {
            (Some(p), Some(q)) => p.0.min(q.0),
            (Some(p), None) => p.0,
            (None, Some(q)) => q.0,
            (None, None) => break,
        };
        let group = |all: &[(u64, u64, u32)], from: usize| from + all[from..].iter().take_while(|e| e.0 == k).count();
        let (i_end, j_end) = (group(&x, i), group(&y, j));
        // Whole rows that are the same first, then what is left in its order.
        let (mut left, mut right) = (vec![], vec![]);
        while i < i_end || j < j_end {
            let order = match (x[..i_end].get(i), y[..j_end].get(j)) {
                (Some(p), Some(q)) => p.1.cmp(&q.1),
                (Some(_), None) => Ordering::Less,
                _ => Ordering::Greater,
            };
            match order {
                Ordering::Equal => same += 1,
                Ordering::Less => left.push(x[i].2),
                Ordering::Greater => right.push(y[j].2),
            }
            i += usize::from(order.is_le());
            j += usize::from(order.is_ge());
        }
        left.sort_unstable();
        right.sort_unstable();
        for n in 0..left.len().max(right.len()) {
            found.push((left.get(n).copied(), right.get(n).copied()));
        }
    }
    drop((x, y));
    // As in the first result, and what only the second has comes last.
    found.sort_unstable_by_key(|f| (f.0.unwrap_or(u32::MAX), f.1));
    let count = |f: fn(&(Option<u32>, Option<u32>)) -> bool| found.iter().filter(|x| f(x)).count() as u64;
    let (changed, only_first, only_second) =
        (count(|f| f.0.is_some() && f.1.is_some()), count(|f| f.1.is_none()), count(|f| f.0.is_none()));

    let text = |name: &str| Column { name: name.into(), type_name: String::new(), ty: Type::Text, nullable: true };
    let mut columns = vec![text("Difference"), text("Changed columns")];
    columns.extend(pairs.iter().map(|p| text(&a.columns()[p.0].name)));
    let (rows, mut w) = ResultSet::new(columns, Arc::new(Storage::new(64 << 20)));
    for (x, y) in found {
        if stop.load(Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut names = vec![];
        for (n, p) in pairs.iter().enumerate() {
            let old = x.map(|r| a.full_text(r.into(), p.0)).transpose()?;
            let new = y.map(|r| b.full_text(r.into(), p.1)).transpose()?;
            let shown = |v: &Option<String>| v.clone().unwrap_or("NULL".into());
            let value = match (old, new) {
                (Some(o), Some(n)) if o != n => {
                    names.push(a.columns()[p.0].name.as_str());
                    Some(format!("{} → {}", shown(&o), shown(&n)))
                }
                (Some(v), _) | (None, Some(v)) => v,
                (None, None) => None,
            };
            match value {
                Some(v) => w.str(n + 2, &v),
                None => w.null(n + 2),
            }
        }
        match (x, y) {
            (Some(_), Some(_)) => w.str(0, "Changed"),
            (Some(_), None) => w.str(0, &format!("Only in {first}")),
            _ => w.str(0, &format!("Only in {second}")),
        }
        w.str(1, &names.join(", "));
        w.end_row()?;
    }
    w.publish()?;
    drop(w);
    Ok(Comparison { same, changed, only_first, only_second, rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows of texts; `-` is NULL.
    fn set(columns: &[&str], rows: &[&[&str]]) -> Arc<ResultSet> {
        let column = |n: &&str| Column { name: (*n).into(), type_name: String::new(), ty: Type::Text, nullable: true };
        let (s, mut w) = ResultSet::new(columns.iter().map(column).collect(), Arc::new(Storage::new(0)));
        for r in rows {
            r.iter().enumerate().for_each(|(c, t)| if *t == "-" { w.null(c) } else { w.str(c, t) });
            w.end_row().unwrap();
        }
        s
    }
    fn lines(c: &Comparison) -> Vec<String> {
        let cell = |r, n| c.rows.full_text(r, n).unwrap().unwrap_or("-".into());
        (0..c.rows.rows()).map(|r| (0..c.rows.columns().len()).map(|n| cell(r, n)).collect::<Vec<_>>().join("|")).collect()
    }
    fn go(a: &ResultSet, b: &ResultSet, key: Option<&[usize]>) -> (Comparison, Vec<usize>) {
        let (pairs, stop) = (pair_columns(a.columns(), b.columns()), AtomicBool::new(false));
        let key = key.map_or_else(|| guess_key(a, b, &pairs, &stop).unwrap(), <[usize]>::to_vec);
        (compare((a, "old"), (b, "new"), &pairs, &key, &stop).unwrap(), key)
    }

    #[test]
    fn rows_are_paired_by_their_key() {
        let a = set(&["Id", "Name", "City"], &[&["1", "Ann", "Oslo"], &["2", "Bob", "-"], &["3", "Cid", "Rome"], &["4", "Dan", "Bonn"]]);
        // Another order, another order of columns, and one more of them.
        let b = set(
            &["city", "Id", "Name", "Extra"],
            &[&["Bonn", "4", "Dan", "x"], &["Oslo", "1", "Anne", "x"], &["NULL", "2", "Bob", "x"], &["Rome", "5", "Cid", "x"]],
        );
        let (c, key) = go(&a, &b, None);
        assert_eq!((key, c.same, c.changed, c.only_first, c.only_second), (vec![0], 1, 2, 1, 1));
        assert_eq!(
            lines(&c),
            ["Changed|Name|1|Ann → Anne|Oslo", "Changed|City|2|Bob|NULL → NULL", "Only in old||3|Cid|Rome", "Only in new||5|Cid|Rome"]
        );
        // By the name, others belong together.
        let (c, _) = go(&a, &b, Some(&[1]));
        assert_eq!((c.same, c.changed, c.only_first, c.only_second), (1, 2, 1, 1));
        let (c, _) = go(&a, &a, None);
        assert_eq!((c.same, c.rows.rows()), (4, 0));
    }

    #[test]
    fn without_a_key_whole_rows_are_counted() {
        let a = set(&["a", "b"], &[&["1", "x"], &["1", "x"], &["1", "y"], &["2", "x"]]);
        let b = set(&["a", "b"], &[&["1", "x"], &["2", "x"], &["2", "x"], &["1", "z"]]);
        let (c, key) = go(&a, &b, None);
        assert_eq!((key.len(), c.same, c.changed, c.only_first, c.only_second), (0, 2, 0, 2, 2));
        // A key that repeats pairs what is the same first, and the rest in order.
        let (c, _) = go(&a, &b, Some(&[0]));
        assert_eq!(lines(&c), ["Changed|b|1|x → z", "Only in old||1|y", "Only in new||2|x"]);
        // Two columns together may be a key.
        let a = set(&["a", "b", "c"], &[&["1", "x", "p"], &["1", "y", "p"], &["2", "x", "p"], &["2", "y", "p"]]);
        assert_eq!(go(&a, &a, None).1, [0, 1]);
    }

    #[test]
    fn columns_find_each_other() {
        let of = |n: &[&str]| set(n, &[]).columns().to_vec();
        assert_eq!(pair_columns(&of(&["Id", "id", "x"]), &of(&["id", "Id"])), [(0, 1), (1, 0)]);
        assert_eq!(pair_columns(&of(&["", ""]), &of(&["a", "b"])), [(0, 0), (1, 1)]);
        assert_eq!(pair_columns(&of(&["a"]), &of(&["b", "c"])), []);
    }

    #[test]
    fn many_rows_are_quick_and_can_be_stopped() {
        let column = |n: &str, ty| Column { name: n.into(), type_name: String::new(), ty, nullable: false };
        let many = |skip: i64| {
            let (s, mut w) = ResultSet::new(vec![column("Id", Type::Integer), column("v", Type::Text)], Arc::new(Storage::new(1 << 20)));
            for i in (0..200_000).filter(|i| skip == 0 || i % skip != 0) {
                w.i64(0, i);
                w.str(1, &format!("value {}", if skip > 0 && i % 1000 == 7 { -i } else { i }));
                w.end_row().unwrap();
            }
            s
        };
        let (a, b) = (many(0), many(5000));
        let (c, key) = go(&a, &b, None);
        assert_eq!((key, c.same, c.changed, c.only_first, c.only_second), (vec![0], 199_760, 200, 40, 0));
        let e = compare((&a, "a"), (&b, "b"), &[(0, 0)], &[], &AtomicBool::new(true)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    }
}
