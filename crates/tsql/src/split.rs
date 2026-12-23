//! Cuts tokens into `GO` batches and statements.

use crate::lexer::{Kind, Token};
use crate::words::is_reserved;
use std::ops::Range;

/// One batch: what the server receives in a single request.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Batch {
    /// Byte range of the text to send.
    pub text: Range<usize>,
    /// How often to run it (`GO 5`).
    pub count: u32,
}

/// Splits a script on `GO`. Batches holding only comments or blanks are dropped.
pub fn batches(src: &str, tokens: &[Token]) -> Vec<Batch> {
    let mut out = vec![];
    let (mut from, mut has_code) = (0, false);
    for t in tokens {
        match t.kind {
            Kind::Go => {
                let digits = t.text(src)[2..].trim();
                // A count too large for u32 is a typo, not a request.
                let count = if digits.is_empty() { 1 } else { digits.parse().unwrap_or(1) };
                if has_code {
                    out.push(Batch { text: from..t.start as usize, count });
                }
                (from, has_code) = (after_line(src, t.end as usize), false);
            }
            Kind::Comment => {}
            _ => has_code = true,
        }
    }
    if has_code {
        out.push(Batch { text: from..src.len(), count: 1 });
    }
    out
}

/// Skips the line break after `GO`. The server stores the text of a procedure
/// from the start of its batch, so it would gain an empty line each time.
fn after_line(src: &str, at: usize) -> usize {
    let rest = &src[at..];
    let blank = rest.len() - rest.trim_start_matches([' ', '\t', '\r']).len();
    if rest[blank..].starts_with('\n') { at + blank + 1 } else { at }
}

