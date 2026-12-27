//! Lays out a script again. Only whitespace and the case of reserved words
//! change: the tokens are compared afterwards, and text that would come out
//! different is left as it was.
//!
//! A statement becomes a tree of tokens and places where a line may break.
//! What fits on a line stays on one, from the outside in.

use crate::lexer::{Kind, Token, lex};
use crate::split::statements;
use crate::words::is_reserved;
use std::ops::Range;

/// Longest line where there is a choice.
const WIDTH: usize = 100;
/// Longest query on a single line. Clauses are easier to read below each other.
const QUERY: usize = 60;
const STEP: usize = 4;
/// Deeper than any person writes, and safe for the stack.
const DEEPEST: usize = 100;
/// Lists longer than this fill their lines instead of having one item on each.
const LONG_LIST: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// Lines such as `:setvar` belong to sqlcmd, and their line breaks count.
    Sqlcmd,
    /// The result would not have been the same script. This is a bug, and the
    /// check is there so that it does no harm. With the place in the text.
    Changed(usize),
}

/// Formats a script, or whole lines of one that start `indent` columns in.
///
/// # Errors
/// When the text cannot be formatted without changing what it says.
pub fn format(src: &str, indent: usize) -> Result<String, Refused> {
    let all = lex(src);
    let first_on_line = |t: &Token| src[..t.start as usize].rsplit('\n').next().is_some_and(|l| l.trim().is_empty());
    let sqlcmd = |t: &Token| {
        let rest = &src[t.start as usize..];
        let command = rest.starts_with("!!") || rest.strip_prefix(':').is_some_and(|r| r.starts_with(|c: char| c.is_ascii_alphabetic()));
        t.kind == Kind::Operator && command && first_on_line(t)
    };
    if all.iter().any(sqlcmd) {
        return Err(Refused::Sqlcmd);
    }
    let (code, notes) = attach(src, &all);
    let mut p = Printer {
        src,
        code: &code,
        notes: &notes,
        out: String::with_capacity(src.len() + src.len() / 8),
        base: indent,
        column: 0,
        fresh: true,
        newline: false,
        line: 0,
        noted: 0,
        first: 0,
    };
    p.script();
    let mut out = p.out;
    if src.starts_with('\u{feff}') {
        out.insert(0, '\u{feff}');
    }
    while out.ends_with([' ', '\t', '\r', '\n']) {
        out.pop();
    }
    if src.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    if src.contains("\r\n") {
        out = out.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    match difference(src, &all, &out) {
        None => Ok(out),
        Some(at) => Err(Refused::Changed(at)),
    }
}

/// Where two scripts stop saying the same, if they do.
fn difference(src: &str, all: &[Token], out: &str) -> Option<usize> {
    let new = lex(out);
    let same = |a: &Token, b: &Token| {
        let (mut x, mut y) = (a.text(src), b.text(out));
        if x.starts_with("--") {
            // Spaces at the end of a line are only layout.
            (x, y) = (x.trim_ascii_end(), y.trim_ascii_end());
        }
        let any_case = match a.kind {
            Kind::Word => is_reserved(x) || SOFT.iter().chain(OPTIONS).any(|s| s.eq_ignore_ascii_case(x)),
            k => k == Kind::Go,
        };
        a.kind == b.kind && (x == y || any_case && x.eq_ignore_ascii_case(y))
    };
    // Operators that touch may be one to the server, and others may not.
    let touches =
        |t: &[Token], i: usize| i > 0 && t[i - 1].kind == Kind::Operator && t[i].kind == Kind::Operator && t[i - 1].end == t[i].start;
    let joined =
        |i: usize| touches(all, i) == touches(&new, i) || is_sign(all[i].text(src)) && is_known(all[i - 1].text(src)) && !touches(&new, i);
    let at = (0..all.len().min(new.len())).position(|i| !same(&all[i], &new[i]) || !joined(i));
    let at = at.or_else(|| (all.len() != new.len()).then(|| all.len().min(new.len())))?;
    Some(all.get(at).map_or(src.len(), |t| t.start as usize))
}

/// Operators that may have spaces around them. Others, such as `::` and the
/// sign of a money value, are part of what they touch.
fn is_known(t: &str) -> bool {
    const KNOWN: &[&str] = &[
        "=", "<", ">", "<=", ">=", "<>", "!=", "!<", "!>", "+", "-", "*", "/", "%", "&", "|", "^", "~", "+=", "-=", "*=", "/=", "%=", "&=",
        "|=", "^=", "||",
    ];
    KNOWN.contains(&t)
}

fn is_currency(t: &str) -> bool {
    let mut c = t.chars();
    matches!((c.next(), c.next()), (Some(c), None) if c == '$' || !c.is_ascii() && !c.is_alphanumeric())
}

/// These may stand before a value, so `=-1` is two operators.
fn is_sign(t: &str) -> bool {
    matches!(t, "-" | "+" | "~")
}

/// Written in capitals too, where they are part of a phrase.
const SOFT: &[&str] = &["TRY", "CATCH", "APPLY", "PARTITION", "THROW"];

/// Settings of a connection, as in `SET NOCOUNT ON`.
const OPTIONS: &[&str] = &[
    "NOCOUNT",
    "XACT_ABORT",
    "ANSI_NULLS",
    "QUOTED_IDENTIFIER",
    "ANSI_PADDING",
    "ANSI_WARNINGS",
    "ARITHABORT",
    "CONCAT_NULL_YIELDS_NULL",
    "NUMERIC_ROUNDABORT",
];

/// A comment, and where it stood.
struct Note {
    token: Token,
    /// The line ends after it.
    ends_line: bool,
    blank_before: bool,
}

/// What stands around a token of code.
#[derive(Default)]
struct Notes {
    /// On lines of their own above it.
    above: Vec<Note>,
    /// Behind it on the same line.
    behind: Vec<Note>,
    blank_before: bool,
    /// It was the first on its line.
    starts_line: bool,
    /// There was a space or a new line before it.
    spaced: bool,
}

/// Separates code from comments. The last entry of the notes is for comments
/// after all code.
fn attach(src: &str, all: &[Token]) -> (Vec<Token>, Vec<Notes>) {
    let mut code = Vec::with_capacity(all.len());
    let mut notes: Vec<Notes> = Vec::with_capacity(all.len() + 1);
    let mut waiting: Vec<Note> = vec![];
    let mut last_end = 0;
    let mut behind = false;
    for (i, t) in all.iter().enumerate() {
        let gap = &src[last_end..t.start as usize];
        let lines = gap.bytes().filter(|b| *b == b'\n').count();
        last_end = t.end as usize;
        if t.kind == Kind::Comment {
            let next = all.get(i + 1).map_or(src.len(), |n| n.start as usize);
            let ends_line = t.text(src).starts_with("--") || src[last_end..next].contains('\n');
            let note = Note { token: *t, ends_line, blank_before: lines > 1 };
            behind &= lines == 0;
            match notes.last_mut() {
                Some(n) if behind => n.behind.push(note),
                _ => waiting.push(note),
            }
        } else {
            let first = i == 0 || lines > 0;
            notes.push(Notes {
                above: std::mem::take(&mut waiting),
                behind: vec![],
                blank_before: lines > 1,
                starts_line: first,
                spaced: !gap.is_empty() || i == 0 || all[i - 1].kind == Kind::Comment,
            });
            code.push(*t);
            behind = true;
        }
    }
    notes.push(Notes { above: waiting, ..Default::default() });
    (code, notes)
}

/// A piece of a statement.
enum Doc {
    Token(usize),
    /// A new line when the group around it does not fit.
    Break,
    /// A new line when the next token does not fit.
    Fill,
    /// Always a new line.
    Line,
    Nest(Vec<Doc>),
    /// Stays on one line if it is no longer than this and fits.
    Group(usize, Vec<Doc>),
    /// The same, but indented from the line it starts on.
    Block(usize, Vec<Doc>),
}
use Doc::{Block, Break, Fill, Group, Line, Nest};

struct Printer<'a> {
    src: &'a str,
    code: &'a [Token],
    notes: &'a [Notes],
    out: String,
    base: usize,
    column: usize,
    /// Nothing is on this line yet.
    fresh: bool,
    /// Whatever comes next has to start a new line.
    newline: bool,
    /// How far the current line is indented.
    line: usize,
    /// Comments above this token and those before it are written.
    noted: usize,
    /// Where the current statement starts.
    first: usize,
}

