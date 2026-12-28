//! Reads records one after the other, however large the file is.

use std::io::{self, Read};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Encoding {
    #[default]
    Utf8,
    Utf16,
    Utf16Big,
    /// The computer's own code page, as Excel and older tools save it.
    CodePage,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16 => "UTF-16",
            Encoding::Utf16Big => "UTF-16 big endian",
            Encoding::CodePage => "Windows code page",
        }
    }
}

/// How a file is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Format {
    pub encoding: Encoding,
    /// What stands between two values: a comma, semicolon, tab or bar.
    pub separator: u8,
    /// The first record has the names of the columns.
    pub header: bool,
}

pub const SEPARATORS: [u8; 4] = *b",;\t|";

impl Format {
    /// Guesses from the beginning of a file.
    pub fn guess(path: &Path) -> io::Result<Self> {
        let mut start = vec![];
        std::fs::File::open(path)?.take(256 << 10).read_to_end(&mut start)?;
        let encoding = guess_encoding(&start)?;
        let whole = Self { encoding, separator: b',', header: false };
        let tried = SEPARATORS.map(|separator| {
            let mut records = Reader::new(&start[..], Self { separator, ..whole });
            let (mut counts, mut record) = (vec![], Record::default());
            // The last one may be cut off, also in the middle of a quote.
            while counts.len() < 200 && records.next(&mut record).is_ok_and(|more| more) {
                counts.push(record.len());
            }
            let most = counts.first().copied().unwrap_or(0);
            let same = counts.iter().filter(|c| **c == most).count();
            // All records with the same number of values tell more than many values.
            let steady = if most > 1 { same * 100 / counts.len().max(1) } else { 0 };
            (steady, most, separator)
        });
        let best = tried.into_iter().max_by_key(|(steady, most, _)| (*steady, *most)).filter(|t| t.0 > 0);
        let separator = best.map_or(b',', |b| b.2);
        let format = Self { separator, ..whole };
        Ok(Self { header: has_header(&start, format), ..format })
    }
}

/// A line of names has a different text in each column, and none of them is a value
/// of another type.
fn has_header(start: &[u8], format: Format) -> bool {
    let mut record = Record::default();
    if !Reader::new(start, format).next(&mut record).is_ok_and(|more| more) {
        return false;
    }
    let names: Vec<String> = record.values().map(|(t, _)| t.trim().to_lowercase()).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    sorted.dedup();
    sorted.len() == names.len() && names.iter().all(|n| !n.is_empty() && !crate::value::is_typed(n))
}

fn guess_encoding(start: &[u8]) -> io::Result<Encoding> {
    Ok(match start {
        [0xEF, 0xBB, 0xBF, ..] => Encoding::Utf8,
        [0xFF, 0xFE, ..] => Encoding::Utf16,
        [0xFE, 0xFF, ..] => Encoding::Utf16Big,
        _ if start.contains(&0) => {
            // Without a mark: Latin letters have a zero in every other byte.
            let zeros = |from: usize| start.iter().skip(from).step_by(2).filter(|b| **b == 0).count();
            let (first, second) = (zeros(0), zeros(1));
            match start.len() / 4 {
                n if second > n && first == 0 => Encoding::Utf16,
                n if first > n && second == 0 => Encoding::Utf16Big,
                _ => return Err(io::Error::other("This does not look like a text file.")),
            }
        }
        _ => match std::str::from_utf8(start) {
            Ok(_) => Encoding::Utf8,
            // Cut off in the middle of a letter.
            Err(e) if e.error_len().is_none() => Encoding::Utf8,
            Err(_) => Encoding::CodePage,
        },
    })
}

/// One record. It is used again for the next one, so that reading allocates
/// nothing.
#[derive(Default, Debug)]
pub struct Record {
    text: String,
    /// Where each value ends, and whether it was in quotes.
    ends: Vec<(usize, bool)>,
    /// The line it begins in, from 1.
    pub line: u64,
}

