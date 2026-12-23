//! What the app keeps on this computer. Nothing here knows about the window,
//! and nothing here ever holds a password.

pub mod crash;
pub mod drafts;
pub mod file;
pub mod history;
pub mod recent;
pub mod settings;

pub use drafts::{Draft, Drafts};
pub use file::{Encoding, Script, write_utf16};
pub use history::{Entry, History};
pub use recent::Recent;
pub use settings::{Settings, SettingsFile, Theme};

#[cfg(test)]
struct Temp(std::path::PathBuf);

#[cfg(test)]
impl Temp {
    /// A new folder that goes away with the test.
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("local-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

#[cfg(test)]
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
