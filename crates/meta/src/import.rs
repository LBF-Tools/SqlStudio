//! Puts the rows of a text file into a table: all of them, or none.

use crate::backup::Work;
use crate::rows::{Table, quote, text_literal};
use crate::server::Server;
use flat::{Format, Reader, Reading, Record, Target, Why};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use tds::{BulkColumn, Cancel, Connection, Error, TextRows};
use tokio::sync::mpsc;

/// A column of a table that a file can fill.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TableColumn {
    pub name: String,
    /// As in `CREATE TABLE`. For a type with a name of its own, what it stands for.
    pub ty: String,
    pub nullable: bool,
    /// Numbered by the server.
    pub identity: bool,
    pub has_default: bool,
    /// Always Encrypted: only a program that has the key can fill it.
    pub encrypted: bool,
}

/// Where the values of a column of the file go.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ImportColumn {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    pub identity: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Import {
    pub file: PathBuf,
    pub format: Format,
    pub reading: Reading,
    pub database: String,
    pub schema: String,
    pub table: String,
    /// Makes the table.
    pub create: bool,
    /// One for each column of the file. `None` is left out.
    pub columns: Vec<Option<ImportColumn>>,
}

/// A value that its column cannot have.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Problem {
    pub line: u64,
    /// Empty if it is about the whole line.
    pub column: String,
    pub value: String,
    pub why: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.column.is_empty() {
            return write!(f, "Line {}: {}.", self.line, self.why);
        }
        write!(f, "Line {}, {}: '{}', {}.", self.line, self.column, self.value, self.why)
    }
}

/// Why nothing was imported.
#[derive(Debug)]
pub enum ImportError {
    Server(Error),
    /// The first problems, and how many rows have one.
    Rows(Vec<Problem>, u64),
    /// The file or what is wanted of it.
    Other(String),
    /// The connection was lost while the server made it final, so it may be there.
    Unsure(Error),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server(e) => e.fmt(f),
            Self::Other(t) => f.write_str(t),
            Self::Unsure(e) => {
                write!(
                    f,
                    "The connection was lost at the very end: {e}\nEither all rows are there or none. Look into the table before you try again."
                )
            }
            Self::Rows(p, count) => {
                p.iter().try_for_each(|p| writeln!(f, "{p}"))?;
                write!(f, "{count} {} a value that does not fit.", if *count == 1 { "row has" } else { "rows have" })
            }
        }
    }
}

impl From<Error> for ImportError {
    fn from(e: Error) -> Self {
        Self::Server(e)
    }
}

impl Import {
    fn quoted(&self) -> String {
        format!("{}.{}", quote(&self.schema), quote(&self.table))
    }

    pub fn create_script(&self) -> String {
        let columns = self.columns.iter().flatten().map(|c| {
            let null = if c.nullable { "NULL" } else { "NOT NULL" };
            format!("    {} {} {null}", quote(&c.name), c.ty.trim())
        });
        format!("CREATE TABLE {} (\n{}\n);", self.quoted(), columns.collect::<Vec<_>>().join(",\n"))
    }

    /// Says what cannot work, before anything is sent.
    pub fn check(&self) -> Result<(), String> {
        if self.table.trim().is_empty() || self.schema.trim().is_empty() {
            return Err("The table needs a name.".into());
        }
        let columns: Vec<_> = self.columns.iter().flatten().collect();
        if columns.is_empty() {
            return Err("Choose at least one column.".into());
        }
        for (i, c) in columns.iter().enumerate() {
            if c.name.trim().is_empty() {
                return Err("Every column needs a name.".into());
            }
            if columns[..i].iter().any(|o| o.name.to_lowercase() == c.name.to_lowercase()) {
                return Err(format!("Two columns go to {}.", c.name));
            }
            if Target::parse(&c.ty).is_none() {
                return Err(format!("{}: a file cannot fill a column of the type {}.", c.name, c.ty));
            }
        }
        Ok(())
    }
}

/// Rows on their way to the server.
struct Batch {
    rows: TextRows,
    lines: (u64, u64),
    /// Bytes of the file up to here.
    read: u64,
}

