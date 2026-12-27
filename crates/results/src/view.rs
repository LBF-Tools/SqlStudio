//! A result set as the user arranged it: filtered and sorted.
//!
//! Arranging makes a list of row numbers and leaves the data alone, so it works
//! the same for rows in memory and on disk. It runs on a background thread.

use crate::page::{Page, Values};
use crate::store::{Cell, ResultSet};
use crate::value::{Column, Layout, Type};
use std::cmp::Ordering;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// Rows of a result set in the order they are shown.
#[derive(Clone, Debug)]
pub struct View {
    set: Arc<ResultSet>,
    /// `None` shows every row in the order it arrived.
    order: Option<Arc<Vec<u32>>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

/// A condition on one column, or on any column.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Filter {
    pub column: Option<usize>,
    pub test: Test,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Test {
    /// Ignores case.
    Contains(String),
    /// The exact text; `None` is NULL.
    Is(Option<String>),
    IsNot(Option<String>),
}

impl View {
    pub fn new(set: Arc<ResultSet>) -> Self {
        Self { set, order: None }
    }

    pub fn arranged(set: Arc<ResultSet>, order: Arc<Vec<u32>>) -> Self {
        Self { set, order: Some(order) }
    }

    pub fn set(&self) -> &Arc<ResultSet> {
        &self.set
    }

    pub fn columns(&self) -> &[Column] {
        self.set.columns()
    }

    pub fn is_arranged(&self) -> bool {
        self.order.is_some()
    }

    pub fn rows(&self) -> u64 {
        self.order.as_ref().map_or_else(|| self.set.rows(), |o| o.len() as u64)
    }

    /// The row's place in the result set. Rows past the end map past the end.
    pub fn row(&self, shown: u64) -> u64 {
        match &self.order {
            None => shown,
            Some(o) => usize::try_from(shown).ok().and_then(|i| o.get(i)).map_or(u64::MAX, |r| u64::from(*r)),
        }
    }

    pub fn text(&self, row: u64, column: usize, limit: usize, out: &mut String) -> Cell {
        self.set.text(self.row(row), column, limit, out)
    }

    /// The whole text of a cell. `None` for NULL.
    pub fn full_text(&self, row: u64, column: usize) -> io::Result<Option<String>> {
        self.set.full_text(self.row(row), column)
    }
}

fn stopped() -> io::Error {
    io::ErrorKind::Interrupted.into()
}

/// Runs `f` over every page on several threads, and returns the answers in
/// page order. Fails with `Interrupted` once `stop` is set.
pub(crate) fn scan<T: Send>(set: &ResultSet, stop: &AtomicBool, f: impl Fn(u64, &Page) -> io::Result<T> + Sync) -> io::Result<Vec<T>> {
    let (count, next) = (set.page_count(), AtomicUsize::new(0));
    // Leave some of the computer to everything else.
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 8).min(count.max(1));
    let work = || {
        let mut out = vec![];
        loop {
            let n = next.fetch_add(1, Relaxed);
            if n >= count {
                return Ok(out);
            }
            if stop.load(Relaxed) {
                return Err(stopped());
            }
            let (first, page) = set.page(n)?;
            out.push((n, f(first, &page)?));
        }
    };
    let mut all = std::thread::scope(|s| {
        let others: Vec<_> = (1..threads).map(|_| s.spawn(work)).collect();
        let mut all = work()?;
        for t in others {
            all.extend(t.join().map_err(|_| io::Error::other("a worker thread failed"))??);
        }
        io::Result::Ok(all)
    })?;
    all.sort_unstable_by_key(|a| a.0);
    Ok(all.into_iter().map(|a| a.1).collect())
}

