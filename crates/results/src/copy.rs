//! Cells as text: for the clipboard, for files and for scripts.

use crate::page::Page;
use crate::store::Cell;
use crate::value::{Column, Type};
use crate::view::{View, scan};
use std::collections::HashSet;
use std::io::{self, Write};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// A rectangle of cells.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Area {
    pub rows: RangeInclusive<u64>,
    pub columns: RangeInclusive<usize>,
}

impl Area {
    /// Everything in the view, or `None` if it has no cells.
    pub fn all(view: &View) -> Option<Self> {
        let (rows, columns) = (view.rows().checked_sub(1)?, view.columns().len().checked_sub(1)?);
        Some(Self { rows: 0..=rows, columns: 0..=columns })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    /// As SSMS copies: tabs between cells, NULL spelled out, and line breaks
    /// inside values replaced so that rows stay rows.
    Tabs,
    /// RFC 4180. NULL is empty and an empty text is `""`.
    Csv,
    /// An array of objects.
    Json,
    Markdown,
    /// `INSERT` statements for a table named `[TableName]`.
    Insert,
    /// `(1, 2, 3)` with each value once and without NULLs.
    InList,
    /// Aligned columns, like SSMS results to text.
    Aligned,
}

/// Lets another thread follow a long export and stop it.
#[derive(Debug, Default)]
pub struct Job {
    pub stop: AtomicBool,
    pub rows_done: AtomicU64,
}

/// Text for the clipboard.
pub fn to_string(view: &View, area: &Area, format: Format, headers: bool, job: &Job) -> io::Result<String> {
    let mut out = vec![];
    write(view, area, format, headers, &mut out, job)?;
    String::from_utf8(out).map_err(io::Error::other)
}

/// Writes complete values, never cut ones. Lines end with CR LF.
pub fn write(view: &View, area: &Area, format: Format, headers: bool, out: &mut dyn Write, job: &Job) -> io::Result<()> {
    let columns: Vec<(usize, &Column)> = area.columns.clone().map(|c| (c, &view.columns()[c])).collect();
    let line = |cells: Vec<String>, separator: &str| cells.join(separator);
    let first = *area.rows.start();
    match format {
        Format::Tabs => {
            if headers {
                out.write_all(line(columns.iter().map(|c| one_line(&c.1.name)).collect(), "\t").as_bytes())?;
            }
            let row = |_, cells: &mut Cells, o: &mut String| {
                cells.each(&columns, |i, _, value| {
                    if i > 0 {
                        o.push('\t');
                    }
                    o.push_str(&value.map_or("NULL".into(), one_line));
                })
            };
            rows(view, area, job, row, |n, text| {
                if headers || n > first {
                    out.write_all(b"\r\n")?;
                }
                out.write_all(text.as_bytes())
            })
        }
        Format::Csv => {
            if headers {
                out.write_all(line(columns.iter().map(|c| csv(&c.1.name)).collect(), ",").as_bytes())?;
                out.write_all(b"\r\n")?;
            }
            let row = |_, cells: &mut Cells, o: &mut String| {
                cells.each(&columns, |i, _, value| {
                    if i > 0 {
                        o.push(',');
                    }
                    o.push_str(&value.map(csv).unwrap_or_default());
                })?;
                o.push_str("\r\n");
                Ok(())
            };
            rows(view, area, job, row, |_, text| out.write_all(text.as_bytes()))
        }
        Format::Json => {
            let names: Vec<String> = unique_names(&columns).iter().map(|n| json(n)).collect();
            out.write_all(b"[")?;
            let row = |_, cells: &mut Cells, o: &mut String| {
                o.push_str("\r\n  {");
                cells.each(&columns, |i, c, value| {
                    o.push_str(if i > 0 { ", " } else { "" });
                    o.push_str(&names[i]);
                    o.push_str(": ");
                    match (value, c.ty) {
                        (None, _) => o.push_str("null"),
                        (Some(v), Type::Bit) => o.push_str(if v == "0" { "false" } else { "true" }),
                        (Some(v), ty) if ty.is_number() => o.push_str(v),
                        (Some(v), ty) => o.push_str(&json(&iso(ty, v))),
                    }
                })?;
                o.push('}');
                Ok(())
            };
            rows(view, area, job, row, |n, text| {
                if n > first {
                    out.write_all(b",")?;
                }
                out.write_all(text.as_bytes())
            })?;
            out.write_all(b"\r\n]\r\n")
        }
        Format::Markdown => {
            let names = columns.iter().map(|c| markdown(&c.1.name)).collect();
            let rule = columns.iter().map(|c| if c.1.ty.is_number() { "---:".into() } else { "---".into() }).collect();
            out.write_all(format!("| {} |\r\n| {} |\r\n", line(names, " | "), line(rule, " | ")).as_bytes())?;
            let row = |_, cells: &mut Cells, o: &mut String| {
                o.push_str("| ");
                cells.each(&columns, |i, _, value| {
                    o.push_str(if i > 0 { " | " } else { "" });
                    o.push_str(&value.map_or("NULL".into(), markdown));
                })?;
                o.push_str(" |\r\n");
                Ok(())
            };
            rows(view, area, job, row, |_, text| out.write_all(text.as_bytes()))
        }
        Format::Insert => write_inserts(view, area, "[TableName]", out, job),
        Format::InList => {
            const WIDTH: usize = 120;
            let mut seen = HashSet::new();
            let row = |_, cells: &mut Cells, o: &mut String| {
                cells.each(&columns, |_, c, value| {
                    if let Some(l) = value.map(|v| literal(c, v)).filter(|l| !seen.contains(l)) {
                        o.push_str(if o.is_empty() { "" } else { ", " });
                        o.push_str(&l);
                        seen.insert(l);
                    }
                })
            };
            let mut width = 0;
            out.write_all(b"(")?;
            rows(view, area, job, row, |_, text| {
                if text.is_empty() {
                    return Ok(());
                }
                if width > 0 {
                    out.write_all(if width + text.len() > WIDTH { b",\r\n " } else { b", " })?;
                    width = if width + text.len() > WIDTH { 0 } else { width };
                }
                width += text.len() + 2;
                out.write_all(text.as_bytes())
            })?;
            // `IN ()` is not valid SQL.
            out.write_all(if width == 0 { b"NULL)" } else { b")" })
        }
        Format::Aligned => {
            let alone = columns.len() == 1;
            let widths = widths(view, area, &columns, job)?;
            let pad = |o: &mut String, text: &str, i: usize, right: bool| {
                let spaces = widths[i].saturating_sub(text.chars().count());
                if right {
                    o.extend(std::iter::repeat_n(' ', spaces));
                }
                o.push_str(text);
                if !right && i + 1 < widths.len() {
                    o.extend(std::iter::repeat_n(' ', spaces));
                }
            };
            if headers {
                let (mut names, mut rule) = (String::new(), String::new());
                for (i, c) in columns.iter().enumerate() {
                    if i > 0 {
                        names.push(' ');
                        rule.push(' ');
                    }
                    pad(&mut names, &one_line(&c.1.name), i, c.1.ty.is_number());
                    rule.extend(std::iter::repeat_n('-', widths[i].max(1)));
                }
                out.write_all(format!("{names}\r\n{rule}\r\n").as_bytes())?;
            }
            let row = |_, cells: &mut Cells, o: &mut String| {
                cells.each(&columns, |i, c, value| {
                    if i > 0 {
                        o.push(' ');
                    }
                    let text = value.map_or("NULL".into(), |v| if alone { v.to_string() } else { one_line(v) });
                    pad(o, &text, i, c.ty.is_number());
                })?;
                o.push_str("\r\n");
                Ok(())
            };
            rows(view, area, job, row, |_, text| out.write_all(text.as_bytes()))
        }
    }
}

/// `INSERT` statements for a table whose name is already quoted.
pub fn write_inserts(view: &View, area: &Area, table: &str, out: &mut dyn Write, job: &Job) -> io::Result<()> {
    let columns: Vec<(usize, &Column)> = area.columns.clone().map(|c| (c, &view.columns()[c])).collect();
    let line = |cells: Vec<String>, separator: &str| cells.join(separator);
    let first = *area.rows.start();
    /// The most rows one VALUES list may have.
    const MOST: u64 = 1000;
    let names = unique_names(&columns).iter().map(|n| format!("[{}]", n.replace(']', "]]"))).collect();
    let head = format!("INSERT INTO {table} ({})\r\nVALUES\r\n", line(names, ", "));
    let row = |_, cells: &mut Cells, o: &mut String| {
        o.push_str("    (");
        cells.each(&columns, |i, c, value| {
            o.push_str(if i > 0 { ", " } else { "" });
            o.push_str(&value.map_or("NULL".into(), |v| literal(c, v)));
        })?;
        o.push(')');
        Ok(())
    };
    rows(view, area, job, row, |n, text| {
        if (n - first).is_multiple_of(MOST) {
            out.write_all(if n > first { b";\r\n\r\n" } else { b"" })?;
            out.write_all(head.as_bytes())?;
        } else {
            out.write_all(b",\r\n")?;
        }
        out.write_all(text.as_bytes())
    })?;
    out.write_all(b";\r\n")
}

/// Width of each column in characters. Longer values are still whole.
fn widths(view: &View, area: &Area, columns: &[(usize, &Column)], job: &Job) -> io::Result<Vec<usize>> {
    const WIDEST: usize = 256;
    let mut all: Vec<usize> = columns.iter().map(|c| c.1.name.chars().count()).collect();
    // Rows that are filtered out may widen a column, which does no harm.
    let parts = scan(view.set(), &job.stop, |first, page| {
        let (mut max, mut text) = (vec![0; columns.len()], String::new());
        for r in 0..page.rows {
            if !view.is_arranged() && !area.rows.contains(&(first + r as u64)) {
                continue;
            }
            for (i, (c, column)) in columns.iter().enumerate() {
                text.clear();
                let cell = page.columns[*c].text(column.ty, r, WIDEST * 4, &mut text);
                max[i] = max[i].max(if cell == Cell::Null { 4 } else { text.chars().count() });
            }
        }
        Ok(max)
    })?;
    for part in parts {
        all.iter_mut().zip(part).for_each(|(a, b)| *a = (*a).max(b.min(WIDEST)));
    }
    Ok(all)
}

/// The cells of one row.
pub(crate) struct Cells<'a> {
    view: &'a View,
    pub page: Arc<Page>,
    pub row: usize,
    text: &'a mut String,
}

