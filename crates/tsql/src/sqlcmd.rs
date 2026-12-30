//! Scripts for `sqlcmd`: lines such as `:r file`, and variables such as `$(name)`.
//!
//! None of it depends on what the server answers, so the whole script is worked
//! out before anything runs. A mistake at its end cannot leave half of it done.

use crate::lexer::{Kind, lex};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

/// A line of the script, or of a file that it includes.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Place {
    /// `None` for the script itself.
    pub file: Option<Arc<str>>,
    /// From 0.
    pub line: u32,
}

/// What goes to the server in one request.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Piece {
    pub text: String,
    pub count: u32,
    /// Where its lines come from: a line of the text, from 0, and its place. The
    /// lines after it follow each other until the next entry.
    pub lines: Arc<[(u32, Place)]>,
}

impl Piece {
    /// The place of a line, which counts from 0.
    pub fn place(&self, line: u32) -> Option<Place> {
        place_of(&self.lines, line)
    }
}

/// See [`Piece::place`].
pub fn place_of(lines: &[(u32, Place)], line: u32) -> Option<Place> {
    let (from, p) = lines[..lines.partition_point(|l| l.0 <= line)].last()?;
    Some(Place { file: p.file.clone(), line: p.line + (line - from) })
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Step {
    Run(Piece),
    /// Goes on with another server, up to the next one or the end.
    Connect {
        server: String,
        user: Option<String>,
        password: Option<String>,
        /// In seconds.
        timeout: Option<u32>,
        at: Place,
    },
    /// Whether an error ends the script.
    OnError {
        exit: bool,
    },
}

/// Why a script cannot run.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Problem {
    pub at: Place,
    pub text: String,
}

/// What a script needs from outside.
pub struct Outside<'a> {
    /// The value of a variable that the script does not set.
    pub variable: &'a dyn Fn(&str) -> Option<String>,
    /// Reads a file: its name as written, and the file that asks for it. Gives
    /// its full name and its text.
    pub file: &'a ReadFile<'a>,
}

pub type ReadFile<'a> = dyn Fn(&str, Option<&str>) -> Result<(Arc<str>, String), String> + 'a;

/// Files may include files, but not forever.
const DEEPEST: usize = 32;
/// The whole script after everything was put in.
const LONGEST: usize = 256 << 20;

/// Works out what a script does. `first_line` is where the text starts, from 0,
/// and `before` is what stands before it: a selection knows the variables that
/// were set above it.
pub fn read(src: &str, first_line: u32, before: &str, outside: &Outside) -> Result<Vec<Step>, Problem> {
    let mut r = Reader {
        outside,
        steps: vec![],
        text: String::new(),
        lines: vec![],
        line: 0,
        values: HashMap::new(),
        used: HashSet::new(),
        state: State::Code,
        done: false,
        size: 0,
    };
    r.learn(before);
    r.feed(src, None, first_line, 0)?;
    if !r.done {
        r.end(1);
    }
    Ok(r.steps)
}

/// Whether there are lines in it that only `sqlcmd` understands.
pub fn has_commands(src: &str) -> bool {
    commands(src).any(|r| {
        let c = &src[r];
        // Without a colon it may be anything.
        c.starts_with("!!") || c.starts_with(':') && KNOWN.iter().chain(REFUSED).any(|k| word(c).eq_ignore_ascii_case(k))
    })
}

/// The script with spaces instead of such lines, as long as before.
pub fn without_commands(src: &str) -> String {
    let (mut out, mut from) = (String::with_capacity(src.len()), 0);
    for r in commands(src) {
        out.push_str(&src[from..r.start]);
        out.extend(std::iter::repeat_n(' ', r.len()));
        from = r.end;
    }
    out + &src[from..]
}

