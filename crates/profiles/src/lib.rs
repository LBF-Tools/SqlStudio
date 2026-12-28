//! Saved connections.
//!
//! The file holds everything except passwords, so it is safe to read, copy or
//! back up. Passwords go to Windows Credential Manager under the profile's ID.

mod import;
mod secret;

pub use import::{Imported, import, known_files};

use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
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
    /// Heading in the list.
    pub group: String,
    /// Marks the tabs of this connection.
    pub color: Option<Color>,
    pub server: String,
    pub database: String,
    /// `None` signs in with Windows.
    pub user: Option<String>,
    pub encryption: Encrypt,
    pub trust_certificate: bool,
    /// Shown in red, and risky statements ask first. Applies to every
    /// connection to the same server.
    pub production: bool,
    /// Queries run here are not written to the history.
    pub no_history: bool,
    /// Seconds since 1970, for sorting by last use.
    pub last_used: u64,
}

/// Red is left out, because it means production.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Color {
    Blue,
    Green,
    Yellow,
    Purple,
    Gray,
}

impl Color {
    pub const ALL: [Self; 5] = [Self::Blue, Self::Green, Self::Yellow, Self::Purple, Self::Gray];

    pub fn name(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Green => "Green",
            Self::Yellow => "Yellow",
            Self::Purple => "Purple",
            Self::Gray => "Gray",
        }
    }

    /// Ours that is closest to `#A1634D` or to a name.
    fn nearest(text: &str) -> Option<Self> {
        if let Some(c) = Self::ALL.into_iter().find(|c| c.name().eq_ignore_ascii_case(text)) {
            return Some(c);
        }
        let n = text.strip_prefix('#').filter(|h| h.len() == 6).and_then(|h| u32::from_str_radix(h, 16).ok())?;
        let (r, g, b) = ((n >> 16 & 255) as f32, (n >> 8 & 255) as f32, (n & 255) as f32);
        let (most, least) = (r.max(g).max(b), r.min(g).min(b));
        if most - least < 30.0 {
            return Some(Self::Gray);
        }
        let hue = 60.0
            * if most == r {
                ((g - b) / (most - least)).rem_euclid(6.0)
            } else if most == g {
                (b - r) / (most - least) + 2.0
            } else {
                (r - g) / (most - least) + 4.0
            };
        Some(match hue as u32 {
            20..=70 => Self::Yellow,
            71..=165 => Self::Green,
            166..=245 => Self::Blue,
            _ => Self::Purple,
        })
    }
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

    fn same_server(&self, other: &Self) -> bool {
        self.server.eq_ignore_ascii_case(&other.server)
    }

    /// The same server, database and user.
    pub fn same_place(&self, other: &Self) -> bool {
        self.same_server(other) && self.database.eq_ignore_ascii_case(&other.database) && self.user == other.user
    }
}

/// The saved connections, most recently used first.
#[derive(Debug)]
pub struct Profiles {
    path: PathBuf,
    list: Vec<Profile>,
}

impl Profiles {
    /// The list in the app's data folder.
    pub fn load(dir: &Path) -> io::Result<Self> {
        Self::open(&dir.join("connections.json"))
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
        profile.id = match self.list.iter().position(|p| p.same_place(&profile)) {
            Some(i) => self.list.remove(i).id,
            None => new_id(),
        };
        // In front, because two can be used in the same second.
        self.list.insert(0, profile.clone());
        for p in self.list.iter_mut().filter(|p| p.same_server(&profile)) {
            p.production = profile.production;
        }
        self.sort();
        self.save()?;
        match (&profile.user, password) {
            (Some(user), Some(p)) => secret::write(&profile.id, user, p),
            _ => Ok(()),
        }
    }

