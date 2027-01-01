//! From changes to statements, and from statements to the server.

use crate::table::{Table, connect, sets};
use crate::value::{has_code_page, literal};
use crate::{Changes, Values};
use meta::quote;
use results::ResultSet;
use std::sync::Arc;
use tds::{Cancel, Connection, Error, Options};

/// Which row a statement or a problem is about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    /// A row of the result set.
    Update(u64),
    Delete(u64),
    /// A new row, by its place in [`Changes::added`].
    Insert(usize),
}

struct Statement {
    change: Change,
    sql: String,
}

/// Something that must be true before anything is written.
struct Check {
    row: u64,
    sql: String,
}

/// Text for a column that keeps its letters in a code page.
struct Letters {
    change: Change,
    column: usize,
    sql: String,
}

/// Everything that would be sent. There is no other way to write.
pub struct Script {
    table: Arc<Table>,
    set: Arc<ResultSet>,
    statements: Vec<Statement>,
    checks: Vec<Check>,
    letters: Vec<Letters>,
    patience: u32,
}

/// A row that is not as it was when it was read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Conflict {
    pub row: u64,
    /// Nothing if the row is gone.
    pub columns: Option<Vec<Difference>>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Difference {
    pub name: String,
    pub was: Option<String>,
    pub is: Option<String>,
}

/// What is wrong with the changes, and in which row.
pub type Problem = (Option<Change>, String);

#[derive(Debug)]
pub enum Failure {
    /// Somebody else was faster. Nothing was written.
    Conflicts(Vec<Conflict>),
    /// The server said no to one change. Nothing was written.
    Refused { change: Change, sql: String, text: String },
    /// It could not even start, or was undone as a whole. Nothing was written.
    Failed(String),
    /// The connection broke while the server was finishing. Either everything
    /// was written or nothing.
    Unknown(String),
    /// A trigger finished the transaction by itself, so what came before stays.
    Partly(String),
}

/// A quoted column and its value as T-SQL.
type Assignment = (String, String);

/// How long to wait for a row that somebody else has locked, in milliseconds.
const PATIENCE: u32 = 10_000;

impl Script {
    /// Works out the statements. Sends nothing.
    ///
    /// # Errors
    /// With a row and a reason when something is missing.
    pub fn new(table: Arc<Table>, set: Arc<ResultSet>, changes: &Changes) -> Result<Self, Problem> {
        if let Some(why) = table.read_only() {
            return Err((None, why.into()));
        }
        let mut s = Self { table, set, statements: vec![], checks: vec![], letters: vec![], patience: PATIENCE };
        let t = s.table.clone();
        // In a transaction the server wants to be told how such a table is read.
        let hint = if t.in_memory { " WITH (SNAPSHOT)" } else { "" };
        // First what goes away, so that its values are free for others.
        for row in &changes.deleted {
            let key = s.place(*row).map_err(|e| (Some(Change::Delete(*row)), e))?;
            s.check(*row, &key);
            s.add(Change::Delete(*row), format!("DELETE FROM {}{hint}\nWHERE {key};", t.name));
        }
        for (row, values) in changes.updated.iter().filter(|(r, _)| !changes.deleted.contains(r)) {
            let change = Change::Update(*row);
            let key = s.place(*row).map_err(|e| (Some(change), e))?;
            s.check(*row, &key);
            let set: Vec<String> = s.assign(change, values)?.into_iter().map(|(n, v)| format!("{n} = {v}")).collect();
            s.add(change, format!("UPDATE {}{hint}\nSET {}\nWHERE {key};", t.name, set.join(",\n    ")));
        }
        for (i, values) in changes.added.iter().enumerate() {
            let change = Change::Insert(i);
            for (c, f) in t.fields.iter().enumerate() {
                if !values.contains_key(&c) && !f.nullable && !f.default && !f.automatic {
                    if f.encrypted {
                        let why = format!("{} needs a value, and only a program that has its key can give it one.", f.name);
                        return Err((Some(change), why));
                    }
                    return Err((Some(change), format!("{} needs a value.", f.name)));
                }
            }
            let (names, values): (Vec<_>, Vec<_>) = s.assign(change, values)?.into_iter().unzip();
            let what =
                if names.is_empty() { "DEFAULT VALUES".into() } else { format!("({})\nVALUES ({})", names.join(", "), values.join(", ")) };
            s.add(change, format!("INSERT INTO {} {what};", t.name));
        }
        Ok(s)
    }

