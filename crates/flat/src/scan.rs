//! Reads a whole file once, to know what every row has. A sample of the first
//! rows would be faster, and wrong as soon as row 100,000 is different.

use crate::read::{Encoding, Format, Reader, Record};
use crate::value::{DateOrder, Reading, Written, is_guid, is_nothing, moment, number, yes_or_no};
use std::io;
use std::path::Path;

/// Why a file could not be read to its end.
#[derive(Debug)]
pub enum Stop {
    Cancelled,
    File(io::Error),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::Cancelled => f.write_str("It was stopped."),
            Stop::File(e) => e.fmt(f),
        }
    }
}

/// What all values of a column have in common.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Column {
    pub name: String,
    /// The first different values.
    pub examples: Vec<String>,
    /// Rows without a value.
    pub empty: u64,
    filled: u64,
    /// Units of UTF-16, as the server counts them.
    longest: usize,
    numbers: Option<Numbers>,
    moments: Option<Moments>,
    guids: bool,
    answers: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Numbers {
    whole: usize,
    fraction: usize,
    dot: bool,
    comma: bool,
    exponent: bool,
    /// Fits into `int` and `bigint`.
    beyond_int: bool,
    beyond_big: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Moments {
    dated: u64,
    timed: u64,
    zoned: u64,
    digits: u8,
    /// Texts such as `03/04/2024`, and whether they are dates in either order.
    open: bool,
    not_day_first: bool,
    not_month_first: bool,
}

/// What a file has.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Scan {
    pub format: Format,
    pub rows: u64,
    pub columns: Vec<Column>,
    /// Rows with more or fewer values than the first one: how many, and of the
    /// first of them the line and the number of its values.
    pub uneven: Option<(u64, u64, usize)>,
}

const EXAMPLES: usize = 3;
/// The server's limit for the columns of a table.
const MOST_COLUMNS: usize = 1024;

impl Column {
    fn new(name: String) -> Self {
        Self {
            name,
            examples: vec![],
            empty: 0,
            filled: 0,
            longest: 0,
            numbers: Some(Numbers::default()),
            moments: Some(Moments::default()),
            guids: true,
            answers: true,
        }
    }

    fn add(&mut self, text: &str, quoted: bool) {
        if is_nothing(text, quoted) {
            self.empty += 1;
            return;
        }
        self.filled += 1;
        let units = if text.is_ascii() { text.len() } else { text.encode_utf16().count() };
        self.longest = self.longest.max(units);
        if self.examples.len() < EXAMPLES && !self.examples.iter().any(|e| e == text) {
            self.examples.push(text.chars().take(100).collect());
        }
        let t = text.trim();
        if let Some(n) = &mut self.numbers {
            match number(t) {
                // `007` is an article number, not seven.
                Some(x) if !x.padded => {
                    n.whole = n.whole.max(x.whole.len());
                    n.fraction = n.fraction.max(x.fraction.len());
                    n.dot |= x.point == Some(b'.');
                    n.comma |= x.point == Some(b',');
                    n.exponent |= x.exponent.is_some();
                    let value = if x.whole.len() > 19 { i128::MAX } else { x.whole.parse().unwrap_or(0) };
                    let value = if x.negative { -value } else { value };
                    n.beyond_int |= i32::try_from(value).is_err();
                    n.beyond_big |= i64::try_from(value).is_err();
                }
                _ => self.numbers = None,
            }
        }
        if let Some(m) = &mut self.moments {
            match moment(t) {
                Some(x) => {
                    m.dated += u64::from(x.date.is_some());
                    m.timed += u64::from(x.time.is_some());
                    m.zoned += u64::from(x.offset.is_some());
                    m.digits = m.digits.max(x.part.1);
                    if matches!(x.date, Some((.., Some(Written::Open(..))))) {
                        m.open = true;
                        m.not_day_first |= x.day(DateOrder::Day).is_none();
                        m.not_month_first |= x.day(DateOrder::Month).is_none();
                    }
                    if m.not_day_first && m.not_month_first {
                        self.moments = None;
                    }
                }
                None => self.moments = None,
            }
        }
        self.guids = self.guids && is_guid(t);
        self.answers = self.answers && yes_or_no(t).is_some();
    }

