//! Parts of a script that can be folded away.

use crate::lexer::{Kind, Token, lex};

/// First and last line of every part, from 0, in the order they start: blocks
/// from BEGIN to END, brackets and comments over several lines, and what lies
/// between `--#region` and `--#endregion`. At most one starts on a line.
pub fn folds(src: &str) -> Vec<(usize, usize)> {
    folds_of(src, &lex(src))
}

/// The same for a text that was cut into tokens before.
pub fn folds_of(src: &str, t: &[Token]) -> Vec<(usize, usize)> {
    let mut lines = Lines { src, at: 0, line: 0 };
    let mut out: Vec<(usize, usize)> = vec![];
    let (mut blocks, mut brackets, mut regions, mut cases) = (vec![], vec![], vec![], 0usize);
    let word = |k: &Token, w: &str| k.kind == Kind::Word && k.text(src).eq_ignore_ascii_case(w);
    for (i, k) in t.iter().enumerate() {
        let line = lines.of(k.start as usize);
        let mut add = |from: usize, to: usize| {
            if to > from {
                out.push((from, to));
            }
        };
        match k.kind {
            Kind::Comment => {
                let text = k.text(src);
                let mark = text.trim_start_matches('-').trim_start().to_ascii_lowercase();
                if text.starts_with("--") && mark.starts_with("#region") {
                    regions.push(line);
                } else if text.starts_with("--") && mark.starts_with("#endregion") {
                    regions.pop().into_iter().for_each(|from| add(from, line));
                } else {
                    add(line, line + text.matches('\n').count());
                }
            }
            Kind::Open => brackets.push(line),
            Kind::Close => brackets.pop().into_iter().for_each(|from| add(from, line)),
            // Nothing goes on past the end of a batch.
            Kind::Go => {
                blocks.clear();
                brackets.clear();
                cases = 0;
            }
            Kind::Word if i > 0 && t[i - 1].kind == Kind::Dot => {}
            Kind::Word if word(k, "CASE") => cases += 1,
            Kind::Word if word(k, "BEGIN") => {
                let next = t[i + 1..].iter().find(|n| n.kind != Kind::Comment);
                let transaction = ["TRAN", "TRANSACTION", "DISTRIBUTED", "DIALOG", "CONVERSATION"];
                if !next.is_some_and(|n| transaction.iter().any(|w| word(n, w))) {
                    blocks.push(line);
                }
            }
            Kind::Word if word(k, "END") => {
                if cases > 0 {
                    cases -= 1;
                } else {
                    blocks.pop().into_iter().for_each(|from| add(from, line));
                }
            }
            _ => {}
        }
    }
    // The longest one of each line.
    out.sort_by_key(|f| (f.0, std::cmp::Reverse(f.1)));
    out.dedup_by_key(|f| f.0);
    out
}

/// Counts lines on the way through a text.
struct Lines<'a> {
    src: &'a str,
    at: usize,
    line: usize,
}

impl Lines<'_> {
    fn of(&mut self, at: usize) -> usize {
        self.line += self.src.as_bytes()[self.at..at].iter().filter(|b| **b == b'\n').count();
        self.at = at;
        self.line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_brackets_and_comments_fold() {
        let sql = "CREATE PROC p AS\nBEGIN\n  BEGIN TRY\n    SELECT CASE WHEN 1 = 1\n      THEN 2 END\n  END TRY\n  BEGIN CATCH THROW END CATCH\nEND\nGO\n/* a\nb */\nSELECT (\n 1\n)";
        assert_eq!(folds(sql), [(1, 7), (2, 5), (9, 10), (11, 13)]);
        assert_eq!(folds("BEGIN TRAN\nSELECT 1\nCOMMIT\nEND"), []);
        assert_eq!(folds("--#region Tables\nSELECT 1\n-- #endregion"), [(0, 2)]);
        // Unfinished parts end with their batch.
        assert_eq!(folds("BEGIN\nSELECT (1\nGO\nSELECT 1)\nEND"), []);
        assert_eq!(folds("IF 1 = 1 BEGIN SELECT (\n1) END"), [(0, 1)]);
        assert_eq!(folds(""), []);
    }
}
