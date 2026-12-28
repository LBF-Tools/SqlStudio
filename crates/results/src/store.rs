//! One result set: a writer appends, readers format cells.

use crate::page::{Data, Long, Page, Values, write_bytes};
use crate::spill::Storage;
use crate::value::{Column, Type};
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

const PAGE_ROWS: usize = 4096;
/// A page of long text is closed early at this size.
const PAGE_BYTES: usize = 8 << 20;
/// The part of a long value that stays in its page.
const KEEP: usize = 64 << 10;
/// Pages read back from disk that stay in memory.
const CACHED_PAGES: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cell {
    Value,
    Null,
    /// The text was cut; the value has this many bytes.
    Cut(u64),
    /// The temp file could not be read.
    Unreadable,
}

#[derive(Debug)]
enum Slot {
    Memory(Arc<Page>),
    Disk { offset: u64, len: usize },
}

#[derive(Debug)]
pub struct ResultSet {
    columns: Vec<Column>,
    storage: Arc<Storage>,
    /// First row of each page, and the page.
    pages: RwLock<Vec<(u64, Slot)>>,
    cache: Mutex<VecDeque<(usize, Arc<Page>)>>,
    rows: AtomicU64,
    finished: AtomicBool,
    begun: Instant,
    shown: OnceLock<Duration>,
}

impl ResultSet {
    /// Creates an empty result set and the only writer for it.
    pub fn new(columns: Vec<Column>, storage: Arc<Storage>) -> (Arc<Self>, Writer) {
        let page = Page::new(&columns);
        let set = Arc::new(Self {
            columns,
            storage,
            pages: RwLock::default(),
            cache: Mutex::default(),
            rows: AtomicU64::new(0),
            finished: AtomicBool::new(false),
            begun: Instant::now(),
            shown: OnceLock::new(),
        });
        (set.clone(), Writer { set, page, error: None, text_size: 0 })
    }

    /// Called when rows are on the screen. Only the first time counts.
    pub fn mark_shown(&self) {
        self.shown.get_or_init(|| self.begun.elapsed());
    }

