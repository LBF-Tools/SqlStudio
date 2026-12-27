//! Queries that were run, newest last, one JSON object per line.

use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// Seconds since 1970.
    pub time: u64,
    pub server: String,
    pub database: String,
    pub milliseconds: u64,
    pub rows: Option<u64>,
    /// "completed", "errors", "cancelled" or "lost".
    pub outcome: String,
    pub sql: String,
}

/// Several windows may append at once, so every write is one whole line.
#[derive(Debug)]
pub struct History {
    path: PathBuf,
    entries: Vec<Entry>,
}

/// A script longer than this is data, not a query to come back to.
const LONGEST: usize = 256 << 10;

impl History {
    /// Reads the history and drops the oldest entries over the limits. Lines
    /// that cannot be read are skipped, since one bad line must not hide the rest.
    pub fn open(path: &Path, most_entries: usize, most_bytes: u64) -> io::Result<Self> {
        let mut entries = vec![];
        let mut size = 0;
        match File::open(path) {
            Ok(f) => {
                size = f.metadata()?.len();
                for line in BufReader::new(f).split(b'\n') {
                    entries.extend(serde_json::from_slice::<Entry>(&line?).ok());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let mut h = Self { path: path.into(), entries };
        // Some slack, so that the file is not rewritten on every start.
        if h.entries.len() > most_entries + most_entries / 10 || size > most_bytes + most_bytes / 10 {
            let (mut keep, mut bytes) = (0, 0);
            for e in h.entries.iter().rev().take(most_entries) {
                bytes += e.sql.len() as u64 + 200;
                if bytes > most_bytes {
                    break;
                }
                keep += 1;
            }
            h.entries.drain(..h.entries.len() - keep);
            h.rewrite()?;
        }
        Ok(h)
    }

    /// Records a query. Passwords in it are replaced first.
    pub fn add(&mut self, mut e: Entry) -> io::Result<()> {
        if e.sql.len() > LONGEST {
            let end = e.sql.floor_char_boundary(LONGEST);
            e.sql = tsql::redact(&e.sql);
            e.sql.truncate(e.sql.floor_char_boundary(end.min(e.sql.len())));
            e.sql.push_str("\n-- (The rest is not kept in the history.)");
        } else {
            e.sql = tsql::redact(&e.sql);
        }
        let mut line = serde_json::to_vec(&e)?;
        line.push(b'\n');
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        OpenOptions::new().create(true).append(true).open(&self.path)?.write_all(&line)?;
        self.entries.push(e);
        Ok(())
    }

    /// The newest entries whose text, server or database contain every word,
    /// newest first and without repeats.
    pub fn search(&self, words: &str, most: usize) -> Vec<Entry> {
        let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
        let mut seen = std::collections::HashSet::new();
        let found = self.entries.iter().rev().filter(|e| {
            let all = if words.is_empty() { String::new() } else { format!("{}\n{}\n{}", e.sql, e.server, e.database).to_lowercase() };
            words.iter().all(|w| all.contains(w))
        });
        found.filter(|e| seen.insert((&e.sql, &e.server, &e.database))).take(most).cloned().collect()
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.entries.clear();
        self.rewrite()
    }

    fn rewrite(&self) -> io::Result<()> {
        let mut all = vec![];
        for e in &self.entries {
            serde_json::to_writer(&mut all, e)?;
            all.push(b'\n');
        }
        profiles::write_safely(&self.path, &all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Temp;

    fn entry(sql: &str) -> Entry {
        Entry { server: "SQL01".into(), database: "Shop".into(), sql: sql.into(), ..Default::default() }
    }
    fn found(h: &History, words: &str) -> Vec<String> {
        h.search(words, 10).into_iter().map(|e| e.sql).collect()
    }

    #[test]
    fn finds_what_was_run_even_after_a_bad_line() {
        let t = Temp::new("history");
        let path = t.0.join("history.jsonl");
        let mut h = History::open(&path, 100, 1 << 20).unwrap();
        for s in ["SELECT * FROM Orders", "SELECT 2\r\nFROM Users", "SELECT * FROM Orders"] {
            h.add(entry(s)).unwrap();
        }
        OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"time\": 1, \"sq\n").unwrap();
        h.add(entry("CREATE LOGIN a WITH PASSWORD = 'pa55'")).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("pa55"));
        let h = History::open(&path, 100, 1 << 20).unwrap();
        assert_eq!(found(&h, ""), ["CREATE LOGIN a WITH PASSWORD = '***'", "SELECT * FROM Orders", "SELECT 2\r\nFROM Users"]);
        assert_eq!(found(&h, "users select shop"), ["SELECT 2\r\nFROM Users"]);
        assert_eq!(found(&h, "nothing"), [""; 0]);
    }

    #[test]
    fn old_entries_go_first() {
        let t = Temp::new("limits");
        let path = t.0.join("history.jsonl");
        let mut h = History::open(&path, 10, 1 << 20).unwrap();
        for i in 0..20 {
            h.add(entry(&format!("SELECT {i}"))).unwrap();
        }
        let h = History::open(&path, 10, 1 << 20).unwrap();
        assert_eq!(h.entries.len(), 10);
        assert_eq!(found(&h, "")[0], "SELECT 19");
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 10);
        assert_eq!(History::open(&path, 10, 900).unwrap().entries.len(), 4);
    }

    #[test]
    fn huge_scripts_are_shortened() {
        let t = Temp::new("huge");
        let mut h = History::open(&t.0.join("h.jsonl"), 10, 1 << 30).unwrap();
        h.add(entry(&"é".repeat(LONGEST))).unwrap();
        let kept = &h.search("", 1)[0].sql;
        assert!(kept.len() < LONGEST + 100 && kept.ends_with("in the history.)"));
        h.clear().unwrap();
        assert!(h.search("", 1).is_empty());
    }
}