/// Token ranges of each statement. Expects tokens without comments.
/// `GO` belongs to no statement; a semicolon ends the one before it.
pub fn statements(src: &str, t: &[Token]) -> Vec<Range<usize>> {
    let mut out = vec![];
    let mut s = State::default();
    for i in 0..t.len() {
        match t[i].kind {
            Kind::Go => {
                s.close(&mut out, i);
                s.first = i + 1;
            }
            Kind::Semicolon => {
                s.close(&mut out, i + 1);
            }
            Kind::Open => s.depth += 1,
            Kind::Close => s.depth = s.depth.saturating_sub(1),
            Kind::Word => {
                let w = t[i].text(src);
                if !is_reserved(w) && !starts_statement(w) {
                    continue;
                }
                let w = w.to_ascii_uppercase();
                if i > 0 && t[i - 1].kind == Kind::Dot && t[i - 1].end == t[i].start && !is_reserved(&w) {
                    continue;
                }
                match w.as_str() {
                    "CASE" => s.case += 1,
                    "END" if s.case > 0 => {
                        s.case -= 1;
                        continue;
                    }
                    "ELSE" if s.case > 0 => continue,
                    // `INSERT ... VALUES` has its rows, so a SELECT after it is separate.
                    "VALUES" if s.depth == 0 => s.main = w.clone(),
                    _ => {}
                }
                if starts_statement(&w) {
                    if s.first < i && begins_new(src, t, i, &w, &s) {
                        s.close(&mut out, i);
                    }
                    if s.first == i {
                        s.verb = w.clone();
                    }
                    match w.as_str() {
                        "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "EXEC" | "EXECUTE" if s.depth == 0 && s.first < i => {
                            s.main = w
                        }
                        "SET" => s.set = true,
                        // `DECLARE c CURSOR FOR WITH ...` goes on like any other CTE.
                        "WITH" if s.verb == "DECLARE" => s.verb = w,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    s.close(&mut out, t.len());
    out
}

#[derive(Default)]
struct State {
    first: usize,
    depth: u32,
    case: u32,
    verb: String,
    /// The verb after a CTE, or the SELECT/EXEC feeding an INSERT.
    main: String,
    set: bool,
}

impl State {
    fn close(&mut self, out: &mut Vec<Range<usize>>, end: usize) {
        if self.first < end {
            out.push(self.first..end);
        }
        *self = State { first: end, ..Default::default() };
    }
}

fn starts_statement(w: &str) -> bool {
    const STARTS: &[&str] = &[
        "ALTER",
        "BEGIN",
        "BREAK",
        "CLOSE",
        "COMMIT",
        "CONTINUE",
        "CREATE",
        "DBCC",
        "DEALLOCATE",
        "DECLARE",
        "DELETE",
        "DENY",
        "DROP",
        "ELSE",
        "END",
        "EXEC",
        "EXECUTE",
        "FETCH",
        "GOTO",
        "GRANT",
        "IF",
        "INSERT",
        "KILL",
        "MERGE",
        "OPEN",
        "PRINT",
        "RAISERROR",
        "RETURN",
        "REVOKE",
        "ROLLBACK",
        "SELECT",
        "SET",
        "THROW",
        "TRUNCATE",
        "UPDATE",
        "USE",
        "WAITFOR",
        "WHILE",
        "WITH",
    ];
    STARTS.iter().any(|s| s.eq_ignore_ascii_case(w))
}

/// Decides whether the statement keyword at `i` starts a new statement or
/// belongs to the current one.
fn begins_new(src: &str, t: &[Token], i: usize, w: &str, s: &State) -> bool {
    let word = |k: Option<&Token>| k.filter(|k| k.kind == Kind::Word).map(|k| k.text(src).to_ascii_uppercase()).unwrap_or_default();
    let (prev, next) = (&t[i - 1], t.get(i + 1));
    let (before, after) = (word(Some(prev)), word(next));
    let before = before.as_str();
    let verb = s.verb.as_str();
    if prev.kind == Kind::Open && w != "BEGIN" {
        return false; // `(SELECT`, `OPTION (USE HINT`
    }
    // A CTE's own statement, or the source of an INSERT, in the same statement.
    let inserting = (verb == "INSERT" && s.main.is_empty()) || (verb == "WITH" && s.main == "INSERT");
    let after_cte = verb == "WITH" && s.main.is_empty() && prev.kind == Kind::Close;
    let feeds = s.depth == 0 && (after_cte || (inserting && matches!(w, "SELECT" | "EXEC" | "EXECUTE" | "WITH")));
    let ddl = matches!(verb, "CREATE" | "ALTER");
    let permission = matches!(verb, "GRANT" | "DENY" | "REVOKE") && (prev.kind == Kind::Comma || starts_statement(before));
    if permission {
        return false;
    }
    match w {
        "SELECT" => !(feeds || matches!(before, "UNION" | "ALL" | "EXCEPT" | "INTERSECT" | "AS" | "FOR")),
        "INSERT" | "UPDATE" | "DELETE" => {
            let trigger = ddl && (matches!(before, "ON" | "FOR" | "AFTER" | "OF") || prev.kind == Kind::Comma);
            let update_function = w == "UPDATE" && next.is_some_and(|n| n.kind == Kind::Open);
            !(feeds || trigger || update_function || before == "THEN" || (w == "UPDATE" && before == "FOR"))
        }
        "SET" => {
            let assigns = (verb == "UPDATE" || s.main == "UPDATE") && !s.set;
            !(assigns || matches!(before, "UPDATE" | "DELETE") || (verb == "ALTER" && !s.set))
        }
        "WITH" => {
            // `WITH name AS (` or `WITH name (`; anything else is a hint or option.
            let named = next.is_some_and(|n| n.kind == Kind::Quoted) || (!after.is_empty() && !is_reserved(&after));
            let option = matches!(
                after.as_str(),
                "SCHEMABINDING"
                    | "RECOMPILE"
                    | "ENCRYPTION"
                    | "VIEW_METADATA"
                    | "NATIVE_COMPILATION"
                    | "NOWAIT"
                    | "TIES"
                    | "ROLLUP"
                    | "CUBE"
            );
            let shape = t.get(i + 2).is_some_and(|n| n.kind == Kind::Open || word(Some(n)) == "AS");
            !feeds && named && !option && shape && !(verb == "DECLARE" && before == "FOR")
        }
        "ALTER" | "DROP" => {
            let part = matches!(
                after.as_str(),
                "COLUMN" | "CONSTRAINT" | "PERIOD" | "INDEX" | "MEMBER" | "PARTITION" | "FILE" | "ENCRYPTION" | "CONTRACT"
            );
            let or_alter = w == "ALTER" && before == "OR" && verb == "CREATE";
            !or_alter && (verb != "ALTER" || !(part || prev.kind == Kind::Comma))
        }
        "ROLLBACK" => !(verb == "ALTER" && before == "WITH"),
        "EXEC" | "EXECUTE" => !(feeds || before == "WITH" || (ddl && prev.kind == Kind::Comma)),
        "IF" => !(verb == "DROP" && after == "EXISTS"),
        "FETCH" => !matches!(before, "ROW" | "ROWS"),
        "MERGE" => after != "JOIN" && after != "UNION" && !(verb == "ALTER" && prev.kind == Kind::Close),
        "BEGIN" | "END" | "ELSE" => true,
        _ => prev.kind != Kind::Dot,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    /// Shows statements separated by ` | `.
    fn cut(src: &str) -> String {
        let t: Vec<Token> = lex(src).into_iter().filter(|t| t.kind != Kind::Comment).collect();
        statements(src, &t)
            .iter()
            .map(|r| src[t[r.start].start as usize..t[r.end - 1].end as usize].to_string())
            .collect::<Vec<_>>()
            .join(" | ")
    }

    #[test]
    fn keeps_whole_statements() {
        for s in [
            "WITH c AS (SELECT 1 a) INSERT dbo.T (a) SELECT a FROM c",
            "WITH c AS (SELECT 1 a) INSERT INTO dbo.T SELECT a FROM c UNION ALL SELECT 2",
            "INSERT dbo.T EXEC dbo.P",
            "UPDATE dbo.T SET a = CASE WHEN b = 1 THEN 2 ELSE 3 END WHERE c = 1",
            "MERGE dbo.A t USING dbo.B s ON t.i = s.i WHEN MATCHED THEN UPDATE SET t.x = 1 WHEN NOT MATCHED THEN INSERT (i) VALUES (s.i) WHEN NOT MATCHED BY SOURCE THEN DELETE",
            "ALTER TABLE dbo.T DROP COLUMN a",
            "ALTER TABLE dbo.T ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES dbo.U (a) ON DELETE SET NULL ON UPDATE CASCADE",
            "DROP TABLE IF EXISTS dbo.T",
            "SELECT a FROM dbo.T ORDER BY a OFFSET 5 ROWS FETCH NEXT 5 ROWS ONLY",
            "GRANT SELECT, INSERT ON dbo.T TO u",
            "SELECT a FROM dbo.T INNER MERGE JOIN dbo.U ON 1 = 1 OPTION (USE HINT ('x'))",
            "CREATE TRIGGER t ON dbo.T AFTER INSERT, UPDATE, DELETE AS",
            "ALTER DATABASE d SET SINGLE_USER WITH ROLLBACK IMMEDIATE",
            "ALTER DATABASE d SET SINGLE_USER WITH ROLLBACK AFTER 10 SECONDS",
            "CREATE OR ALTER VIEW v AS SELECT 1",
            "DECLARE c CURSOR FOR WITH a (x) AS (SELECT 1) SELECT x FROM a",
            "ALTER PARTITION FUNCTION f () MERGE RANGE (10)",
            "ALTER MASTER KEY DROP ENCRYPTION BY PASSWORD = 'x'",
            "ALTER SERVICE s (ADD CONTRACT a, DROP CONTRACT b)",
        ] {
            assert_eq!(cut(s), s);
        }
    }

    #[test]
    fn separates_statements_without_semicolons() {
        assert_eq!(cut("INSERT T (a) VALUES (1) SELECT 2"), "INSERT T (a) VALUES (1) | SELECT 2");
        assert_eq!(cut("SELECT 1 SELECT 2 UPDATE T SET a = 1 SET NOCOUNT ON"), "SELECT 1 | SELECT 2 | UPDATE T SET a = 1 | SET NOCOUNT ON");
        assert_eq!(cut("DECLARE @a int; IF @a = 1 PRINT 'x' ELSE PRINT 'y'"), "DECLARE @a int; | IF @a = 1 | PRINT 'x' | ELSE | PRINT 'y'");
    }

    #[test]
    fn splits_batches_on_go() {
        let run = |s: &str| batches(s, &lex(s)).into_iter().map(|b| (s[b.text].trim().to_string(), b.count)).collect::<Vec<_>>();
        let one = |s: &str, n| (s.to_string(), n);
        assert_eq!(run("SELECT 1\r\nGO\r\nSELECT 2\r\ngo 5 -- again\r\n"), [one("SELECT 1", 1), one("SELECT 2", 5)]);
        let raw = |s: &'static str| batches(s, &lex(s)).into_iter().map(|b| &s[b.text]).collect::<Vec<_>>();
        assert_eq!(raw("A\r\nGO \r\n\r\nB\nGO 2\nC"), ["A\r\n", "\r\nB\n", "C"], "only the line of GO itself goes");
        assert_eq!(raw("A\nGO -- why\nB"), ["A\n", " -- why\nB"]);
        // Not separators: inside text or a comment, or followed by code.
        for s in ["SELECT '\nGO\n'", "SELECT 1 /*\nGO\n*/", "SELECT 1 AS go", "SELECT 1\nGO SELECT 2"] {
            assert_eq!(run(s).len(), 1, "{s}");
        }
        assert_eq!(run("GO\n-- only a comment\nGO\n"), []);
    }
}
