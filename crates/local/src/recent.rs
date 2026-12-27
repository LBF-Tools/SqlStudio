//! Files opened or saved lately, newest first.

use std::path::{Path, PathBuf};

const MOST: usize = 30;

#[derive(Debug)]
pub struct Recent {
    path: PathBuf,
    files: Vec<PathBuf>,
}

impl Recent {
    /// A list that cannot be read starts empty: it is only a convenience.
    pub fn load(path: &Path) -> Self {
        let files = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { path: path.into(), files }
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn add(&mut self, file: &Path) {
        self.files.retain(|f| f != file);
        self.files.insert(0, file.into());
        self.files.truncate(MOST);
        self.save();
    }

    pub fn remove(&mut self, file: &Path) {
        self.files.retain(|f| f != file);
        self.save();
    }

    fn save(&self) {
        if let Ok(b) = serde_json::to_vec_pretty(&self.files) {
            let _ = profiles::write_safely(&self.path, &b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_without_repeats() {
        let t = crate::Temp::new("recent");
        let path = t.0.join("recent.json");
        let mut r = Recent::load(&path);
        for f in ["a", "b", "a"] {
            r.add(Path::new(f));
        }
        assert_eq!(Recent::load(&path).files(), [PathBuf::from("a"), "b".into()]);
        (0..50).for_each(|i| r.add(Path::new(&i.to_string())));
        assert_eq!(Recent::load(&path).files().len(), MOST);
    }
}
