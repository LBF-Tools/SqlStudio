//! Questions about a script as a whole: what is at the caret, what is risky,
//! and what must not be written down.

use crate::lexer::{Kind, Token, lex};
use crate::split::statements;
use crate::words::{is_reserved, is_type};
use std::ops::Range;

/// Tokens without comments, and the statements they form.
struct Script<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    statements: Vec<Range<usize>>,
}

impl<'a> Script<'a> {
    fn read(src: &'a str) -> Self {
        let tokens: Vec<Token> = lex(src).into_iter().filter(|t| t.kind != Kind::Comment).collect();
        let statements = statements(src, &tokens);
        Self { src, tokens, statements }
    }

    fn is(&self, i: usize, word: &str) -> bool {
        self.tokens.get(i).is_some_and(|t| t.kind == Kind::Word && t.text(self.src).eq_ignore_ascii_case(word))
    }

    fn any(&self, i: usize, words: &[&str]) -> bool {
        words.iter().any(|w| self.is(i, w))
    }

    /// Whether a statement and the next one are in the same batch.
    fn joined(&self, s: usize) -> bool {
        s + 1 < self.statements.len() && self.statements[s].end == self.statements[s + 1].start
    }

    /// Index after the whole statement that starts at `s`: with the bodies of
    /// IF, WHILE and BEGIN, and the rest of the batch for procedures.
    fn after(&self, s: usize, depth: u32) -> usize {
        const TOO_DEEP: u32 = 200;
        let first = self.statements[s].start;
        let next = s + 1;
        if !self.joined(s) || depth > TOO_DEEP {
            return next;
        }
        if self.any(first, &["IF", "WHILE"]) {
            let body = self.after(next, depth + 1);
            if self.is(first, "IF") && self.joined(body - 1) && self.is(self.statements[body].start, "ELSE") {
                return if self.joined(body) { self.after(body + 1, depth + 1) } else { body + 1 };
            }
            return body;
        }
        if self.is(first, "BEGIN") && !self.any(first + 1, &["TRAN", "TRANSACTION", "DISTRIBUTED", "DIALOG", "CONVERSATION"]) {
            let mut at = next;
            loop {
                let start = self.statements[at].start;
                if self.is(start, "END") && !self.is(start + 1, "CONVERSATION") {
                    // CATCH belongs to its TRY.
                    let catch = self.joined(at)
                        && self.is(start + 1, "TRY")
                        && self.is(self.statements[at + 1].start, "BEGIN")
                        && self.is(self.statements[at + 1].start + 1, "CATCH");
                    return if catch { self.after(at + 1, depth + 1) } else { at + 1 };
                }
                let after = self.after(at, depth + 1);
                if !self.joined(after - 1) {
                    return after; // END is missing
                }
                at = after;
            }
        }
        if self.defines_module(first) {
            let mut at = s;
            while self.joined(at) {
                at += 1;
            }
            return at + 1;
        }
        next
    }

    /// CREATE or ALTER of something whose body is the rest of the batch.
    fn defines_module(&self, first: usize) -> bool {
        let kind = if self.is(first + 1, "OR") { first + 3 } else { first + 1 };
        self.any(first, &["CREATE", "ALTER"]) && self.any(kind, &["PROC", "PROCEDURE", "FUNCTION", "TRIGGER"])
    }
}

/// Every whole statement, as byte ranges. See [`statement_at`].
pub fn whole_statements(src: &str) -> Vec<Range<usize>> {
    let s = Script::read(src);
    let (mut out, mut i) = (vec![], 0);
    while i < s.statements.len() {
        let after = s.after(i, 0);
        out.push(s.tokens[s.statements[i].start].start as usize..s.tokens[s.statements[after - 1].end - 1].end as usize);
        i = after;
    }
    out
}

/// The statement at the caret, as a byte range. Inside IF, WHILE, BEGIN or a
/// procedure this is the whole of it, because running half of a condition is
/// never what was meant. Between statements it is the one before the caret on
/// the same line, or the next one.
pub fn statement_at(src: &str, caret: usize) -> Option<Range<usize>> {
    let mut before = None;
    for range in whole_statements(src) {
        if caret < range.start {
            let same_line = before.clone().filter(|b: &Range<usize>| !src[b.end..caret].contains('\n'));
            return same_line.or(Some(range));
        }
        if caret <= range.end {
            return Some(range);
        }
        before = Some(range);
    }
    before
}