impl Record {
    pub fn len(&self) -> usize {
        self.ends.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
    pub fn value(&self, i: usize) -> Option<(&str, bool)> {
        let (end, quoted) = *self.ends.get(i)?;
        let start = if i == 0 { 0 } else { self.ends[i - 1].0 };
        Some((&self.text[start..end], quoted))
    }
    pub fn values(&self) -> impl Iterator<Item = (&str, bool)> {
        (0..self.len()).filter_map(|i| self.value(i))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// At the beginning of a value.
    Start,
    Plain,
    Quoted,
    /// After a quote inside quotes: the end, or the first half of a real one.
    Quote,
}

const CHUNK: usize = 1 << 20;
/// A file where no line ends in this much is not one with rows.
const LONGEST_LINE: usize = 64 << 20;

pub struct Reader<R> {
    from: R,
    format: Format,
    bytes: Vec<u8>,
    /// Decoded, and read up to `at`.
    text: String,
    at: usize,
    line: u64,
    done: bool,
    began: bool,
    /// Bytes read from the file so far.
    pub consumed: u64,
}

impl<R: Read> Reader<R> {
    pub fn new(from: R, format: Format) -> Self {
        Self { from, format, bytes: vec![], text: String::new(), at: 0, line: 1, done: false, began: false, consumed: 0 }
    }

    /// Reads and decodes up to the end of a line, so that no letter is cut.
    /// `false` at the end of the file.
    fn fill(&mut self) -> io::Result<bool> {
        self.text.clear();
        self.at = 0;
        let mut looked = 0;
        let end = loop {
            if self.done {
                break self.bytes.len();
            }
            let had = self.bytes.len();
            let n = (&mut self.from).take(CHUNK as u64).read_to_end(&mut self.bytes)?;
            self.consumed += n as u64;
            self.done = n < CHUNK;
            if !self.began {
                self.began = true;
                let mark: &[u8] = match self.format.encoding {
                    Encoding::Utf8 => &[0xEF, 0xBB, 0xBF],
                    Encoding::Utf16 => &[0xFF, 0xFE],
                    Encoding::Utf16Big => &[0xFE, 0xFF],
                    Encoding::CodePage => &[],
                };
                if self.bytes.starts_with(mark) {
                    self.bytes.drain(..mark.len());
                }
            }
            if self.done {
                break self.bytes.len();
            }
            if let Some(end) = last_line_end(&self.bytes, looked, self.format.encoding) {
                break end;
            }
            looked = had.min(self.bytes.len()) & !1;
            if self.bytes.len() > LONGEST_LINE {
                return Err(io::Error::other("The file has a line of more than 64 MB. It does not look like a file with rows."));
            }
        };
        if end == 0 {
            return Ok(false);
        }
        decode(&self.bytes[..end], self.format.encoding, &mut self.text)?;
        self.bytes.drain(..end);
        Ok(true)
    }

    /// Reads the next record. `false` at the end. Empty lines are no records.
    pub fn next(&mut self, record: &mut Record) -> io::Result<bool> {
        record.text.clear();
        record.ends.clear();
        record.line = self.line;
        let (mut state, separator) = (State::Start, self.format.separator);
        let mut was_quoted = false;
        loop {
            if self.at >= self.text.len() && !self.fill()? {
                return match state {
                    State::Quoted => {
                        let text = format!("The quote that opens in the record of line {} is never closed.", record.line);
                        Err(io::Error::new(io::ErrorKind::UnexpectedEof, text))
                    }
                    State::Start if record.ends.is_empty() => Ok(false),
                    _ => {
                        record.ends.push((record.text.len(), was_quoted));
                        Ok(true)
                    }
                };
            }
            let bytes = &self.text.as_bytes()[self.at..];
            if state == State::Quoted {
                let n = bytes.iter().position(|b| *b == b'"').unwrap_or(bytes.len());
                self.line += bytes[..n].iter().filter(|b| **b == b'\n').count() as u64;
                record.text.push_str(&self.text[self.at..self.at + n]);
                self.at += n;
                if n < bytes.len() {
                    self.at += 1;
                    state = State::Quote;
                }
                continue;
            }
            match bytes[0] {
                b'"' if state == State::Start => {
                    (state, was_quoted) = (State::Quoted, true);
                    self.at += 1;
                }
                b'"' if state == State::Quote => {
                    record.text.push('"');
                    state = State::Quoted;
                    self.at += 1;
                }
                b if b == separator => {
                    record.ends.push((record.text.len(), was_quoted));
                    (state, was_quoted) = (State::Start, false);
                    self.at += 1;
                }
                b'\n' => {
                    self.at += 1;
                    self.line += 1;
                    if state == State::Start && record.ends.is_empty() {
                        record.line = self.line;
                        continue;
                    }
                    record.ends.push((record.text.len(), was_quoted));
                    return Ok(true);
                }
                // Alone it belongs to the value.
                b'\r' if bytes.get(1) == Some(&b'\n') => self.at += 1,
                _ => {
                    let stop = |b: &u8| *b == separator || *b == b'\n' || *b == b'\r';
                    // At least one, for a return that ends no line.
                    let n = 1 + bytes[1..].iter().position(stop).unwrap_or(bytes.len() - 1);
                    record.text.push_str(&self.text[self.at..self.at + n]);
                    self.at += n;
                    state = State::Plain;
                }
            }
        }
    }
}

/// The end of the last whole line, in bytes. Everything before `from` was
/// looked at before.
fn last_line_end(b: &[u8], from: usize, e: Encoding) -> Option<usize> {
    let wide = |unit: [u8; 2]| {
        let pairs = b[from..].as_chunks::<2>().0;
        pairs.iter().rposition(|p| *p == unit).map(|i| from + i * 2 + 2)
    };
    match e {
        Encoding::Utf16 => wide([b'\n', 0]),
        Encoding::Utf16Big => wide([0, b'\n']),
        _ => b[from..].iter().rposition(|x| *x == b'\n').map(|i| from + i + 1),
    }
}

fn decode(b: &[u8], e: Encoding, out: &mut String) -> io::Result<()> {
    let bad = |text| io::Error::new(io::ErrorKind::InvalidData, text);
    let wide = |b: &[u8], read: fn([u8; 2]) -> u16, out: &mut String| {
        for c in char::decode_utf16(b.as_chunks::<2>().0.iter().map(|p| read(*p))) {
            out.push(c.map_err(|_| bad("The file is not valid UTF-16 text."))?);
        }
        Ok(())
    };
    match e {
        Encoding::Utf8 => {
            out.push_str(std::str::from_utf8(b).map_err(|_| bad("The file is not valid UTF-8 text."))?);
            Ok(())
        }
        Encoding::Utf16 => wide(b, u16::from_le_bytes, out),
        Encoding::Utf16Big => wide(b, u16::from_be_bytes, out),
        Encoding::CodePage => from_code_page(b, out),
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MultiByteToWideChar(page: u32, flags: u32, from: *const u8, len: i32, to: *mut u16, room: i32) -> i32;
}

fn from_code_page(b: &[u8], out: &mut String) -> io::Result<()> {
    const ANSI: u32 = 0;
    if b.is_empty() {
        return Ok(());
    }
    let len = i32::try_from(b.len()).map_err(io::Error::other)?;
    let mut wide = vec![0u16; b.len()];
    // SAFETY: a code page never gives more units than bytes, and both lengths
    // are those of the buffers.
    let n = unsafe { MultiByteToWideChar(ANSI, 0, b.as_ptr(), len, wide.as_mut_ptr(), len) };
    if n <= 0 {
        return Err(io::Error::last_os_error());
    }
    out.extend(char::decode_utf16(wide[..n as usize].iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type Row = (u64, Vec<(String, bool)>);
    fn all(bytes: &[u8], format: Format) -> io::Result<Vec<Row>> {
        let (mut r, mut record, mut out) = (Reader::new(bytes, format), Record::default(), vec![]);
        while r.next(&mut record)? {
            out.push((record.line, record.values().map(|(t, q)| (t.to_string(), q)).collect()));
        }
        Ok(out)
    }
    fn plain(text: &str) -> Vec<(u64, Vec<String>)> {
        let f = Format { encoding: Encoding::Utf8, separator: b',', header: false };
        all(text.as_bytes(), f).unwrap().into_iter().map(|(l, v)| (l, v.into_iter().map(|v| v.0).collect())).collect()
    }
    fn row(line: u64, values: &[&str]) -> (u64, Vec<String>) {
        (line, values.iter().map(|v| v.to_string()).collect())
    }

    #[test]
    fn quotes_lines_and_empty_values() {
        assert_eq!(plain("a,b\r\n1,\n"), [row(1, &["a", "b"]), row(2, &["1", ""])]);
        assert_eq!(plain("a,b\n,"), [row(1, &["a", "b"]), row(2, &["", ""])], "no line end after the last");
        assert_eq!(plain("\"x,\"\"y\"\"\",\"1\r\n2\"\nz,w"), [row(1, &["x,\"y\"", "1\r\n2"]), row(3, &["z", "w"])]);
        assert_eq!(plain("a\n\n\r\nb\n"), [row(1, &["a"]), row(4, &["b"])], "empty lines are left out");
        assert_eq!(plain("5\" pipe,\"a\"b\n"), [row(1, &["5\" pipe", "ab"])], "a quote inside is a letter");
        assert_eq!(plain("a\rb,c"), [row(1, &["a\rb", "c"])]);
        assert_eq!(plain("\"\"\n"), [row(1, &[""])]);
        assert!(plain("").is_empty());
        let f = Format { encoding: Encoding::Utf8, separator: b',', header: false };
        assert_eq!(all(b"\"\",", f).unwrap()[0].1, [(String::new(), true), (String::new(), false)], "quotes make an empty text");
        let e = all(b"a\nb,\"c\n", f).unwrap_err().to_string();
        assert!(e.contains("line 2"), "{e}");
    }

    #[test]
    fn large_files_are_read_in_parts() {
        let line = |i: usize| format!("{i},\"a \u{e9}\u{1f600}\nb\",{}", "x".repeat(i % 90));
        let text = (0..60_000).map(line).collect::<Vec<_>>().join("\r\n");
        assert!(text.len() > 3 * CHUNK);
        let wide = |big: bool| text.encode_utf16().flat_map(|u| if big { u.to_be_bytes() } else { u.to_le_bytes() }).collect::<Vec<u8>>();
        for (bytes, encoding) in
            [(text.clone().into_bytes(), Encoding::Utf8), (wide(false), Encoding::Utf16), (wide(true), Encoding::Utf16Big)]
        {
            let rows = all(&bytes, Format { encoding, separator: b',', header: false }).unwrap();
            assert_eq!(rows.len(), 60_000);
            for (i, (at, values)) in rows.iter().enumerate() {
                assert_eq!(*at, i as u64 * 2 + 1);
                assert_eq!(
                    (values[0].0.as_str(), values[1].0.as_str(), values[2].0.len()),
                    (&*i.to_string(), "a \u{e9}\u{1f600}\nb", i % 90)
                );
            }
        }
    }

    #[test]
    fn the_format_is_guessed() {
        let path = std::env::temp_dir().join(format!("flat_guess_{}.csv", std::process::id()));
        let guess = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            Format::guess(&path).map(|f| (f.encoding, f.separator as char, f.header))
        };
        assert_eq!(guess(b"Id,Name\n1,\"a;b;c\"\n").unwrap(), (Encoding::Utf8, ',', true));
        assert_eq!(guess(b"1;2,5\n2;3,5\n").unwrap(), (Encoding::Utf8, ';', false));
        assert_eq!(guess(b"\xEF\xBB\xBFa\tb\n1\t2\n").unwrap(), (Encoding::Utf8, '\t', true));
        assert_eq!(guess(b"a|b\ncaf\xE9|2\n").unwrap(), (Encoding::CodePage, '|', true));
        assert_eq!(guess(b"Name\nAnn\n").unwrap(), (Encoding::Utf8, ',', true));
        assert!(!guess(b"a,a\n1,2\n").unwrap().2, "the same name twice");
        let wide: Vec<u8> = "a;b\n1;2\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(guess(&wide).unwrap(), (Encoding::Utf16, ';', true), "without a mark");
        assert!(guess(b"MZ\0\0\0\x01\x02\x03").is_err());
        assert_eq!(guess(b"").unwrap(), (Encoding::Utf8, ',', false));
        std::fs::remove_file(&path).unwrap();
    }
}