    /// Adds connections from elsewhere. Those that are here already stay as they
    /// are. Returns how many were new.
    pub fn add(&mut self, all: Vec<Profile>) -> io::Result<usize> {
        let before = self.list.len();
        for mut p in all {
            if self.list.iter().any(|x| x.same_place(&p)) {
                continue;
            }
            if let Some((production, no_history)) = self.marks(&p.server) {
                (p.production, p.no_history) = (production, no_history);
            }
            p.id = new_id();
            self.list.push(p);
        }
        if self.list.len() > before {
            self.save()?;
        }
        Ok(self.list.len() - before)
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

    /// How a server is marked: production, and without history. `None` for a
    /// server that was never used.
    pub fn marks(&self, server: &str) -> Option<(bool, bool)> {
        self.list.iter().find(|p| p.server.eq_ignore_ascii_case(server.trim())).map(|p| (p.production, p.no_history))
    }

    /// Fills in what is known about a connection made elsewhere, for example on
    /// the command line: its marks, and the saved password if it has one.
    pub fn complete(&self, profile: &mut Profile) -> Option<String> {
        if let Some((production, no_history)) = self.marks(&profile.server) {
            (profile.production, profile.no_history) = (production, no_history);
        }
        // Another database on the same server uses the same sign-in.
        let place = self.list.iter().filter(|p| p.same_server(profile) && p.user == profile.user);
        // The first of them is the one that was used last.
        let found = place.min_by_key(|p| !p.same_place(profile))?;
        profile.no_history = found.no_history;
        if found.same_place(profile) {
            (profile.name, profile.group) = (found.name.clone(), found.group.clone());
        }
        profile.color = profile.color.or(found.color);
        self.password(&found.id)
    }

    fn sort(&mut self) {
        self.list.sort_by_key(|p| std::cmp::Reverse(p.last_used));
    }

    /// Writes a new file and swaps it in, so a crash cannot leave half a list.
    fn save(&self) -> io::Result<()> {
        write_safely(&self.path, &serde_json::to_vec_pretty(&self.list)?)
    }
}

/// Names a connection and its password for good. The clock of Windows goes in
/// steps, so the time alone could be the same twice, and removing one connection
/// would take the password of another one along.
fn new_id() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("{:x}-{:x}-{:x}", now.as_nanos(), std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The app's data folder for this user.
pub fn data_folder() -> io::Result<PathBuf> {
    let dir = std::env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other("LOCALAPPDATA is not set"))?;
    Ok(Path::new(&dir).join(APP_ID))
}

/// Writes beside the file and swaps it in, so that a crash or a full disk
/// leaves the old file whole.
pub fn write_safely(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.new", std::process::id()));
    let new = path.with_file_name(name);
    let written = (|| {
        let mut f = std::fs::File::create(&new)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    let swapped = written.and_then(|()| std::fs::rename(&new, path));
    if swapped.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    swapped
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
    fn no_two_connections_share_a_password() {
        let some = || (0..20_000).map(|_| new_id()).collect::<Vec<_>>();
        let mut all = std::thread::scope(|s| [s.spawn(some), s.spawn(some), s.spawn(some)].map(|t| t.join().unwrap()).concat());
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 60_000);
    }

    #[test]
    fn using_a_connection_again_updates_it() {
        let t = Temp::new("again");
        let mut p = Profiles::open(&t.0).unwrap();
        p.remember(Profile { name: "Shop".into(), ..sql("one") }, None).unwrap();
        p.remember(Profile { name: "Store".into(), ..sql("ONE") }, None).unwrap();
        let p = Profiles::open(&t.0).unwrap();
        assert_eq!((p.list().len(), p.list()[0].title()), (1, "Store"));
        // From the command line or a draft, where there is no name.
        let mut again = sql("one");
        p.complete(&mut again);
        assert_eq!(again.title(), "Store");
    }

    #[test]
    fn marks_belong_to_the_server() {
        let t = Temp::new("marks");
        let mut p = Profiles::open(&t.0).unwrap();
        p.remember(sql("one"), Some("secret")).unwrap();
        p.remember(Profile { database: "Shop".into(), production: true, ..sql("One") }, None).unwrap();
        assert!(p.list().iter().all(|p| p.production));
        // However much time went by between them.
        assert_eq!(p.list()[0].database, "Shop");
        p.list[1].last_used -= 100;
        let mut new = Profile { database: "Other".into(), ..sql("ONE") };
        assert_eq!(p.complete(&mut new), None, "the latest entry has no password");
        assert!(new.production);
        let mut same = sql("one");
        assert_eq!(p.complete(&mut same).as_deref(), Some("secret"));
        assert_eq!(p.complete(&mut sql("two")), None);
        for id in p.list().iter().map(|p| p.id.clone()).collect::<Vec<_>>() {
            p.remove(&id).unwrap();
        }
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