    /// Time from the first word of this result to its first rows on the screen.
    pub fn time_to_show(&self) -> Option<Duration> {
        self.shown.get().copied()
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// Rows that can be read now.
    pub fn rows(&self) -> u64 {
        self.rows.load(Ordering::Acquire)
    }

    /// True once no more rows will come.
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Replaces `out` with the text of a cell, cut at about `limit` bytes.
    pub fn text(&self, row: u64, column: usize, limit: usize, out: &mut String) -> Cell {
        out.clear();
        let Some((page, r)) = self.page_at(row) else { return Cell::Unreadable };
        page.columns[column].text(self.columns[column].ty, r, limit, out)
    }

    /// The whole text of a cell, however long. `None` for NULL. May read the disk.
    pub fn full_text(&self, row: u64, column: usize) -> io::Result<Option<String>> {
        let (page, r) = self.page_at(row).ok_or(io::ErrorKind::NotFound)?;
        let mut out = String::new();
        Ok(self.whole(&page, r, column, &mut out)?.then_some(out))
    }

    /// Replaces `out` with a complete value. Returns false for NULL.
    pub(crate) fn whole(&self, page: &Page, r: usize, column: usize, out: &mut String) -> io::Result<bool> {
        out.clear();
        let (data, ty) = (&page.columns[column], self.columns[column].ty);
        if let Some(l) = data.long(r) {
            let all = self.storage.read(l.offset, usize::try_from(l.len).map_err(io::Error::other)?)?;
            write_bytes(ty, &all, usize::MAX, out);
            return Ok(true);
        }
        Ok(data.text(ty, r, usize::MAX, out) != Cell::Null)
    }

    /// About how many bytes a row takes, long values included.
    pub(crate) fn row_size(&self) -> u64 {
        (self.storage.memory_used() as u64 + self.storage.disk_used()) / self.rows().max(1)
    }

    pub(crate) fn page_count(&self) -> usize {
        self.pages.read().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// First row of a page, and the page. Does not disturb the cache, so
    /// reading everything once keeps what is on screen in memory.
    pub(crate) fn page(&self, n: usize) -> io::Result<(u64, Arc<Page>)> {
        let pages = self.pages.read().unwrap_or_else(PoisonError::into_inner);
        let (first, slot) = pages.get(n).ok_or(io::ErrorKind::NotFound)?;
        let (first, offset, len) = match slot {
            Slot::Memory(p) => return Ok((*first, p.clone())),
            Slot::Disk { offset, len } => (*first, *offset, *len),
        };
        drop(pages);
        let page = Page::from_bytes(&self.columns, &self.storage.read(offset, len)?).ok_or(io::ErrorKind::InvalidData)?;
        Ok((first, Arc::new(page)))
    }

    pub(crate) fn page_at(&self, row: u64) -> Option<(Arc<Page>, usize)> {
        let pages = self.pages.read().unwrap_or_else(PoisonError::into_inner);
        let n = pages.partition_point(|p| p.0 <= row).checked_sub(1)?;
        let r = (row - pages[n].0) as usize;
        let (offset, len) = match &pages[n].1 {
            Slot::Memory(p) => return (r < p.rows).then(|| (p.clone(), r)),
            Slot::Disk { offset, len } => (*offset, *len),
        };
        drop(pages);
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let page = match cache.iter().position(|c| c.0 == n) {
            Some(i) => cache.remove(i)?.1,
            None => Arc::new(Page::from_bytes(&self.columns, &self.storage.read(offset, len).ok()?)?),
        };
        cache.push_front((n, page.clone()));
        cache.truncate(CACHED_PAGES);
        (r < page.rows).then_some((page, r))
    }
}

impl Drop for ResultSet {
    fn drop(&mut self) {
        let pages = self.pages.get_mut().unwrap_or_else(PoisonError::into_inner);
        let held = pages.iter().map(|p| if let Slot::Memory(p) = &p.1 { p.size() } else { 0 }).sum();
        self.storage.release(held);
    }
}

/// Appends rows. Push one value per column, then call [`end_row`](Self::end_row).
#[derive(Debug)]
pub struct Writer {
    set: Arc<ResultSet>,
    page: Page,
    /// The first disk error. Checked by `publish`, so pushing stays simple.
    error: Option<io::Error>,
    text_size: usize,
}

impl Writer {
    pub fn column_type(&self, column: usize) -> Type {
        self.set.columns[column].ty
    }

    pub fn null(&mut self, column: usize) {
        let row = self.page.rows;
        let c = &mut self.page.columns[column];
        c.set_null(row);
        match &mut c.values {
            Values::I64(v) => v.push(0),
            Values::F64(v) => v.push(0.0),
            Values::I128(v) => v.push(0),
            Values::Bytes { ends, data } => ends.push(data.len() as u32),
        }
    }

    pub fn i64(&mut self, column: usize, value: i64) {
        if let Values::I64(v) = &mut self.page.columns[column].values {
            v.push(value);
        }
    }

    pub fn f64(&mut self, column: usize, value: f64) {
        if let Values::F64(v) = &mut self.page.columns[column].values {
            v.push(value);
        }
    }

    pub fn i128(&mut self, column: usize, value: i128) {
        if let Values::I128(v) = &mut self.page.columns[column].values {
            v.push(value);
        }
    }

    pub fn str(&mut self, column: usize, value: &str) {
        self.bytes(column, value.as_bytes());
    }

    /// For text columns the bytes must be UTF-8.
    pub fn bytes(&mut self, column: usize, value: &[u8]) {
        let row = self.page.rows as u32;
        let Data { values: Values::Bytes { ends, data }, long, .. } = &mut self.page.columns[column] else { return };
        let mut kept = value;
        if value.len() > KEEP {
            match self.set.storage.write(value) {
                Ok(offset) => {
                    long.push(Long { row, offset, len: value.len() as u64 });
                    kept = &value[..KEEP];
                }
                Err(e) => self.error = self.error.take().or(Some(e)),
            }
        }
        data.extend_from_slice(kept);
        ends.push(data.len() as u32);
        self.text_size += kept.len();
    }

    /// Finishes a row. Fails if the temp file could not be written.
    pub fn end_row(&mut self) -> io::Result<()> {
        self.page.rows += 1;
        if self.page.rows >= PAGE_ROWS || self.text_size >= PAGE_BYTES { self.publish() } else { Ok(()) }
    }

    /// Rows not visible to readers yet.
    pub fn pending(&self) -> usize {
        self.page.rows
    }

    /// Makes the rows so far visible to readers.
    pub fn publish(&mut self) -> io::Result<()> {
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        if self.page.rows == 0 {
            return Ok(());
        }
        let mut page = std::mem::replace(&mut self.page, Page::new(&self.set.columns));
        self.text_size = 0;
        page.trim();
        self.add_page(page)
    }

    /// Adds finished rows behind the ones that are visible.
    pub(crate) fn add_page(&self, page: Page) -> io::Result<()> {
        let (rows, storage) = (page.rows as u64, &self.set.storage);
        let slot = if storage.reserve(page.size()) {
            Slot::Memory(Arc::new(page))
        } else {
            let b = page.to_bytes();
            Slot::Disk { offset: storage.write(&b)?, len: b.len() }
        };
        let mut pages = self.set.pages.write().unwrap_or_else(PoisonError::into_inner);
        let first = self.set.rows.load(Ordering::Relaxed);
        pages.push((first, slot));
        self.set.rows.store(first + rows, Ordering::Release);
        Ok(())
    }
}

impl Drop for Writer {
    /// Drops a half-written row and publishes the rest.
    fn drop(&mut self) {
        let _ = self.publish();
        self.set.finished.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns() -> Vec<Column> {
        [("i", Type::Integer), ("f", Type::Float), ("d", Type::Decimal { scale: 2 }), ("t", Type::Text), ("b", Type::Binary)]
            .map(|(n, ty)| Column { name: n.into(), type_name: String::new(), ty, nullable: true })
            .into()
    }
    fn fill(w: &mut Writer, rows: u64) {
        for r in 0..rows {
            w.i64(0, r as i64);
            if r % 3 == 0 {
                w.null(1)
            } else {
                w.f64(1, r as f64 / 2.0)
            }
            w.i128(2, i128::from(r) * 7);
            if r % 5 == 0 {
                w.null(3)
            } else {
                w.str(3, &format!("سلام {r}"))
            }
            w.bytes(4, &r.to_le_bytes()[..2]);
            w.end_row().unwrap();
        }
    }
    fn get(s: &ResultSet, r: u64, c: usize) -> (Cell, String) {
        let mut t = String::new();
        let k = s.text(r, c, 1000, &mut t);
        (k, t)
    }
    fn verify(s: &ResultSet, rows: u64) {
        assert_eq!(s.rows(), rows);
        for r in (0..rows).step_by(37).chain([rows - 1]) {
            assert_eq!(get(s, r, 0), (Cell::Value, r.to_string()));
            assert_eq!(get(s, r, 1), if r % 3 == 0 { (Cell::Null, String::new()) } else { (Cell::Value, (r as f64 / 2.0).to_string()) });
            assert_eq!(get(s, r, 2).1, format!("{}.{:02}", r * 7 / 100, r * 7 % 100));
            assert_eq!(get(s, r, 3), if r % 5 == 0 { (Cell::Null, String::new()) } else { (Cell::Value, format!("سلام {r}")) });
        }
    }

    #[test]
    fn same_answers_from_memory_and_disk() {
        for limit in [usize::MAX, 300_000, 0] {
            let storage = Arc::new(Storage::new(limit));
            let (s, mut w) = ResultSet::new(columns(), storage.clone());
            fill(&mut w, 20_000);
            drop(w);
            assert!(s.is_finished());
            verify(&s, 20_000);
            assert_eq!(storage.disk_used() > 0, limit != usize::MAX);
            assert!(storage.memory_used() <= limit);
            drop(s);
            assert_eq!(storage.memory_used(), 0, "budget is given back");
        }
    }

    #[test]
    fn rows_appear_when_published() {
        let (s, mut w) = ResultSet::new(columns(), Arc::new(Storage::new(usize::MAX)));
        fill(&mut w, 10);
        assert_eq!((s.rows(), w.pending()), (0, 10));
        w.publish().unwrap();
        assert_eq!((s.rows(), s.is_finished()), (10, false));
        assert_eq!(get(&s, 10, 0).0, Cell::Unreadable, "past the end");
    }

    #[test]
    fn long_values_are_cut_but_kept_whole_on_disk() {
        let (s, mut w) = ResultSet::new(columns(), Arc::new(Storage::new(usize::MAX)));
        let long = "é".repeat(100_000);
        w.i64(0, 1);
        w.null(1);
        w.null(2);
        w.str(3, &long);
        w.bytes(4, &vec![0xAB; 70_000]);
        w.end_row().unwrap();
        drop(w);
        let (k, t) = get(&s, 0, 3);
        assert_eq!(k, Cell::Cut(200_000));
        assert_eq!(t, "é".repeat(500));
        assert_eq!(s.full_text(0, 3).unwrap().unwrap(), long);
        assert_eq!(get(&s, 0, 4).0, Cell::Cut(70_000));
        assert_eq!(s.full_text(0, 4).unwrap().unwrap().len(), 2 + 140_000);
        assert_eq!(s.full_text(0, 1).unwrap(), None);
    }

    #[test]
    fn half_a_row_is_dropped() {
        for limit in [usize::MAX, 0] {
            let (s, mut w) = ResultSet::new(columns(), Arc::new(Storage::new(limit)));
            fill(&mut w, 50);
            w.i64(0, 999);
            w.null(1); // cancelled here
            drop(w);
            verify(&s, 50);
        }
    }

    #[test]
    fn readers_see_consistent_rows_while_writing() {
        let (s, mut w) = ResultSet::new(columns(), Arc::new(Storage::new(200_000)));
        let t = std::thread::spawn(move || fill(&mut w, 60_000));
        while !s.is_finished() {
            if let Some(r) = s.rows().checked_sub(1) {
                assert_eq!(get(&s, r, 0).1, r.to_string());
                assert_eq!(get(&s, r / 2, 0).1, (r / 2).to_string());
            }
        }
        t.join().unwrap();
        verify(&s, 60_000);
    }
}
