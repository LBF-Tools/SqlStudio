//! Catalog query results by column name.

use results::{Cell, ResultSet};
use std::cell::RefCell;
use std::sync::Arc;
use tds::{Cancel, Connection, Error, Event};

/// One result set of a catalog query.
pub(crate) struct Table {
    set: Arc<ResultSet>,
    buffer: RefCell<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct Row<'a> {
    table: &'a Table,
    row: u64,
}

impl Table {
    pub fn rows(&self) -> impl Iterator<Item = Row<'_>> {
        (0..self.set.rows()).map(|row| Row { table: self, row })
    }

    pub fn first(&self) -> Option<Row<'_>> {
        self.rows().next()
    }

    fn column(&self, name: &str) -> usize {
        // Our own queries name every column, so this is a mistake in them.
        self.set.columns().iter().position(|c| c.name == name).unwrap_or_else(|| panic!("the query has no column {name}"))
    }
}

impl<'a> Row<'a> {
    /// Calls `f` with the text, or returns `None` for NULL.
    pub fn with<T>(self, name: &str, f: impl FnOnce(&str) -> T) -> Option<T> {
        self.with_column(self.table.column(name), f)
    }

    /// Faster than by name, for results with many thousands of rows.
    pub fn with_column<T>(self, column: usize, f: impl FnOnce(&str) -> T) -> Option<T> {
        // Taken out, because `f` may read another column.
        let mut b = self.table.buffer.take();
        let answer = match self.table.set.text(self.row, column, usize::MAX, &mut b) {
            Cell::Value => Some(f(&b)),
            // Definitions of procedures can be long.
            Cell::Cut(_) => self.table.set.full_text(self.row, column).ok().flatten().map(|t| f(&t)),
            Cell::Null | Cell::Unreadable => None,
        };
        self.table.buffer.replace(b);
        answer
    }

    pub fn text(self, name: &str) -> String {
        self.with(name, str::to_string).unwrap_or_default()
    }

    pub fn maybe(self, name: &str) -> Option<String> {
        self.with(name, str::to_string)
    }

    pub fn number(self, name: &str) -> i64 {
        self.with(name, |t| t.parse().ok()).flatten().unwrap_or(0)
    }

    pub fn flag(self, name: &str) -> bool {
        self.number(name) != 0
    }
}

/// Runs our own SQL and returns its result sets in order.
pub(crate) async fn query(c: &mut Connection, sql: &str) -> Result<Vec<Table>, Error> {
    let events = c.run_quietly(sql, &Cancel::default()).await?;
    let tables = events.into_iter().filter_map(|e| if let Event::Results(set) = e { Some(set) } else { None });
    Ok(tables.map(|set| Table { set, buffer: RefCell::default() }).collect())
}

/// `[name]`, with closing brackets doubled.
pub fn quote(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// `N'text'`
pub fn text_literal(text: &str) -> String {
    format!("N'{}'", text.replace('\'', "''"))
}
