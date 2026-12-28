//! An immutable block of rows, and its form on disk.

use crate::store::Cell;
use crate::value::{Column, Layout, Type, write_hex};

#[derive(Debug, Default)]
pub(crate) struct Page {
    pub rows: usize,
    pub columns: Vec<Data>,
}

#[derive(Clone, Debug)]
pub(crate) struct Data {
    /// One bit per row, set when the value is NULL.
    pub nulls: Vec<u64>,
    pub values: Values,
    /// Values too long to keep whole.
    pub long: Vec<Long>,
}

#[derive(Clone, Debug)]
pub(crate) enum Values {
    I64(Vec<i64>),
    F64(Vec<f64>),
    I128(Vec<i128>),
    Bytes { ends: Vec<u32>, data: Vec<u8> },
}

/// Where the whole of a cut value is in the temp file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Long {
    pub row: u32,
    pub offset: u64,
    pub len: u64,
}

impl Data {
    pub fn new(layout: Layout) -> Self {
        let values = match layout {
            Layout::I64 => Values::I64(vec![]),
            Layout::F64 => Values::F64(vec![]),
            Layout::I128 => Values::I128(vec![]),
            Layout::Bytes => Values::Bytes { ends: vec![], data: vec![] },
        };
        Self { nulls: vec![], values, long: vec![] }
    }

    pub fn is_null(&self, row: usize) -> bool {
        self.nulls.get(row / 64).is_some_and(|w| w >> (row % 64) & 1 == 1)
    }

    pub fn set_null(&mut self, row: usize) {
        if self.nulls.len() <= row / 64 {
            self.nulls.resize(row / 64 + 1, 0);
        }
        self.nulls[row / 64] |= 1 << (row % 64);
    }

    /// Bytes of one value. Only for the byte layout.
    pub fn bytes(&self, row: usize) -> &[u8] {
        let Values::Bytes { ends, data } = &self.values else { return &[] };
        let from = if row == 0 { 0 } else { ends[row - 1] as usize };
        &data[from..ends[row] as usize]
    }

    /// The place of a value that is not whole in this page.
    pub fn long(&self, row: usize) -> Option<&Long> {
        self.long.iter().find(|l| l.row as usize == row)
    }

    /// Appends the text of a value, cut at about `limit` bytes.
    pub fn text(&self, ty: Type, row: usize, limit: usize, out: &mut String) -> Cell {
        if self.is_null(row) {
            return Cell::Null;
        }
        match &self.values {
            Values::I64(v) => ty.write_i64(v[row], out),
            Values::F64(v) => ty.write_f64(v[row], out),
            Values::I128(v) => ty.write_i128(v[row], out),
            Values::Bytes { .. } => {
                let (kept, long) = (self.bytes(row), self.long(row));
                let shown = write_bytes(ty, kept, limit, out);
                if long.is_some() || shown < kept.len() {
                    return Cell::Cut(long.map_or(kept.len() as u64, |l| l.len));
                }
            }
        }
        Cell::Value
    }

    fn size(&self) -> usize {
        let values = match &self.values {
            Values::I64(v) => v.len() * 8,
            Values::F64(v) => v.len() * 8,
            Values::I128(v) => v.len() * 16,
            Values::Bytes { ends, data } => ends.len() * 4 + data.len(),
        };
        values + self.nulls.len() * 8 + self.long.len() * 24
    }

    /// Drops values of an unfinished row, then gives back spare memory.
    fn trim(&mut self, rows: usize) {
        self.long.retain(|l| (l.row as usize) < rows);
        match &mut self.values {
            Values::I64(v) => v.truncate(rows),
            Values::F64(v) => v.truncate(rows),
            Values::I128(v) => v.truncate(rows),
            Values::Bytes { ends, data } => {
                ends.truncate(rows);
                data.truncate(ends.last().copied().unwrap_or(0) as usize);
            }
        }
        match &mut self.values {
            Values::I64(v) => v.shrink_to_fit(),
            Values::F64(v) => v.shrink_to_fit(),
            Values::I128(v) => v.shrink_to_fit(),
            Values::Bytes { ends, data } => {
                ends.shrink_to_fit();
                data.shrink_to_fit();
            }
        }
    }
}