/// Something a script would do that deserves a question first.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Risk {
    pub kind: RiskKind,
    /// The table or object, as written.
    pub name: String,
    pub start: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RiskKind {
    UpdateAll,
    DeleteAll,
    /// Only worth a question on a production server.
    Truncate,
    Drop,
}

/// Finds UPDATE and DELETE without WHERE, and TRUNCATE and DROP. Temp tables
/// and table variables don't count, and neither does code that is only being
/// stored, such as a procedure's body.
pub fn risks(src: &str) -> Vec<Risk> {
    let s = Script::read(src);
    let (mut out, mut i) = (vec![], 0);
    while i < s.statements.len() {
        let r = s.statements[i].clone();
        if s.defines_module(r.start) {
            i = s.after(i, 0);
            continue;
        }
        i += 1;
        let Some((kind, name)) = risk(&s, r.clone()) else { continue };
        if !name.starts_with(['#', '@']) && !name.starts_with("[#") {
            out.push(Risk { kind, name, start: s.tokens[r.start].start as usize });
        }
    }
    out
}

fn risk(s: &Script, r: Range<usize>) -> Option<(RiskKind, String)> {
    let (first, t) = (r.start, &s.tokens);
    if s.is(first, "TRUNCATE") {
        return Some((RiskKind::Truncate, name(s, first + 2)));
    }
    if s.is(first, "DROP") {
        let after = first + 2;
        let after = if s.is(after, "IF") { after + 2 } else { after };
        return Some((RiskKind::Drop, name(s, after)));
    }
    // The verb is first, or follows the last CTE.
    let mut depth = 0u32;
    let (mut verb, mut limited, mut from) = (None, false, None);
    for i in r {
        match t[i].kind {
            Kind::Open => depth += 1,
            Kind::Close => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            _ if verb.is_none() => {
                if s.any(i, &["UPDATE", "DELETE"]) {
                    verb = Some(i);
                } else if !s.is(first, "WITH") || s.any(i, &["SELECT", "INSERT", "MERGE"]) {
                    return None;
                }
            }
            _ if s.is(i, "FROM") => from = from.or(Some(i)),
            // A join to a list of keys is a condition too. An outer join is not.
            _ if s.is(i, "JOIN") => limited |= !(i.saturating_sub(2)..i).any(|k| s.any(k, &["LEFT", "RIGHT", "FULL", "OUTER", "CROSS"])),
            _ => limited |= s.any(i, &["WHERE", "TOP"]),
        }
    }
    let verb = verb?;
    if limited || s.is(verb + 1, "STATISTICS") {
        return None;
    }
    let target = if s.is(verb + 1, "FROM") { verb + 2 } else { verb + 1 };
    let mut shown = name(s, target);
    // `UPDATE o SET ... FROM dbo.Orders o`: show the table, not its alias.
    if let Some(f) = from.filter(|f| *f > target) {
        let table = name(s, f + 1);
        let alias = f + 1 + name_length(s, f + 1);
        let alias = if s.is(alias, "AS") { alias + 1 } else { alias };
        if t.get(alias).is_some_and(|a| a.text(s.src).eq_ignore_ascii_case(&shown)) {
            shown = table;
        }
    }
    let kind = if s.is(verb, "UPDATE") { RiskKind::UpdateAll } else { RiskKind::DeleteAll };
    Some((kind, shown))
}

/// Tokens in the dotted name at `i`.
fn name_length(s: &Script, i: usize) -> usize {
    let mut n = 0;
    let part = |i: usize| s.tokens.get(i).is_some_and(|t| matches!(t.kind, Kind::Word | Kind::Quoted | Kind::Variable));
    let dot = |i: usize| s.tokens.get(i).is_some_and(|t| t.kind == Kind::Dot);
    while part(i + n) || dot(i + n) {
        n += 1;
        if !dot(i + n) && !dot(i + n - 1) {
            break;
        }
    }
    n
}

fn name(s: &Script, i: usize) -> String {
    match name_length(s, i) {
        0 => String::new(),
        n => s.src[s.tokens[i].start as usize..s.tokens[i + n - 1].end as usize].into(),
    }
}

