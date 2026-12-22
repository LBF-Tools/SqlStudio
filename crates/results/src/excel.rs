//! Excel workbooks, written row by row so that size does not matter.

use crate::copy::{Area, Job, rows};
use crate::page::Values;
use crate::store::Cell;
use crate::value::Type;
use crate::view::View;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use std::cell::Cell as Shared;
use std::fmt::Write as _;
use std::io::{self, Write};

/// What Excel could not hold. Worth telling the user when not zero.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Notes {
    pub sheets: u64,
    /// Numbers written as text, because Excel keeps only 15 digits.
    pub numbers_as_text: u64,
    /// Texts cut at Excel's limit of 32,767 characters.
    pub cut: u64,
    /// Times shortened to milliseconds.
    pub shortened_times: u64,
}

const SHEET_ROWS: u64 = 1_048_576;
const SHEET_COLUMNS: usize = 16_384;
const CELL_TEXT: usize = 32_767;
/// 1900-03-01. Excel counts earlier days wrongly.
const FIRST_DAY: i64 = 693_595 + 59;
/// Days from 0001-01-01 to Excel's day 0.
const DAY_ZERO: i64 = 693_593;

const HEADER: u8 = 1;
const DATE: u8 = 2;
const DATE_TIME: u8 = 3;
const TIME: u8 = 4;