impl Cells<'_> {
    /// Calls `f` with each column's position in the area, and its value.
    fn each(&mut self, columns: &[(usize, &Column)], mut f: impl FnMut(usize, &Column, Option<&str>)) -> io::Result<()> {
        for (i, (c, column)) in columns.iter().enumerate() {
            let value = self.value(*c)?;
            f(i, column, value);
        }
        Ok(())
    }

    pub fn value(&mut self, column: usize) -> io::Result<Option<&str>> {
        Ok(self.view.set().whole(&self.page, self.row, column, self.text)?.then_some(self.text.as_str()))
    }
}

/// Formats every row of an area and hands the texts on in the shown order.
///
/// An arranged view jumps between pages, and reading a page from disk for every
/// row would take minutes. So it is formatted block by block, each in the order
/// the rows are stored.
pub(crate) fn rows(
    view: &View,
    area: &Area,
    job: &Job,
    mut format: impl FnMut(u64, &mut Cells, &mut String) -> io::Result<()>,
    mut emit: impl FnMut(u64, &str) -> io::Result<()>,
) -> io::Result<()> {
    const BLOCK_BYTES: u64 = 64 << 20;
    let set = view.set();
    let block = if view.is_arranged() { (BLOCK_BYTES / set.row_size().max(1)).clamp(1, 200_000) } else { 1 };
    let (mut texts, mut value) = (String::new(), String::new());
    let mut page: Option<(u64, Arc<Page>)> = None;
    let (mut from, end) = (*area.rows.start(), *area.rows.end());
    let (mut wanted, mut places) = (vec![], vec![]);
    while from <= end {
        if job.stop.load(Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let to = end.min(from.saturating_add(block - 1));
        wanted.clear();
        wanted.extend((from..=to).map(|shown| (view.row(shown), shown)));
        wanted.sort_unstable();
        places.clear();
        places.resize(wanted.len(), 0..0);
        texts.clear();
        for (row, shown) in &wanted {
            let near = page.as_ref().is_some_and(|(first, p)| row >= first && row - first < p.rows as u64);
            if !near {
                let (p, r) = set.page_at(*row).ok_or(io::ErrorKind::NotFound)?;
                page = Some((row - r as u64, p));
            }
            let Some((first, p)) = &page else { continue };
            let start = texts.len();
            let mut cells = Cells { view, page: p.clone(), row: (row - first) as usize, text: &mut value };
            // Kept apart so that a format can tell whether its row is still empty.
            let mut one = texts.split_off(start);
            format(*shown, &mut cells, &mut one)?;
            texts.push_str(&one);
            places[(shown - from) as usize] = start..texts.len();
        }
        for (i, place) in places.iter().enumerate() {
            emit(from + i as u64, &texts[place.clone()])?;
        }
        job.rows_done.fetch_add(to - from + 1, Relaxed);
        from = to + 1;
    }
    Ok(())
}

fn one_line(s: &str) -> String {
    if s.contains(['\t', '\r', '\n']) { s.replace("\r\n", " ").replace(['\t', '\r', '\n'], " ") } else { s.into() }
}

fn csv(s: &str) -> String {
    if s.is_empty() || s.contains([',', '"', '\r', '\n']) || s.starts_with(' ') || s.ends_with(' ') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.into()
    }
}