/// Whether running the script may add, change or remove objects, temp tables
/// aside. Rather yes than no: the answer only decides about a refresh.
pub fn changes_objects(src: &str) -> bool {
    let s = Script::read(src);
    s.statements.iter().any(|r| {
        let first = r.start;
        if s.any(first, &["CREATE", "ALTER", "DROP"]) {
            let named = (first + 1..r.end).find(|i| s.tokens[*i].text(s.src).starts_with(['#', '[']));
            // CREATE TABLE #t, DROP TABLE IF EXISTS #t
            return !named.is_some_and(|i| s.tokens[i].text(s.src).trim_start_matches('[').starts_with('#'));
        }
        if s.any(first, &["SELECT", "WITH"]) {
            let into = r.clone().find(|i| s.is(*i, "INTO"));
            return into.is_some_and(|i| s.tokens.get(i + 1).is_some_and(|t| !t.text(s.src).starts_with(['#', '@'])));
        }
        // Dynamic SQL may do anything; a plain call of a procedure rarely does.
        r.clone().any(|i| s.any(i, &["sp_rename"]))
            || (s.any(first, &["EXEC", "EXECUTE"]) && s.tokens.get(first + 1).is_some_and(|t| t.kind == Kind::Open))
    })
}

/// The object name at the caret, for example `dbo.Orders`, quotes included.
pub fn name_at(src: &str, caret: usize) -> Option<&str> {
    let t = lex(src);
    let touches = |t: &Token| t.start as usize <= caret && caret <= t.end as usize;
    let part = |t: &Token| matches!(t.kind, Kind::Quoted | Kind::Word);
    let at = t
        .iter()
        .position(|t| touches(t) && (t.kind == Kind::Quoted || (t.kind == Kind::Word && !is_reserved(t.text(src)))))
        .or_else(|| t.iter().position(|t| touches(t) && t.kind == Kind::Dot))?;
    let near = |a: usize, b: usize| t[a].end == t[b].start && (t[a].kind == Kind::Dot || t[b].kind == Kind::Dot);
    let (mut from, mut to) = (at, at);
    while from > 0 && near(from - 1, from) && (part(&t[from - 1]) || t[from - 1].kind == Kind::Dot) {
        from -= 1;
    }
    while to + 1 < t.len() && near(to, to + 1) && (part(&t[to + 1]) || t[to + 1].kind == Kind::Dot) {
        to += 1;
    }
    while to > from && t[to].kind == Kind::Dot {
        to -= 1;
    }
    (t[to].kind != Kind::Dot).then(|| &src[t[from].start as usize..t[to].end as usize])
}