/// The script with passwords in such lines replaced by `***`. `None` if there is
/// nothing to replace.
pub(crate) fn redact(src: &str) -> Option<String> {
    let secret = |name: &str| {
        let n = name.to_ascii_uppercase();
        ["PASSWORD", "PASSWD", "PWD", "SECRET", "TOKEN"].iter().any(|s| n.contains(s))
    };
    let mut hide: Vec<Range<usize>> = vec![];
    for r in commands(src) {
        let (at, c) = (r.start, &src[r.clone()]);
        let words = split(c);
        let text = |i: usize| words.get(i).map(|w: &Range<usize>| &c[w.clone()]);
        let end = words.last().map_or(0, |w| w.end);
        if text(0).is_some_and(|w| w.eq_ignore_ascii_case(":setvar")) && text(1).is_some_and(secret) && words.len() > 2 {
            hide.push(at + words[2].start..at + end);
        } else if text(0).is_some_and(|w| w.eq_ignore_ascii_case(":connect"))
            && let Some((i, w)) = words.iter().enumerate().find(|(_, w)| c[(*w).clone()].starts_with("-P"))
        {
            // `-Psecret`, or `-P secret`. Whatever follows may belong to it.
            if w.len() > 2 {
                hide.push(at + w.start + 2..at + end);
            } else if let Some(next) = words.get(i + 1) {
                hide.push(at + next.start..at + end);
            }
        }
    }
    let (mut out, mut from) = (String::with_capacity(src.len()), 0);
    for r in hide {
        out.push_str(&src[from..r.start]);
        out.push_str("***");
        from = r.end;
    }
    out.push_str(&src[from..]);
    (out != src).then_some(out)
}

const KNOWN: &[&str] = &["setvar", "r", "connect", "on", "exit", "quit"];
/// Commands of `sqlcmd` that have no meaning here, or that we do not want.
const REFUSED: &[&str] = &["out", "error", "perftrace", "list", "listvar", "reset", "serverlist", "help", "ed", "xml"];

/// The word after the colon, if there is one.
fn word(command: &str) -> &str {
    let c = command.strip_prefix(':').unwrap_or(command);
    &c[..c.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(c.len())]
}

fn is_command(line: &str) -> bool {
    line.starts_with("!!") || (line.starts_with(':') && line[1..].starts_with(|c: char| c.is_ascii_alphabetic())) || is_end(line)
}

/// `exit` and `quit` are older than the colon, and still work without it. As
/// ordinary SQL they would be an error, and the rest of the script would run.
fn is_end(line: &str) -> bool {
    let w = word(line);
    let rest = line.get(w.len()..).unwrap_or_default().trim();
    (w.eq_ignore_ascii_case("exit") || w.eq_ignore_ascii_case("quit"))
        && (rest.is_empty() || rest.starts_with("--") || rest.starts_with('('))
}

/// Where the commands are, each without its indentation and its line break.
fn commands(src: &str) -> impl Iterator<Item = Range<usize>> {
    let (mut state, mut at) = (State::Code, 0);
    src.split_inclusive('\n').filter_map(move |line| {
        let start = at;
        at += line.len();
        let code = line.trim_start_matches(BLANK);
        if state == State::Code && is_command(code) {
            let from = start + line.len() - code.len();
            return Some(from..from + code.trim_end().len());
        }
        state = state.after(line, |_, _| {});
        None
    })
}

/// A byte order mark may be left at the start of a file.
const BLANK: [char; 3] = [' ', '\t', '\u{feff}'];

/// What the end of a line leaves open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Code,
    /// Until this sign.
    Text(u8),
    /// Comments can be inside of each other.
    Comment(u32),
}

impl State {
    /// Reads on, and reports every `$(` where a variable may be.
    fn after(mut self, line: &str, mut found: impl FnMut(usize, &str)) -> Self {
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let pair = |a: u8, z: u8| b[i] == a && b.get(i + 1) == Some(&z);
            match self {
                State::Comment(n) => {
                    if pair(b'*', b'/') {
                        self = if n > 1 { State::Comment(n - 1) } else { State::Code };
                        i += 1;
                    } else if pair(b'/', b'*') {
                        self = State::Comment(n + 1);
                        i += 1;
                    }
                }
                _ if pair(b'$', b'(') => {
                    let rest = &line[i + 2..];
                    let name = &rest[..rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))).unwrap_or(rest.len())];
                    if !name.is_empty() && rest[name.len()..].starts_with(')') {
                        found(i, name);
                        i += name.len() + 2;
                    }
                }
                State::Text(end) => {
                    if b[i] == end && b.get(i + 1) == Some(&end) {
                        i += 1; // doubled, it is part of the text
                    } else if b[i] == end {
                        self = State::Code;
                    }
                }
                State::Code => match b[i] {
                    b'\'' | b'"' => self = State::Text(b[i]),
                    b'[' => self = State::Text(b']'),
                    _ if pair(b'-', b'-') => return self,
                    _ if pair(b'/', b'*') => {
                        self = State::Comment(1);
                        i += 1;
                    }
                    _ => {}
                },
            }
            i += 1;
        }
        self
    }
}