impl Printer<'_> {
    fn text(&self, i: usize) -> &str {
        self.code.get(i).map_or("", |t| t.text(self.src))
    }

    fn kind(&self, i: usize) -> Option<Kind> {
        self.code.get(i).map(|t| t.kind)
    }

    fn is(&self, i: usize, w: &str) -> bool {
        self.kind(i) == Some(Kind::Word) && self.text(i).eq_ignore_ascii_case(w)
    }

    fn any(&self, i: usize, list: &[&str]) -> bool {
        list.iter().any(|w| self.is(i, w))
    }

    fn reserved(&self, i: usize) -> bool {
        self.kind(i) == Some(Kind::Word) && is_reserved(self.text(i)) && !(i > 0 && self.kind(i - 1) == Some(Kind::Dot))
    }

    // ---- Spaces -----------------------------------------------------------------

    /// Whether the token before `i` finishes a value, so that a `-` subtracts.
    fn value_before(&self, i: usize) -> bool {
        i.checked_sub(1).is_some_and(|p| match self.kind(p) {
            _ if is_currency(self.text(p)) => false,
            Some(Kind::Word) => {
                !self.reserved(p)
                    || self.any(p, &["END", "NULL", "CURRENT_TIMESTAMP", "CURRENT_USER", "SESSION_USER", "SYSTEM_USER", "USER"])
            }
            Some(Kind::Quoted | Kind::Variable | Kind::String | Kind::Number | Kind::Close) => true,
            _ => false,
        })
    }

    fn known_operator(&self, i: usize) -> bool {
        is_known(self.text(i))
    }

    /// Whether a space belongs between token `i` and the one before it.
    fn space(&self, i: usize) -> bool {
        let Some(p) = i.checked_sub(1) else { return false };
        let (Some(before), Some(kind)) = (self.kind(p), self.kind(i)) else { return false };
        let as_written = self.notes[i].spaced;
        match (before, kind) {
            (Kind::Go, _) | (_, Kind::Go) => true,
            // `FROM .a` is nothing one writes, but `SELECT .a` must not become `SELECT.a`.
            (Kind::Word, Kind::Dot) if self.reserved(p) => as_written,
            (Kind::Comma, Kind::Dot) => true,
            (Kind::Number, Kind::Dot) | (Kind::Dot, Kind::Number) => as_written,
            (Kind::Dot | Kind::Open, _) | (_, Kind::Dot | Kind::Comma | Kind::Semicolon | Kind::Close) => false,
            // A money value may have its sign, and even spaces, behind the currency.
            _ if is_currency(self.text(p)) => as_written,
            // `||=` and `<<` are more than one token here, but not for the server.
            (Kind::Operator, Kind::Operator) if !as_written && !(is_sign(self.text(i)) && self.known_operator(p)) => false,
            (Kind::Operator, _) if !self.known_operator(p) => as_written,
            (_, Kind::Operator) if !self.known_operator(i) => as_written,
            (Kind::Operator, _) if is_sign(self.text(p)) && !self.value_before(p) => as_written,
            (Kind::Word, Kind::Open) => {
                // Those that are called like functions.
                const CALLED: &[&str] = &[
                    "COALESCE",
                    "CONVERT",
                    "TRY_CONVERT",
                    "NULLIF",
                    "LEFT",
                    "RIGHT",
                    "UPDATE",
                    "IDENTITY",
                    "CONTAINS",
                    "FREETEXT",
                    "CONTAINSTABLE",
                    "FREETEXTTABLE",
                    "OPENROWSET",
                    "OPENQUERY",
                    "OPENXML",
                    "OPENDATASOURCE",
                    "RAISERROR",
                    "USER",
                    "SCHEMA",
                    "DATABASE",
                    "COLUMN",
                    "INDEX",
                ];
                if self.reserved(p) && !self.any(p, CALLED) { true } else { as_written }
            }
            (Kind::Quoted | Kind::Variable | Kind::Close | Kind::Number | Kind::String, Kind::Open) => as_written,
            _ => true,
        }
    }

    // ---- Writing -------------------------------------------------------------------

    fn new_line(&mut self, indent: usize) {
        while self.out.ends_with([' ', '\t']) {
            self.out.pop();
        }
        if !self.out.is_empty() {
            self.out.push('\n');
        }
        self.start(indent);
    }

    fn start(&mut self, indent: usize) {
        self.out.extend(std::iter::repeat_n(' ', self.base + indent));
        self.column = self.base + indent;
        self.line = indent;
        self.fresh = true;
        self.newline = false;
    }

    fn put(&mut self, text: &str) {
        self.out.push_str(text);
        self.column = match text.rfind('\n') {
            Some(n) => text[n + 1..].chars().count(),
            None => self.column + text.chars().count(),
        };
        self.fresh = false;
    }

    /// Comments on their own lines above what comes next.
    fn above(&mut self, i: usize, indent: usize, blanks: bool) {
        let (src, notes) = (self.src, self.notes);
        if i < self.noted {
            return;
        }
        self.noted = i + 1;
        for (n, note) in notes[i].above.iter().enumerate() {
            if self.newline || !self.fresh && (n == 0 || notes[i].above[n - 1].ends_line) {
                self.new_line(indent);
            }
            if blanks
                && note.blank_before
                && self.fresh
                && !self.out.trim_end_matches(' ').is_empty()
                && (n > 0 || !self.out.trim_end_matches(' ').ends_with("\n\n"))
            {
                self.new_line(indent);
            }
            if !self.fresh {
                self.put(" ");
            }
            self.put(note.token.text(src));
            self.newline = note.ends_line;
        }
    }

    fn token(&mut self, i: usize, indent: usize) {
        self.above(i, indent, false);
        if self.newline {
            self.new_line(indent);
        }
        if !self.fresh && (self.space(i) || !self.notes[i].above.is_empty()) {
            self.put(" ");
        }
        let (src, notes) = (self.src, self.notes);
        let text = self.code[i].text(src);
        if self.upper(i) {
            self.put(&text.to_ascii_uppercase())
        } else {
            self.put(text)
        }
        for note in &notes[i].behind {
            self.put(" ");
            self.put(note.token.text(src));
            self.newline = note.ends_line;
        }
    }

    fn upper(&self, i: usize) -> bool {
        self.reserved(i)
            || i > 0
                && (self.any(i - 1, &["BEGIN", "END"]) && self.any(i, &["TRY", "CATCH"])
                    || self.any(i - 1, &["CROSS", "OUTER"]) && self.is(i, "APPLY")
                    || self.is(i, "PARTITION") && self.is(i + 1, "BY")
                    || self.is(i - 1, "SET") && self.any(i + 1, &["ON", "OFF"]) && self.any(i, OPTIONS))
            || self.kind(i) == Some(Kind::Go)
            || i == self.first && self.is(i, "THROW")
    }

    /// The length on one line, or nothing if that is over `most` or impossible.
    /// `first` is whether nothing has been counted yet.
    fn length(&self, docs: &[Doc], most: usize, first: &mut bool) -> Option<usize> {
        let mut n = 0;
        for d in docs {
            match d {
                Doc::Token(i) => {
                    let notes = &self.notes[*i];
                    // What is above the first token is written before the group.
                    let before = i.checked_sub(1).map_or(&[][..], |p| &self.notes[p].behind);
                    if !*first && (!notes.above.is_empty() || before.iter().any(|b| b.ends_line)) {
                        return None;
                    }
                    n += usize::from(!*first && self.space(*i));
                    let text = self.text(*i);
                    if text.contains('\n') {
                        return None;
                    }
                    n += text.chars().count();
                    *first = false;
                }
                Doc::Line => return None,
                Break | Fill => {}
                Nest(inner) => n += self.length(inner, most - n, first)?,
                Group(own, inner) | Block(own, inner) => n += self.length(inner, (most - n).min(*own), first)?,
            }
            if n > most {
                return None;
            }
        }
        Some(n)
    }

    fn print(&mut self, docs: &[Doc], indent: usize, flat: bool) {
        for (n, d) in docs.iter().enumerate() {
            match d {
                Doc::Token(i) => self.token(*i, indent),
                Break | Fill if flat => {}
                Fill => {
                    let rest = &docs[n + 1..];
                    let next = &rest[..rest.iter().position(|d| matches!(d, Fill | Break | Doc::Line)).unwrap_or(rest.len())];
                    let fits = |room: usize| self.length(next, room, &mut false).is_some();
                    // What is too long for any line may as well start here.
                    if self.newline || !fits(WIDTH.saturating_sub(self.column)) && fits(WIDTH.saturating_sub(self.base + indent)) {
                        self.break_line(indent);
                    }
                }
                Break | Doc::Line => self.break_line(indent),
                Nest(inner) => self.print(inner, indent + STEP, flat),
                Group(most, inner) | Block(most, inner) => {
                    let room = WIDTH.saturating_sub(self.column).min(*most);
                    let fits = flat || self.length(inner, room, &mut true).is_some();
                    let indent = if matches!(d, Block(..)) && !self.newline { self.line } else { indent };
                    self.print(inner, indent, fits);
                }
            }
        }
    }

    /// Starts a line, unless nothing is on this one yet.
    fn break_line(&mut self, indent: usize) {
        if self.newline || !self.fresh {
            self.new_line(indent);
        } else {
            let keep = self.out.trim_end_matches(' ').len();
            self.out.truncate(keep);
            self.start(indent);
        }
    }

    // ---- Statements ------------------------------------------------------------------

    fn script(&mut self) {
        /// What to go back to at END.
        struct Outer {
            level: usize,
            base: usize,
            ifs: Vec<usize>,
        }
        let mut pieces: Vec<Range<usize>> = statements(self.src, self.code);
        pieces.extend((0..self.code.len()).filter(|i| self.code[*i].kind == Kind::Go).map(|i| i..i + 1));
        pieces.sort_by_key(|p| p.start);
        let mut blocks: Vec<Outer> = vec![];
        // The level of statements here, those waiting for their one statement
        // after IF, ELSE or WHILE, and the levels of IFs that may get an ELSE.
        let (mut base, mut extra) = (0, 0);
        let mut ifs: Vec<usize> = vec![];
        let mut same_line = false;
        for (n, piece) in pieces.iter().enumerate() {
            let i = piece.start;
            let mut level = base + extra;
            let is_end = self.is(i, "END") && !self.is(i + 1, "CONVERSATION");
            let is_block = self.is(i, "BEGIN") && !self.any(i + 1, &["TRAN", "TRANSACTION", "DISTRIBUTED", "DIALOG", "CONVERSATION"]);
            if self.kind(i) == Some(Kind::Go) {
                blocks.clear();
                ifs.clear();
                (base, extra, level) = (0, 0, 0);
            }
            if is_end {
                // Comments before END are about what is inside.
                if !self.notes[i].above.is_empty() {
                    self.start_statement(i, base, same_line);
                    self.above(i, base * STEP, true);
                }
                if let Some(b) = blocks.pop() {
                    (level, base, ifs) = (b.level, b.base, b.ifs);
                } else {
                    level = base;
                }
                extra = 0;
            } else if self.is(i, "ELSE") {
                level = ifs.pop().unwrap_or(level);
            } else if is_block && extra > 0 {
                level -= 1;
            }
            if extra == 0 && !is_end && !self.is(i, "ELSE") && self.kind(i) != Some(Kind::Semicolon) {
                ifs.clear();
            }
            // `ELSE IF` stays together.
            let chained =
                self.is(i, "IF") && n > 0 && self.is(pieces[n - 1].start, "ELSE") && self.notes[i].above.is_empty() && !self.newline;
            if chained {
                level -= 1;
            }
            let prints_above = !is_end || self.notes[i].above.is_empty();
            if !(chained || same_line && !self.newline) {
                self.start_statement(i, level, !prints_above);
            }
            if prints_above && !chained {
                self.above(i, level * STEP, true);
            }
            if self.newline {
                self.new_line(level * STEP);
                if !self.notes[i].above.is_empty() && self.notes[i].blank_before && !is_end {
                    self.new_line(level * STEP);
                }
            }
            self.first = i;
            self.statement(piece.clone(), level * STEP);
            // `;WITH` stays together too.
            let next = i + 1;
            same_line = self.kind(i) == Some(Kind::Semicolon)
                && piece.len() == 1
                && next < self.code.len()
                && !self.notes[next].starts_line
                && self.notes[next].above.is_empty();
            if self.any(i, &["IF", "WHILE"]) {
                if self.is(i, "IF") {
                    ifs.push(level);
                }
                extra = level + 1 - base.min(level);
            } else if self.is(i, "ELSE") {
                extra = level + 1 - base.min(level);
            } else if is_block {
                blocks.push(Outer { level, base, ifs: std::mem::take(&mut ifs) });
                (base, extra) = (level + 1, 0);
            } else if self.kind(i) != Some(Kind::Semicolon) {
                extra = 0;
            }
        }
        let end = self.code.len();
        if !self.notes[end].above.is_empty() {
            self.start_statement(end, base, false);
            self.above(end, base * STEP, true);
        }
    }

    /// A new line for a statement, after an empty one if there was one.
    fn start_statement(&mut self, i: usize, level: usize, no_blank: bool) {
        let blank = self.notes[i].above.first().map_or(self.notes.get(i).is_some_and(|n| n.blank_before), |n| n.blank_before);
        if self.out.is_empty() {
            self.start(level * STEP);
            return;
        }
        self.new_line(level * STEP);
        if blank && !no_blank && !self.out.trim_end_matches(' ').ends_with("\n\n") {
            self.new_line(level * STEP);
        }
    }

    fn statement(&mut self, r: Range<usize>, indent: usize) {
        match self.balanced(&r) {
            true => {
                let docs = self.layout(r);
                self.print(&docs, indent, false);
            }
            // It is not finished or not understood, so it stays as it is.
            false => {
                let src = self.src;
                let notes = self.notes;
                for i in r.clone() {
                    let from = if i == r.start { self.code[i].start as usize } else { self.code[i - 1].end as usize };
                    let gap = &src[from..self.code[i].start as usize];
                    self.put(gap);
                    self.put(self.code[i].text(src));
                }
                let end = self.code[r.end - 1].end as usize;
                if let Some(last) = notes[r.end - 1].behind.last() {
                    self.put(&src[end..last.token.end as usize]);
                    self.newline = last.ends_line;
                }
            }
        }
    }

    fn balanced(&self, r: &Range<usize>) -> bool {
        let (mut depth, mut deepest, mut cases) = (0usize, 0, 0usize);
        for i in r.clone() {
            match self.kind(i) {
                Some(Kind::Open) => depth += 1,
                Some(Kind::Close) if depth == 0 => return false,
                Some(Kind::Close) => depth -= 1,
                Some(Kind::Word) if self.is(i, "CASE") && self.reserved(i) => cases += 1,
                // Not in `o.END`, which is what an unfinished `o. END` looks like.
                Some(Kind::Word) if self.is(i, "END") && self.reserved(i) && cases > 0 => cases -= 1,
                _ => {}
            }
            deepest = deepest.max(depth + cases);
        }
        depth == 0 && cases == 0 && deepest < DEEPEST
    }

    // ---- From tokens to a tree --------------------------------------------------------

    fn close_of(&self, open: usize, end: usize) -> usize {
        let mut depth = 0;
        for i in open..end {
            match self.kind(i) {
                Some(Kind::Open) => depth += 1,
                Some(Kind::Close) => {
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

    fn end_of_case(&self, case: usize, end: usize) -> usize {
        let mut depth = 0;
        for i in case..end {
            if self.is(i, "CASE") && self.reserved(i) {
                depth += 1;
            } else if self.is(i, "END") && self.reserved(i) {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
        }
        end
    }

    fn layout(&self, r: Range<usize>) -> Vec<Doc> {
        let i = r.start;
        const QUERIES: &[&str] = &["SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "MERGE"];
        let routine =
            self.any(i, &["CREATE", "ALTER"]) && (i..r.end.min(i + 5)).any(|k| self.any(k, &["PROC", "PROCEDURE", "FUNCTION", "VIEW"]));
        if self.any(i, QUERIES) || self.kind(i) == Some(Kind::Open) {
            // Rows of values are easier to compare on one line each.
            let rows = self.is(i, "INSERT") && r.clone().any(|k| self.is(k, "VALUES")) && !r.clone().any(|k| self.is(k, "SELECT"));
            return vec![Group(if rows { WIDTH } else { QUERY }, self.query(r))];
        }
        if routine {
            return self.routine(r);
        }
        if self.any(i, &["CREATE", "DECLARE"]) && (i..r.end.min(i + 4)).any(|k| self.is(k, "TABLE")) {
            return self.table(r);
        }
        if self.any(i, &["IF", "WHILE", "RETURN", "PRINT", "SET", "ELSE", "BEGIN", "END", "RAISERROR", "THROW"]) && !self.has_lost_line(&r)
        {
            return vec![Group(WIDTH, vec![Nest(self.values(r, true))])];
        }
        if self.any(i, &["DECLARE", "EXEC", "EXECUTE"]) && !self.has_lost_line(&r) {
            let cursor = r
                .clone()
                .find(|k| self.is(*k, "CURSOR"))
                .and_then(|c| (c..r.end).find(|k| self.is(k - 1, "FOR") && self.any(*k, &["SELECT", "WITH"])));
            if let Some(select) = cursor {
                let mut out = self.values(i..select, true);
                out.push(Nest(vec![Break, Group(QUERY, self.query(select..r.end))]));
                return vec![Group(QUERY, out)];
            }
            return vec![Group(WIDTH, vec![Nest(self.arguments(r))])];
        }
        self.as_written(r)
    }

    /// Whether a line starts with a statement that `statements` does not know,
    /// or with a label. Its line break is worth keeping.
    fn has_lost_line(&self, r: &Range<usize>) -> bool {
        r.clone().any(|k| self.lost_line(k, r.start))
    }

    fn lost_line(&self, k: usize, first: usize) -> bool {
        const OTHERS: &[&str] = &[
            "SAVE",
            "CHECKPOINT",
            "BACKUP",
            "RESTORE",
            "RECONFIGURE",
            "ENABLE",
            "DISABLE",
            "REVERT",
            "SHUTDOWN",
            "BULK",
            "SEND",
            "RECEIVE",
            "GET",
            "MOVE",
        ];
        let label = |k: usize| {
            matches!(self.kind(k), Some(Kind::Word | Kind::Quoted)) && self.text(k + 1) == ":" && self.code[k].end == self.code[k + 1].start
        };
        k > first && self.notes[k].starts_line && (self.any(k, OTHERS) || label(k) || k > 1 && self.text(k - 1) == ":" && label(k - 2))
    }

    /// Keeps the lines of statements that are not known in detail.
    fn as_written(&self, r: Range<usize>) -> Vec<Doc> {
        let mut out = vec![];
        let mut inner = vec![];
        for i in r.clone() {
            if self.lost_line(i, r.start) {
                out.push(Nest(std::mem::take(&mut inner)));
                out.push(Line);
            } else if i > r.start && self.notes[i].starts_line {
                inner.push(Line);
            }
            inner.push(Doc::Token(i));
        }
        out.push(Nest(inner));
        out
    }

    /// Whether there is a comma outside of brackets.
    fn has_comma(&self, r: &Range<usize>) -> bool {
        let mut k = r.start;
        while k < r.end {
            match self.kind(k) {
                Some(Kind::Comma) => return true,
                Some(Kind::Open) => k = self.close_of(k, r.end),
                _ => {}
            }
            k += 1;
        }
        false
    }

    /// Declarations or arguments: each on its own line if they do not fit.
    fn arguments(&self, r: Range<usize>) -> Vec<Doc> {
        let first = r.start;
        let mut out = vec![];
        // The first argument, which has no comma before it.
        let start = r.clone().skip(1).find(|k| match self.kind(*k) {
            Some(Kind::Variable) => self.is(first, "DECLARE") || self.text(k + 1) != "=" || !self.any(k - 1, &["EXEC", "EXECUTE"]),
            _ => false,
        });
        match start {
            // A single variable stays beside its DECLARE.
            Some(s)
                if (!self.is(first, "DECLARE") || self.has_comma(&r))
                    && self.kind(s - 1) != Some(Kind::Comma)
                    && !(first + 1..s).any(|k| self.kind(k) == Some(Kind::Open)) =>
            {
                out.extend(self.values(first..s, true));
                out.push(Break);
                out.extend(self.values(s..r.end, true));
            }
            _ => out.extend(self.values(r, true)),
        }
        out
    }

    /// The head of a procedure, function or view, and what follows on its AS.
    fn routine(&self, r: Range<usize>) -> Vec<Doc> {
        let mut depth = 0usize;
        let mut body = None;
        for k in r.clone() {
            match self.kind(k) {
                Some(Kind::Open) => depth += 1,
                Some(Kind::Close) => depth = depth.saturating_sub(1),
                _ => {}
            }
            // Not the AS of `@id AS int`.
            let ends = k + 1 == r.end
                || self.any(
                    k + 1,
                    &[
                        "SELECT", "WITH", "BEGIN", "EXTERNAL", "RETURN", "SET", "INSERT", "UPDATE", "DELETE", "MERGE", "EXEC", "DECLARE",
                        "IF",
                    ],
                );
            if depth == 0 && self.is(k, "AS") && (ends || self.kind(k + 1) == Some(Kind::Open)) {
                body = Some(k);
                break;
            }
        }
        let head_end = body.unwrap_or(r.end);
        let returns = (r.start..head_end).find(|k| self.is(*k, "RETURNS")).unwrap_or(head_end);
        let mut out = vec![Group(WIDTH, vec![Nest(self.arguments(r.start..returns))])];
        if returns < head_end {
            out.push(Line);
            out.push(Group(WIDTH, vec![Nest(self.values(returns..head_end, true))]));
        }
        if let Some(b) = body {
            out.push(Line);
            out.push(Doc::Token(b));
            if b + 1 < r.end {
                out.push(Line);
                out.push(Group(QUERY, self.query(b + 1..r.end)));
            }
        }
        out
    }

    /// A table has every column on its own line.
    fn table(&self, r: Range<usize>) -> Vec<Doc> {
        let Some(open) = r.clone().find(|k| self.kind(*k) == Some(Kind::Open)) else { return self.as_written(r) };
        let close = self.close_of(open, r.end);
        if self.is(r.start, "DECLARE") && !self.is(open - 1, "TABLE") {
            return vec![Group(WIDTH, vec![Nest(self.arguments(r))])];
        }
        let mut out: Vec<Doc> = (r.start..=open).map(Doc::Token).collect();
        let mut inner = vec![Line];
        inner.extend(self.split(open + 1..close, Line));
        out.push(Nest(inner));
        out.push(Line);
        out.push(Doc::Token(close));
        out.extend(self.as_written_after(close + 1..r.end));
        out
    }

    fn as_written_after(&self, r: Range<usize>) -> Vec<Doc> {
        r.clone()
            .flat_map(|i| if i > r.start && self.notes[i].starts_line { vec![Line, Doc::Token(i)] } else { vec![Doc::Token(i)] })
            .collect()
    }

    /// Items between commas, each in a group of its own.
    fn split(&self, r: Range<usize>, gap: Doc) -> Vec<Doc> {
        let mut out = vec![];
        let mut from = r.start;
        let mut k = r.start;
        while k < r.end {
            if self.kind(k) == Some(Kind::Open) {
                k = self.close_of(k, r.end);
            } else if self.kind(k) == Some(Kind::Comma) {
                let mut item = self.values(from..k, false);
                item.push(Doc::Token(k));
                out.push(Group(WIDTH, vec![Nest(item)]));
                out.push(match gap {
                    Doc::Line => Line,
                    _ => Break,
                });
                from = k + 1;
            }
            k += 1;
        }
        if from < r.end {
            out.push(Group(WIDTH, vec![Nest(self.values(from..r.end, false))]));
        }
        out
    }

    /// The words that start a clause at `i`, or 0.
    fn clause(&self, i: usize, first: usize, merge: bool) -> usize {
        if self.kind(i) != Some(Kind::Word) || i > 0 && self.kind(i - 1) == Some(Kind::Dot) {
            return 0;
        }
        if merge {
            return usize::from(self.any(i, &["USING", "ON", "WHEN", "OPTION"]) || self.is(i, "OUTPUT") && self.value_before(i));
        }
        let hint = |k: usize| k + usize::from(self.any(k, &["LOOP", "HASH", "MERGE", "REMOTE"]));
        let joins = |k: usize| self.is(hint(k), "JOIN").then(|| hint(k) + 1 - i);
        let before = |list: &[&str]| i > first && self.any(i - 1, list);
        if self.any(i, &["LEFT", "RIGHT", "FULL"]) {
            return joins(i + 1 + usize::from(self.is(i + 1, "OUTER"))).unwrap_or(0);
        }
        if self.is(i, "INNER") {
            return joins(i + 1).unwrap_or(0);
        }
        if self.any(i, &["CROSS", "OUTER"]) && self.any(i + 1, &["JOIN", "APPLY"]) {
            return 2;
        }
        if self.any(i, &["GROUP", "ORDER"]) && self.is(i + 1, "BY") {
            return 2;
        }
        if self.any(i, &["UNION", "EXCEPT", "INTERSECT"]) {
            return 1 + usize::from(self.is(i + 1, "ALL"));
        }
        let plain = match self.text(i).to_ascii_uppercase().as_str() {
            "JOIN" | "WHERE" | "HAVING" | "SELECT" | "VALUES" | "OPTION" => true,
            "SET" => i > first,
            "INSERT" | "UPDATE" | "DELETE" | "MERGE" => i == first || self.kind(i - 1) == Some(Kind::Close),
            "FROM" => !before(&["DELETE", "DISTINCT"]),
            "INTO" => !before(&["INSERT", "MERGE"]),
            "OUTPUT" => i > first && self.value_before(i),
            "FOR" => self.any(i + 1, &["XML", "JSON", "BROWSE"]),
            "WITH" => i == first,
            _ => false,
        };
        usize::from(plain)
    }

    /// A query, or a statement that changes data: one clause below the other.
    fn query(&self, r: Range<usize>) -> Vec<Doc> {
        let first = r.start;
        let mut out = vec![];
        let mut k = r.start;
        let mut merge = self.is(first, "MERGE");
        while k < r.end {
            let words = self.clause(k, first, merge).max(1);
            let head = k..(k + words).min(r.end);
            // Up to the next clause outside of brackets.
            let mut end = if self.kind(k) == Some(Kind::Open) { self.close_of(k, r.end) + 1 } else { head.end };
            while end < r.end && self.clause(end, first, merge) == 0 && !self.lost_line(end, first) {
                end = match self.kind(end) {
                    Some(Kind::Open) => self.close_of(end, r.end) + 1,
                    _ if self.is(end, "CASE") => self.end_of_case(end, r.end) + 1,
                    _ => end + 1,
                };
            }
            let end = end.min(r.end);
            if k > first {
                out.push(if self.lost_line(k, first) { Line } else { Break });
            }
            out.push(self.one_clause(head, end));
            k = end;
            if self.is(k, "MERGE") {
                merge = true; // after WITH
            }
        }
        out
    }

    fn one_clause(&self, head: Range<usize>, end: usize) -> Doc {
        let k = head.start;
        let mut out: Vec<Doc> = head.clone().map(Doc::Token).collect();
        let mut from = head.end;
        if self.kind(k) == Some(Kind::Open) {
            // A query in brackets, as in `(SELECT 1) UNION (SELECT 2)`.
            return Group(QUERY, self.values(k..end, true));
        }
        if self.is(k, "WITH") {
            let mut parts = vec![];
            let mut start = from;
            let mut i = from;
            while i < end {
                match self.kind(i) {
                    Some(Kind::Open) => i = self.close_of(i, end),
                    Some(Kind::Comma) => {
                        parts.extend(self.values(start..i + 1, false));
                        parts.push(Line);
                        start = i + 1;
                    }
                    _ => {}
                }
                i += 1;
            }
            parts.extend(self.values(start..end, false));
            out.extend(parts);
            return Group(WIDTH, out);
        }
        if self.is(k, "SELECT") {
            // DISTINCT and TOP belong to SELECT rather than to the first column.
            if self.any(from, &["DISTINCT", "ALL"]) {
                out.push(Doc::Token(from));
                from += 1;
            }
            if self.is(from, "TOP") && from + 1 < end {
                let last = if self.kind(from + 1) == Some(Kind::Open) { self.close_of(from + 1, end) } else { from + 1 };
                let last = last + usize::from(self.is(last + 1, "PERCENT"));
                let last = last + if self.is(last + 1, "WITH") { 2 } else { 0 };
                out.extend((from..(last + 1).min(end)).map(Doc::Token));
                from = (last + 1).min(end);
            }
        }
        let list = self.any(k, &["SELECT", "SET", "VALUES", "GROUP", "ORDER"]);
        let body = if list {
            let mut items = vec![Break];
            items.extend(self.split(from..end, Break));
            // One item needs no line of its own.
            if items.len() == 2 {
                items.remove(0);
            }
            items
        } else {
            self.values(from..end, true)
        };
        out.push(Nest(body));
        Group(WIDTH, out)
    }

    /// Anything else: values, conditions, names. Lines break before AND and OR
    /// and, if `commas`, after commas.
    fn values(&self, r: Range<usize>, commas: bool) -> Vec<Doc> {
        let mut out = vec![];
        let mut between = false;
        let mut k = r.start;
        while k < r.end {
            match self.kind(k) {
                Some(Kind::Open) => {
                    let close = self.close_of(k, r.end);
                    out.push(self.brackets(k, close));
                    k = close + 1;
                    continue;
                }
                Some(Kind::Comma) => {
                    out.push(Doc::Token(k));
                    if commas {
                        out.push(Break);
                    }
                }
                Some(Kind::Word) if self.reserved(k) => {
                    if self.is(k, "CASE") {
                        let end = self.end_of_case(k, r.end);
                        out.push(self.case(k, end));
                        k = end + 1;
                        continue;
                    }
                    if self.is(k, "BETWEEN") {
                        between = true;
                    } else if self.is(k, "AND") && between {
                        between = false;
                    } else if self.any(k, &["AND", "OR"]) && k > r.start {
                        out.push(Break);
                    }
                    out.push(Doc::Token(k));
                }
                Some(Kind::Operator) if matches!(self.text(k), "+" | "-" | "||") && self.value_before(k) => {
                    out.push(Fill);
                    out.push(Doc::Token(k));
                }
                _ => out.push(Doc::Token(k)),
            }
            k += 1;
        }
        out
    }

    fn case(&self, case: usize, end: usize) -> Doc {
        let mut out = vec![Doc::Token(case)];
        let mut parts = vec![];
        let mut from = case + 1;
        let mut k = case + 1;
        let flush = |parts: &mut Vec<Doc>, r: Range<usize>| {
            if self.any(r.start, &["WHEN", "ELSE"]) {
                parts.push(Break);
            }
            if !r.is_empty() {
                parts.push(Group(WIDTH, vec![Nest(self.values(r, true))]));
            }
        };
        while k < end {
            if self.kind(k) == Some(Kind::Open) {
                k = self.close_of(k, end);
            } else if self.is(k, "CASE") {
                k = self.end_of_case(k, end);
            } else if self.any(k, &["WHEN", "ELSE"]) {
                flush(&mut parts, from..k);
                from = k;
            }
            k += 1;
        }
        flush(&mut parts, from..end);
        out.push(Nest(parts));
        out.push(Break);
        if end < self.code.len() {
            out.push(Doc::Token(end));
        }
        Block(WIDTH, out)
    }

    fn brackets(&self, open: usize, close: usize) -> Doc {
        let inside = open + 1..close;
        if self.any(open + 1, &["SELECT", "WITH"]) {
            return Block(QUERY, vec![Doc::Token(open), Nest(vec![Break, Group(QUERY, self.query(inside))]), Break, Doc::Token(close)]);
        }
        let simple = |k: usize| !matches!(self.kind(k), Some(Kind::Open | Kind::Dot)) && !self.reserved(k);
        let commas = inside.clone().filter(|k| self.kind(*k) == Some(Kind::Comma)).count();
        let body: Vec<Doc> = if commas >= LONG_LIST && inside.clone().all(simple) {
            inside.flat_map(|k| if self.kind(k) == Some(Kind::Comma) { vec![Doc::Token(k), Fill] } else { vec![Doc::Token(k)] }).collect()
        } else {
            self.values(inside, true)
        };
        let mut nested = vec![Break];
        nested.extend(body);
        Block(WIDTH, vec![Doc::Token(open), Nest(nested), Break, Doc::Token(close)])
    }
}

#[cfg(test)]
#[path = "format_tests.rs"]
mod tests;
