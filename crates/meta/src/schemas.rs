//! What is different between the objects of two databases.
//!
//! Each object is written down as a script in both, and the scripts are compared.
//! They leave out names that a server made up, so a table is the same as its copy.

use crate::catalog::{Catalog, Kind, Object};
use crate::generate::{Generate, Instead, Progress, is_made};
use crate::server::Server;
use std::collections::{HashMap, HashSet};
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
    /// Its number in the second database, when both have it.
    other: Option<i32>,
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
    let (made_a, made_b) = tokio::try_join!(first.server.made_by_ledger(&first.database), second.server.made_by_ledger(&second.database))?;
    let wanted = |c: &Catalog, made: &HashSet<i32>| {
        let ours = c.objects().iter().filter(|o| KINDS.contains(&o.kind) && !is_made(made, o));
        ours.cloned().collect::<Vec<_>>()
    };
    let mut pairs = pair(wanted(&a, &made_a), wanted(&b, &made_b));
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
        let other = x.as_ref().and(y.as_ref()).map(|o| o.id);
        let Some(object) = x.or(y) else { continue };
        out.differences.push(Difference { how, object, other, first: s, second: t });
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
    /// missing, replaces what has a text of its own, such as views and procedures, and
    /// changes tables in place. What could lose data is only named.
    pub async fn script(&self, first: &Place, second: &Place) -> Result<String, Error> {
        let mut out = format!(
            "-- Brings {} on {} nearer to {} on {}.\n\
             -- Read it before you run it. Nothing in it deletes a table, a column or a row. What the\n\
             -- changes would do to the rows was looked at when this was written, not when it runs.\n\
             -- Each part is done as a whole or not at all, so compare again afterwards.\n\nUSE {};\nGO\n",
            line(&second.database),
            line(&second.server.options().server),
            line(&first.database),
            line(&first.server.options().server),
            crate::quote(&second.database)
        );
        let of = |how: Differs| self.differences.iter().filter(move |d| d.how == how);
        let mut picked: Vec<Object> = of(Differs::OnlyFirst).map(|d| d.object.clone()).collect();
        // Those of the tables come after everything they may need.
        let triggers = self
            .first
            .objects()
            .iter()
            .filter(|t| t.kind == Kind::Trigger && picked.iter().any(|o| o.id == t.parent && o.kind != Kind::Type));
        let triggers: Vec<Object> = triggers.cloned().collect();
        picked.extend(triggers);

        let (mut instead, mut notes) = (HashMap::new(), vec![]);
        for d in of(Differs::Changed) {
            let name = format!("the {} {}", d.object.kind.name(), line(&d.object.title()));
            if d.object.kind == Kind::Table
                && let Some(id) = d.other
            {
                let left = Box::pin(self.table(first, second, &d.object, id, &mut picked, &mut instead)).await?;
                notes.extend(left.iter().map(|l| format!("-- In {name}: {}.", line(l))));
            } else if d.object.kind.is_module() {
                instead.insert(d.object.id, Instead::Alter);
                picked.push(d.object.clone());
            } else {
                notes.push(format!("-- Different, and left alone: {name}"));
            }
        }
        if !picked.is_empty() {
            let mut text = vec![];
            // In an order in which they can be made.
            let progress = Progress::default();
            let all =
                first.server.generate_with(&first.database, &self.first, &picked, Generate::default(), &instead, &mut text, &progress);
            Box::pin(all).await?;
            out += "\n";
            out += without_use(String::from_utf8_lossy(&text).trim_start_matches('\u{feff}'));
        }
        if out.contains("\nSET LOCK_TIMEOUT 10000;\n") {
            // Whatever is run in the same tab later should not be surprised.
            out += "\nSET XACT_ABORT OFF;\nSET LOCK_TIMEOUT -1;\nGO\n";
        }
        notes.extend(
            of(Differs::OnlySecond)
                .map(|d| format!("-- Only here, and left alone: the {} {}", d.object.kind.name(), line(&d.object.title()))),
        );
        if !notes.is_empty() {
            out += &format!("\n-- What this script does not do\n{}\n", notes.join("\n"));
        }
        Ok(out)
    }

    /// Adds what a table and its triggers need. Returns what stays different.
    async fn table(
        &self,
        first: &Place,
        second: &Place,
        o: &Object,
        id: i32,
        picked: &mut Vec<Object>,
        instead: &mut HashMap<i32, Instead>,
    ) -> Result<Vec<String>, Error> {
        let wanted = first.server.details(&first.database, o.id).await?;
        let mut nearer = second.server.nearer(&second.database, id, &wanted).await?;
        let had = second.server.details(&second.database, id).await?.triggers;
        let trigger = |of: &Object, t: &crate::Trigger| Object {
            id: t.id,
            name: t.name.as_str().into(),
            kind: Kind::Trigger,
            parent: of.id,
            ..of.clone()
        };
        for t in &wanted.triggers {
            let new = trigger(o, t);
            if let Some(old) = had.iter().find(|h| h.name.to_lowercase() == t.name.to_lowercase()) {
                let there = trigger(&Object { id, ..o.clone() }, old);
                if old.disabled && !t.disabled {
                    nearer.left.push(format!("the trigger {} is switched off here", t.name));
                }
                let (a, b) = (first.server.script_alone(&first.database, &new), second.server.script_alone(&second.database, &there));
                let (a, b) = tokio::try_join!(Box::pin(a), Box::pin(b))?;
                if same(&a, &b) || old.disabled && !t.disabled && same(&a, b.split("\nDISABLE TRIGGER").next().unwrap_or("")) {
                    continue;
                }
                instead.insert(new.id, Instead::Alter);
            }
            picked.push(new);
        }
        let gone = had.iter().filter(|h| !wanted.triggers.iter().any(|t| t.name.to_lowercase() == h.name.to_lowercase()));
        nearer.left.extend(gone.map(|t| format!("the trigger {} is only here", t.name)));
        if nearer.left.is_empty()
            && nearer.now.is_empty()
            && nearer.keys.is_empty()
            && !picked.iter().any(|p| p.parent == o.id && p.kind == Kind::Trigger)
        {
            nearer.left.push("something small is different, and this script does not know how to change it".into());
        }
        picked.push(o.clone());
        instead.insert(o.id, Instead::Table { now: nearer.now, keys: nearer.keys });
        Ok(nearer.left)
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
