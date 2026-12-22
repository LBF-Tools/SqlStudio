//! Changes to the editor's text, worked out without the editor.

use std::collections::BTreeMap;
use std::ops::Range;
use tsql::{Kind, lex};

/// Replace `range` with `text`, then select `select` in the new text.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
    pub select: Range<usize>,
}

/// The whole lines a selection touches. A selection that ends at the start of a
/// line does not touch that line.
fn lines(text: &str, s: &Range<usize>) -> Range<usize> {
    let start = text[..s.start].rfind('\n').map_or(0, |i| i + 1);
    let last = if s.end > s.start && text[..s.end].ends_with('\n') { s.end - 1 } else { s.end };
    let end = text[last..].find('\n').map_or(text.len(), |i| last + i);
    let end = if text[..end].ends_with('\r') { end - 1 } else { end };
    start..end.max(start)
}

fn each_line(text: &str, s: &Range<usize>, change: impl Fn(&str) -> String) -> Option<Edit> {
    let range = lines(text, s);
    let old = &text[range.clone()];
    let new = old.split('\n').map(change).collect::<Vec<_>>().join("\n");
    if new == old {
        return None;
    }
    let select = if s.is_empty() {
        // The caret stays on its character.
        let moved = new.len() as isize - old.len() as isize;
        let at = s.start.saturating_add_signed(moved).clamp(range.start, range.start + new.len());
        at..at
    } else {
        range.start..range.start + new.len()
    };
    Some(Edit { range, text: new, select })
}

/// Puts `--` before every line, as SSMS does.
pub fn comment(text: &str, selection: &Range<usize>) -> Option<Edit> {
    each_line(text, selection, |l| if l.trim().is_empty() { l.into() } else { format!("--{l}") })
}

pub fn uncomment(text: &str, selection: &Range<usize>) -> Option<Edit> {
    each_line(text, selection, |l| {
        let code = l.trim_start();
        let indent = &l[..l.len() - code.len()];
        code.strip_prefix("--").map_or_else(|| l.into(), |rest| format!("{indent}{rest}"))
    })
}

pub fn change_case(text: &str, s: &Range<usize>, upper: bool) -> Option<Edit> {
    let old = &text[s.clone()];
    let new = if upper { old.to_uppercase() } else { old.to_lowercase() };
    let select = s.start..s.start + new.len();
    (new != old).then(|| Edit { range: s.clone(), text: new, select })
}

/// Places to fill in, each with every spot it appears at.
///
/// Spots are measured from the end of the text: typing in one place moves the
/// later ones, but not their distance to the end.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Stops {
    start: usize,
    after: usize,
    left: Vec<Vec<usize>>,
}

impl Stops {
    /// The spots of the next place, or `None` when the caret has left the
    /// snippet or nothing is left to fill in.
    pub fn next(&mut self, len: usize, caret: usize) -> Option<Vec<usize>> {
        if self.left.is_empty() || caret < self.start || caret + self.after > len {
            self.left.clear();
            return None;
        }
        self.left.remove(0).into_iter().map(|from_end| len.checked_sub(from_end)).collect()
    }
}

