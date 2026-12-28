//! What is different between the objects of two databases.
//!
//! Each object is written down as a script in both, and the scripts are compared.
//! They leave out names that a server made up, so a table is the same as its copy.

use crate::catalog::{Catalog, Kind, Object};
use crate::generate::{Generate, Progress};
use crate::script::How;
use crate::server::Server;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use tds::Error;

/// A database on a server.
#[derive(Clone)]
pub struct Place {
    pub server: Arc<Server>,
    pub database: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Differs {
    /// Only the first database has it.
    OnlyFirst,
    OnlySecond,
    Changed,
}

/// An object that is not the same on both sides.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Difference {
    pub how: Differs,
    /// As the first database has it, or the second if only that does.
    pub object: Object,
    /// Its script in each, empty where it is not.
    pub first: String,
    pub second: String,
}

#[derive(Clone, Debug, Default)]
pub struct Schemas {
    pub differences: Vec<Difference>,
    pub same: usize,
    /// One of the logins may not see every definition, so something may be missing.
    pub complete: bool,
    first: Arc<Catalog>,
}

/// What is compared by itself. A trigger of a table comes with its table.
const KINDS: [Kind; 10] = [
    Kind::Table,
    Kind::View,
    Kind::Procedure,
    Kind::ScalarFunction,
    Kind::TableFunction,
    Kind::DatabaseTrigger,
    Kind::TableType,
    Kind::Type,
    Kind::Sequence,
    Kind::Synonym,
];

/// Whatever their case, as in most databases.
fn key(o: &Object) -> (Kind, String) {
    (o.kind, o.title().to_lowercase())
}

type Pair = (Option<Object>, Option<Object>);

/// Finds the counterpart of each. In some databases `item` and `Item` are two things,
/// so the very same name comes first, and only what is left may be written in another
/// way.
fn pair(first: Vec<Object>, second: Vec<Object>) -> Vec<Pair> {
    let mut exact: HashMap<(Kind, String), Object> = second.into_iter().map(|o| ((o.kind, o.title()), o)).collect();
    let mut out: Vec<Pair> = first
        .into_iter()
        .map(|o| {
            let other = exact.remove(&(o.kind, o.title()));
            (Some(o), other)
        })
        .collect();
    let mut left: HashMap<(Kind, String), Vec<Object>> = HashMap::new();
    let mut rest: Vec<Object> = exact.into_values().collect();
    // Backwards, because they are taken from the end.
    rest.sort_by_key(|o| std::cmp::Reverse(o.title()));
    rest.into_iter().for_each(|o| left.entry(key(&o)).or_default().push(o));
    for (o, other) in out.iter_mut().filter(|p| p.1.is_none()) {
        *other = o.as_ref().and_then(|o| left.get_mut(&key(o))?.pop());
    }
    out.extend(left.into_values().flatten().map(|o| (None, Some(o))));
    out
}

/// `None` when it was stopped.
pub async fn compare_schemas(first: &Place, second: &Place, progress: &Progress) -> Result<Option<Schemas>, Error> {
    let (a, b) =
        tokio::try_join!(Box::pin(first.server.catalog(&first.database, None)), Box::pin(second.server.catalog(&second.database, None)))?;
    let (a, b) = (Arc::new(a), b);
    let wanted = |c: &Catalog| c.objects().iter().filter(|o| KINDS.contains(&o.kind)).cloned().collect::<Vec<_>>();
    let mut pairs = pair(wanted(&a), wanted(&b));
    pairs.sort_by_cached_key(|(x, y)| x.as_ref().or(y.as_ref()).map(|o| (key(o), o.title())));
    progress.total.store(pairs.len(), Relaxed);

    // Several at a time, each with connections of its own to both sides.
    let next = AtomicUsize::new(0);
    let worker = async || {
        let own = |p: &Place| Place { server: Server::new(p.server.options().clone(), None), database: p.database.clone() };
        let (first, second) = (own(first), own(second));
        let mut texts = vec![];
        while !progress.stop.load(Relaxed) {
            let i = next.fetch_add(1, Relaxed);
            let Some((x, y)) = pairs.get(i) else { break };
            // Boxed, because all of these together are too large for the stack of a thread.
            let (s, t) = tokio::try_join!(Box::pin(text(&first, x.as_ref())), Box::pin(text(&second, y.as_ref())))?;
            progress.done.fetch_add(1, Relaxed);
            // What is the same is not needed any more, and may be a lot.
            let equal = x.is_some() && y.is_some() && same(&s, &t);
            texts.push((i, if equal { None } else { Some((s, t)) }));
        }
        Ok::<_, Error>(texts)
    };
    let (w1, w2, w3, w4) = tokio::try_join!(Box::pin(worker()), Box::pin(worker()), Box::pin(worker()), Box::pin(worker()))?;
    if progress.stop.load(Relaxed) {
        return Ok(None);
    }
    let mut texts = [w1, w2, w3, w4].concat();
    texts.sort_unstable_by_key(|t| t.0);

    let mut out = Schemas { complete: a.complete && b.complete, first: a, ..Default::default() };
    for ((x, y), (_, texts)) in pairs.into_iter().zip(texts) {
        let Some((s, t)) = texts else {
            out.same += 1;
            continue;
        };
        let how = match (&x, &y) {
            (Some(_), None) => Differs::OnlyFirst,
            (None, _) => Differs::OnlySecond,
            _ => Differs::Changed,
        };
        let Some(object) = x.or(y) else { continue };
        out.differences.push(Difference { how, object, first: s, second: t });
    }
    Ok(Some(out))
}

