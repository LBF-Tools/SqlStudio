//! Works out what the caret is on and which tables are in reach.

use crate::lexer::{Kind, Token, lex};
use crate::split::statements;
use crate::words::{can_be_alias, is_reserved};
use std::ops::Range;

/// What kind of thing belongs at the caret.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Context {
    /// Inside a comment or string: offer nothing.
    None,
    /// The start of a statement.
    Statement,
    /// A table, view or schema. The qualifier holds the parts already typed.
    Table { qualifier: Vec<String> },
    /// After `alias.` or `schema.table.`.
    Member { qualifier: Vec<String> },
    /// Any expression: columns, functions, variables.
    Expression,
    /// Right after `ON`: offer whole join conditions.
    JoinCondition,
    /// The column list of `INSERT INTO table (`.
    InsertColumns { table: Vec<String> },
    /// A procedure name.
    Procedure { qualifier: Vec<String> },
    /// `@` followed by a variable name.
    Variable,
    /// After a finished table name: an alias, or the next clause.
    AfterTable,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceKind {
    /// Must be looked up in the metadata cache.
    Object,
    Function,
    Derived,
    Cte,
    /// `#temp` or `@table`.
    Local,
}

/// Something in FROM, or the target of a change.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Source {
    pub kind: SourceKind,
    /// Name parts as written, without quoting. Empty for a derived table.
    pub name: Vec<String>,
    pub alias: Option<String>,
    /// Known columns. `None` means look them up. A `*` entry stands for every
    /// column of the query's own sources.
    pub columns: Option<Vec<String>>,
    /// Comes from an enclosing query, so it ranks lower.
    pub outer: bool,
}

impl Source {
    /// The name columns are qualified with.
    pub fn label(&self) -> &str {
        self.alias.as_deref().or(self.name.last().map(String::as_str)).unwrap_or("")
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Completion {
    pub context: Context,
    /// The part of the word before the caret, without quoting.
    pub prefix: String,
    /// Bytes to replace when a suggestion is accepted.
    pub replace: Range<usize>,
    pub sources: Vec<Source>,
    /// CTEs, temp tables and table variables that can be named here.
    pub locals: Vec<Source>,
    /// Variables declared earlier in the batch.
    pub variables: Vec<String>,
}

/// Analyses the script at `caret`, a byte offset.
pub fn complete(src: &str, caret: usize) -> Completion {
    let all = lex(src);
    let nothing =
        |context| Completion { context, prefix: String::new(), replace: caret..caret, sources: vec![], locals: vec![], variables: vec![] };
    if all.iter().any(|t| inside_text(src, t, caret)) {
        return nothing(Context::None);
    }
    let t: Vec<Token> = all.into_iter().filter(|t| t.kind != Kind::Comment).collect();

    // The word being typed. It is not part of the finished SQL.
    let typed = t.iter().position(|k| {
        (k.start as usize) < caret && caret <= k.end as usize && matches!(k.kind, Kind::Word | Kind::Quoted | Kind::Variable)
    });
    let (prefix, replace) = match typed {
        Some(i) => {
            let s = t[i].start as usize;
            (src[s..caret].trim_start_matches(['[', '"']).to_string(), s..t[i].end as usize)
        }
        None => (String::new(), caret..caret),
    };
    let at = typed.unwrap_or_else(|| t.partition_point(|k| (k.end as usize) <= caret));

    let q = Query { src, t: &t, typed, at };
    let all_statements = statements(src, &t);
    let stmt = q.current(&all_statements);
    let batch = q.batch();
    let mut locals = q.temp_tables(batch.start, stmt.start.max(batch.start));
    locals.extend(q.ctes(&stmt));
    let mut sources = q.sources_at_caret(&stmt);
    for s in &mut sources {
        q.resolve(s, &locals);
    }
    Completion { context: q.context(&stmt), prefix, replace, sources, locals, variables: q.variables(batch.start) }
}

/// True inside a comment or string. At the very end of a finished one the
/// caret is outside again.
fn inside_text(src: &str, t: &Token, caret: usize) -> bool {
    let (s, e) = (t.start as usize, t.end as usize);
    if caret <= s || caret > e {
        return false;
    }
    let text = t.text(src);
    match t.kind {
        Kind::Comment if text.starts_with("--") => true,
        Kind::Comment => caret < e || !text.ends_with("*/") || text.len() < 4,
        Kind::String => {
            let body = text.trim_start_matches(['N', 'n']);
            let closed = body.len() > 1 && body[1..].bytes().rev().take_while(|b| *b == b'\'').count() % 2 == 1;
            caret < e || !closed
        }
        _ => false,
    }
}

struct Query<'a> {
    src: &'a str,
    /// Without comments.
    t: &'a [Token],
    /// Index of the word under the caret.
    typed: Option<usize>,
    /// Index the caret sits at: everything before it is finished.
    at: usize,
}

impl Query<'_> {
    fn is(&self, i: usize, word: &str) -> bool {
        self.t.get(i).is_some_and(|k| k.kind == Kind::Word && k.text(self.src).eq_ignore_ascii_case(word))
    }
    fn any(&self, i: usize, words: &[&str]) -> bool {
        words.iter().any(|w| self.is(i, w))
    }
    fn kind(&self, i: usize) -> Option<Kind> {
        self.t.get(i).map(|k| k.kind)
    }