    /// Whether it has a name or a value. One without either comes from a
    /// separator at the end of every line.
    pub fn is_blank(&self) -> bool {
        self.filled == 0 && self.name.starts_with("Column")
    }

    /// The type for a new table: nothing is lost, and a little more would fit too.
    pub fn sql_type(&self, reading: Reading) -> String {
        if self.filled == 0 {
            return "nvarchar(255)".into();
        }
        if self.answers {
            return "bit".into();
        }
        if self.guids {
            return "uniqueidentifier".into();
        }
        if let Some(t) = self.numbers.and_then(|n| n.sql_type(reading)) {
            return t;
        }
        if let Some(t) = self.moments.and_then(|m| m.sql_type(self.filled, reading)) {
            return t;
        }
        match [50, 100, 255, 500, 1000, 2000, 4000].into_iter().find(|n| *n >= self.longest) {
            Some(n) => format!("nvarchar({n})"),
            None => "nvarchar(max)".into(),
        }
    }
}

impl Numbers {
    fn sql_type(self, reading: Reading) -> Option<String> {
        if if reading.decimal_comma { self.dot } else { self.comma } {
            return None;
        }
        if self.exponent {
            return Some("float".into());
        }
        if self.fraction == 0 && !self.dot && !self.comma {
            if !self.beyond_int {
                return Some("int".into());
            }
            if !self.beyond_big {
                return Some("bigint".into());
            }
        }
        let digits = self.whole + self.fraction;
        (digits <= 38).then(|| format!("decimal({}, {})", if digits <= 18 { 18 } else { 38 }, self.fraction))
    }
}

impl Moments {
    fn sql_type(self, filled: u64, reading: Reading) -> Option<String> {
        let wrong_order = match reading.dates {
            DateOrder::Unknown => true,
            DateOrder::Day => self.not_day_first,
            DateOrder::Month => self.not_month_first,
        };
        if self.open && wrong_order {
            return None;
        }
        let digits = match self.digits {
            0 => 0,
            1..=3 => 3,
            4..=7 => 7,
            _ => return None,
        };
        match (self.dated, self.timed, self.zoned) {
            (d, 0, 0) if d == filled => Some("date".into()),
            (0, t, 0) if t == filled => Some(format!("time({digits})")),
            (d, _, 0) if d == filled => Some(format!("datetime2({digits})")),
            (d, _, z) if d == filled && z == filled => Some(format!("datetimeoffset({digits})")),
            _ => None,
        }
    }
}

impl Scan {
    /// Reads the file. `progress` gets the bytes read so far and says whether to
    /// go on.
    pub fn of(path: &Path, format: Format, mut progress: impl FnMut(u64) -> bool) -> Result<Self, Stop> {
        match Self::once(path, format, &mut progress) {
            // The first letter that is no UTF-8 may come late.
            Err(Stop::File(e)) if format.encoding == Encoding::Utf8 && e.kind() == io::ErrorKind::InvalidData => {
                Self::once(path, Format { encoding: Encoding::CodePage, ..format }, &mut progress)
            }
            r => r,
        }
    }

    fn once(path: &Path, format: Format, progress: &mut dyn FnMut(u64) -> bool) -> Result<Self, Stop> {
        let mut reader = Reader::new(std::fs::File::open(path).map_err(Stop::File)?, format);
        let mut record = Record::default();
        let mut scan = Self { format, rows: 0, columns: vec![], uneven: None };
        let mut first = true;
        let mut told = 0;
        while reader.next(&mut record).map_err(Stop::File)? {
            if reader.consumed != told {
                told = reader.consumed;
                if !progress(told) {
                    return Err(Stop::Cancelled);
                }
            }
            if std::mem::take(&mut first) {
                if record.len() > MOST_COLUMNS {
                    let text = format!("The first line has {} values. A table can have {MOST_COLUMNS} columns.", record.len());
                    return Err(Stop::File(io::Error::other(text)));
                }
                let names = names(if format.header { Some(&record) } else { None }, record.len());
                scan.columns = names.into_iter().map(Column::new).collect();
                if format.header {
                    continue;
                }
            }
            scan.rows += 1;
            if record.len() != scan.columns.len() {
                let (count, ..) = scan.uneven.get_or_insert((0, record.line, record.len()));
                *count += 1;
                continue;
            }
            for (c, (text, quoted)) in scan.columns.iter_mut().zip(record.values()) {
                c.add(text, quoted);
            }
        }
        Ok(scan)
    }