async fn text(p: &Place, o: Option<&Object>) -> Result<String, Error> {
    let Some(o) = o else { return Ok(String::new()) };
    p.server.script_alone(&p.database, o).await
}

fn without_use(script: &str) -> &str {
    let rest = script.strip_prefix("USE ").and_then(|s| s.split_once("\nGO\n"));
    rest.map_or(script, |r| r.1)
}

/// Line ends and blanks at the end of a line are no difference.
fn same(a: &str, b: &str) -> bool {
    let lines = |t: &'_ str| t.lines().map(str::trim_end).filter(|l| !l.is_empty()).map(str::to_string).collect::<Vec<_>>();
    a == b || lines(a) == lines(b)
}

impl Schemas {
    /// A script that brings the second database nearer to the first: it makes what is
    /// missing and replaces what has a text of its own, such as views and procedures.
    /// What could lose data is only named.
    pub async fn script(&self, first: &Place, second: &Place) -> Result<String, Error> {
        let mut out = format!(
            "-- Brings {} on {} nearer to {} on {}.\n-- Read it before you run it. Nothing in it removes anything.\n\nUSE {};\nGO\n",
            line(&second.database),
            line(&second.server.options().server),
            line(&first.database),
            line(&first.server.options().server),
            crate::quote(&second.database)
        );
        let mut missing: Vec<Object> = self.differences.iter().filter(|d| d.how == Differs::OnlyFirst).map(|d| d.object.clone()).collect();
        // Those of the tables come after everything they may need.
        let triggers = self
            .first
            .objects()
            .iter()
            .filter(|t| t.kind == Kind::Trigger && missing.iter().any(|o| o.id == t.parent && o.kind != Kind::Type));
        let triggers: Vec<Object> = triggers.cloned().collect();
        missing.extend(triggers);
        if !missing.is_empty() {
            let mut text = vec![];
            // In an order in which they can be made.
            let progress = Progress::default();
            Box::pin(first.server.generate(&first.database, &self.first, &missing, Generate::default(), &mut text, &progress)).await?;
            out += "\n-- What is missing\n";
            out += without_use(String::from_utf8_lossy(&text).trim_start_matches('\u{feff}'));
        }
        let changed =
            |module: bool| self.differences.iter().filter(move |d| d.how == Differs::Changed && d.object.kind.is_module() == module);
        if changed(true).next().is_some() {
            out += "\n-- What has changed\n";
        }
        for d in changed(true) {
            out += without_use(&Box::pin(first.server.script(&first.database, &d.object, How::Alter)).await?);
        }
        let mut notes = vec![];
        notes.extend(changed(false).map(|d| {
            format!("-- The {} {} is different. Change it with the designer or by hand.", d.object.kind.name(), line(&d.object.title()))
        }));
        let gone = self.differences.iter().filter(|d| d.how == Differs::OnlySecond);
        notes.extend(gone.map(|d| format!("-- Only here, and left alone: the {} {}", d.object.kind.name(), line(&d.object.title()))));
        if !notes.is_empty() {
            out += &format!("\n-- What this script does not do\n{}\n", notes.join("\n"));
        }
        Ok(out)
    }
}

/// A name for a comment, which ends with the line.
fn line(name: &str) -> String {
    name.replace(['\r', '\n'], " ")
}

/// A line of two texts beside each other.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Beside {
    pub first: Option<String>,
    pub second: Option<String>,
    pub same: bool,
}