    /// An identifier's text without quoting, or `None` if it is not a name.
    fn name(&self, i: usize) -> Option<String> {
        let k = self.t.get(i)?;
        let s = k.text(self.src);
        match k.kind {
            Kind::Word if !is_reserved(s) => Some(s.to_string()),
            Kind::Variable => Some(s.to_string()),
            Kind::Quoted => {
                let close = if s.starts_with('[') { ']' } else { '"' };
                let body = &s[1..];
                let body = body.strip_suffix(close).unwrap_or(body);
                Some(body.replace(&format!("{close}{close}"), &close.to_string()))
            }
            _ => None,
        }
    }

    /// Index of the token matching the `(` at `open`, or `end`.
    fn close_of(&self, open: usize, end: usize) -> usize {
        let mut depth = 0;
        for i in open..end {
            match self.t[i].kind {
                Kind::Open => depth += 1,
                Kind::Close => {
                    depth -= 1;
                    if depth == 0 {
                        return i;
                    }
                }
                _ => {}
            }
        }
        end
    }

    /// The batch around the caret.
    fn batch(&self) -> Range<usize> {
        let from = self.t[..self.at].iter().rposition(|k| k.kind == Kind::Go).map_or(0, |i| i + 1);
        let to = self.t[self.at..].iter().position(|k| k.kind == Kind::Go).map_or(self.t.len(), |i| self.at + i);
        from..to
    }

    /// The statement around the caret. Empty when the caret starts a new one.
    fn current(&self, all: &[Range<usize>]) -> Range<usize> {
        let first_after = self.typed.map_or(self.at, |i| i + 1);
        let found = all.iter().rfind(|r| r.start < first_after);
        match found {
            Some(r) => {
                let ended = r.end <= self.at && matches!(self.kind(r.end - 1), Some(Kind::Semicolon));
                let go_between = self.t[r.end.min(self.at)..self.at].iter().any(|k| k.kind == Kind::Go);
                if ended || go_between { self.at..self.at } else { r.clone() }
            }
            None => self.at..self.at,
        }
    }

    // ---- What is at the caret ------------------------------------------------

