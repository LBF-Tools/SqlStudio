//! Settings in a JSON file that people can edit.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    /// Points, as in SSMS.
    pub editor_font_size: f32,
    pub editor_font: String,
    /// Show the panel with the objects of the connected servers.
    pub object_explorer: bool,
    /// Suggest names and keywords while typing. Ctrl+J asks for them anyway.
    pub suggest: bool,
    /// Underline what the server does not understand while typing.
    pub check_syntax: bool,
    /// Ask before UPDATE or DELETE without WHERE.
    pub warn_unsafe: bool,
    pub history: HistoryLimits,
    /// Shortcut to command, for example `"ctrl-enter": "run-statement"`.
    /// `null` turns a shortcut off.
    pub keys: BTreeMap<String, Option<String>>,
    /// Shortcut to SQL. `{name}` is the name at the caret as a quoted text, and
    /// `{selection}` is the selected text as it is.
    pub query_shortcuts: BTreeMap<String, Option<String>>,
    /// Word to SQL, inserted with Tab. `$1`, `$2` are places to fill in.
    /// `null` removes a built-in one.
    pub snippets: BTreeMap<String, Option<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    /// Black, white and strong colors. Also used when Windows has a contrast
    /// theme.
    Contrast,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryLimits {
    pub enabled: bool,
    pub entries: usize,
    pub megabytes: u64,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self { enabled: true, entries: 10_000, megabytes: 50 }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            editor_font_size: 10.5,
            editor_font: "Consolas".into(),
            object_explorer: true,
            suggest: true,
            check_syntax: true,
            warn_unsafe: true,
            history: HistoryLimits::default(),
            keys: BTreeMap::new(),
            query_shortcuts: BTreeMap::new(),
            snippets: BTreeMap::new(),
        }
    }
}

/// As in SSMS, except that names are quoted for you.
const QUERY_SHORTCUTS: &[(&str, &str)] =
    &[("alt-f1", "EXEC sp_help {name}"), ("ctrl-1", "EXEC sp_who {selection}"), ("ctrl-2", "EXEC sp_lock {selection}")];

const SNIPPETS: &[(&str, &str)] = &[
    ("ssf", "SELECT * FROM $1"),
    ("st1", "SELECT TOP (100) * FROM $1"),
    ("scf", "SELECT COUNT(*) FROM $1"),
    ("ii", "INSERT INTO $1 ($2)\nVALUES ($3)"),
    ("upd", "UPDATE $1\nSET $2\nWHERE $3"),
    ("dlf", "DELETE FROM $1\nWHERE $2"),
    ("ij", "INNER JOIN $1 ON $2"),
    ("lj", "LEFT JOIN $1 ON $2"),
    ("cte", "WITH $1 AS (\n    $2\n)\nSELECT * FROM $3"),
    ("btr", "BEGIN TRAN\n\n$1\n\n-- COMMIT\n-- ROLLBACK"),
    ("trc", "BEGIN TRY\n    $1\nEND TRY\nBEGIN CATCH\n    IF @@TRANCOUNT > 0 ROLLBACK;\n    THROW;\nEND CATCH"),
    ("tmp", "DROP TABLE IF EXISTS #$1;\nCREATE TABLE #$1 (\n    $2\n)"),
];

impl Settings {
    /// Built-in shortcuts with the user's changes applied.
    pub fn query_shortcuts(&self) -> BTreeMap<String, String> {
        merged(QUERY_SHORTCUTS, &self.query_shortcuts)
    }

    pub fn snippets(&self) -> BTreeMap<String, String> {
        merged(SNIPPETS, &self.snippets)
    }
}

fn merged(built_in: &[(&str, &str)], changes: &BTreeMap<String, Option<String>>) -> BTreeMap<String, String> {
    let mut all: BTreeMap<String, String> = built_in.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    for (k, v) in changes {
        match v {
            Some(v) => all.insert(k.clone(), v.clone()),
            None => all.remove(k),
        };
    }
    all
}

/// The settings file. A file that cannot be read is reported and never replaced.
#[derive(Debug)]
pub struct SettingsFile {
    pub path: PathBuf,
    pub settings: Settings,
    seen: Option<SystemTime>,
}