fn markdown(s: &str) -> String {
    s.replace('\\', "\\\\").replace('|', "\\|").replace("\r\n", "<br>").replace(['\r', '\n'], "<br>")
}

fn json(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if c < ' ' => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Dates and times as ISO 8601.
fn iso(ty: Type, s: &str) -> String {
    match ty {
        Type::DateTime | Type::SmallDateTime | Type::DateTime2 { .. } => s.replacen(' ', "T", 1),
        Type::DateTimeOffset { .. } => s.replacen(' ', "T", 1).replacen(' ', "", 1),
        _ => s.into(),
    }
}

/// A value as T-SQL. Text gets an `N` only when it needs one, because comparing
/// a `varchar` column with `N'...'` can stop SQL Server from using its index.
pub(crate) fn literal(c: &Column, value: &str) -> String {
    if c.ty.is_number() || matches!(c.ty, Type::Bit | Type::Binary) {
        return value.into();
    }
    let national = !value.is_ascii() || c.type_name.starts_with('n') || matches!(c.ty, Type::Xml | Type::Json | Type::Variant);
    let text = if matches!(c.ty, Type::DateTimeOffset { .. }) { value.into() } else { iso(c.ty, value) };
    format!("{}'{}'", if national { "N" } else { "" }, text.replace('\'', "''"))
}

/// Column names that can be keys: none empty, none twice.
fn unique_names(columns: &[(usize, &Column)]) -> Vec<String> {
    let mut seen = HashSet::new();
    columns
        .iter()
        .map(|(c, column)| {
            let base = if column.name.is_empty() { format!("Column{}", c + 1) } else { column.name.clone() };
            let (mut name, mut n) = (base.clone(), 2);
            while !seen.insert(name.clone()) {
                name = format!("{base}_{n}");
                n += 1;
            }
            name
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ResultSet, Storage};

    fn view() -> View {
        let col = |n: &str, t: &str, ty| Column { name: n.into(), type_name: t.into(), ty, nullable: true };
        let columns = vec![
            col("Id", "int", Type::Integer),
            col("Note", "varchar(50)", Type::Text),
            col("At", "datetime", Type::DateTime),
            col("", "bit", Type::Bit),
        ];
        let (s, mut w) = ResultSet::new(columns, Arc::new(Storage::new(usize::MAX)));
        for (i, note, bit) in [(1, Some("two\r\nlines\there"), 1), (2, None, 0), (3, Some("O'Neil | \"x\", \\"), 1), (3, Some(""), 0)] {
            w.i64(0, i);
            match note {
                Some(n) => w.str(1, n),
                None => w.null(1),
            }
            w.i64(2, (1 << 32) + 300);
            w.i64(3, bit);
            w.end_row().unwrap();
        }
        drop(w);
        View::new(s)
    }
    fn text(v: &View, columns: RangeInclusive<usize>, format: Format, headers: bool) -> String {
        to_string(v, &Area { rows: 0..=v.rows() - 1, columns }, format, headers, &Job::default()).unwrap()
    }

    #[test]
    fn copies_like_ssms() {
        let v = view();
        assert_eq!(text(&v, 0..=1, Format::Tabs, true), "Id\tNote\r\n1\ttwo lines here\r\n2\tNULL\r\n3\tO'Neil | \"x\", \\\r\n3\t");
        let one = Area { rows: 1..=1, columns: 0..=0 };
        assert_eq!(to_string(&v, &one, Format::Tabs, false, &Job::default()).unwrap(), "2");
    }

    #[test]
    fn csv_keeps_null_apart_from_empty() {
        let want = "Id,Note\r\n1,\"two\r\nlines\there\"\r\n2,\r\n3,\"O'Neil | \"\"x\"\", \\\"\r\n3,\"\"\r\n";
        assert_eq!(text(&view(), 0..=1, Format::Csv, true), want);
    }

    #[test]
    fn json_is_valid_and_typed() {
        let got = text(&view(), 0..=3, Format::Json, true);
        assert!(got.starts_with(
            "[\r\n  {\"Id\": 1, \"Note\": \"two\\r\\nlines\\there\", \"At\": \"1900-01-02T00:00:01.000\", \"Column4\": true},"
        ));
        assert!(got.contains("{\"Id\": 2, \"Note\": null,") && got.contains("\"O'Neil | \\\"x\\\", \\\\\""), "{got}");
        assert!(got.ends_with("\"Column4\": false}\r\n]\r\n"));
    }

    #[test]
    fn markdown_escapes_what_breaks_tables() {
        let got = text(&view(), 0..=1, Format::Markdown, true);
        assert!(got.starts_with("| Id | Note |\r\n| ---: | --- |\r\n| 1 | two<br>lines\there |\r\n| 2 | NULL |\r\n"), "{got}");
        assert!(got.contains("O'Neil \\| \"x\", \\\\ |"));
    }

    #[test]
    fn scripts_quote_values() {
        let v = view();
        let got = text(&v, 0..=3, Format::Insert, true);
        assert!(got.starts_with("INSERT INTO [TableName] ([Id], [Note], [At], [Column4])\r\nVALUES\r\n    (1, 'two"), "{got}");
        assert!(got.contains("(2, NULL, '1900-01-02T00:00:01.000', 0),\r\n") && got.contains("(3, 'O''Neil | \"x\", \\',"), "{got}");
        assert!(got.ends_with(";\r\n"));
        assert_eq!(text(&v, 0..=0, Format::InList, false), "(1, 2, 3)");
        assert_eq!(to_string(&v, &Area { rows: 1..=1, columns: 1..=1 }, Format::InList, false, &Job::default()).unwrap(), "(NULL)");
    }

    #[test]
    fn inserts_are_split_at_the_servers_limit() {
        let c = Column { name: "a".into(), type_name: "nvarchar(5)".into(), ty: Type::Text, nullable: true };
        let (s, mut w) = ResultSet::new(vec![c], Arc::new(Storage::new(0)));
        for i in 0..2001 {
            w.str(0, &i.to_string());
            w.end_row().unwrap();
        }
        drop(w);
        let got = text(&View::new(s), 0..=0, Format::Insert, true);
        assert_eq!((got.matches("INSERT INTO").count(), got.matches(";\r\n").count(), got.matches("(N'").count()), (3, 3, 2001));
    }

    #[test]
    fn aligned_text_lines_up() {
        let got = text(&view(), 0..=1, Format::Aligned, true);
        let lines: Vec<&str> = got.lines().collect();
        assert_eq!(lines[..4], ["Id Note", "-- ---------------", " 1 two lines here", " 2 NULL"]);
    }

    #[test]
    fn an_arranged_view_is_written_in_its_order() {
        for limit in [usize::MAX, 0] {
            let c = Column { name: "a".into(), type_name: "int".into(), ty: Type::Integer, nullable: true };
            let (s, mut w) = ResultSet::new(vec![c], Arc::new(Storage::new(limit)));
            for i in 0..30_000 {
                w.i64(0, i);
                w.end_row().unwrap();
            }
            drop(w);
            let order: Vec<u32> = (0..30_000).map(|i| i * 7919 % 30_000).collect();
            let want: Vec<String> = order.iter().map(ToString::to_string).collect();
            let v = View::arranged(s, Arc::new(order));
            assert!(text(&v, 0..=0, Format::Tabs, false) == want.join("\r\n"));
        }
    }
}