    fn context(&self, stmt: &Range<usize>) -> Context {
        if self.typed.is_some_and(|i| self.kind(i) == Some(Kind::Variable)) {
            return Context::Variable;
        }
        if self.at <= stmt.start {
            return Context::Statement;
        }
        let mut before = self.at - 1; // last finished token
        let mut qualifier = vec![];
        if self.kind(before) == Some(Kind::Dot) {
            // Walk back over `a.b.`; an empty part (`db..`) is kept as "".
            loop {
                if before == stmt.start {
                    return Context::Member { qualifier };
                }
                match self.name(before - 1) {
                    Some(n) => {
                        qualifier.insert(0, n);
                        if before < stmt.start + 2 {
                            return Context::Member { qualifier };
                        }
                        before -= 2;
                    }
                    None => {
                        qualifier.insert(0, String::new());
                        before -= 1;
                    }
                }
                if self.kind(before) != Some(Kind::Dot) {
                    break;
                }
            }
        }
        let dotted = !qualifier.is_empty();
        let b = before;
        if self.any(b, &["FROM", "JOIN", "APPLY", "INTO", "USING", "UPDATE", "TABLE", "VIEW", "REFERENCES", "MERGE"])
            || (self.any(b, &["INSERT", "DELETE"]) && b == stmt.start)
        {
            return Context::Table { qualifier };
        }
        if self.kind(b) == Some(Kind::Comma) && self.clause(stmt, b) == "FROM" {
            return Context::Table { qualifier };
        }
        if self.any(b, &["EXEC", "EXECUTE", "PROCEDURE", "PROC"]) {
            return Context::Procedure { qualifier };
        }
        if dotted {
            return Context::Member { qualifier };
        }
        if self.is(b, "ON") && self.clause(stmt, b) == "FROM" {
            return Context::JoinCondition;
        }
        if let Some(table) = self.insert_list(stmt, b) {
            return Context::InsertColumns { table };
        }
        if self.clause(stmt, self.at) == "FROM" && self.ends_table(stmt, b) {
            return Context::AfterTable;
        }
        if self.any(b, &["BEGIN", "ELSE", "THEN"]) && !self.in_case(stmt) {
            return Context::Statement;
        }
        Context::Expression
    }