/// What is known after the last row.
#[derive(Default)]
struct End {
    /// The file was read to its last row. Anything else must never be made final.
    complete: bool,
    problems: Vec<Problem>,
    bad_rows: u64,
    /// Of each column that keeps one byte for a letter: its other letters, and the
    /// first line with each.
    letters: Vec<(String, BTreeMap<char, u64>)>,
}

const ROWS: usize = 10_000;
const BYTES: usize = 4 << 20;
const PROBLEMS: usize = 5;

/// Reads the file and checks its values. After the first problem nothing more is
/// sent, and the rest is only counted.
fn read(i: &Import, cancel: &Cancel, out: &mpsc::Sender<Batch>) -> Result<End, String> {
    let targets: Vec<Option<(&ImportColumn, Target)>> =
        i.columns.iter().map(|c| c.as_ref().and_then(|c| Some((c, Target::parse(&c.ty)?)))).collect();
    let mut letters: Vec<BTreeMap<char, u64>> = vec![BTreeMap::new(); targets.len()];
    let file = std::fs::File::open(&i.file).map_err(|e| e.to_string())?;
    let (mut reader, mut record) = (Reader::new(file, i.format), Record::default());
    let (mut rows, mut count, mut from, mut to) = (TextRows::default(), 0, 0, 0);
    let mut end = End::default();
    let mut skip = i.format.header;
    let mut seen = 0u64;
    while reader.next(&mut record).map_err(|e| e.to_string())? {
        if std::mem::take(&mut skip) {
            continue;
        }
        seen += 1;
        if seen.is_multiple_of(4096) && cancel.is_cancelled() {
            return Ok(end);
        }
        if count == 0 {
            from = record.line;
        }
        to = record.line;
        let mut problem = None;
        if record.len() == targets.len() {
            for (n, ((text, quoted), target)) in record.values().zip(&targets).enumerate() {
                let Some((c, target)) = target else { continue };
                let start = rows.text.len();
                let written = match target.write(text, quoted, i.reading, &mut rows.text) {
                    Ok(false) if !c.nullable => Err(Why("and this column needs a value".into())),
                    w => w,
                };
                match written {
                    Ok(has_value) => rows.end(has_value),
                    Err(Why(why)) => {
                        let value = text.chars().take(50).collect();
                        problem = Some(Problem { line: record.line, column: c.name.clone(), value, why });
                        break;
                    }
                }
                if matches!(target, Target::Text { narrow: true, .. }) && !rows.text[start..].is_ascii() {
                    for l in rows.text[start..].chars().filter(|l| !l.is_ascii()) {
                        letters[n].entry(l).or_insert(record.line);
                    }
                }
            }
        } else {
            let why = format!("it has {} values and not {}", record.len(), targets.len());
            problem = Some(Problem { line: record.line, column: String::new(), value: String::new(), why });
        }
        count += 1;
        if let Some(p) = problem {
            end.bad_rows += 1;
            if end.problems.len() < PROBLEMS {
                end.problems.push(p);
            }
        }
        if end.bad_rows > 0 {
            (rows, count) = (TextRows::default(), 1);
        } else if count == ROWS || rows.text.len() > BYTES {
            let batch = Batch { rows: std::mem::take(&mut rows), lines: (from, to), read: reader.consumed };
            if out.blocking_send(batch).is_err() {
                return Ok(end); // stopped, or the server refused
            }
            count = 0;
        }
    }
    if end.bad_rows == 0 && !rows.is_empty() && out.blocking_send(Batch { rows, lines: (from, to), read: reader.consumed }).is_err() {
        return Ok(end);
    }
    let named = targets.iter().zip(letters).filter(|(_, l)| !l.is_empty());
    end.letters = named.filter_map(|(t, l)| Some((t.as_ref()?.0.name.clone(), l))).collect();
    end.complete = true;
    Ok(end)
}