/// Writes the area with a header row. More rows than a sheet can hold continue
/// on the next sheet.
pub fn write_excel(view: &View, area: &Area, out: impl Write, job: &Job) -> io::Result<Notes> {
    let columns: Vec<usize> = area.columns.clone().collect();
    if columns.len() > SHEET_COLUMNS {
        return Err(io::Error::other("An Excel sheet holds at most 16,384 columns."));
    }
    let count = area.rows.end() - area.rows.start() + 1;
    let sheets = count.div_ceil(SHEET_ROWS - 1);
    let mut zip = Zip::new(out);
    let each = |f: &dyn Fn(u64) -> String| (1..=sheets).map(f).collect::<String>();
    let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
    let types = "application/vnd.openxmlformats-officedocument.spreadsheetml";
    let relations = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let main = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    zip.file(
        "[Content_Types].xml",
        &format!(
            r#"{xml}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/xl/workbook.xml" ContentType="{types}.sheet.main+xml"/><Override PartName="/xl/styles.xml" ContentType="{types}.styles+xml"/>{}</Types>"#,
            each(&|n| format!(r#"<Override PartName="/xl/worksheets/sheet{n}.xml" ContentType="{types}.worksheet+xml"/>"#))
        ),
    )?;
    zip.file(
        "_rels/.rels",
        &format!(
            r#"{xml}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{relations}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
        ),
    )?;
    zip.file(
        "xl/workbook.xml",
        &format!(
            r#"{xml}<workbook xmlns="{main}" xmlns:r="{relations}"><sheets>{}</sheets></workbook>"#,
            each(&|n| format!(
                r#"<sheet name="Results{}" sheetId="{n}" r:id="rId{n}"/>"#,
                if n > 1 { n.to_string() } else { String::new() }
            ))
        ),
    )?;
    zip.file(
        "xl/_rels/workbook.xml.rels",
        &format!(
            r#"{xml}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{}<Relationship Id="rId{}" Type="{relations}/styles" Target="styles.xml"/></Relationships>"#,
            each(&|n| format!(r#"<Relationship Id="rId{n}" Type="{relations}/worksheet" Target="worksheets/sheet{n}.xml"/>"#)),
            sheets + 1
        ),
    )?;
    zip.file(
        "xl/styles.xml",
        &format!(
            r#"{xml}<styleSheet xmlns="{main}"><numFmts count="3"><numFmt numFmtId="164" formatCode="yyyy\-mm\-dd"/><numFmt numFmtId="165" formatCode="yyyy\-mm\-dd\ hh:mm:ss.000"/><numFmt numFmtId="166" formatCode="hh:mm:ss.000"/></numFmts><fonts count="2"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="5"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/><xf numFmtId="164" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="165" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/><xf numFmtId="166" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/></cellXfs></styleSheet>"#
        ),
    )?;

    let names: Vec<String> = columns.iter().map(|c| column_name(c - columns[0])).collect();
    let mut head = format!(
        r#"{xml}<worksheet xmlns="{main}"><sheetViews><sheetView workbookViewId="0"><pane ySplit="1" topLeftCell="A2" activePane="bottomLeft" state="frozen"/></sheetView></sheetViews><cols>"#
    );
    let mut text = String::new();
    for (i, c) in columns.iter().enumerate() {
        let mut width = view.columns()[*c].name.chars().count();
        for r in area.rows.clone().take(100) {
            view.text(r, *c, 240, &mut text);
            width = width.max(text.chars().count());
        }
        let _ = write!(head, r#"<col min="{0}" max="{0}" width="{1}" customWidth="1"/>"#, i + 1, width.clamp(6, 60) + 2);
    }
    head.push_str(r#"</cols><sheetData><row r="1">"#);
    for (i, c) in columns.iter().enumerate() {
        let _ = write!(head, r#"<c r="{}1" s="{HEADER}" t="inlineStr"><is><t xml:space="preserve">"#, names[i]);
        escape(&view.columns()[*c].name, &mut head);
        head.push_str("</t></is></c>");
    }
    head.push_str("</row>");

    let notes = Shared::new(Notes { sheets, ..Default::default() });
    let mut from = *area.rows.start();
    for sheet in 1..=sheets {
        let to = (from + SHEET_ROWS - 2).min(*area.rows.end());
        zip.begin(&format!("xl/worksheets/sheet{sheet}.xml"))?;
        zip.write(head.as_bytes())?;
        let part = Area { rows: from..=to, columns: area.columns.clone() };
        let format = |shown: u64, cells: &mut crate::copy::Cells, o: &mut String| {
            let (line, mut n) = (shown - from + 2, notes.get());
            let _ = write!(o, r#"<row r="{line}">"#);
            for (i, c) in columns.iter().enumerate() {
                let (page, r, ty) = (cells.page.clone(), cells.row, view.columns()[*c].ty);
                let data = &page.columns[*c];
                if data.is_null(r) {
                    continue;
                }
                let _ = write!(o, r#"<c r="{}{line}""#, names[i]);
                match number(ty, &data.values, r, &mut n) {
                    Some(Number::Plain) => {
                        o.push_str("><v>");
                        let cell = data.text(ty, r, usize::MAX, o);
                        debug_assert_eq!(cell, Cell::Value);
                        o.push_str("</v></c>");
                    }
                    Some(Number::Styled(style, v)) => {
                        let _ = write!(o, r#" s="{style}"><v>{v}</v></c>"#);
                    }
                    None => {
                        let value = cells.value(*c)?.unwrap_or_default();
                        o.push_str(r#" t="inlineStr"><is><t xml:space="preserve">"#);
                        // Excel counts UTF-16 units.
                        let mut units = 0;
                        let end = value.char_indices().find(|(_, c)| {
                            units += c.len_utf16();
                            units > CELL_TEXT
                        });
                        n.cut += u64::from(end.is_some());
                        escape(&value[..end.map_or(value.len(), |e| e.0)], o);
                        o.push_str("</t></is></c>");
                    }
                }
            }
            o.push_str("</row>");
            notes.set(n);
            Ok(())
        };
        rows(view, &part, job, format, |_, text| zip.write(text.as_bytes()))?;
        zip.write(b"</sheetData></worksheet>")?;
        zip.end()?;
        from = to + 1;
    }
    zip.finish()?;
    Ok(notes.get())
}

enum Number {
    /// The text of the value is the number.
    Plain,
    Styled(u8, f64),
}

/// How a value is held as a number, or `None` if it must be text.
fn number(ty: Type, values: &Values, r: usize, notes: &mut Notes) -> Option<Number> {
    let exact = |v: i128, notes: &mut Notes| {
        let mut digits = v.unsigned_abs();
        while digits >= 10u128.pow(15) && digits.is_multiple_of(10) {
            digits /= 10;
        }
        let fits = digits < 10u128.pow(15);
        notes.numbers_as_text += u64::from(!fits);
        fits.then_some(Number::Plain)
    };
    let moment = |day: i64, ticks: i64, notes: &mut Notes| {
        if day < FIRST_DAY {
            return None;
        }
        notes.shortened_times += u64::from(ticks % 10_000 != 0);
        let ms = ticks / 10_000;
        Some(Number::Styled(DATE_TIME, (day - DAY_ZERO) as f64 + ms as f64 / 86_400_000.0))
    };
    const DAY: i64 = 864_000_000_000;
    match (values, ty) {
        (Values::I64(v), Type::Bit | Type::Integer | Type::Money) => exact(v[r].into(), notes),
        (Values::I128(v), Type::Decimal { .. }) => exact(v[r], notes),
        (Values::F64(_), _) => Some(Number::Plain),
        (Values::I64(v), Type::Date) => (v[r] >= FIRST_DAY).then(|| Number::Styled(DATE, (v[r] - DAY_ZERO) as f64)),
        (Values::I64(v), Type::DateTime) => {
            let ms = ((v[r] & 0xFFFF_FFFF) * 10 + 1) / 3;
            moment((v[r] >> 32) + 693_595, ms * 10_000, notes)
        }
        (Values::I64(v), Type::SmallDateTime) => moment(v[r].div_euclid(1440) + 693_595, v[r].rem_euclid(1440) * 600_000_000, notes),
        (Values::I64(v), Type::DateTime2 { .. }) => moment(v[r].div_euclid(DAY), v[r].rem_euclid(DAY), notes),
        (Values::I64(v), Type::Time { .. }) => {
            notes.shortened_times += u64::from(v[r] % 10_000 != 0);
            Some(Number::Styled(TIME, (v[r] / 10_000) as f64 / 86_400_000.0))
        }
        // An offset has no place in an Excel date.
        _ => None,
    }
}

/// A, B, ... Z, AA, AB, ...
fn column_name(mut n: usize) -> String {
    let mut s = vec![];
    loop {
        s.push(b'A' + (n % 26) as u8);
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    s.iter().rev().map(|b| char::from(*b)).collect()
}

/// XML cannot hold control characters, so Excel spells them `_x0001_`.
fn escape(s: &str, o: &mut String) {
    for (i, c) in s.char_indices() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '\r' if s[i + 1..].starts_with('\n') => {}
            '\t' | '\n' => o.push(c),
            '\0'..=' ' if c != ' ' => {
                let _ = write!(o, "_x{:04X}_", c as u32);
            }
            '\u{fffe}' | '\u{ffff}' => o.push('\u{fffd}'),
            // Text that already looks like that spelling must not be read as one.
            '_' if is_spelled(&s[i..]) => o.push_str("_x005F_"),
            c => o.push(c),
        }
    }
}

fn is_spelled(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 7 && b[1] == b'x' && b[6] == b'_' && b[2..6].iter().all(u8::is_ascii_hexdigit)
}

/// The few parts of the ZIP format that a workbook needs.
struct Zip<W: Write> {
    out: W,
    at: u64,
    entry: Option<Entry>,
    directory: Vec<u8>,
    count: u16,
}

struct Entry {
    name: String,
    start: u64,
    encoder: DeflateEncoder<Vec<u8>>,
    crc: Crc,
    size: u64,
    packed: u64,
}

/// Larger files need a format extension that some readers lack.
fn small(v: u64) -> io::Result<u32> {
    u32::try_from(v).map_err(|_| io::Error::other("This is too much data for an Excel file. Save it as CSV."))
}

impl<W: Write> Zip<W> {
    fn new(out: W) -> Self {
        Self { out, at: 0, entry: None, directory: vec![], count: 0 }
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.at += b.len() as u64;
        self.out.write_all(b)
    }

    fn file(&mut self, name: &str, text: &str) -> io::Result<()> {
        self.begin(name)?;
        self.write(text.as_bytes())?;
        self.end()
    }

    fn begin(&mut self, name: &str) -> io::Result<()> {
        let encoder = DeflateEncoder::new(vec![], Compression::fast());
        self.entry = Some(Entry { name: name.into(), start: self.at, encoder, crc: Crc::new(), size: 0, packed: 0 });
        // Sizes follow the data, so nothing has to be known in advance.
        self.put(b"PK\x03\x04\x14\x00\x08\x00\x08\x00\x00\x00\x21\x00")?;
        self.put(&[0; 12])?;
        self.put(&(name.len() as u16).to_le_bytes())?;
        self.put(&[0; 2])?;
        self.put(name.as_bytes())
    }

    fn write(&mut self, b: &[u8]) -> io::Result<()> {
        let Some(e) = &mut self.entry else { return Ok(()) };
        e.crc.update(b);
        e.size += b.len() as u64;
        e.encoder.write_all(b)?;
        if e.encoder.get_ref().len() > 1 << 16 {
            let ready = std::mem::take(e.encoder.get_mut());
            e.packed += ready.len() as u64;
            self.put(&ready)?;
        }
        Ok(())
    }

    fn end(&mut self) -> io::Result<()> {
        let Some(e) = self.entry.take() else { return Ok(()) };
        let rest = e.encoder.finish()?;
        self.put(&rest)?;
        let sizes = [e.crc.sum(), small(e.packed + rest.len() as u64)?, small(e.size)?].map(u32::to_le_bytes).concat();
        self.put(b"PK\x07\x08")?;
        self.put(&sizes)?;
        let d = &mut self.directory;
        d.extend(b"PK\x01\x02\x14\x00\x14\x00\x08\x00\x08\x00\x00\x00\x21\x00");
        d.extend(&sizes);
        d.extend((e.name.len() as u16).to_le_bytes());
        d.extend([0; 12]);
        d.extend(small(e.start)?.to_le_bytes());
        d.extend(e.name.as_bytes());
        self.count += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        let (start, directory) = (small(self.at)?, std::mem::take(&mut self.directory));
        self.put(&directory)?;
        let mut e = b"PK\x05\x06\x00\x00\x00\x00".to_vec();
        e.extend(self.count.to_le_bytes());
        e.extend(self.count.to_le_bytes());
        e.extend((directory.len() as u32).to_le_bytes());
        e.extend(start.to_le_bytes());
        e.extend([0; 2]);
        self.put(&e)?;
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Column, ResultSet, Storage};
    use std::io::Read;
    use std::sync::Arc;

    /// Reads one file back through the directory at the end.
    fn unzip(b: &[u8], name: &str) -> String {
        let int = |at: usize, n: usize| b[at..at + n].iter().rev().fold(0usize, |a, x| a << 8 | usize::from(*x));
        let end = b.len() - 22;
        assert_eq!(&b[end..end + 4], b"PK\x05\x06");
        let mut at = int(end + 16, 4);
        for _ in 0..int(end + 10, 2) {
            let (packed, size, len, start) = (int(at + 20, 4), int(at + 24, 4), int(at + 28, 2), int(at + 42, 4));
            if &b[at + 46..at + 46 + len] == name.as_bytes() {
                let data = start + 30 + len;
                let mut s = String::new();
                flate2::read::DeflateDecoder::new(&b[data..data + packed]).read_to_string(&mut s).unwrap();
                let mut crc = Crc::new();
                crc.update(s.as_bytes());
                assert_eq!((s.len(), crc.sum() as usize), (size, int(at + 16, 4)));
                return s;
            }
            at += 46 + len;
        }
        panic!("{name} is missing");
    }

    #[test]
    fn values_keep_their_meaning() {
        let col = |ty| Column { name: "a & b".into(), type_name: String::new(), ty, nullable: true };
        let columns = [Type::Integer, Type::Text, Type::DateTime2 { scale: 7 }, Type::Date, Type::Decimal { scale: 2 }].map(col);
        let (s, mut w) = ResultSet::new(columns.into(), Arc::new(Storage::new(usize::MAX)));
        const DAY: i64 = 864_000_000_000;
        w.i64(0, 123_456_789_012_345);
        w.str(1, "<x>\r\n\u{1} _x0041_");
        w.i64(2, (693_595 + 43_829) * DAY + DAY / 2 + 1);
        w.i64(3, 0);
        w.i128(4, -1050);
        w.end_row().unwrap();
        w.i64(0, 1_234_567_890_123_456);
        w.str(1, &"é".repeat(40_000));
        w.null(2);
        w.i64(3, 693_595 + 43_829);
        w.i128(4, 10i128.pow(20));
        w.end_row().unwrap();
        drop(w);
        let v = View::new(s);
        let mut b = vec![];
        let n = write_excel(&v, &Area::all(&v).unwrap(), &mut b, &Job::default()).unwrap();
        assert_eq!(n, Notes { sheets: 1, numbers_as_text: 1, cut: 1, shortened_times: 1 });
        let sheet = unzip(&b, "xl/worksheets/sheet1.xml");
        for want in [
            "<c r=\"A1\" s=\"1\" t=\"inlineStr\"><is><t xml:space=\"preserve\">a &amp; b</t></is></c>",
            "<c r=\"A2\"><v>123456789012345</v></c>",
            "&lt;x&gt;\n_x0001_ _x005F_x0041_</t>",
            // 2020-01-01 is day 43831 in Excel, and noon is half a day.
            "<c r=\"C2\" s=\"3\"><v>43831.5</v></c>",
            ">0001-01-01</t>",
            "<c r=\"E2\"><v>-10.50</v></c>",
            "<c r=\"A3\" t=\"inlineStr\"><is><t xml:space=\"preserve\">1234567890123456</t>",
            "<c r=\"D3\" s=\"2\"><v>43831</v></c>",
            "<c r=\"E3\"><v>1000000000000000000.00</v></c>",
        ] {
            assert!(sheet.contains(want), "{want} is not in {}", &sheet[..2000.min(sheet.len())]);
        }
        assert!(!sheet.contains("r=\"C3\""), "NULL is an empty cell");
        assert!(unzip(&b, "xl/workbook.xml").contains("sheetId=\"1\""));
    }

    #[test]
    fn many_rows_continue_on_another_sheet() {
        let c = Column { name: "n".into(), type_name: String::new(), ty: Type::Integer, nullable: true };
        let (s, mut w) = ResultSet::new(vec![c], Arc::new(Storage::new(usize::MAX)));
        for i in 0..SHEET_ROWS as i64 {
            w.i64(0, i);
            w.end_row().unwrap();
        }
        drop(w);
        let (v, mut b) = (View::new(s), vec![]);
        assert_eq!(write_excel(&v, &Area::all(&v).unwrap(), &mut b, &Job::default()).unwrap().sheets, 2);
        assert!(
            unzip(&b, "xl/worksheets/sheet1.xml")
                .ends_with("<row r=\"1048576\"><c r=\"A1048576\"><v>1048574</v></c></row></sheetData></worksheet>")
        );
        assert!(unzip(&b, "xl/worksheets/sheet2.xml").contains("<c r=\"A2\"><v>1048575</v></c>"));
        assert!(unzip(&b, "[Content_Types].xml").contains("sheet2.xml"));
    }

    #[test]
    fn columns_are_named_like_in_excel() {
        assert_eq!([0, 25, 26, 701, 702, 16_383].map(column_name), ["A", "Z", "AA", "ZZ", "AAA", "XFD"]);
    }
}