    pub fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }

    pub fn len(&self) -> usize {
        self.statements.len()
    }

    /// Waits less long for locks. For tests.
    #[doc(hidden)]
    pub fn hurried(mut self) -> Self {
        self.patience = 300;
        self
    }

    pub fn table(&self) -> &Table {
        &self.table
    }

    /// The statements as one script that can also be run by itself.
    pub fn text(&self) -> String {
        let n = self.len();
        let all: Vec<String> = self.statements.iter().map(|s| format!("{}\n", s.sql)).collect();
        format!(
            "-- {n} {} in {}: all of them or none.\nSET NOCOUNT, XACT_ABORT ON;\n{BEGIN}\n\n{}\n{COMMIT}\n",
            if n == 1 { "change" } else { "changes" },
            self.table.name,
            all.join("\n")
        )
    }

    fn add(&mut self, change: Change, sql: String) {
        let sql = format!("{sql}\nIF @@ROWCOUNT <> 1 THROW 50000, N'This did not change exactly one row.', 1;");
        self.statements.push(Statement { change, sql });
    }

    /// The condition that finds a row by its key, as it was read.
    fn place(&self, row: u64) -> Result<String, String> {
        let one = |c: &usize| {
            let column = &self.set.columns()[*c];
            let value = self.set.full_text(row, *c).map_err(|e| format!("The key of the row could not be read: {e}"))?;
            let value = value.ok_or("The key of the row is NULL.")?;
            Ok(format!("{} = {}", quote(&self.table.fields[*c].name), literal(column, Some(&value))))
        };
        self.table.key.iter().map(one).collect::<Result<Vec<_>, String>>().map(|k| k.join(" AND "))
    }

    fn check(&mut self, row: u64, key: &str) {
        // The lock keeps everybody out until the change is written. A memory-optimized
        // table has none: whoever changes a row that somebody else has changed since our
        // transaction began is refused by the server.
        let hint = if self.table.in_memory { "SNAPSHOT" } else { "UPDLOCK, HOLDLOCK" };
        let sql = format!("SELECT {}\nFROM {} WITH ({hint})\nWHERE {key};", self.table.columns(), self.table.name);
        self.checks.push(Check { row, sql });
    }

    fn assign(&mut self, change: Change, values: &Values) -> Result<Vec<Assignment>, Problem> {
        let mut out = vec![];
        for (c, v) in values {
            let (field, column) = (&self.table.fields[*c], &self.set.columns()[*c]);
            let wrong = |text: String| Err((Some(change), format!("{}: {text}", field.name)));
            if let Some(why) = self.table.locked(*c, column) {
                return wrong(why.into());
            }
            match v {
                None if !field.nullable => return wrong("NULL is not allowed.".into()),
                None => {}
                // Checked again, because nothing unchecked may get into a statement.
                Some(t) => {
                    if let Err(e) = crate::check(column, t) {
                        return wrong(e);
                    }
                    if !t.is_ascii() && has_code_page(column) {
                        let (text, collation) = (literal(column, Some(t)), self.table.collation(*c));
                        let collation = if collation.is_empty() { "DATABASE_DEFAULT" } else { collation };
                        self.letters.push(Letters {
                            change,
                            column: *c,
                            sql: format!(
                                "SELECT CASE WHEN CONVERT(nvarchar(max), CONVERT(varchar(max), {text} COLLATE {collation})) COLLATE Latin1_General_BIN2 \
                                 = {text} COLLATE Latin1_General_BIN2 THEN 1 ELSE 0 END;"
                            ),
                        });
                    }
                }
            }
            out.push((quote(&field.name), literal(column, v.as_deref())));
        }
        Ok(out)
    }

    /// Sends the statements in one transaction. After any problem, even a small
    /// one, everything is undone.
    ///
    /// # Errors
    /// Says what stood in the way. Nothing was written then, except for
    /// [`Failure::Unknown`] and [`Failure::Partly`].
    pub async fn apply(&self, options: &Options, database: &str) -> Result<(), Failure> {
        let mut c = connect(options, database).await.map_err(|e| Failure::Failed(e.to_string()))?;
        let cancel = Cancel::default();
        let mut done = self.write(&mut c, &cancel).await;
        if let Err(Failure::Refused { text, .. } | Failure::Failed(text)) = &done
            && !c.is_dead()
            && !c.in_transaction()
        {
            // Our mark is only still there if the transaction was committed.
            let mark = c.run_quietly(MARKED, &cancel).await.map(sets).ok();
            if mark.and_then(|s| s.first()?.full_text(0, 0).ok()?).is_some_and(|t| t == "1") {
                done = Err(Failure::Partly(text.clone()));
            }
        }
        if done.is_err() && !c.is_dead() {
            // The server does the same when the connection closes; this is only
            // sooner.
            let _ = c.run_quietly("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION;", &cancel).await;
        }
        c.close().await;
        done
    }

    async fn write(&self, c: &mut Connection, cancel: &Cancel) -> Result<(), Failure> {
        let failed = |e: Error| Failure::Failed(explain(&e));
        c.run_quietly(&format!("SET NOCOUNT, XACT_ABORT ON; SET LOCK_TIMEOUT {};", self.patience), cancel).await.map_err(failed)?;
        for l in &self.letters {
            let answer = sets(c.run_quietly(&l.sql, cancel).await.map_err(failed)?);
            if answer.first().and_then(|s| s.full_text(0, 0).ok().flatten()).as_deref() != Some("1") {
                let name = &self.table.fields[l.column].name;
                let text = format!(
                    "{name} is a {} and cannot store all of these letters. They would become question marks.",
                    self.set.columns()[l.column].type_name
                );
                return Err(Failure::Refused { change: l.change, sql: String::new(), text });
            }
        }
        c.run_quietly(BEGIN, cancel).await.map_err(failed)?;
        c.run_quietly(MARK, cancel).await.map_err(failed)?;
        let mut conflicts = vec![];
        for k in &self.checks {
            let now = sets(c.run_quietly(&k.sql, cancel).await.map_err(failed)?);
            conflicts.extend(self.compare(k.row, now.first()).map_err(Failure::Failed)?);
        }
        if !conflicts.is_empty() {
            return Err(Failure::Conflicts(conflicts));
        }
        for s in &self.statements {
            // A trigger may have ended the transaction. What came next would then
            // be written at once, and stay.
            if !c.in_transaction() {
                return Err(Failure::Failed("A trigger ended the transaction.".into()));
            }
            if let Err(e) = c.run_quietly(&s.sql, cancel).await {
                return Err(Failure::Refused { change: s.change, sql: s.sql.clone(), text: explain(&e) });
            }
        }
        if !c.in_transaction() {
            return Err(Failure::Failed("A trigger ended the transaction.".into()));
        }
        match c.run_quietly(COMMIT, cancel).await {
            Ok(_) => Ok(()),
            Err(e @ Error::Server(_)) => Err(failed(e)),
            Err(e) => Err(Failure::Unknown(e.to_string())),
        }
    }

    /// Compares a row with what was read at first. `now` has it if it is there.
    fn compare(&self, row: u64, now: Option<&Arc<ResultSet>>) -> Result<Option<Conflict>, String> {
        let Some(now) = now.filter(|n| n.rows() == 1) else { return Ok(Some(Conflict { row, columns: None })) };
        let mut different = vec![];
        for (i, f) in self.table.fields.iter().enumerate() {
            let read = |s: &ResultSet, r| s.full_text(r, i).map_err(|e| format!("{} could not be compared: {e}", f.name));
            let (was, is) = (read(&self.set, row)?, read(now, 0)?);
            if was != is {
                different.push(Difference { name: f.name.clone(), was, is });
            }
        }
        Ok((!different.is_empty()).then_some(Conflict { row, columns: Some(different) }))
    }
}

const BEGIN: &str = "BEGIN TRANSACTION;";
/// Made inside of the transaction, so a rollback takes it away again.
const MARK: &str = "CREATE TABLE #edit_mark (x int);";
const MARKED: &str = "SELECT CASE WHEN OBJECT_ID('tempdb..#edit_mark') IS NULL THEN 0 ELSE 1 END;";
const COMMIT: &str =
    "IF @@TRANCOUNT <> 1 OR XACT_STATE() <> 1 THROW 50000, N'The transaction is not as it should be.', 1;\nCOMMIT TRANSACTION;";

fn explain(e: &Error) -> String {
    match e {
        Error::Server(m) if m.iter().any(|m| m.number == 1222) => {
            "Another connection has locked the row and did not let go of it in time.".into()
        }
        // Only memory-optimized tables say these.
        Error::Server(m) if m.iter().any(|m| matches!(m.number, 41301 | 41302 | 41305 | 41325)) => {
            "Another connection changed the same rows at the same moment. Read them again and try once more.".into()
        }
        e => e.to_string(),
    }
}