/// The script with passwords replaced by `'***'`, so that it can be kept.
pub fn redact(src: &str) -> String {
    // A password there may look like anything, so those lines come first.
    if let Some(clean) = crate::sqlcmd::redact(src) {
        return redact(&clean);
    }
    /// Words whose value, after `=` or not, is a secret.
    const SECRET: &[&str] = &["PASSWORD", "OLD_PASSWORD", "SECRET", "PWD", "@RMTPASSWORD", "@PASSWORD", "@PASSWD", "@NEW", "@OLD", "@PWD"];
    /// Procedures that take a password by position.
    const PROCEDURES: &[&str] = &[
        "sp_addlogin",
        "sp_password",
        "sp_addlinkedsrvlogin",
        "sp_addapprole",
        "sp_setapprole",
        "sp_approlepassword",
        "sp_change_users_login",
    ];
    let t = lex(src);
    let is = |t: &Token, words: &[&str]| {
        let w = t.text(src).trim_matches(['[', ']', '"']);
        words.iter().any(|x| x.eq_ignore_ascii_case(w))
    };
    let (mut out, mut from) = (String::with_capacity(src.len()), 0);
    let (mut risky, mut call) = (false, false);
    for k in &t {
        match k.kind {
            Kind::Comment => continue,
            Kind::Word | Kind::Quoted | Kind::Variable => {
                call |= is(k, PROCEDURES);
                // The type in `DECLARE @password varchar(50) = '...'` is no new subject.
                risky = is(k, SECRET) || (risky && is_type(k.text(src)));
            }
            Kind::Operator | Kind::Open | Kind::Close | Kind::Number => {}
            Kind::Semicolon | Kind::Go => (risky, call) = (false, false),
            Kind::String => {
                let text = k.text(src);
                let lower = text.to_ascii_lowercase();
                let connection = ["password", "pwd", "accountkey", "sharedaccesskey"]
                    .iter()
                    .any(|w| lower.match_indices(w).any(|(i, _)| lower[i + w.len()..].trim_start().starts_with('=')));
                // Text inside text: EXEC('CREATE LOGIN a WITH PASSWORD = ''x''').
                if risky || call || connection {
                    out.push_str(&src[from..k.start as usize]);
                    out.push_str("'***'");
                    from = k.end as usize;
                }
                risky = false;
            }
            _ => risky = false,
        }
    }
    out.push_str(&src[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` marks the caret.
    fn at(s: &str) -> String {
        let caret = s.find('|').unwrap();
        let src = s.replacen('|', "", 1);
        statement_at(&src, caret).map(|r| src[r].to_string()).unwrap_or_default()
    }

    #[test]
    fn finds_the_statement_at_the_caret() {
        assert_eq!(at("SELECT 1\nSEL|ECT 2\nSELECT 3"), "SELECT 2");
        assert_eq!(at("SELECT 1;|\nSELECT 2"), "SELECT 1;");
        assert_eq!(at("SELECT 1 -- note|\nSELECT 2"), "SELECT 1");
        assert_eq!(at("SELECT 1\n\n|\nSELECT 2"), "SELECT 2");
        assert_eq!(at("SELECT 1\nGO\nSELECT 2\nGO\n|"), "SELECT 2");
        assert_eq!(at("WITH a AS (SELECT 1 x)\nSELECT * FR|OM a\nORDER BY x"), "WITH a AS (SELECT 1 x)\nSELECT * FROM a\nORDER BY x");
        assert_eq!(at("|"), "");
    }

    #[test]
    fn never_runs_part_of_a_block() {
        let block = "IF @a = 1\nBEGIN\n  DELETE T;\n  SELECT 1\nEND\nELSE IF @a = 2 PRINT 'x';\nELSE\n  PRINT 'y'";
        for word in ["IF @a = 1", "DELETE", "ELSE IF", "'y'"] {
            let caret = block.find(word).unwrap() + 2;
            let src = format!("SELECT 0\n{}|{}\nSELECT 9", &block[..caret], &block[caret..]);
            assert_eq!(at(&src), block, "{word}");
        }
        let try_block = "BEGIN TRY\n BEGIN TRAN\n UPDATE T SET a = 1 WHERE b = 2\n COMMIT\nEND TRY\nBEGIN CATCH\n ROLLBACK\nEND CATCH";
        assert_eq!(at(&format!("{}\nSELECT 1", try_block.replace("ROLLBACK", "ROLL|BACK"))), try_block);
        assert_eq!(at("BEGIN TRAN\nSELECT |1\nCOMMIT"), "SELECT 1");
        assert_eq!(at("WHILE 1 = 1 BEGIN SELECT 1 BREAK| END SELECT 2"), "WHILE 1 = 1 BEGIN SELECT 1 BREAK END");
        let procedure = "CREATE OR ALTER PROC p AS\nSELECT 1\nSELECT 2";
        assert_eq!(at(&format!("{}\nGO\nEXEC p", procedure.replace("SELECT 2", "SELECT| 2"))), procedure);
        assert_eq!(at("BEGIN SELECT |1"), "BEGIN SELECT 1", "END is still missing");
    }

    fn risky(s: &str) -> Vec<(RiskKind, String)> {
        risks(s).into_iter().map(|r| (r.kind, r.name)).collect()
    }

    #[test]
    fn warns_about_changing_every_row() {
        use RiskKind::*;
        for (s, kind, name) in [
            ("UPDATE dbo.Orders SET a = 1", UpdateAll, "dbo.Orders"),
            ("DELETE FROM [My Table]", DeleteAll, "[My Table]"),
            ("DELETE Orders", DeleteAll, "Orders"),
            ("UPDATE o SET a = (SELECT 1 WHERE 1 = 1) FROM dbo.Orders AS o", UpdateAll, "dbo.Orders"),
            ("DELETE o FROM Orders o LEFT JOIN X ON X.i = o.i", DeleteAll, "Orders"),
            ("WITH c AS (SELECT 1 a WHERE 1 = 1) DELETE FROM dbo.T", DeleteAll, "dbo.T"),
            ("IF @x = 1 DELETE T", DeleteAll, "T"),
            ("TRUNCATE TABLE dbo.T", Truncate, "dbo.T"),
            ("DROP TABLE IF EXISTS a.b", Drop, "a.b"),
        ] {
            assert_eq!(risky(s), [(kind, name.to_string())], "{s}");
        }
    }

    #[test]
    fn does_not_cry_wolf() {
        for s in [
            "UPDATE T SET a = 1 WHERE b = 2",
            "DELETE TOP (10) FROM T",
            "DELETE o FROM Orders o INNER JOIN #ids i ON i.id = o.id",
            "DELETE FROM #work",
            "UPDATE @t SET a = 1",
            "DROP TABLE #work",
            "UPDATE STATISTICS dbo.T",
            "CREATE PROC p AS DELETE FROM T",
            "CREATE TRIGGER x ON T AFTER UPDATE AS IF UPDATE(a) DELETE U",
            "MERGE A USING B ON A.i = B.i WHEN MATCHED THEN DELETE;",
            "ALTER TABLE T ADD CONSTRAINT f FOREIGN KEY (a) REFERENCES U (a) ON DELETE CASCADE",
            "SELECT 'DELETE FROM T' -- DELETE FROM T",
            "GRANT DELETE ON T TO u",
            "WITH c AS (SELECT 1 a) SELECT * FROM c",
        ] {
            assert_eq!(risky(s), [], "{s}");
        }
    }

    #[test]
    fn knows_when_objects_may_have_changed() {
        for s in [
            "CREATE TABLE dbo.T (a int)",
            "SELECT 1; DROP VIEW v",
            "SELECT * INTO dbo.T FROM U",
            "EXEC sp_rename 'a', 'b'",
            "EXEC('CREATE TABLE x (a int)')",
            "IF 1 = 1 ALTER TABLE [dbo].[T] ADD b int",
        ] {
            assert!(changes_objects(s), "{s}");
        }
        for s in [
            "SELECT 1",
            "CREATE TABLE #t (a int)",
            "DROP TABLE IF EXISTS #t",
            "SELECT 1 a INTO #x",
            "INSERT INTO T SELECT 1",
            "EXEC dbo.P",
            "UPDATE T SET a = 1",
            "-- CREATE TABLE T",
        ] {
            assert!(!changes_objects(s), "{s}");
        }
    }

    #[test]
    fn finds_names() {
        let at = |s: &str| {
            let caret = s.find('|').unwrap();
            name_at(&s.replacen('|', "", 1), caret).map(str::to_string)
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(at("SELECT * FROM dbo.Ord|ers o"), some("dbo.Orders"));
        assert_eq!(at("SELECT * FROM |[my db]..[a.b] o"), some("[my db]..[a.b]"));
        assert_eq!(at("SELECT * FROM Orders|"), some("Orders"));
        assert_eq!(at("SELECT * FROM dbo|."), some("dbo"));
        assert_eq!(at("SEL|ECT 1"), None);
        assert_eq!(at("SELECT '|x'"), None);
        assert_eq!(at("|"), None);
    }

    #[test]
    fn passwords_are_not_kept() {
        for s in [
            "CREATE LOGIN a WITH PASSWORD = 'pa55', CHECK_POLICY = OFF",
            "CREATE LOGIN a WITH PASSWORD=N'pa55' MUST_CHANGE",
            "ALTER LOGIN a WITH PASSWORD = 'new' OLD_PASSWORD = 'pa55'",
            "EXEC sp_addlogin 'a', 'pa55'",
            "EXEC master.dbo.sp_addlinkedsrvlogin @rmtsrvname = 'x', @rmtpassword = 'pa55'",
            "SELECT * FROM OPENROWSET('MSOLEDBSQL', 'Server=x;UID=a;PWD=pa55', 'SELECT 1')",
            "OPEN SYMMETRIC KEY k DECRYPTION BY PASSWORD = 'pa55'",
            "CREATE DATABASE SCOPED CREDENTIAL c WITH IDENTITY = 'x', SECRET = 'pa55'",
            "EXEC('CREATE LOGIN a WITH PASSWORD = ''pa55''')",
            "DECLARE @password nvarchar(50) = 'pa55'",
            "SET @Pwd = 'pa55'",
        ] {
            let r = redact(s);
            assert!(!r.contains("pa55") && r.contains("'***'"), "{r}");
        }
        let plain = "SELECT Password, 'x' FROM Users WHERE Name = 'password' -- it's fine";
        assert_eq!(redact(plain), plain);
    }
}