/// Expands the snippet named by the word before the caret.
pub fn expand(text: &str, caret: usize, snippets: &BTreeMap<String, String>) -> Option<(Edit, Stops)> {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let start = text.as_bytes()[..caret].iter().rposition(|b| !is_word(*b)).map_or(0, |i| i + 1);
    let body = snippets.get(&text[start..caret].to_ascii_lowercase())?;
    let tokens = lex(text);
    // Not in a string or comment, and not the end of `o.ssf` or `@ssf`.
    let at = tokens.iter().position(|t| t.start as usize == start && t.end as usize == caret && t.kind == Kind::Word)?;
    if at > 0 && tokens[at - 1].kind == Kind::Dot {
        return None;
    }
    let line = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent: String = text[line..start].chars().take_while(|c| c.is_whitespace()).collect();
    let body = body.replace("\r\n", "\n").replace('\n', &format!("\n{indent}"));
    let (mut out, mut places, mut rest) = (String::new(), BTreeMap::<u32, Vec<usize>>::new(), body.as_str());
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        match rest.chars().next().and_then(|c| c.to_digit(10)) {
            Some(n) => {
                places.entry(n).or_default().push(out.len());
                rest = &rest[1..];
            }
            None => out.push('$'),
        }
    }
    out.push_str(rest);
    let after = text.len() - caret;
    let left = places.into_values().map(|p| p.into_iter().map(|at| out.len() - at + after).collect()).collect();
    let end = start + out.len();
    Some((Edit { range: start..caret, text: out, select: end..end }, Stops { start, after, left }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, e: Option<Edit>) -> (String, String) {
        let e = e.unwrap();
        let new = format!("{}{}{}", &text[..e.range.start], e.text, &text[e.range.end..]);
        let selected = new[e.select].to_string();
        (new, selected)
    }

    #[test]
    fn comments_whole_lines_and_back() {
        let text = "SELECT 1\r\n\r\n  FROM T\r\nGO";
        let (got, selected) = apply(text, comment(text, &(3..18)));
        assert_eq!(got, "--SELECT 1\r\n\r\n--  FROM T\r\nGO");
        assert_eq!(selected, "--SELECT 1\r\n\r\n--  FROM T");
        assert_eq!(apply(&got, uncomment(&got, &(0..20))).0, text);
        assert_eq!(apply("  -- x", uncomment("  -- x", &(4..4))).0, "   x");
        assert_eq!(uncomment("x", &(0..1)), None);
        // Selecting a line with its line break is that line alone.
        assert_eq!(apply("a\nb", comment("a\nb", &(0..2))).0, "--a\nb");
        assert_eq!(comment("a", &(1..1)).unwrap().select, 3..3);
    }

    #[test]
    fn changes_case() {
        assert_eq!(apply("select é", change_case("select é", &(0..9), true)), ("SELECT É".into(), "SELECT É".into()));
        assert_eq!(change_case("abc", &(1..1), true), None);
    }

    fn snippets() -> BTreeMap<String, String> {
        [("ssf", "SELECT * FROM $1"), ("t", "DROP #$1;\nCREATE #$1 ($2) -- $x")].map(|(k, v)| (k.to_string(), v.to_string())).into()
    }

    #[test]
    fn snippets_expand_and_step_through_their_places() {
        let text = "  t\nGO";
        let (e, mut stops) = expand(text, 3, &snippets()).unwrap();
        let (mut new, _) = apply(text, Some(e));
        assert_eq!(new, "  DROP #;\n  CREATE # () -- $x\nGO");
        assert_eq!(stops.next(new.len(), 3), Some(vec![8, 20]));
        // Typed at both spots, as two carets do.
        new = new.replace('#', "#ab");
        assert_eq!(stops.next(new.len(), 10), Some(vec![26]));
        assert_eq!(&new[..26], "  DROP #ab;\n  CREATE #ab (");
        assert_eq!(stops.next(new.len(), 26), None);
    }

    #[test]
    fn snippets_only_expand_where_a_name_may_be() {
        for s in ["o.ssf", "@ssf", "'ssf", "-- ssf", "#ssf", "ssfx", "[ssf"] {
            assert_eq!(expand(s, s.len(), &snippets()), None, "{s}");
        }
        assert!(expand("SELECT 1 SSF", 12, &snippets()).is_some());
        let (_, mut stops) = expand("ssf", 3, &snippets()).unwrap();
        assert_eq!(stops.next(14, 0), Some(vec![14]));
        let (_, mut stops) = expand("a ssf b", 5, &snippets()).unwrap();
        assert_eq!(stops.next(18, 0), None, "the caret left the snippet");
    }
}