impl SettingsFile {
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let mut f = Self { path: path.into(), settings: Settings::default(), seen: None };
        let error = f.reload().err();
        (f, error)
    }

    /// Reads the file again if it changed. Returns whether it did.
    pub fn refresh(&mut self) -> Result<bool, String> {
        if modified(&self.path) == self.seen {
            return Ok(false);
        }
        self.reload().map(|()| true)
    }

    fn reload(&mut self) -> Result<(), String> {
        self.seen = modified(&self.path);
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.settings = Settings::default();
                return Ok(());
            }
            Err(e) => return Err(format!("The settings could not be read: {e}")),
        };
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        self.settings = serde_json::from_slice(bytes).map_err(|e| format!("The settings file has a mistake, so it is not used: {e}"))?;
        Ok(())
    }

    /// Changes one setting and leaves everything else in the file as it is.
    pub fn set(&mut self, key: &str, value: Value) -> Result<(), String> {
        let text = |e: &dyn std::fmt::Display| format!("The setting could not be saved: {e}");
        let mut all = self.object()?;
        all.insert(key.into(), value);
        let changed = serde_json::from_value(Value::Object(all.clone())).map_err(|e| text(&e))?;
        self.write(&all)?;
        self.settings = changed;
        Ok(())
    }

    /// Makes sure the file exists and lists every setting, so that it can be edited.
    pub fn write_all_settings(&mut self) -> Result<(), String> {
        let mut all = self.object()?;
        if let Ok(Value::Object(defaults)) = serde_json::to_value(&self.settings) {
            for (k, v) in defaults {
                all.entry(k).or_insert(v);
            }
        }
        self.write(&all)
    }

    fn object(&self) -> Result<Map<String, Value>, String> {
        match std::fs::read(&self.path) {
            Ok(b) => serde_json::from_slice(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b))
                .map_err(|e| format!("The settings file has a mistake, so it was not changed: {e}")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
            Err(e) => Err(format!("The settings could not be read: {e}")),
        }
    }

    fn write(&mut self, all: &Map<String, Value>) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(all).map_err(|e| e.to_string())?;
        profiles::write_safely(&self.path, &bytes).map_err(|e| format!("The setting could not be saved: {e}"))?;
        self.seen = modified(&self.path);
        Ok(())
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Temp;

    #[test]
    fn changing_one_setting_keeps_the_rest() {
        let t = Temp::new("settings");
        let path = t.0.join("settings.json");
        std::fs::write(&path, "\u{feff}{ \"mine\": 1, \"keys\": { \"ctrl-k\": null }, \"history\": { \"entries\": 5 } }").unwrap();
        let (mut f, error) = SettingsFile::load(&path);
        assert_eq!(error, None);
        assert_eq!((f.settings.history.entries, f.settings.history.enabled), (5, true));
        f.set("theme", "light".into()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"mine\": 1") && text.contains("\"ctrl-k\": null") && text.contains("\"theme\": \"light\""), "{text}");
        assert_eq!(f.refresh(), Ok(false), "our own change is not news");
        assert_eq!(SettingsFile::load(&path).0.settings.theme, Theme::Light);
    }

    #[test]
    fn a_mistake_is_reported_and_kept() {
        let t = Temp::new("mistake");
        let path = t.0.join("settings.json");
        std::fs::write(&path, "{ \"theme\": \"blue\" }").unwrap();
        let (mut f, error) = SettingsFile::load(&path);
        assert!(error.unwrap().contains("blue"));
        assert_eq!(f.settings, Settings::default());
        std::fs::write(&path, "{ oops").unwrap();
        assert!(f.set("theme", "light".into()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ oops");
    }

    #[test]
    fn built_in_lists_can_be_changed() {
        let s: Settings =
            serde_json::from_str(r#"{"snippets": {"ssf": null, "x": "EXEC $1"}, "query_shortcuts": {"ctrl-3": "SELECT 1"}}"#).unwrap();
        let snippets = s.snippets();
        assert!(!snippets.contains_key("ssf") && snippets["x"] == "EXEC $1" && snippets.contains_key("st1"));
        assert_eq!(s.query_shortcuts().len(), 4);
    }

    #[test]
    fn the_whole_file_can_be_written_for_editing() {
        let t = Temp::new("whole");
        let (mut f, _) = SettingsFile::load(&t.0.join("settings.json"));
        f.write_all_settings().unwrap();
        let (again, error) = SettingsFile::load(&f.path);
        assert_eq!((error, again.settings), (None, Settings::default()));
    }
}
