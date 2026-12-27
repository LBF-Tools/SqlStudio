//! Reports about failures of the app itself. They stay on this computer.
//!
//! A report says where the program was, and nothing about what it was working
//! on: messages of failures can carry parts of a query or of a result, so
//! everything in quotes is left out.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};

/// Reports that are kept.
const KEPT: usize = 10;
/// The end of a file that nobody was told about yet.
const NEW: &str = ".new.txt";

/// The folder for them, below the one for the app's data.
pub fn folder(data: &Path) -> PathBuf {
    data.join("crashes")
}

/// Writes a report and removes the oldest ones.
///
/// # Errors
/// When the folder cannot be written to.
pub fn write(data: &Path, text: &str) -> io::Result<PathBuf> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let dir = folder(data);
    std::fs::create_dir_all(&dir)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    // One failure can lead to many. The first ones tell the most.
    let n = COUNT.fetch_add(1, Relaxed);
    if n as usize >= KEPT {
        return Err(io::Error::other("enough reports"));
    }
    let path = dir.join(format!("{now}-{}-{n}{NEW}", std::process::id()));
    std::fs::write(&path, text)?;
    let mut all = list(&dir);
    all.sort();
    for old in all.iter().rev().skip(KEPT) {
        let _ = std::fs::remove_file(old);
    }
    Ok(path)
}

fn list(dir: &Path) -> Vec<PathBuf> {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path());
    files.filter(|p| p.extension().is_some_and(|e| e == "txt")).collect()
}

/// Reports since the last time this was asked.
pub fn fresh(data: &Path) -> Vec<PathBuf> {
    let new = list(&folder(data)).into_iter().filter_map(|p| Some((p.to_str()?.strip_suffix(NEW)?.to_string(), p)));
    new.filter_map(|(name, p)| {
        let seen = PathBuf::from(format!("{name}.txt"));
        std::fs::rename(p, &seen).ok()?;
        Some(seen)
    })
    .collect()
}

/// A failure's message without anything in quotes.
pub fn scrub(message: &str) -> String {
    let mut out = String::new();
    let mut before = ' ';
    let mut chars = message.chars();
    while let Some(c) = chars.next() {
        // Not the one in "can't".
        if !matches!(c, '"' | '`' | '\'') || c == '\'' && before.is_alphanumeric() {
            out.push(c);
            before = c;
            continue;
        }
        out.push_str("[...]");
        let mut skip = false;
        // Without its end, everything up to the end of the message goes.
        for d in chars.by_ref() {
            if skip {
                skip = false;
            } else if d == '\\' {
                skip = true;
            } else if d == c {
                break;
            }
        }
        before = ']';
    }
    out.chars().take(1000).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_in_quotes_is_kept() {
        for (message, want) in [
            ("index out of bounds: the len is 3 but the index is 5", "index out of bounds: the len is 3 but the index is 5"),
            (
                "called `Result::unwrap()` on an `Err` value: Server(\"SELECT 'x' FROM \\\"T\\\" -- secret\")",
                "called [...] on an [...] value: Server([...])",
            ),
            (
                "byte index 5 is not a char boundary; it is inside 'é' (bytes 4..6) of `PWD=abc",
                "byte index 5 is not a char boundary; it is inside [...] (bytes 4..6) of [...]",
            ),
            ("it can't be: 'secret'", "it can't be: [...]"),
        ] {
            assert_eq!(scrub(message), want);
        }
    }

    #[test]
    fn reports_are_told_about_once() {
        let data = std::env::temp_dir().join(format!("crash-test-{}", std::process::id()));
        assert_eq!(fresh(&data), Vec::<PathBuf>::new());
        write(&data, "one").unwrap();
        write(&data, "two").unwrap();
        assert_eq!(fresh(&data).len(), 2);
        assert_eq!(fresh(&data).len(), 0);
        assert_eq!(list(&folder(&data)).len(), 2, "they are still there");
        for _ in 0..20 {
            let _ = write(&data, "more");
        }
        assert!(list(&folder(&data)).len() <= KEPT);
        std::fs::remove_dir_all(data).unwrap();
    }
}