/// Lists the rows that pass every filter, sorted. Rows that compare equal keep
/// their order, and NULL sorts first, as on the server.
pub fn arrange(set: &ResultSet, filters: &[Filter], sort: Option<Sort>, stop: &AtomicBool) -> io::Result<Vec<u32>> {
    if u32::try_from(set.rows()).is_err() {
        return Err(io::Error::other("More than 4 billion rows cannot be sorted or filtered here."));
    }
    let filters: Vec<Prepared> = filters.iter().map(|f| Prepared::new(f, set.columns())).collect();
    let passes = |page: &Page, r: usize, text: &mut String| -> io::Result<bool> {
        for f in &filters {
            if !f.passes(set, page, r, text)? {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let Some(sort) = sort else {
        let parts = scan(set, stop, |first, page| {
            let (mut rows, mut text) = (vec![], String::new());
            for r in 0..page.rows {
                if passes(page, r, &mut text)? {
                    rows.push((first + r as u64) as u32);
                }
            }
            Ok(rows)
        })?;
        return Ok(parts.concat());
    };
    let (column, ty) = (sort.column, set.columns()[sort.column].ty);
    if ty.layout() != Layout::Bytes {
        let parts = scan(set, stop, |first, page| {
            let (mut keys, mut text) = (vec![], String::new());
            for r in 0..page.rows {
                if passes(page, r, &mut text)? {
                    let data = &page.columns[column];
                    let key = if data.is_null(r) { i128::MIN } else { number_key(ty, &data.values, r) };
                    keys.push((key, (first + r as u64) as u32));
                }
            }
            Ok(keys)
        })?;
        let mut keys = parts.concat();
        keys.sort_unstable_by(|a, b| directed(a.0.cmp(&b.0), sort.descending).then(a.1.cmp(&b.1)));
        return Ok(keys.into_iter().map(|k| k.1).collect());
    }
    // Text: Windows sort keys, which order words the way SQL Server's Windows
    // collations do. The keys of one page share a buffer.
    struct Key {
        /// The first bytes of the key decide most comparisons.
        start: [u8; 12],
        row: u32,
        page: u32,
        at: u32,
        len: u32,
    }
    let parts = scan(set, stop, |first, page| {
        let (mut keys, mut bytes, mut text, mut wide) = (vec![], Vec::<u8>::new(), String::new(), vec![]);
        for r in 0..page.rows {
            if !passes(page, r, &mut text)? {
                continue;
            }
            let (data, at) = (&page.columns[column], bytes.len());
            if !data.is_null(r) {
                bytes.push(1); // after NULL, even for an empty text
                if ty == Type::Binary {
                    bytes.extend_from_slice(&data.bytes(r)[..data.bytes(r).len().min(KEY_TEXT)]);
                } else {
                    text.clear();
                    data.text(ty, r, KEY_TEXT, &mut text);
                    sort_key(&text, &mut wide, &mut bytes);
                }
            }
            let key = &bytes[at..];
            let mut start = [0; 12];
            let n = key.len().min(12);
            start[..n].copy_from_slice(&key[..n]);
            keys.push(Key { start, row: (first + r as u64) as u32, page: 0, at: at as u32, len: key.len() as u32 });
        }
        Ok((keys, bytes))
    })?;
    let mut keys = Vec::with_capacity(parts.iter().map(|p| p.0.len()).sum());
    let mut buffers = Vec::with_capacity(parts.len());
    for (i, (k, b)) in parts.into_iter().enumerate() {
        keys.extend(k.into_iter().map(|k| Key { page: i as u32, ..k }));
        buffers.push(b);
    }
    if stop.load(Relaxed) {
        return Err(stopped());
    }
    let bytes = |k: &Key| &buffers[k.page as usize][k.at as usize..(k.at + k.len) as usize];
    keys.sort_unstable_by(|a, b| {
        let order = a.start.cmp(&b.start).then_with(|| bytes(a).cmp(bytes(b)));
        directed(order, sort.descending).then(a.row.cmp(&b.row))
    });
    Ok(keys.into_iter().map(|k| k.row).collect())
}

/// Text past this many bytes does not affect the order.
const KEY_TEXT: usize = 1000;

fn directed(o: Ordering, descending: bool) -> Ordering {
    if descending { o.reverse() } else { o }
}

/// A number that sorts like the value.
fn number_key(ty: Type, values: &Values, r: usize) -> i128 {
    match values {
        Values::I64(v) => i128::from(v[r]),
        // Flipping the bits of negatives makes floats sort like integers.
        Values::F64(v) => {
            let b = (v[r] + 0.0).to_bits() as i64;
            i128::from(b ^ (((b >> 63) as u64) >> 1) as i64)
        }
        Values::I128(v) => match ty {
            // By moment, not by local time.
            Type::DateTimeOffset { .. } => v[r] >> 16,
            // As shown. SQL Server's own order for uniqueidentifier looks random.
            // Half of the range, so that it cannot wrap below NULL.
            Type::Guid => ((v[r] as u128) >> 1) as i128,
            _ => v[r],
        },
        Values::Bytes { .. } => 0,
    }
}

fn sort_key(text: &str, wide: &mut Vec<u16>, out: &mut Vec<u8>) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LCMapStringEx(
            locale: *const u16,
            flags: u32,
            source: *const u16,
            source_len: i32,
            out: *mut u8,
            out_len: i32,
            version: *const u8,
            reserved: *const u8,
            handle: isize,
        ) -> i32;
    }
    const SORT_KEY: u32 = 0x400;
    const IGNORE_CASE: u32 = 0x1;
    /// The empty name: the same order on every computer.
    const INVARIANT: [u16; 1] = [0];
    if text.is_empty() {
        return;
    }
    wide.clear();
    wide.extend(text.encode_utf16());
    let at = out.len();
    let mut room = wide.len() * 8 + 32;
    loop {
        out.resize(at + room, 0);
        // SAFETY: both pointers cover the lengths passed with them, and for
        // sort keys the output length counts bytes.
        let n = unsafe {
            LCMapStringEx(
                INVARIANT.as_ptr(),
                SORT_KEY | IGNORE_CASE,
                wide.as_ptr(),
                wide.len() as i32,
                out.as_mut_ptr().add(at),
                room as i32,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
        if n > 0 {
            out.truncate(at + n as usize);
            return;
        }
        if room > wide.len() * 64 {
            // Windows refused the text, so fall back to its characters.
            out.truncate(at);
            out.extend_from_slice(text.as_bytes());
            return;
        }
        room *= 4;
    }
}

/// A filter ready to be asked about millions of cells.
struct Prepared<'a> {
    columns: std::ops::Range<usize>,
    test: &'a Test,
    needle: Needle,
}

impl<'a> Prepared<'a> {
    fn new(f: &'a Filter, columns: &[Column]) -> Self {
        let needle = if let Test::Contains(t) = &f.test { Needle::new(t) } else { Needle::new("") };
        Self { columns: f.column.map_or(0..columns.len(), |c| c..c + 1), test: &f.test, needle }
    }

    fn passes(&self, set: &ResultSet, page: &Page, r: usize, text: &mut String) -> io::Result<bool> {
        for c in self.columns.clone() {
            let value = set.whole(page, r, c, text)?;
            let found = match self.test {
                Test::Contains(_) => value && self.needle.is_in(text),
                Test::Is(want) | Test::IsNot(want) => want.as_deref() == value.then_some(text.as_str()),
            };
            if found {
                return Ok(!matches!(self.test, Test::IsNot(_)));
            }
        }
        Ok(matches!(self.test, Test::IsNot(_)))
    }
}

/// Text to look for, ignoring case.
#[derive(Clone, Debug)]
pub struct Needle {
    lower: String,
    ascii: bool,
}

impl Needle {
    pub fn new(text: &str) -> Self {
        let lower = text.to_lowercase();
        Self { ascii: lower.is_ascii(), lower }
    }

    pub fn is_in(&self, text: &str) -> bool {
        let n = self.lower.as_bytes();
        let Some(first) = n.first() else { return true };
        if self.ascii && text.is_ascii() {
            let (t, upper) = (text.as_bytes(), first.to_ascii_uppercase());
            let last = t.len().checked_sub(n.len()).map_or(0, |l| l + 1);
            return (0..last).any(|i| (t[i] == *first || t[i] == upper) && t[i..i + n.len()].eq_ignore_ascii_case(n));
        }
        text.to_lowercase().contains(&self.lower)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Storage, Writer};

    fn set(limit: usize, columns: &[(&str, Type)], fill: impl FnOnce(&mut Writer)) -> Arc<ResultSet> {
        let columns = columns.iter().map(|(n, ty)| Column { name: (*n).into(), type_name: String::new(), ty: *ty, nullable: true });
        let (s, mut w) = ResultSet::new(columns.collect(), Arc::new(Storage::new(limit)));
        fill(&mut w);
        s
    }
    fn texts(values: &[Option<&str>]) -> Arc<ResultSet> {
        set(usize::MAX, &[("t", Type::Text)], |w| {
            for v in values {
                match v {
                    Some(v) => w.str(0, v),
                    None => w.null(0),
                }
                w.end_row().unwrap();
            }
        })
    }
    fn go(s: &ResultSet, filters: &[Filter], sort: Option<(usize, bool)>) -> Vec<u32> {
        arrange(s, filters, sort.map(|(column, descending)| Sort { column, descending }), &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn numbers_sort_by_value_with_nulls_first() {
        let s = set(usize::MAX, &[("i", Type::Integer), ("f", Type::Float)], |w| {
            for (i, f) in [(Some(10), 0.5), (None, -1.5), (Some(-3), -0.0), (Some(9), 0.0), (Some(i64::MIN), 1e300)] {
                match i {
                    Some(i) => w.i64(0, i),
                    None => w.null(0),
                }
                w.f64(1, f);
                w.end_row().unwrap();
            }
        });
        assert_eq!(go(&s, &[], Some((0, false))), [1, 4, 2, 3, 0]);
        assert_eq!(go(&s, &[], Some((0, true))), [0, 3, 2, 4, 1]);
        assert_eq!(go(&s, &[], Some((1, false))), [1, 2, 3, 0, 4], "0 and -0 are equal and keep their order");
    }

    #[test]
    fn text_sorts_like_words_and_ignores_case() {
        let s = texts(&[Some("b"), Some("Ä"), None, Some("a"), Some("Z"), Some("B"), Some(""), Some("az")]);
        assert_eq!(go(&s, &[], Some((0, false))), [2, 6, 3, 1, 7, 0, 5, 4]);
        assert_eq!(go(&s, &[], Some((0, true))), [4, 0, 5, 7, 1, 3, 6, 2]);
    }

    #[test]
    fn moments_and_ids() {
        let moment = |ticks: i64, offset: i16| (i128::from(ticks) << 16) | i128::from(offset as u16);
        let s = set(usize::MAX, &[("o", Type::DateTimeOffset { scale: 0 }), ("g", Type::Guid)], |w| {
            for (o, g) in [(moment(20, -600), u128::MAX), (moment(10, 600), 0)] {
                w.i128(0, o);
                w.i128(1, g as i128);
                w.end_row().unwrap();
            }
            w.null(0);
            w.null(1);
            w.end_row().unwrap();
        });
        assert_eq!(go(&s, &[], Some((0, false))), [2, 1, 0]);
        assert_eq!(go(&s, &[], Some((1, false))), [2, 1, 0]);
    }

    #[test]
    fn filters_match_what_is_shown() {
        let s = texts(&[Some("Apple"), None, Some("pineAPPLE"), Some("ÄPFEL"), Some("")]);
        let f = |test| Filter { column: Some(0), test };
        assert_eq!(go(&s, &[f(Test::Contains("aPPle".into()))], None), [0, 2]);
        assert_eq!(go(&s, &[f(Test::Contains("äpf".into()))], None), [3]);
        assert_eq!(go(&s, &[f(Test::Is(None))], None), [1]);
        assert_eq!(go(&s, &[f(Test::Is(Some(String::new())))], None), [4], "empty is not NULL");
        assert_eq!(go(&s, &[f(Test::IsNot(None)), f(Test::IsNot(Some("Apple".into())))], None), [2, 3, 4]);
        assert_eq!(go(&s, &[Filter { column: None, test: Test::Contains("ine".into()) }], None), [2]);
    }

    #[test]
    fn large_results_agree_in_memory_and_on_disk() {
        for limit in [usize::MAX, 0] {
            let s = set(limit, &[("i", Type::Integer), ("t", Type::Text)], |w| {
                for r in 0..50_000i64 {
                    w.i64(0, r * 7919 % 50_000);
                    w.str(1, &format!("name {:05}", r * 7919 % 50_000));
                    w.end_row().unwrap();
                }
            });
            for column in [0, 1] {
                let v = View::arranged(s.clone(), Arc::new(go(&s, &[], Some((column, false)))));
                let mut t = String::new();
                for r in [0, 1, 25_000, 49_999] {
                    v.text(r, 0, 100, &mut t);
                    assert_eq!(t, r.to_string());
                }
            }
            let f = Filter { column: Some(1), test: Test::Contains("999".into()) };
            assert_eq!(go(&s, &[f], None).len(), 95);
        }
    }

    #[test]
    fn long_values_are_searched_to_the_end() {
        let long = format!("{}needle", "x".repeat(100_000));
        let s = texts(&[Some(&long), Some("short")]);
        assert_eq!(go(&s, &[Filter { column: None, test: Test::Contains("NEEDLE".into()) }], None), [0]);
    }

    #[test]
    fn stops_when_asked() {
        let s = texts(&[Some("a")]);
        let e = arrange(&s, &[], None, &AtomicBool::new(true)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
    }
}
