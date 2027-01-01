//! Finds syntax errors while a script is being written, by asking the server.
//!
//! With `SET PARSEONLY ON` it reads a batch and runs nothing. A connection of
//! its own does this, so a running query is never in the way.

use crate::server::Server;
use std::ops::Range;
use tds::{Cancel, Error, Message};
use tsql::{Kind, batches, lex};

/// Something the server does not understand.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Mistake {
    /// Where it is, in bytes of the script.
    pub range: Range<usize>,
    pub text: String,
}

/// Larger scripts are not checked while typing. F5 finds their errors.
const LARGEST: usize = 1 << 20;

/// "Database 'x' does not exist."
const NO_SUCH_DATABASE: u32 = 911;

/// Whether the script makes or restores a database before this place.
fn makes_database(script: &str, tokens: &[tsql::Token], before: usize) -> bool {
    let words: Vec<&str> = tokens.iter().filter(|t| t.kind == Kind::Word && (t.start as usize) < before).map(|t| t.text(script)).collect();
    let makes = |w: &[&str]| w[1].eq_ignore_ascii_case("DATABASE") && ["CREATE", "RESTORE"].iter().any(|m| w[0].eq_ignore_ascii_case(m));
    words.windows(2).any(makes)
}

impl Server {
    /// The syntax errors in a script. Runs nothing.
    ///
    /// # Errors
    /// When the server cannot be asked.
    pub async fn check(&self, database: &str, script: &str) -> Result<Vec<Mistake>, Error> {
        let tokens = lex(script);
        // A script that turns the setting off would run from there on. It takes
        // effect wherever it stands, so not even one batch may be sent.
        let sets_it = |t: &tsql::Token| {
            let w = t.text(script);
            t.kind == Kind::Word && (w.eq_ignore_ascii_case("PARSEONLY") || w.eq_ignore_ascii_case("NOEXEC"))
        };
        if script.len() > LARGEST || tokens.iter().any(sets_it) {
            return Ok(vec![]);
        }
        let mut lease = self.lease_to_check(database).await?;
        let c = lease.connection()?;
        let cancel = Cancel::default();
        // Every time, because the connection may be new.
        c.run_quietly("SET PARSEONLY ON", &cancel).await?;
        let mut out = vec![];
        for b in batches(script, &tokens) {
            let sql = &script[b.text.clone()];
            // One for each batch: what follows the first is often only its echo.
            match c.run_quietly(sql, &cancel).await {
                Err(Error::Server(m)) => {
                    // It looks for the database of a `USE` even now. One that this script
                    // makes before cannot be there yet.
                    let new = makes_database(script, &tokens, b.text.start);
                    let real = m.into_iter().filter(|m| !(new && m.number == NO_SUCH_DATABASE));
                    out.extend(real.map(|m| Mistake { range: place(script, &b.text, &m), text: m.text }));
                }
                other => drop(other?),
            }
        }
        Ok(out)
    }
}

/// The server names a line and usually a word on it.
fn place(script: &str, batch: &Range<usize>, m: &Message) -> Range<usize> {
    let text = &script[batch.clone()];
    let line = usize::try_from(m.line.unwrap_or(1)).unwrap_or(1).max(1) - 1;
    let start = if line == 0 { 0 } else { text.match_indices('\n').nth(line - 1).map_or(text.len(), |n| n.0 + 1) };
    let end = text[start..].find('\n').map_or(text.len(), |n| start + n);
    let shown = text[start..end].trim();
    let from = start + text[start..end].len() - text[start..end].trim_start().len();
    // `Incorrect syntax near 'x'.`, `near the keyword 'FROM'.` and
    // `Must declare the scalar variable "@x".`
    let after = |mark: &str, quote: char| m.text.split_once(mark)?.1.split_once(quote)?.1.split_once(quote).map(|t| t.0);
    let word = after("near ", '\'').or_else(|| after("variable ", '"'));
    if let Some(w) = word.filter(|w| !w.is_empty()) {
        let found = lex(&text[start..end]).into_iter().find(|t| {
            let t = t.text(&text[start..end]);
            t == w || t.trim_matches(['[', ']', '"', '\'']) == w
        });
        if let Some(t) = found {
            return batch.start + start + t.start as usize..batch.start + start + t.end as usize;
        }
    }
    let at = batch.start + from;
    // An empty line has nothing to underline, so the text before it is.
    if shown.is_empty() {
        let before = script[..at].trim_end().len();
        let word = script[..before].rfind(char::is_whitespace).map_or(0, |i| i + 1);
        return word..before;
    }
    at..at + shown.len()
}