/// The words of a command. One in quotes keeps its blanks and its quotes.
fn split(command: &str) -> Vec<Range<usize>> {
    let (b, mut out, mut i) = (command.as_bytes(), vec![], 0);
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let (start, mut quoted) = (i, false);
        while i < b.len() && (quoted || !b[i].is_ascii_whitespace()) {
            quoted ^= b[i] == b'"';
            i += 1;
        }
        if command[start..].starts_with("--") {
            break; // a comment
        }
        out.push(start..i);
    }
    out
}

struct Reader<'a> {
    outside: &'a Outside<'a>,
    steps: Vec<Step>,
    /// The batch so far.
    text: String,
    lines: Vec<(u32, Place)>,
    /// Line breaks in it.
    line: u32,
    /// In lower case. `None` was taken away.
    values: HashMap<String, Option<String>>,
    /// Variables that the batch has used so far, in lower case.
    used: HashSet<String>,
    state: State,
    done: bool,
    size: usize,
}

impl Reader<'_> {
    /// Only takes the variables. What is wrong there does not matter here.
    fn learn(&mut self, src: &str) {
        let place = Place::default();
        for r in commands(src).filter(|r| word(&src[r.clone()]).eq_ignore_ascii_case("setvar")) {
            let _ = self.command(&src[r], &place, 0);
        }
    }

    fn feed(&mut self, src: &str, file: Option<&Arc<str>>, first_line: u32, depth: usize) -> Result<(), Problem> {
        for (n, line) in src.split_inclusive('\n').enumerate() {
            if self.done {
                return Ok(());
            }
            let at = Place { file: file.cloned(), line: first_line + n as u32 };
            if self.state == State::Code {
                let code = line.trim_start_matches(BLANK);
                if is_command(code) {
                    self.command(code.trim_end(), &at, depth)?;
                    continue;
                }
                if code.get(..2).is_some_and(|g| g.eq_ignore_ascii_case("go"))
                    && let Some(go) = lex(code).first().filter(|t| t.kind == Kind::Go)
                {
                    let digits = go.text(code)[2..].trim();
                    self.end(if digits.is_empty() { 1 } else { digits.parse().unwrap_or(1) });
                    let rest = &code[go.end as usize..];
                    // A comment that starts here may go on for lines.
                    if !rest.trim().is_empty() {
                        self.add(rest, &at)?;
                    }
                    continue;
                }
            }
            self.add(line, &at)?;
        }
        Ok(())
    }

    fn add(&mut self, line: &str, at: &Place) -> Result<(), Problem> {
        // The last line of a file may have no end.
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
            self.line += 1;
        }
        if place_of(&self.lines, self.line).as_ref() != Some(at) {
            self.lines.push((self.line, at.clone()));
        }
        let mut found = vec![];
        self.state = self.state.after(line, |i, name| found.push((i, name.to_string())));
        let mut from = 0;
        let before = self.text.len();
        for (i, name) in found {
            self.text.push_str(&line[from..i]);
            self.text.push_str(&self.value(&name, at)?);
            self.used.insert(name.to_lowercase());
            from = i + name.len() + 3;
        }
        self.text.push_str(&line[from..]);
        self.line += self.text[before..].matches('\n').count() as u32;
        self.size += self.text.len() - before;
        if self.size > LONGEST {
            return Err(Problem {
                at: at.clone(),
                text: format!("With everything it includes, the script is longer than {} MB.", LONGEST >> 20),
            });
        }
        Ok(())
    }

    /// Ends the batch. One with only comments is dropped, as everywhere.
    fn end(&mut self, count: u32) {
        let text = std::mem::take(&mut self.text);
        let lines = std::mem::take(&mut self.lines).into();
        self.line = 0;
        self.state = State::Code;
        self.used.clear();
        if lex(&text).iter().any(|t| t.kind != Kind::Comment) {
            self.steps.push(Step::Run(Piece { text, count, lines }));
        }
    }

    /// `sqlcmd` puts the last value into the whole batch, also above the line that sets
    /// it. Others go from line to line. A `USE [$(db)]` should not depend on that.
    fn set(&mut self, name: &str, value: Option<&str>, at: &Place) -> Result<(), Problem> {
        let key = name.to_lowercase();
        if self.used.contains(&key) && self.value(name, at).ok().as_deref() != value {
            let text = format!(
                "$({name}) has another value above, in the same batch. Write GO before this line. sqlcmd would use the new value there, too."
            );
            return Err(Problem { at: at.clone(), text });
        }
        self.values.insert(key, value.map(Into::into));
        Ok(())
    }

    fn value(&self, name: &str, at: &Place) -> Result<String, Problem> {
        let known = match self.values.get(&name.to_lowercase()) {
            Some(v) => v.clone(),
            None => (self.outside.variable)(name),
        };
        known.ok_or_else(|| Problem {
            at: at.clone(),
            text: format!("The variable $({name}) has no value. Set one with :setvar {name} \"value\" before it is used."),
        })
    }

    fn command(&mut self, command: &str, at: &Place, depth: usize) -> Result<(), Problem> {
        let wrong = |text: String| Err(Problem { at: at.clone(), text });
        if command.starts_with("!!") {
            return wrong("Lines that start with !! run a program on this computer. Scripts cannot do that here.".into());
        }
        let name = word(command).to_ascii_lowercase();
        if !KNOWN.contains(&name.as_str()) {
            return wrong(if REFUSED.contains(&name.as_str()) {
                format!("The command :{name} of sqlcmd is not supported here.")
            } else {
                format!(":{name} is not a command of sqlcmd.")
            });
        }
        if name == "quit" || name == "exit" {
            return match command.trim_start_matches(':')[name.len()..]
                .split("--")
                .next()
                .unwrap_or_default()
                .replace(char::is_whitespace, "")
                .as_str()
            {
                // Without brackets, what was not sent yet is not run.
                "" => {
                    self.done = true;
                    Ok(())
                }
                "()" if name == "exit" => {
                    self.end(1);
                    self.done = true;
                    Ok(())
                }
                _ => wrong(format!("Only :{name} without anything after it is supported here.")),
            };
        }
        let mut words = vec![];
        for r in split(command).into_iter().skip(1) {
            let raw = &command[r];
            let plain = match raw.strip_prefix('"') {
                Some(q) => match q.strip_suffix('"') {
                    Some(q) => q.replace("\"\"", "\""),
                    None => return wrong(format!("The closing quote is missing: {raw}")),
                },
                None => raw.into(),
            };
            // The name of a variable to set is not a place for its value.
            let mut found = vec![];
            State::Text(0).after(&plain, |i, name| found.push((i, name.to_string())));
            let (mut out, mut from) = (String::new(), 0);
            for (i, name) in found {
                out += &plain[from..i];
                out += &self.value(&name, at)?;
                from = i + name.len() + 3;
            }
            words.push(out + &plain[from..]);
        }
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        match (name.as_str(), words.as_slice()) {
            ("setvar", [name]) => {
                self.set(name, None, at)?;
            }
            ("setvar", [name, value]) => {
                if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')) {
                    return wrong(format!("\"{name}\" cannot be the name of a variable."));
                }
                self.set(name, Some(value), at)?;
            }
            ("setvar", []) => return wrong("Write :setvar name \"value\".".into()),
            ("setvar", _) => return wrong("A value with spaces needs quotes: :setvar name \"the value\".".into()),
            ("r", [file]) => {
                if depth >= DEEPEST {
                    return wrong(format!("{file} is not included, because {DEEPEST} files include each other already."));
                }
                let (full, text) = (self.outside.file)(file, at.file.as_deref())
                    .map_err(|e| Problem { at: at.clone(), text: format!("{file} cannot be read: {e}") })?;
                self.feed(&text, Some(&full), 0, depth + 1)?;
            }
            ("r", _) => return wrong("Write :r and one file. A name with spaces needs quotes.".into()),
            ("on", [what, how]) if what.eq_ignore_ascii_case("error") && how.eq_ignore_ascii_case("exit") => {
                self.steps.push(Step::OnError { exit: true });
            }
            ("on", [what, how]) if what.eq_ignore_ascii_case("error") && how.eq_ignore_ascii_case("ignore") => {
                self.steps.push(Step::OnError { exit: false });
            }
            ("on", _) => return wrong("Write :on error exit or :on error ignore.".into()),
            ("connect", [server, options @ ..]) if !server.starts_with('-') => self.connect(server, options, at)?,
            _ => return wrong("Write :connect server, and after it -U user -P password if the server needs them.".into()),
        }
        Ok(())
    }

    fn connect(&mut self, server: &str, options: &[&str], at: &Place) -> Result<(), Problem> {
        let wrong = |text: String| Err(Problem { at: at.clone(), text });
        let (mut user, mut password, mut timeout) = (None, None, None);
        let mut rest = options.iter();
        while let Some(o) = rest.next() {
            let (key, joined) = o.split_at(o.floor_char_boundary(2));
            if !matches!(key, "-U" | "-P" | "-l") {
                return wrong(format!("{o} is not known. After :connect server there can be -U user, -P password and -l seconds."));
            }
            let Some(value) = (if joined.is_empty() { rest.next().copied() } else { Some(joined) }) else {
                return wrong(format!("Something is missing after {key}."));
            };
            match key {
                "-U" => user = Some(value.to_string()),
                "-P" => password = Some(value.to_string()),
                _ => match value.parse() {
                    Ok(n) => timeout = Some(n),
                    Err(_) => return wrong(format!("-l needs a number of seconds, not {value}.")),
                },
            }
        }
        if password.is_some() && user.is_none() {
            return wrong("There is a password but no user. Write -U user before it.".into());
        }
        if lex(&self.text).iter().any(|t| t.kind != Kind::Comment) {
            return wrong(
                "There is no GO between this and the SQL above it. Write one, so that it runs before the change. sqlcmd would send it to the new server.".into(),
            );
        }
        // Only comments, if anything.
        self.end(1);
        self.values.insert("sqlcmdserver".into(), Some(server.into()));
        self.values.insert("sqlcmduser".into(), Some(user.clone().unwrap_or_default()));
        self.steps.push(Step::Connect { server: server.into(), user, password, timeout, at: at.clone() });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(name: &str, from: Option<&str>) -> Result<(Arc<str>, String), String> {
        let text = match name {
            "a.sql" => "SELECT 'a'",
            "two.sql" => "SELECT 2\nGO\n\nSELECT 3\n",
            "deep/b.sql" => ":r c.sql\nSELECT $(x)",
            "c.sql" if from == Some("/deep/b.sql") => "SELECT 'c'\n",
            "loop.sql" => ":r loop.sql",
            _ => return Err("It does not exist.".into()),
        };
        Ok((format!("/{name}").into(), text.into()))
    }

    fn read_all(src: &str) -> Result<Vec<Step>, String> {
        let variable = |n: &str| (n == "COMPUTERNAME").then(|| "PC".to_string());
        read(src, 0, "", &Outside { variable: &variable, file: &files })
            .map_err(|p| format!("{}{}: {}", p.at.file.map(|f| format!("{f} ")).unwrap_or_default(), p.at.line + 1, p.text))
    }

    /// Every step in one line, and every line of a batch with its place.
    fn show(src: &str) -> Vec<String> {
        let one = |s| match s {
            Step::Run(p) => {
                let line = |(i, l): (usize, &str)| {
                    let at = p.place(i as u32).unwrap();
                    format!("{}{}|{l}", at.file.map(|f| f.to_string() + ":").unwrap_or_default(), at.line + 1)
                };
                let lines: Vec<String> = p.text.lines().enumerate().map(line).collect();
                format!("{}{}", if p.count > 1 { format!("{}x ", p.count) } else { String::new() }, lines.join(" "))
            }
            Step::Connect { server, user, password, timeout, .. } => format!("connect {server} {user:?} {password:?} {timeout:?}"),
            Step::OnError { exit } => format!("exit {exit}"),
        };
        read_all(src).unwrap().into_iter().map(one).collect()
    }

    #[test]
    fn variables_are_put_in_everywhere_but_in_comments() {
        let src =
            ":setvar db \"My Db\"\n:SETVAR n 5\nUSE [$(DB)]; -- $(none)\nSELECT '$(n)', \"$(n)\", $(n) /* $(none)\n:r none */\nGO $(n)";
        assert_eq!(show(src), ["3|USE [My Db]; -- $(none) 4|SELECT '5', \"5\", 5 /* $(none) 5|:r none */ 6|GO 5"]);
        // Not a variable, whatever it is.
        assert_eq!(show("SELECT '$(''#id'')', '$()', '$( x )', $1"), ["1|SELECT '$(''#id'')', '$()', '$( x )', $1"]);
        assert_eq!(show("SELECT '$(COMPUTERNAME)'"), ["1|SELECT 'PC'"]);
        assert_eq!(show(":setvar a 1\n:setvar b \"$(a)$(a) \"\"x\"\"\"\nSELECT '$(b)'"), ["3|SELECT '11 \"x\"'"]);
        let e = read_all("SELECT 1\nSELECT $(oops)").unwrap_err();
        assert!(e.starts_with("2: The variable $(oops) has no value."), "{e}");
        assert!(read_all(":setvar a 1\n:setvar a\nSELECT $(a)").unwrap_err().starts_with("3: "));
    }

    #[test]
    fn a_selection_knows_the_variables_above_it() {
        let variable = |_: &str| None;
        let o = Outside { variable: &variable, file: &files };
        let above = ":setvar a 1\n:setvar b 2\n:r missing.sql\n:setvar a 3\n/*\n:setvar b 9\n*/";
        let got = read("SELECT $(a), $(b)", 7, above, &o).unwrap();
        let [Step::Run(p)] = got.as_slice() else { panic!("{got:?}") };
        assert_eq!((p.text.as_str(), p.place(0).unwrap().line), ("SELECT 3, 2", 7));
    }

    #[test]
    fn files_are_put_in_and_lines_keep_their_place() {
        assert_eq!(show("SELECT 1\n:r a.sql\nSELECT 9"), ["1|SELECT 1 /a.sql:1|SELECT 'a' 3|SELECT 9"]);
        assert_eq!(
            show("SELECT 1\n:r two.sql\nSELECT 9\nGO 3"),
            ["1|SELECT 1 /two.sql:1|SELECT 2", "3x /two.sql:3| /two.sql:4|SELECT 3 3|SELECT 9"]
        );
        assert_eq!(show(":setvar x 7\n  :r \"deep/b.sql\"  -- ours"), ["/c.sql:1|SELECT 'c' /deep/b.sql:2|SELECT 7"]);
        assert_eq!(read_all("\n:r none.sql").unwrap_err(), "2: none.sql cannot be read: It does not exist.");
        assert_eq!(read_all(":r deep/b.sql").unwrap_err().split(':').next(), Some("/deep/b.sql 2"));
        assert!(read_all(":r loop.sql").unwrap_err().contains("32 files"));
        // A value with a line break does not move what comes after it.
        let variable = |_: &str| Some("1,\n2".to_string());
        let got = read("SELECT $(v)\nSELECT 3", 0, "", &Outside { variable: &variable, file: &files }).unwrap();
        let [Step::Run(p)] = got.as_slice() else { panic!("{got:?}") };
        assert_eq!((p.text.as_str(), p.place(2).unwrap().line), ("SELECT 1,\n2\nSELECT 3", 1));
    }

    #[test]
    fn a_command_in_a_text_is_none() {
        let src = "SELECT '\n:r a.sql\n', [x\n:quit\n]\n/* /* */\n:quit\n*/\nSELECT 'it''s\n:quit'";
        assert_eq!(read_all(src).unwrap().len(), 1);
        assert!(!has_commands(src));
        assert!(!has_commands("SELECT 1\n:: x\nlabel:\nGOTO label"));
        assert!(has_commands("SELECT 1\n  :setvar a b") && has_commands("!!dir") && has_commands(":out x"));
        assert!(!has_commands(":nothing"));
    }

    #[test]
    fn other_servers_and_errors() {
        let src = "SELECT 1\n:on error exit\nGO\n:connect web\\one -l 5 -U sa -P \"a b\"\nSELECT '$(SQLCMDSERVER)'\nGO\n:connect .\nSELECT 2\n:exit\nSELECT 3";
        assert_eq!(
            show(src),
            [
                "exit true",
                "1|SELECT 1",
                "connect web\\one Some(\"sa\") Some(\"a b\") Some(5)",
                "5|SELECT 'web\\one'",
                "connect . None None None"
            ]
        );
        assert_eq!(show("SELECT 1\n:exit()\nSELECT 3"), ["1|SELECT 1"]);
        assert_eq!(show(":connect s -Usa -Px"), ["connect s Some(\"sa\") Some(\"x\") None"]);
        for (src, want) in [
            ("!!del *.*", "1: Lines that start with !! run a program"),
            (":out x.txt", "1: The command :out of sqlcmd is not supported"),
            (":nonsense", "1: :nonsense is not a command"),
            (":setvar a b c", "1: A value with spaces needs quotes"),
            (":setvar a \"b", "1: The closing quote is missing"),
            (":setvar a$ b", "1: \"a$\" cannot be the name"),
            (":on error maybe", "1: Write :on error exit"),
            (":connect", "1: Write :connect server"),
            (":connect s -U", "1: Something is missing after -U"),
            (":connect s -P x", "1: There is a password but no user"),
            (":connect s -x", "1: -x is not known"),
            (":connect s -é", "1: -é is not known"),
            (":exit(SELECT 1)", "1: Only :exit without"),
            ("exit(SELECT 1)", "1: Only :exit without"),
            ("SELECT 1\n:connect s", "2: There is no GO between"),
            (":setvar a 1\nUSE $(a)\n:setvar a 2\nUSE $(a)", "3: $(a) has another value above"),
        ] {
            let e = read_all(src).unwrap_err();
            assert!(e.starts_with(want), "{src}: {e}");
        }
    }

    #[test]
    fn a_script_ends_without_a_colon_too() {
        for end in ["exit", "QUIT", "  Exit -- enough", ":quit"] {
            assert_eq!(show(&format!("SELECT 1\nGO\nSELECT 2\n{end}\nSELECT 3")), ["1|SELECT 1"], "{end}");
        }
        assert_eq!(show("SELECT 1\nexit()\nSELECT 3"), ["1|SELECT 1"]);
        // It has to be all there is on the line, and no part of a text.
        assert_eq!(show("SELECT 1 AS exit\nexit_all\nSELECT '\nquit\n'"), ["1|SELECT 1 AS exit 2|exit_all 3|SELECT ' 4|quit 5|'"]);
        assert!(!has_commands("quit"), "alone it is no reason to offer the mode");
        // The same value once more changes nothing, and after a GO it may be another one.
        assert_eq!(show(":setvar a 1\nSELECT $(a)\n:setvar A 1\nGO\n:setvar a 2\nSELECT $(a)"), ["2|SELECT 1", "6|SELECT 2"]);
        assert_eq!(show("-- first\n:connect s\nSELECT 1"), ["connect s None None None", "3|SELECT 1"]);
    }

    #[test]
    fn batches_are_cut_like_everywhere() {
        for src in [
            "SELECT 1\nGO\nSELECT 2\nGO 5\n\n-- only this\nGO\nSELECT 3",
            "GO\nGO\n/* a\nGO\n*/ SELECT 1\ngo -- x\nSELECT 'a\nGO\nb'\n GO 2 /* a\nb */ SELECT 1",
            "\u{feff}SELECT 1\r\nGO\r\nCREATE PROC p AS\r\nSELECT 1\r\nGO\r\n",
            "SELECT 1 -- it's\nGO\nSELECT [a]]\nGO\n]\nGO\nGOTO x\ngone:\nSELECT 1",
        ] {
            let plain: Vec<(String, u32, u32)> = crate::batches(src, &lex(src))
                .into_iter()
                .map(|b| (src[b.text.clone()].trim().into(), b.count, src[..b.text.start].matches('\n').count() as u32))
                .collect();
            let ours: Vec<(String, u32, u32)> = read_all(src)
                .unwrap()
                .into_iter()
                .map(|s| {
                    let Step::Run(p) = s else { panic!() };
                    (p.text.trim().into(), p.count, p.place(0).unwrap().line)
                })
                .collect();
            assert_eq!(ours, plain, "{src}");
        }
    }

    #[test]
    fn commands_can_be_hidden() {
        let src = "SELECT 1\n :r é.sql\nSELECT 2";
        let got = without_commands(src);
        assert_eq!(got.len(), src.len());
        assert_eq!(got.find("SELECT 2"), src.find("SELECT 2"));
        assert!(!got.contains(":r"));
        let secret = ":connect a -U sa -P pa ss\n:connect b -Us -Px -l 3\n:setvar DbPassword \"a b\"\n:setvar Name x";
        assert_eq!(redact(secret).unwrap(), ":connect a -U sa -P ***\n:connect b -Us -P***\n:setvar DbPassword ***\n:setvar Name x");
        assert_eq!(redact("SELECT 1\n:connect a"), None);
        assert_eq!(crate::redact(secret), redact(secret).unwrap());
    }
}