/// Puts two texts beside each other so that equal lines stand on the same height.
pub fn beside(a: &str, b: &str) -> Vec<Beside> {
    let (x, y): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let equal = |i: usize, j: usize| x[i].trim_end() == y[j].trim_end();
    let mut start = 0;
    while start < x.len().min(y.len()) && equal(start, start) {
        start += 1;
    }
    let mut end = 0;
    while end < x.len().min(y.len()) - start && equal(x.len() - 1 - end, y.len() - 1 - end) {
        end += 1;
    }
    let (n, m) = (x.len() - start - end, y.len() - start - end);
    let mut out: Vec<Beside> = vec![];
    let both = |i: usize, j: usize| Beside { first: Some(x[i].into()), second: Some(y[j].into()), same: true };
    out.extend((0..start).map(|i| both(i, i)));
    // Lines that differ stand beside each other as far as they go.
    let mut open: (Vec<String>, Vec<String>) = (vec![], vec![]);
    let flush = |open: &mut (Vec<String>, Vec<String>), out: &mut Vec<Beside>| {
        let (l, r) = (std::mem::take(&mut open.0), std::mem::take(&mut open.1));
        for i in 0..l.len().max(r.len()) {
            out.push(Beside { first: l.get(i).cloned(), second: r.get(i).cloned(), same: false });
        }
    };
    // The longest list of common lines. For very long texts that would take too much
    // memory, and then the middle is simply different.
    const LARGEST: usize = 16_000_000;
    if n * m <= LARGEST {
        let mut best = vec![0u32; (n + 1) * (m + 1)];
        let at = |i: usize, j: usize| i * (m + 1) + j;
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                best[at(i, j)] =
                    if equal(start + i, start + j) { best[at(i + 1, j + 1)] + 1 } else { best[at(i + 1, j)].max(best[at(i, j + 1)]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if equal(start + i, start + j) {
                flush(&mut open, &mut out);
                out.push(both(start + i, start + j));
                (i, j) = (i + 1, j + 1);
            } else if best[at(i + 1, j)] >= best[at(i, j + 1)] {
                open.0.push(x[start + i].into());
                i += 1;
            } else {
                open.1.push(y[start + j].into());
                j += 1;
            }
        }
        open.0.extend((i..n).map(|i| x[start + i].to_string()));
        open.1.extend((j..m).map(|j| y[start + j].to_string()));
    } else {
        open.0.extend((0..n).map(|i| x[start + i].to_string()));
        open.1.extend((0..m).map(|j| y[start + j].to_string()));
    }
    flush(&mut open, &mut out);
    out.extend((0..end).rev().map(|k| both(x.len() - 1 - k, y.len() - 1 - k)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(a: &str, b: &str) -> Vec<String> {
        let side = |s: &Option<String>| s.clone().unwrap_or("-".into());
        beside(a, b).iter().map(|l| format!("{}{}|{}", if l.same { "=" } else { "!" }, side(&l.first), side(&l.second))).collect()
    }

    #[test]
    fn equal_lines_stand_beside_each_other() {
        assert_eq!(show("a\nb\nc", "a\nb\nc"), ["=a|a", "=b|b", "=c|c"]);
        assert_eq!(show("a\nb\nc\nd", "a\nx\nc\ny\nd"), ["=a|a", "!b|x", "=c|c", "!-|y", "=d|d"]);
        assert_eq!(show("", "a\nb"), ["!-|a", "!-|b"]);
        assert_eq!(show("a\nb  ", "a"), ["=a|a", "!b  |-"]);
        assert_eq!(show("one\ntwo\nthree\nfour", "zero\ntwo\nfour\nfive"), ["!one|zero", "=two|two", "!three|-", "=four|four", "!-|five"]);
        assert_eq!(show("", ""), [""; 0]);
    }

    #[test]
    fn nothing_gets_lost_beside_each_other() {
        // Two long texts, near to each other and far from it.
        for step in [2, 7, 1000] {
            let a: Vec<String> = (0..3000).map(|i| format!("line {}", i % 97)).collect();
            let b: Vec<String> = (0..3000).filter(|i| i % step != 0).map(|i| format!("line {}", (i * 3) % 97)).collect();
            let all = beside(&a.join("\n"), &b.join("\n"));
            assert_eq!(all.iter().filter_map(|l| l.first.clone()).collect::<Vec<_>>(), a);
            assert_eq!(all.iter().filter_map(|l| l.second.clone()).collect::<Vec<_>>(), b);
            assert!(all.iter().all(|l| !l.same || l.first == l.second));
        }
        let long = "x\n".repeat(9000);
        assert_eq!(beside(&long, &"y\n".repeat(9000)).len(), 9000);
    }

    #[test]
    fn the_name_of_the_database_is_no_difference() {
        assert_eq!(without_use("USE [a]\nGO\nCREATE TABLE x\nGO\n"), "CREATE TABLE x\nGO\n");
        assert_eq!(without_use("CREATE TABLE x"), "CREATE TABLE x");
        assert!(same("a  \r\nb\n\n", "a\nb") && !same("a", "b"));
    }
}