    /// How the numbers and dates are to be read, as far as the values tell.
    pub fn reading(&self) -> Reading {
        let any = |f: fn(&Numbers) -> bool| self.columns.iter().filter_map(|c| c.numbers.as_ref()).any(f);
        // Between commas, a comma in a number is far more often one for thousands.
        let decimal_comma = self.format.separator != b',' && any(|n| n.comma && !n.dot) && !any(|n| n.dot && !n.comma);
        let open = || self.columns.iter().filter(|c| c.filled > 0).filter_map(|c| c.moments.as_ref()).filter(|m| m.open);
        let dates = match (open().any(|m| m.not_month_first), open().any(|m| m.not_day_first)) {
            (true, false) => DateOrder::Day,
            (false, true) => DateOrder::Month,
            _ => DateOrder::Unknown,
        };
        Reading { decimal_comma, dates }
    }

    /// Whether there are dates that can be read in two ways.
    pub fn has_open_dates(&self) -> bool {
        self.columns.iter().any(|c| c.filled > 0 && c.moments.is_some_and(|m| m.open))
    }

    /// Whether there are numbers with a comma or point in them.
    pub fn has_fractions(&self) -> bool {
        self.columns.iter().any(|c| c.numbers.is_some_and(|n| n.dot || n.comma))
    }
}

