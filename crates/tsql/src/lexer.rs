//! Splits text into tokens. Never fails: unterminated text runs to the end.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Keyword or plain identifier, including `#temp`.
    Word,
    /// `[name]` or `"name"`.
    Quoted,
    /// `@name` or `@@name`.
    Variable,
    /// `'text'` or `N'text'`.
    String,
    Number,
    Comment,
    Dot,
    Comma,
    Open,
    Close,
    Semicolon,
    Operator,
    /// A `GO` line, including its repeat count.
    Go,
}

/// A token's place in the text, in bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Token {
    pub kind: Kind,
    pub start: u32,
    pub end: u32,
}

impl Token {
    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start as usize..self.end as usize]
    }
}

/// Lexes a whole script. Whitespace is skipped; comments are kept.
///
/// # Panics
/// If the text is 4 GB or longer.
pub fn lex(src: &str) -> Vec<Token> {
    let s = src.as_bytes();
    assert!(u32::try_from(s.len()).is_ok(), "script too large");
    let mut out = Vec::with_capacity(s.len() / 5);
    let mut i = 0;
    let mut line_start = true;
    while i < s.len() {
        let c = s[i];
        let start = i;
        let kind = match c {
            b'\n' => {
                line_start = true;
                i += 1;
                continue;
            }
            // U+FEFF is a byte order mark left at the start of a file.
            0xEF if s[i..].starts_with(b"\xEF\xBB\xBF") => {
                i += 3;
                continue;
            }
            // Non-breaking space, often pasted from web pages.
            0xC2 if s.get(i + 1) == Some(&0xA0) => {
                i += 2;
                continue;
            }
            b' ' | b'\t' | b'\r' | 0x0B | 0x0C => {
                i += 1;
                continue;
            }
            b'-' if s.get(i + 1) == Some(&b'-') => {
                i = find(s, i, b'\n');
                if i > start + 2 && s[i - 1] == b'\r' {
                    i -= 1; // the line ending is not part of the comment
                }
                Kind::Comment
            }
            b'/' if s.get(i + 1) == Some(&b'*') => {
                i = block_comment(s, i);
                Kind::Comment
            }
            b'\'' => {
                i = quoted(s, i + 1, b'\'');
                Kind::String
            }
            b'N' | b'n' if s.get(i + 1) == Some(&b'\'') => {
                i = quoted(s, i + 2, b'\'');
                Kind::String
            }
            b'[' => {
                i = quoted(s, i + 1, b']');
                Kind::Quoted
            }
            b'"' => {
                i = quoted(s, i + 1, b'"');
                Kind::Quoted
            }
            b'0'..=b'9' => {
                i = number(s, i);
                Kind::Number
            }
            b'.' if s.get(i + 1).is_some_and(u8::is_ascii_digit) && !after_name(&out, i) => {
                i = number(s, i);
                Kind::Number
            }
            b'.' => one(&mut i, Kind::Dot),
            b',' => one(&mut i, Kind::Comma),
            b'(' => one(&mut i, Kind::Open),
            b')' => one(&mut i, Kind::Close),
            b';' => one(&mut i, Kind::Semicolon),
            _ if is_name(c) => {
                while i < s.len() && is_name(s[i]) && !(s[i] == 0xC2 && s.get(i + 1) == Some(&0xA0)) {
                    i += 1;
                }
                if c == b'@' {
                    Kind::Variable
                } else if line_start
                    && s[start..i].eq_ignore_ascii_case(b"go")
                    && let Some(end) = go_line(s, i)
                {
                    i = end;
                    Kind::Go
                } else {
                    Kind::Word
                }
            }
            _ => {
                i += 1;
                // Two-character operators, so `>=` is one token.
                if i < s.len()
                    && matches!(
                        (c, s[i]),
                        (b'<' | b'>' | b'!' | b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^', b'=')
                            | (b'<', b'>')
                            | (b'!', b'<' | b'>')
                            | (b':', b':')
                            | (b'|', b'|')
                    )
                {
                    i += 1;
                }
                Kind::Operator
            }
        };
        line_start = false;
        out.push(Token { kind, start: start as u32, end: i as u32 });
    }
    out
}

fn one(i: &mut usize, kind: Kind) -> Kind {
    *i += 1;
    kind
}

fn is_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'@' | b'#' | b'$') || c >= 0x80
}

/// `a.5` is not a number after a name.
fn after_name(out: &[Token], i: usize) -> bool {
    out.last().is_some_and(|t| t.end as usize == i && matches!(t.kind, Kind::Word | Kind::Quoted))
}

fn find(s: &[u8], from: usize, b: u8) -> usize {
    s[from..].iter().position(|c| *c == b).map_or(s.len(), |n| from + n)
}

/// Reads to the closing character. A doubled closing character is an escape.
fn quoted(s: &[u8], mut i: usize, close: u8) -> usize {
    loop {
        i = find(s, i, close);
        if i >= s.len() {
            return s.len();
        }
        if s.get(i + 1) != Some(&close) {
            return i + 1;
        }
        i += 2;
    }
}

/// T-SQL block comments nest.
fn block_comment(s: &[u8], mut i: usize) -> usize {
    let mut depth = 0;
    while i < s.len() {
        match (s[i], s.get(i + 1)) {
            (b'/', Some(b'*')) => {
                depth += 1;
                i += 2;
            }
            (b'*', Some(b'/')) => {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    s.len()
}

fn number(s: &[u8], mut i: usize) -> usize {
    if s[i] == b'0' && matches!(s.get(i + 1), Some(b'x' | b'X')) {
        i += 2;
        while i < s.len() && s[i].is_ascii_hexdigit() {
            i += 1;
        }
        return i;
    }
    let digits = |mut i: usize| {
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
        }
        i
    };
    i = digits(i);
    if s.get(i) == Some(&b'.') {
        i = digits(i + 1);
    }
    if matches!(s.get(i), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(s.get(i + 1), Some(b'+' | b'-')));
        // `1e` alone is a valid float literal in T-SQL.
        if s.get(i + 1 + sign).is_none_or(|c| c.is_ascii_digit() || !is_name(*c)) {
            i = digits(i + 1 + sign);
        }
    }
    i
}

/// `GO` counts only when the rest of its line is a number or a comment.
/// Returns where the token ends.
fn go_line(s: &[u8], mut i: usize) -> Option<usize> {
    let blanks = |mut i: usize| {
        while matches!(s.get(i), Some(b' ' | b'\t' | b'\r')) {
            i += 1;
        }
        i
    };
    let mut end = i;
    i = blanks(i);
    let digits = i;
    while s.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i > digits {
        end = i;
        i = blanks(i);
    }
    match s.get(i..) {
        None | Some([] | [b'\n', ..] | [b'-', b'-', ..] | [b'/', b'*', ..]) => Some(end),
        _ => None,
    }
}