impl Server {
    /// The columns of a table that a file can fill. `None` if there is no object of
    /// that name.
    pub async fn import_columns(&self, database: &str, schema: &str, table: &str) -> Result<Option<Vec<TableColumn>>, Error> {
        let name = text_literal(&format!("{}.{}", quote(schema), quote(table)));
        let mut lease = self.lease(database).await?;
        let t = lease.query(&COLUMNS.replace("$name", &name)).await?;
        let Some(kind) = t.first().and_then(Table::first).and_then(|r| r.maybe("type")) else { return Ok(None) };
        if kind.trim() != "U" {
            let text = format!("{schema}.{table} is no table.");
            return Err(Error::Server(vec![tds::Message { number: 0, severity: 16, state: 1, procedure: None, line: None, text }]));
        }
        let one = |r: crate::rows::Row<'_>| TableColumn {
            name: r.text("name"),
            ty: crate::types::type_name(&r.text("type_name"), r.number("max_length"), r.number("precision"), r.number("scale")),
            nullable: r.flag("is_nullable"),
            identity: r.flag("is_identity"),
            has_default: r.flag("has_default"),
            encrypted: r.flag("encrypted"),
        };
        Ok(Some(t.get(1).map(|t| t.rows().map(one).collect()).unwrap_or_default()))
    }

    /// Imports the file in one transaction and says how many rows it had.
    pub async fn import(&self, i: &Import, work: &Work) -> Result<u64, ImportError> {
        i.check().map_err(ImportError::Other)?;
        let size = std::fs::metadata(&i.file).map_or(1, |m| m.len().max(1));
        let mut o = self.options().clone();
        o.database.clone_from(&i.database);
        let mut c = Connection::connect(&o, &work.cancel, |_| {}).await?;
        // Whatever stops us, the connection goes away with this, and the server
        // takes back what it has got.
        let done = tokio::select! {
            r = self.send(i, size, &mut c, work) => r?,
            () = work.cancel.cancelled() => return Err(Error::Cancelled.into()),
        };
        // From here on a cancel comes too late.
        c.run_quietly("COMMIT TRANSACTION", &Cancel::default()).await.map_err(|e| match e {
            Error::Server(_) => ImportError::Server(e),
            e => ImportError::Unsure(e),
        })?;
        c.close().await;
        Ok(done)
    }

    async fn send(&self, i: &Import, size: u64, c: &mut Connection, work: &Work) -> Result<u64, ImportError> {
        let table = i.quoted();
        c.run_quietly("SET XACT_ABORT ON; BEGIN TRANSACTION", &work.cancel).await?;
        if i.create {
            c.run_quietly(&i.create_script(), &work.cancel).await?;
        }
        let long = |ty: &str| Target::parse(ty).is_some_and(Target::is_long);
        let columns: Vec<BulkColumn> = i
            .columns
            .iter()
            .flatten()
            .map(|c| BulkColumn { name: c.name.clone(), long: long(&c.ty), identity: c.identity, nullable: c.nullable })
            .collect();
        let (out, mut batches) = mpsc::channel(2);
        let (import, cancel) = (i.clone(), work.cancel.clone());
        let reading = tokio::task::spawn_blocking(move || read(&import, &cancel, &out));
        let mut sent = 0;
        while let Some(b) = batches.recv().await {
            let Batch { rows, lines, read } = b;
            sent += c.bulk_insert(&table, &columns, &rows, i.create).await.map_err(|e| match e {
                Error::Server(m) => {
                    let text = m.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n");
                    ImportError::Other(format!("The server refused the rows in lines {} to {}: {text}", lines.0, lines.1))
                }
                e => e.into(),
            })?;
            work.percent.store((read * 100 / size).min(99) as u32, Relaxed);
        }
        let end = reading.await.map_err(|e| ImportError::Other(e.to_string()))?.map_err(ImportError::Other)?;
        // Stopping makes the reader end early, which looks like the end of the file.
        if !end.complete || work.cancel.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        if end.bad_rows > 0 {
            return Err(ImportError::Rows(end.problems, end.bad_rows));
        }
        for (column, letters) in &end.letters {
            Self::check_letters(c, i, column, letters).await?;
        }
        Ok(sent)
    }

    /// The server silently puts a similar letter or a question mark in place of one
    /// that a `varchar` column does not have. So each letter is tried once.
    async fn check_letters(c: &mut Connection, i: &Import, column: &str, letters: &BTreeMap<char, u64>) -> Result<(), ImportError> {
        let (table, name) = (text_literal(&i.quoted()), text_literal(column));
        let sql = format!("SELECT collation_name AS name FROM sys.columns WHERE object_id = OBJECT_ID({table}) AND name = {name}");
        let t = crate::rows::query(c, &sql).await?;
        let Some(collation) = t.first().and_then(Table::first).and_then(|r| r.maybe("name")) else { return Ok(()) };
        for some in letters.keys().collect::<Vec<_>>().chunks(500) {
            let values: Vec<String> = some.iter().map(|l| format!("({}, N'{l}')", u32::from(**l))).collect();
            let sql = format!(
                "SELECT TOP (1) n FROM (VALUES {}) v (n, l) \
                 WHERE CONVERT(nvarchar(4), CONVERT(varchar(8), l COLLATE {collation})) COLLATE Latin1_General_BIN2 <> l COLLATE Latin1_General_BIN2 \
                 ORDER BY n",
                values.join(", ")
            );
            let t = crate::rows::query(c, &sql).await?;
            let lost = t.first().and_then(Table::first).and_then(|r| char::from_u32(r.number("n") as u32));
            if let Some(l) = lost {
                let line = letters.get(&l).copied().unwrap_or(0);
                return Err(ImportError::Other(format!(
                    "Line {line}, {column}: this column cannot keep the letter '{l}'. It needs the type nvarchar."
                )));
            }
        }
        Ok(())
    }
}