impl Page {
    pub fn new(columns: &[Column]) -> Self {
        Self { rows: 0, columns: columns.iter().map(|c| Data::new(c.ty.layout())).collect() }
    }

    pub fn size(&self) -> usize {
        self.columns.iter().map(Data::size).sum()
    }

    /// Leaves exactly the finished rows, in no more memory than they need.
    pub fn trim(&mut self) {
        let rows = self.rows;
        self.columns.iter_mut().for_each(|c| c.trim(rows));
    }

    /// The columns' types are known to the reader, so only lengths are stored.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(self.size() + self.columns.len() * 24 + 8);
        put(&mut o, [self.rows as u64], u64::to_le_bytes);
        for c in &self.columns {
            put(&mut o, [c.nulls.len() as u64, c.long.len() as u64], u64::to_le_bytes);
            put(&mut o, c.nulls.iter().copied(), u64::to_le_bytes);
            for l in &c.long {
                put(&mut o, [u64::from(l.row), l.offset, l.len], u64::to_le_bytes);
            }
            match &c.values {
                Values::I64(v) => put(&mut o, v.iter().copied(), i64::to_le_bytes),
                Values::F64(v) => put(&mut o, v.iter().copied(), f64::to_le_bytes),
                Values::I128(v) => put(&mut o, v.iter().copied(), i128::to_le_bytes),
                Values::Bytes { ends, data } => {
                    put(&mut o, ends.iter().copied(), u32::to_le_bytes);
                    o.extend_from_slice(data);
                }
            }
        }
        o
    }

    /// Returns `None` if the bytes are not a page with these columns.
    pub fn from_bytes(columns: &[Column], b: &[u8]) -> Option<Self> {
        let mut r = Reader(b);
        let rows = usize::try_from(r.u64()?).ok()?;
        let mut page = Self { rows, columns: Vec::with_capacity(columns.len()) };
        for c in columns {
            let (nulls, long) = (r.u64()? as usize, r.u64()? as usize);
            let nulls = r.many(nulls, u64::from_le_bytes)?;
            let long = (0..long).map(|_| Some(Long { row: r.u64()? as u32, offset: r.u64()?, len: r.u64()? })).collect::<Option<_>>()?;
            let values = match c.ty.layout() {
                Layout::I64 => Values::I64(r.many(rows, i64::from_le_bytes)?),
                Layout::F64 => Values::F64(r.many(rows, f64::from_le_bytes)?),
                Layout::I128 => Values::I128(r.many(rows, i128::from_le_bytes)?),
                Layout::Bytes => {
                    let ends = r.many(rows, u32::from_le_bytes)?;
                    let data = r.take(ends.last().copied().unwrap_or(0) as usize)?.to_vec();
                    Values::Bytes { ends, data }
                }
            };
            page.columns.push(Data { nulls, values, long });
        }
        Some(page)
    }
}

/// Writes at most `limit` bytes of a value, never splitting a character.
/// Returns how many were used.
pub(crate) fn write_bytes(ty: Type, b: &[u8], limit: usize, out: &mut String) -> usize {
    if ty == Type::Binary {
        let n = b.len().min(limit / 2);
        write_hex(&b[..n], out);
        return n;
    }
    // The writer only accepts valid UTF-8, but may cut it anywhere.
    let s = match std::str::from_utf8(b) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&b[..e.valid_up_to()]).unwrap_or_default(),
    };
    let n = s.floor_char_boundary(limit.min(s.len()));
    out.push_str(&s[..n]);
    n
}

fn put<T, const N: usize>(o: &mut Vec<u8>, v: impl IntoIterator<Item = T>, f: impl Fn(T) -> [u8; N]) {
    v.into_iter().for_each(|x| o.extend_from_slice(&f(x)));
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn many<T, const N: usize>(&mut self, n: usize, f: impl Fn([u8; N]) -> T) -> Option<Vec<T>> {
        Some(self.take(n.checked_mul(N)?)?.as_chunks::<N>().0.iter().map(|c| f(*c)).collect())
    }
}
