//! Saved connections.
//!
//! The file holds everything except passwords, so it is safe to read, copy or
//! back up. Passwords go to Windows Credential Manager under the profile's ID.

mod secret;

use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tds::{Auth, Encryption, Options};

/// Names the data folder and the stored passwords. Neutral on purpose, because
/// the product name will change and this must not.
pub const APP_ID: &str = "MsSqlDevClient";

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: String,
    /// Shown in the list. Empty means show the server.
    pub name: String,
    pub server: String,
    pub database: String,
    /// `None` signs in with Windows.
    pub user: Option<String>,
    pub encryption: Encrypt,
    pub trust_certificate: bool,
    /// Seconds since 1970, for sorting by last use.
    pub last_used: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encrypt {
    Optional,
    #[default]
    Mandatory,
    Strict,
}

impl Profile {
    pub fn title(&self) -> &str {
        if self.name.is_empty() { &self.server } else { &self.name }
    }

    /// Settings for connecting. The password comes separately.
    pub fn options(&self, password: String) -> Options {
        let mut o = Options::new(&self.server);
        o.database.clone_from(&self.database);
        if let Some(user) = &self.user {
            o.auth = Auth::Sql { user: user.clone(), password };
        }
        o.encryption = match self.encryption {
            Encrypt::Optional => Encryption::Optional,
            Encrypt::Mandatory => Encryption::Mandatory,
            Encrypt::Strict => Encryption::Strict,
        };
        o.trust_certificate = self.trust_certificate;
        o
    }

    pub fn from_options(o: &Options) -> Self {
        Self {
            server: o.server.clone(),
            database: o.database.clone(),
            user: if let Auth::Sql { user, .. } = &o.auth { Some(user.clone()) } else { None },
            encryption: match o.encryption {
                Encryption::Optional => Encrypt::Optional,
                Encryption::Mandatory => Encrypt::Mandatory,
                Encryption::Strict => Encrypt::Strict,
            },
            trust_certificate: o.trust_certificate,
            ..Self::default()
        }
    }

    fn same_place(&self, other: &Self) -> bool {
        self.server.eq_ignore_ascii_case(&other.server) && self.database.eq_ignore_ascii_case(&other.database) && self.user == other.user
    }
}

/// The saved connections, most recently used first.
#[derive(Debug)]
pub struct Profiles {
    path: PathBuf,
    list: Vec<Profile>,
}

impl Profiles {
    /// The user's own list.
    pub fn load() -> io::Result<Self> {
        let dir = std::env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other("LOCALAPPDATA is not set"))?;
        Self::open(&Path::new(&dir).join(APP_ID).join("connections.json"))
    }

    /// A missing file is an empty list. An unreadable one is an error, so it is
    /// never silently replaced.
    pub fn open(path: &Path) -> io::Result<Self> {
        let list = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e),
        };
        let mut p = Self { path: path.into(), list };
        p.sort();
        Ok(p)
    }

    pub fn list(&self) -> &[Profile] {
        &self.list
    }

    /// Records a successful connection. The same server, database and user
    /// update their existing entry. `password` is saved only when given.
    pub fn remember(&mut self, mut profile: Profile, password: Option<&str>) -> io::Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        profile.last_used = now.as_secs();
        match self.list.iter_mut().find(|p| p.same_place(&profile)) {
            Some(old) => {
                profile.id.clone_from(&old.id);
                if profile.name.is_empty() {
                    profile.name.clone_from(&old.name);
                }
                *old = profile.clone();
            }
            None => {
                profile.id = format!("{:x}-{:x}", now.as_nanos(), std::process::id());
                self.list.push(profile.clone());
            }
        }
        self.sort();
        self.save()?;
        match (&profile.user, password) {
            (Some(user), Some(p)) => secret::write(&profile.id, user, p),
            _ => Ok(()),
        }
    }

    /// Forgets a connection and its password.
    pub fn remove(&mut self, id: &str) -> io::Result<()> {
        self.list.retain(|p| p.id != id);
        self.save()?;
        secret::delete(id)
    }

    pub fn password(&self, id: &str) -> Option<String> {
        secret::read(id)
    }

    fn sort(&mut self) {
        self.list.sort_by_key(|p| std::cmp::Reverse(p.last_used));
    }

    /// Writes a new file and swaps it in, so a crash cannot leave half a list.
    fn save(&self) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let new = self.path.with_extension("json.new");
        let mut f = std::fs::File::create(&new)?;
        f.write_all(&serde_json::to_vec_pretty(&self.list)?)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(new, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            Self(std::env::temp_dir().join(format!("profiles-test-{}-{name}.json", std::process::id())))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    fn sql(server: &str) -> Profile {
        Profile { server: server.into(), user: Some("app".into()), ..Default::default() }
    }

    #[test]
    fn passwords_never_reach_the_file() {
        let t = Temp::new("secret");
        let mut p = Profiles::open(&t.0).unwrap();
        p.remember(sql("one"), Some("pa55 سلام")).unwrap();
        let id = p.list()[0].id.clone();
        assert_eq!(p.password(&id).as_deref(), Some("pa55 سلام"));
        assert!(!std::fs::read_to_string(&t.0).unwrap().contains("pa55"));
        p.remove(&id).unwrap();
        assert_eq!(p.password(&id), None);
        assert!(Profiles::open(&t.0).unwrap().list().is_empty());
    }

    #[test]
    fn using_a_connection_again_updates_it() {
        let t = Temp::new("again");
        let mut p = Profiles::open(&t.0).unwrap();
        p.remember(Profile { name: "Shop".into(), ..sql("one") }, None).unwrap();
        p.remember(sql("ONE"), None).unwrap();
        let p = Profiles::open(&t.0).unwrap();
        assert_eq!((p.list().len(), p.list()[0].title()), (1, "Shop"));
    }

    #[test]
    fn a_damaged_file_is_not_replaced() {
        let t = Temp::new("damaged");
        std::fs::write(&t.0, "{ not json").unwrap();
        assert!(Profiles::open(&t.0).is_err());
        assert_eq!(std::fs::read_to_string(&t.0).unwrap(), "{ not json");
    }

    #[test]
    fn options_round_trip() {
        let p = Profile { database: "db".into(), encryption: Encrypt::Strict, trust_certificate: true, ..sql("one") };
        assert_eq!(Profile::from_options(&p.options("x".into())), p);
    }
}