const COLUMNS: &str = "\
SELECT type FROM sys.objects WHERE object_id = OBJECT_ID($name);
SELECT c.name, ISNULL(b.name, 'unknown') AS type_name, c.max_length, c.precision, c.scale, c.is_nullable, c.is_identity, \
    CASE WHEN c.default_object_id = 0 THEN 0 ELSE 1 END AS has_default, \
    CASE WHEN {c:columns.encryption_type|NULL} IS NULL THEN 0 ELSE 1 END AS encrypted \
FROM sys.columns c LEFT JOIN sys.types t ON t.user_type_id = c.user_type_id \
    LEFT JOIN sys.types b ON b.user_type_id = CASE WHEN t.user_type_id IS NULL OR t.is_user_defined = 1 AND t.is_assembly_type = 0 THEN c.system_type_id ELSE c.user_type_id END \
WHERE c.object_id = OBJECT_ID($name) AND c.is_computed = 0 AND {c:columns.generated_always_type|0} = 0 AND {c:columns.graph_type|NULL} IS NULL AND c.system_type_id <> 189 ORDER BY c.column_id;";

#[cfg(test)]
mod tests {
    use super::*;

    /// A stopped reader ends like one that is done. If that were not told apart, half
    /// a file could be made final.
    #[test]
    fn only_a_whole_file_is_complete() {
        let file = std::env::temp_dir().join(format!("meta_import_{}.csv", std::process::id()));
        std::fs::write(&file, (0..30_000).fold(String::new(), |t, n| t + &format!("{n}\n"))).unwrap();
        let column = ImportColumn { name: "Id".into(), ty: "int".into(), nullable: false, identity: false };
        let i = Import {
            file: file.clone(),
            format: Format { encoding: flat::Encoding::Utf8, separator: b',', header: false },
            reading: Reading::default(),
            database: String::new(),
            schema: "dbo".into(),
            table: "T".into(),
            create: false,
            columns: vec![Some(column)],
        };
        let run = |cancel: &Cancel, keep: bool| {
            let (out, batches) = mpsc::channel(10);
            let batches = keep.then_some(batches);
            let end = read(&i, cancel, &out).unwrap();
            drop(out);
            let mut count = 0;
            if let Some(mut b) = batches {
                while b.blocking_recv().is_some() {
                    count += 1;
                }
            }
            (end.complete, count)
        };
        assert_eq!(run(&Cancel::default(), true), (true, 3));
        let stopped = Cancel::default();
        stopped.cancel();
        assert_eq!(run(&stopped, true), (false, 0));
        assert!(!run(&Cancel::default(), false).0, "nobody takes the rows any more");
        std::fs::remove_file(file).unwrap();
    }
}