/// Names that a table can have: none empty, none twice.
fn names(header: Option<&Record>, count: usize) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for i in 0..count {
        let given = header.and_then(|h| h.value(i)).map_or("", |v| v.0).trim();
        let given: String = given.chars().filter(|c| !c.is_control()).take(120).collect();
        let base = if given.is_empty() { format!("Column{}", i + 1) } else { given };
        let taken = |n: &str| out.iter().any(|o| o.to_lowercase() == n.to_lowercase());
        let free = if taken(&base) { (2..).map(|n| format!("{base}_{n}")).find(|n| !taken(n)) } else { None };
        out.push(free.unwrap_or(base));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(name: &str, bytes: &[u8]) -> Scan {
        let path = std::env::temp_dir().join(format!("flat_scan_{name}_{}.csv", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let s = Scan::of(&path, Format::guess(&path).unwrap(), |_| true).unwrap();
        std::fs::remove_file(&path).unwrap();
        s
    }
    fn types(s: &Scan) -> Vec<String> {
        s.columns.iter().map(|c| c.sql_type(s.reading())).collect()
    }

    #[test]
    fn types_come_from_all_rows() {
        let text = "Id,Big,Price,Code,Day,At,Zoned,Clock,Key,Ok,Name,Rate,Nothing\n\
            1,5,1.5,007,2024-01-31,2024-01-31 10:00,2024-01-31T10:00:00Z,10:00,6F9619FF-8B86-D011-B42D-00C04FC964FF,true,Ann,1e-5,\n\
            2,9000000000,12.255,12,2024-02-01,2024-01-31 10:00:00.12,2024-01-31T10:00:00.1234+02:00,23:59:59,6F9619FF-8B86-D011-B42D-00C04FC964FF,FALSE,\"\",2,NULL\n";
        let s = scan("types", text.as_bytes());
        assert_eq!((s.rows, s.uneven), (2, None));
        let wanted = [
            "int",
            "bigint",
            "decimal(18, 3)",
            "nvarchar(50)",
            "date",
            "datetime2(3)",
            "datetimeoffset(7)",
            "time(0)",
            "uniqueidentifier",
            "bit",
            "nvarchar(50)",
            "float",
            "nvarchar(255)",
        ];
        assert_eq!(types(&s), wanted);
        assert_eq!((s.columns[12].empty, s.columns[10].empty), (2, 0), "an empty text in quotes is a text");
        assert_eq!(s.columns[1].examples, ["5", "9000000000"]);
    }

    #[test]
    fn the_last_row_counts() {
        let mut text = String::from("a,b\n");
        (0..200_000).for_each(|i| text += &format!("{i},{i}\n"));
        assert_eq!(types(&scan("last1", text.as_bytes())), ["int", "int"]);
        text += "n/a,1.5\n";
        assert_eq!(types(&scan("last2", text.as_bytes())), ["nvarchar(50)", "decimal(18, 1)"]);
        // The first letter that is no UTF-8 is far behind.
        let mut bytes = text.into_bytes();
        bytes.extend(b"caf\xE9,1\n");
        assert_eq!(scan("last3", &bytes).format.encoding, Encoding::CodePage);
    }

    #[test]
    fn dates_are_read_only_if_they_can_be_told() {
        let of = |t: &str| {
            let s = scan(&format!("dates{}", t.len()), format!("d,e\n{t}").as_bytes());
            (s.reading().dates, types(&s)[0].clone(), s.has_open_dates())
        };
        assert_eq!(of("03/04/2024,\n31/01/2024,1\n"), (DateOrder::Day, "date".into(), true));
        assert_eq!(of("03/04/2024,\n01/31/2024 5:00 PM,11\n"), (DateOrder::Month, "datetime2(0)".into(), true));
        assert_eq!(of("03/04/2024,\n"), (DateOrder::Unknown, "nvarchar(50)".into(), true));
        assert_eq!(of("13/01/2024,\n01/13/2024,2\n"), (DateOrder::Unknown, "nvarchar(50)".into(), false), "no order fits both");
        assert_eq!(of("31.01.2024,\n2024-02-01,12\n"), (DateOrder::Unknown, "date".into(), false));
    }

    #[test]
    fn commas_in_numbers() {
        let s = scan("comma", b"a;b\n1,5;1\n2;2\n");
        assert_eq!((s.reading().decimal_comma, types(&s)), (true, vec!["decimal(18, 1)".into(), "int".into()]));
        let s = scan("comma2", b"a,b\n\"1,500\",1\n\"2,250\",2\n");
        assert_eq!((s.reading().decimal_comma, types(&s)[0].as_str()), (false, "nvarchar(50)"), "this may be 1500");
        assert_eq!(s.columns[0].sql_type(Reading { decimal_comma: true, ..Default::default() }), "decimal(18, 3)");
        assert_eq!(types(&scan("huge", format!("a\n{}\n", "9".repeat(39)).as_bytes())), ["nvarchar(50)"]);
        assert_eq!(types(&scan("large", format!("a\n-{}\n", "9".repeat(20)).as_bytes())), ["decimal(38, 0)"]);
    }

    #[test]
    fn names_and_uneven_rows() {
        let s = scan("names", b"Id,,id,Name,\n1,2,3,4,\n1,2\n\n1,2,3,4,5,6\n");
        assert_eq!(s.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Column1", "Column2", "Column3", "Column4", "Column5"]);
        assert!(!s.format.header, "an empty name is no name");
        assert_eq!(s.uneven, Some((2, 3, 2)));
        let path = std::env::temp_dir().join(format!("flat_scan_header_{}.csv", std::process::id()));
        std::fs::write(&path, "Id,,id,Name,\n1,2,3,4,\n").unwrap();
        let format = Format { encoding: Encoding::Utf8, separator: b',', header: true };
        let s = Scan::of(&path, format, |_| true).unwrap();
        assert_eq!(s.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Id", "Column2", "id_2", "Name", "Column5"]);
        assert!(s.columns[4].is_blank() && !s.columns[1].is_blank());
        assert!(matches!(Scan::of(&path, format, |_| false), Err(Stop::Cancelled)));
        std::fs::remove_file(&path).unwrap();
    }
}
