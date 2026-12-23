//! Changes that were made in the grid and not sent yet.

use results::ResultSet;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// New values by column. `None` is NULL, and a column that is missing keeps its
/// value, or gets its default in a new row.
pub type Values = BTreeMap<usize, Option<String>>;

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Changes {
    /// By the row in the result set.
    pub updated: BTreeMap<u64, Values>,
    pub deleted: BTreeSet<u64>,
    pub added: Vec<Values>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.updated.is_empty() && self.deleted.is_empty() && self.added.is_empty()
    }

    /// How many rows will be changed, added and deleted.
    pub fn counts(&self) -> (usize, usize, usize) {
        (self.updated.keys().filter(|r| !self.deleted.contains(r)).count(), self.added.len(), self.deleted.len())
    }

    /// Sets a cell of a row that exists. The value it had is no change.
    pub fn set(&mut self, row: u64, column: usize, value: Option<String>, original: &Option<String>) {
        let values = self.updated.entry(row).or_default();
        if value == *original {
            values.remove(&column);
        } else {
            values.insert(column, value);
        }
        if values.is_empty() {
            self.updated.remove(&row);
        }
    }

    /// Carries the changes over to a newer copy of the rows, found by their
    /// key. Also says how many are lost because their row is not there.
    pub fn moved(&self, from: &ResultSet, to: &ResultSet, key: &[usize]) -> (Self, usize) {
        let name = |s: &ResultSet, r: u64| key.iter().map(|c| s.full_text(r, *c).ok().flatten()).collect::<Vec<_>>();
        let places: HashMap<_, u64> = (0..to.rows()).map(|r| (name(to, r), r)).collect();
        let (mut out, mut lost) = (Self { added: self.added.clone(), ..Self::default() }, 0);
        for (row, values) in &self.updated {
            let Some(new) = places.get(&name(from, *row)) else {
                lost += usize::from(!self.deleted.contains(row));
                continue;
            };
            for (c, v) in values {
                out.set(*new, *c, v.clone(), &to.full_text(*new, *c).ok().flatten());
            }
        }
        for row in &self.deleted {
            match places.get(&name(from, *row)) {
                Some(new) => {
                    out.deleted.insert(*new);
                }
                None => lost += 1,
            }
        }
        (out, lost)
    }
}