    /// The clause that `end` belongs to, looking back at the same depth.
    /// `ON` counts as part of FROM.
    fn clause(&self, stmt: &Range<usize>, end: usize) -> &'static str {
        const CLAUSES: &[&str] =
            &["SELECT", "FROM", "WHERE", "GROUP", "ORDER", "HAVING", "SET", "VALUES", "OUTPUT", "INTO", "OPTION", "WHEN", "WITH"];
        let mut depth = 0;
        for i in (stmt.start..end).rev() {
            match self.t[i].kind {
                Kind::Close => depth += 1,
                Kind::Open if depth == 0 => return "",
                Kind::Open => depth -= 1,
                Kind::Word if depth == 0 => {
                    if let Some(c) = CLAUSES.iter().find(|c| self.is(i, c)) {
                        // `FROM t WITH (NOLOCK)` is still FROM.
                        if *c == "WITH" && i > stmt.start {
                            continue;
                        }
                        return c;
                    }
                }
                _ => {}
            }
        }
        ""
    }

    fn in_case(&self, stmt: &Range<usize>) -> bool {
        (stmt.start..self.at).fold(0i32, |n, i| {
            if self.is(i, "CASE") {
                n + 1
            } else if self.is(i, "END") {
                n - 1
            } else {
                n
            }
        }) > 0
    }

    /// Whether token `b` finishes a table in FROM without starting a condition.
    fn ends_table(&self, stmt: &Range<usize>, b: usize) -> bool {
        if self.name(b).is_none() && self.kind(b) != Some(Kind::Close) {
            return false;
        }
        // An `ON` after the last JOIN means we are in its condition.
        (stmt.start..=b).rev().find(|i| self.any(*i, &["ON", "FROM", "JOIN", "APPLY"])).is_some_and(|i| !self.is(i, "ON"))
    }

    /// The table name if `b` is inside `INSERT INTO table ( ...`.
    fn insert_list(&self, stmt: &Range<usize>, b: usize) -> Option<Vec<String>> {
        if !self.is(stmt.start, "INSERT") || !matches!(self.kind(b), Some(Kind::Open | Kind::Comma)) {
            return None;
        }
        let i = stmt.start + 1 + usize::from(self.is(stmt.start + 1, "INTO"));
        let (name, next) = self.dotted(i);
        let inside = self.kind(next) == Some(Kind::Open) && next <= b && self.close_of(next, stmt.end) >= self.at;
        (inside && !name.is_empty()).then_some(name)
    }

    // ---- What is in reach ----------------------------------------------------

    /// Reads `a.b..c` from `i`. Returns the parts and the index after them.
    fn dotted(&self, mut i: usize) -> (Vec<String>, usize) {
        let mut parts = vec![];
        while let Some(n) = self.name(i) {
            parts.push(n);
            i += 1;
            if self.kind(i) != Some(Kind::Dot) {
                break;
            }
            i += 1;
            while self.kind(i) == Some(Kind::Dot) {
                parts.push(String::new());
                i += 1;
            }
        }
        (parts, i)
    }

    /// Sources of the innermost query at the caret, then of the enclosing ones.
    fn sources_at_caret(&self, stmt: &Range<usize>) -> Vec<Source> {
        let mut open = vec![];
        for i in stmt.start..self.at.min(stmt.end) {
            match self.t[i].kind {
                Kind::Open => open.push(i),
                Kind::Close => {
                    open.pop();
                }
                _ => {}
            }
        }
        let mut blocks: Vec<Range<usize>> =
            open.iter().filter(|o| self.any(**o + 1, &["SELECT", "WITH"])).map(|o| o + 1..self.close_of(*o, stmt.end)).collect();
        blocks.insert(0, stmt.clone());
        // Inside a CTE body the outer statement's tables are out of reach.
        let in_cte = self.is(stmt.start, "WITH") && blocks.len() > 1 && blocks[1].start >= 2 && self.is(blocks[1].start - 2, "AS");
        let mut out = vec![];
        for (n, b) in blocks.iter().rev().enumerate() {
            let last = n + 1 == blocks.len();
            if last && in_cte {
                break;
            }
            // Something typed in FROM cannot see tables outside its own query.
            let mut found = self.sources(&self.segment(b));
            found.iter_mut().for_each(|s| s.outer = n > 0);
            out.extend(found);
        }
        out
    }

    /// The part between UNION, EXCEPT or INTERSECT that holds the caret.
    fn segment(&self, b: &Range<usize>) -> Range<usize> {
        let (mut from, mut depth) = (b.start, 0);
        for i in b.clone() {
            match self.t[i].kind {
                Kind::Open => depth += 1,
                Kind::Close => depth -= 1,
                Kind::Word if depth == 0 && self.any(i, &["UNION", "EXCEPT", "INTERSECT"]) => {
                    if i >= self.at {
                        return from..i;
                    }
                    from = i + 1;
                }
                _ => {}
            }
        }
        from..b.end
    }

    fn sources(&self, r: &Range<usize>) -> Vec<Source> {
        let mut out: Vec<Source> = vec![];
        let mut target = None;
        let (mut in_from, mut i) = (false, r.start);
        while i < r.end {
            let k = self.t[i].kind;
            let starts = if k == Kind::Open {
                i = self.close_of(i, r.end) + 1;
                continue;
            } else if k == Kind::Comma {
                in_from
            } else if k != Kind::Word {
                false
            } else if self.is(i, "FROM") && i > r.start && self.is(i - 1, "DELETE") {
                target = self.source(i + 1, r.end).map(|(s, _)| s);
                false
            } else if self.is(i, "FROM") {
                in_from = true;
                true
            } else if self.any(i, &["PIVOT", "UNPIVOT"]) && self.kind(i + 1) == Some(Kind::Open) {
                // The result has its own alias; its columns come from the source.
                let named = self.close_of(i + 1, r.end) + 1;
                let named = named + usize::from(self.is(named, "AS"));
                if let Some(a) = self.name(named).filter(|_| named < r.end) {
                    out.push(Source {
                        kind: SourceKind::Derived,
                        name: vec![],
                        alias: Some(a),
                        columns: Some(vec!["*".into()]),
                        outer: false,
                    });
                }
                false
            } else if self.any(i, &["JOIN", "APPLY", "USING"]) {
                true
            } else if self.any(i, &["UPDATE", "MERGE", "INTO", "DELETE", "INSERT"]) {
                // `SELECT ... INTO` names a new table; that is not a source.
                let changes = !(self.is(i, "INTO") && self.is(r.start, "SELECT")) && !self.any(i.wrapping_sub(1), &["THEN"]);
                if changes && !self.any(i + 1, &["FROM", "INTO"]) {
                    let at = if self.is(i + 1, "TOP") { self.close_of(i + 2, r.end) + 1 } else { i + 1 };
                    target = self.source(at, r.end).map(|(s, _)| s).or(target);
                }
                false
            } else {
                if self.any(i, &["WHERE", "GROUP", "ORDER", "HAVING", "SELECT", "SET", "VALUES", "OUTPUT", "WHEN", "OPTION", "FOR"]) {
                    in_from = false;
                }
                false
            };
            i += 1;
            if !starts {
                continue;
            }
            // `(a JOIN b ON ...)` groups tables rather than holding a query.
            if self.kind(i) == Some(Kind::Open) && !self.any(i + 1, &["SELECT", "WITH", "VALUES"]) && !self.derived_alias(i, r.end) {
                let close = self.close_of(i, r.end);
                let mut inner = self.sources(&(i + 1..close));
                if let Some((first, _)) = self.source(i + 1, close) {
                    inner.insert(0, first);
                }
                out.extend(inner);
                i = close + 1;
            } else if let Some((s, next)) = self.source(i, r.end) {
                out.push(s);
                i = next;
            }
        }
        // `UPDATE o SET ... FROM dbo.Orders o` names the alias, not a table.
        if let Some(t) = target
            && !out.iter().any(|s| t.name.len() == 1 && s.label().eq_ignore_ascii_case(t.label()))
        {
            out.insert(0, t);
        }
        out
    }

    fn derived_alias(&self, open: usize, end: usize) -> bool {
        let c = self.close_of(open, end);
        self.is(c + 1, "AS") || self.name(c + 1).is_some_and(|n| can_be_alias(&n))
    }

    /// One table, function or derived table starting at `i`.
    fn source(&self, i: usize, end: usize) -> Option<(Source, usize)> {
        if i >= end {
            return None;
        }
        let mut s = Source { kind: SourceKind::Object, name: vec![], alias: None, columns: None, outer: false };
        let mut next;
        if self.kind(i) == Some(Kind::Open) {
            let close = self.close_of(i, end);
            // A derived table cannot see itself.
            if i < self.at && self.at <= close {
                return None;
            }
            s.kind = SourceKind::Derived;
            s.columns = Some(self.projection(i + 1..close));
            next = close + 1;
        } else {
            (s.name, next) = self.dotted(i);
            // The name being typed is not a source yet.
            let unfinished = self.at > i && self.at <= next && self.kind(self.at - 1) == Some(Kind::Dot);
            if s.name.is_empty() || unfinished || self.typed.is_some_and(|t| (i..next).contains(&t)) {
                return None;
            }
            if s.name.len() == 1 && s.name[0].starts_with(['#', '@']) {
                s.kind = SourceKind::Local;
            }
            if self.kind(next) == Some(Kind::Open) {
                s.kind = SourceKind::Function;
                next = self.close_of(next, end) + 1;
                // `OPENJSON(...) WITH (Id int, ...)` declares its columns.
                if self.is(next, "WITH") && self.kind(next + 1) == Some(Kind::Open) {
                    s.columns = Some(self.definitions(next + 1, end));
                    next = self.close_of(next + 1, end) + 1;
                }
            }
            next = self.skip_system_time(next, end);
        }
        let named = next + usize::from(self.is(next, "AS"));
        if named < end
            && Some(named) != self.typed
            && let Some(a) = self.name(named)
            && (self.kind(named) == Some(Kind::Quoted) || can_be_alias(&a))
        {
            s.alias = Some(a);
            next = named + 1;
            // `(...) d (a, b)` renames the columns.
            if self.kind(next) == Some(Kind::Open) && s.kind != SourceKind::Object {
                let close = self.close_of(next, end);
                s.columns = Some(self.name_list(next + 1..close));
                next = close + 1;
            }
        }
        (s.kind != SourceKind::Derived || s.alias.is_some()).then_some((s, next))
    }

    /// Skips `FOR SYSTEM_TIME ...`, which sits between a table and its alias.
    fn skip_system_time(&self, i: usize, end: usize) -> usize {
        if !self.is(i, "FOR") || !self.is(i + 1, "SYSTEM_TIME") {
            return i;
        }
        let k = i + 2;
        let next = match () {
            () if self.is(k, "ALL") => k + 1,
            () if self.is(k, "AS") => k + 3,
            () if self.any(k, &["FROM", "BETWEEN"]) => k + 4,
            () if self.is(k, "CONTAINED") => self.close_of(k + 2, end) + 1,
            () => k,
        };
        next.min(end)
    }

    fn name_list(&self, r: Range<usize>) -> Vec<String> {
        r.filter_map(|i| self.name(i)).collect()
    }

    /// Column names a query returns. Unnamed expressions are left out.
    fn projection(&self, r: Range<usize>) -> Vec<String> {
        let Some(mut i) = r.clone().find(|i| self.is(*i, "SELECT")).map(|i| i + 1) else { return vec![] };
        while self.any(i, &["DISTINCT", "ALL", "TOP", "PERCENT"]) || self.kind(i) == Some(Kind::Number) {
            let top = self.is(i, "TOP");
            i += 1;
            if top && self.kind(i) == Some(Kind::Open) {
                i = self.close_of(i, r.end) + 1;
            }
        }
        let (mut out, mut from, mut depth) = (vec![], i, 0);
        while i <= r.end {
            let done = i == r.end || (depth == 0 && self.any(i, &["FROM", "INTO", "WHERE", "UNION", "ORDER"]));
            match self.kind(i) {
                Some(Kind::Open) => depth += 1,
                Some(Kind::Close) => depth -= 1,
                _ => {}
            }
            if done || (depth == 0 && self.kind(i) == Some(Kind::Comma)) {
                out.extend(self.column_name(from..i));
                from = i + 1;
            }
            if done {
                break;
            }
            i += 1;
        }
        out
    }

    fn column_name(&self, r: Range<usize>) -> Option<String> {
        let last = r.end.checked_sub(1).filter(|l| *l >= r.start)?;
        if self.t[last].text(self.src) == "*" && (r.len() == 1 || self.kind(last - 1) == Some(Kind::Dot)) {
            return Some("*".into());
        }
        if r.len() > 2 && self.t[r.start + 1].text(self.src) == "=" {
            return self.name(r.start);
        }
        let name = self.name(last).filter(|n| !n.starts_with('@'))?;
        // `a.b`, `expr AS b` and `expr b` name a column; `a + b` does not.
        let named = r.len() == 1
            || matches!(
                self.kind(last - 1),
                Some(Kind::Dot | Kind::Close | Kind::Word | Kind::Quoted | Kind::String | Kind::Number | Kind::Variable)
            );
        named.then_some(name)
    }

    // ---- Names defined in the script -----------------------------------------

    /// CTEs of the statement that are finished before the caret.
    fn ctes(&self, stmt: &Range<usize>) -> Vec<Source> {
        let mut out = vec![];
        if !self.is(stmt.start, "WITH") {
            return out;
        }
        let mut i = stmt.start + 1;
        while let Some(name) = self.name(i) {
            i += 1;
            let mut columns = None;
            if self.kind(i) == Some(Kind::Open) {
                let close = self.close_of(i, stmt.end);
                columns = Some(self.name_list(i + 1..close));
                i = close + 1;
            }
            if !self.is(i, "AS") || self.kind(i + 1) != Some(Kind::Open) {
                break;
            }
            let close = self.close_of(i + 1, stmt.end);
            // A CTE can name itself, so it counts from its own body onwards.
            if i + 1 < self.at {
                let columns = columns.or_else(|| Some(self.projection(i + 2..close)));
                out.push(Source { kind: SourceKind::Cte, name: vec![name], alias: None, columns, outer: false });
            }
            i = close + 1;
            if self.kind(i) != Some(Kind::Comma) {
                break;
            }
            i += 1;
        }
        out
    }

    /// `CREATE TABLE #t`, `DECLARE @t TABLE` and `SELECT ... INTO #t`.
    /// Temp tables outlive `GO`; table variables do not.
    fn temp_tables(&self, batch: usize, end: usize) -> Vec<Source> {
        let mut out: Vec<Source> = vec![];
        let end = end.min(self.t.len());
        for i in 0..end {
            let found = if self.is(i, "TABLE") && self.is(i.wrapping_sub(1), "CREATE") && self.kind(i + 2) == Some(Kind::Open) {
                self.name(i + 1).filter(|n| n.starts_with('#')).map(|n| (n, self.definitions(i + 2, end)))
            } else if self.is(i, "TABLE") && i > batch && self.kind(i + 1) == Some(Kind::Open) {
                let v = i - 1 - usize::from(self.is(i - 1, "AS"));
                self.name(v).filter(|n| n.starts_with('@')).map(|n| (n, self.definitions(i + 1, end)))
            } else if self.is(i, "INTO") && self.name(i + 1).is_some_and(|n| n.starts_with('#')) {
                let select = (0..i).rev().find(|s| self.is(*s, "SELECT"));
                let inserts = i > 0 && self.is(i - 1, "INSERT");
                select.filter(|_| !inserts).and_then(|s| Some((self.name(i + 1)?, self.projection(s..i))))
            } else {
                None
            };
            if let Some((name, columns)) = found {
                out.retain(|s| !s.label().eq_ignore_ascii_case(&name)); // dropped and created again
                out.push(Source { kind: SourceKind::Local, name: vec![name], alias: None, columns: Some(columns), outer: false });
            }
        }
        out
    }

    /// Column names of a table definition starting at its `(`.
    fn definitions(&self, open: usize, end: usize) -> Vec<String> {
        let close = self.close_of(open, end);
        let (mut out, mut depth, mut first) = (vec![], 0, true);
        for i in open + 1..close {
            match self.t[i].kind {
                Kind::Open => depth += 1,
                Kind::Close => depth -= 1,
                Kind::Comma if depth == 0 => {
                    first = true;
                    continue;
                }
                _ if first => out.extend(self.name(i)), // PRIMARY, INDEX and others are reserved
                _ => {}
            }
            first = false;
        }
        out
    }

    fn variables(&self, batch: usize) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for i in (batch..self.at).filter(|i| self.kind(*i) == Some(Kind::Variable)) {
            let v = self.t[i].text(self.src);
            if !v.starts_with("@@") && !out.iter().any(|o| o.eq_ignore_ascii_case(v)) {
                out.push(v.to_string());
            }
        }
        out
    }

    /// Fills in columns for sources defined in the script itself.
    fn resolve(&self, s: &mut Source, locals: &[Source]) {
        if let [name] = s.name.as_slice()
            && let Some(l) = locals.iter().rfind(|l| l.name[0].eq_ignore_ascii_case(name))
        {
            s.kind = l.kind;
            s.columns = s.columns.take().or_else(|| l.columns.clone());
        }
    }
}
