//! Open tabs and their unsaved text, kept so that a crash loses nothing.
//!
//! Each running window has its own folder with a locked file in it. A folder
//! whose lock is free belongs to a window that closed or crashed, and the next
//! window to start takes over its tabs.

use profiles::Profile;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    /// Unique within the window, and part of the text's file name.
    pub id: u64,
    pub title: String,
    pub path: Option<PathBuf>,
    /// The text differs from the file, or there is no file.
    pub edited: bool,
    /// Where to connect again. Holds no password.
    pub connection: Option<Profile>,
    pub caret: usize,
    pub active: bool,
    /// In a file of its own.
    #[serde(skip)]
    pub text: String,
}

#[derive(Debug)]
pub struct Drafts {
    dir: PathBuf,
    /// Held open while the window lives.
    _lock: File,
    /// Texts already on disk, by draft: length and hash.
    written: Vec<(u64, u64)>,
}

const LIST: &str = "tabs.json";
const LOCK: &str = "lock";

impl Drafts {
    /// Starts this window's folder and returns the tabs of windows that are gone.
    pub fn start(root: &Path) -> io::Result<(Self, Vec<Draft>)> {
        std::fs::create_dir_all(root)?;
        let mut left: Vec<PathBuf> = std::fs::read_dir(root)?.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.is_dir()).collect();
        left.sort();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let dir = root.join(format!("{:020}-{}", now.as_nanos(), std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let mut d = Self { _lock: lock(&dir)?, dir, written: vec![] };

        let (mut found, mut adopted) = (vec![], vec![]);
        for old in left {
            let Ok(held) = lock(&old) else { continue }; // its window is open
            if let Ok(tabs) = read(&old) {
                found.extend(tabs);
                adopted.push((old, held));
            }
            // A folder that cannot be read stays, for someone to look at.
        }
        for (i, t) in found.iter_mut().enumerate() {
            t.id = i as u64;
        }
        if !found.is_empty() {
            // Ours must be safe before the old ones go.
            d.save(&found)?;
        }
        for (old, held) in adopted {
            drop(held);
            let _ = std::fs::remove_dir_all(old);
        }
        Ok((d, found))
    }

    /// Writes what changed since the last call.
    pub fn save(&mut self, tabs: &[Draft]) -> io::Result<()> {
        for t in tabs.iter().filter(|t| t.edited) {
            let hash = hash(&t.text);
            if self.written.contains(&(t.id, hash)) {
                continue;
            }
            profiles::write_safely(&self.dir.join(name(t.id)), t.text.as_bytes())?;
            self.written.retain(|w| w.0 != t.id);
            self.written.push((t.id, hash));
        }
        profiles::write_safely(&self.dir.join(LIST), &serde_json::to_vec_pretty(tabs)?)?;
        // Only now is the text of closed or saved tabs no longer needed.
        let kept: HashSet<u64> = tabs.iter().filter(|t| t.edited).map(|t| t.id).collect();
        self.written.retain(|w| {
            if !kept.contains(&w.0) {
                let _ = std::fs::remove_file(self.dir.join(name(w.0)));
            }
            kept.contains(&w.0)
        });
        Ok(())
    }
}

fn name(id: u64) -> String {
    format!("{id}.sql")
}

fn hash(text: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Fails while another window holds it. Windows frees it even after a crash.
fn lock(dir: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(dir.join(LOCK))
}

fn read(dir: &Path) -> io::Result<Vec<Draft>> {
    let list = match std::fs::read(dir.join(LIST)) {
        Ok(b) => b,
        // Closed before it had any tabs.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut tabs: Vec<Draft> = serde_json::from_slice(&list)?;
    for t in tabs.iter_mut().filter(|t| t.edited) {
        t.text = String::from_utf8_lossy(&std::fs::read(dir.join(name(t.id)))?).into_owned();
    }
    Ok(tabs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Temp;

    fn draft(id: u64, text: &str) -> Draft {
        Draft { id, title: format!("Query {id}"), edited: true, text: text.into(), ..Default::default() }
    }
    fn texts(d: &[Draft]) -> Vec<&str> {
        d.iter().map(|d| d.text.as_str()).collect()
    }

    #[test]
    fn tabs_come_back_after_a_crash() {
        let t = Temp::new("crash");
        let (mut a, none) = Drafts::start(&t.0).unwrap();
        assert!(none.is_empty());
        let saved = Draft { path: Some("C:/x.sql".into()), edited: false, text: "not kept".into(), ..draft(7, "") };
        a.save(&[draft(3, "SELECT 'سلام'"), saved]).unwrap();
        a.save(&[draft(3, "SELECT 2"), draft(9, "")]).unwrap();
        a.save(&[draft(3, "SELECT 3"), Draft { path: Some("C:/x.sql".into()), edited: false, ..draft(7, "") }]).unwrap();
        drop(a); // as after a crash: nothing was tidied
        let (b, found) = Drafts::start(&t.0).unwrap();
        assert_eq!(texts(&found), ["SELECT 3", ""]);
        assert_eq!(found[1].path.as_deref(), Some(Path::new("C:/x.sql")));
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), 1, "the old folder is gone");
        drop(b);
        assert_eq!(texts(&Drafts::start(&t.0).unwrap().1), ["SELECT 3", ""], "kept even if the new window crashes at once");
    }

    #[test]
    fn open_windows_keep_their_own_tabs() {
        let t = Temp::new("windows");
        let (mut a, _) = Drafts::start(&t.0).unwrap();
        a.save(&[draft(1, "first")]).unwrap();
        let (mut b, found) = Drafts::start(&t.0).unwrap();
        assert!(found.is_empty());
        b.save(&[draft(1, "second")]).unwrap();
        drop((a, b));
        let (_c, found) = Drafts::start(&t.0).unwrap();
        assert_eq!(texts(&found), ["first", "second"]);
        assert_ne!(found[0].id, found[1].id);
    }

    #[test]
    fn a_damaged_folder_is_left_alone() {
        let t = Temp::new("damaged");
        let (mut a, _) = Drafts::start(&t.0).unwrap();
        a.save(&[draft(1, "text")]).unwrap();
        let dir = a.dir.clone();
        drop(a);
        std::fs::write(dir.join(LIST), "[{").unwrap();
        assert!(Drafts::start(&t.0).unwrap().1.is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("1.sql")).unwrap(), "text");
    }
}
