//! Databases as files, `.dacpac` and `.bacpac`, with Microsoft's `SqlPackage`.
//!
//! It is a program of its own that the user may have or download. What it needs to
//! know goes to it in a file and not on its command line, where every other program
//! could read the password.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tds::{Auth, Encryption, Options};

/// Where Microsoft has it.
pub const PLACE: (&str, &str) = ("https://aka.ms", "sqlpackage-windows");
const PROGRAM: &str = "sqlpackage.exe";

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Dac {
    /// The structure of a database as a `.dacpac`.
    Structure { database: String, file: PathBuf },
    /// Structure and rows as a `.bacpac`.
    WithRows { database: String, file: PathBuf },
    /// A new database from either of them.
    Create { file: PathBuf, database: String },
    /// A script that gives a database the structure of a `.dacpac`.
    Script { file: PathBuf, database: String, script: PathBuf },
}

/// Lets another thread follow and stop it.
#[derive(Debug, Default)]
pub struct DacProgress {
    /// The last line that it said.
    pub line: Mutex<String>,
    pub stop: AtomicBool,
}

/// The program, if it is somewhere. `ours` is where the app puts it.
pub fn find_tool(ours: &Path) -> Option<PathBuf> {
    let env = |n: &str| std::env::var_os(n).map(PathBuf::from);
    let mut places = vec![ours.to_path_buf()];
    places.extend(env("USERPROFILE").map(|p| p.join(r".dotnet\tools")));
    places.extend(env("PATH").iter().flat_map(std::env::split_paths));
    for version in [170, 160, 150] {
        places.extend(env("ProgramFiles").map(|p| p.join(format!(r"Microsoft SQL Server\{version}\DAC\bin"))));
    }
    // A relative folder in the path could be anywhere.
    places.into_iter().filter(|p| p.is_absolute()).map(|p| p.join(PROGRAM)).find(|p| p.is_file())
}

/// `Password='it''s'`. The file for the parameters has no way to write a double quote.
fn connection_string(o: &Options, database: &str) -> Result<String, String> {
    let value = |v: &str| format!("'{}'", v.replace('\'', "''"));
    let mut s = format!("Server={};Database={}", value(&o.server), value(database));
    match &o.auth {
        Auth::Windows => s += ";Integrated Security=true",
        Auth::Sql { user, password } => s += &format!(";User ID={};Password={}", value(user), value(password)),
    }
    let encrypt = match o.encryption {
        Encryption::Optional => "false",
        Encryption::Mandatory => "true",
        Encryption::Strict => "strict",
    };
    s += &format!(";Encrypt={encrypt};TrustServerCertificate={};Application Name={}", o.trust_certificate, value(&o.application));
    if s.contains(['"', '\r', '\n']) {
        return Err("SqlPackage cannot be told a name or a password with a double quote in it.".into());
    }
    Ok(s)
}

impl Dac {
    /// The parameters, one on each line. `to` is the file that is written.
    fn parameters(&self, o: &Options, to: &Path) -> Result<String, String> {
        let file = |p: &Path| p.display().to_string();
        let ends_with = |p: &Path, e: &str| p.extension().is_some_and(|x| x.eq_ignore_ascii_case(e));
        let lines = match self {
            Self::Structure { database, .. } => {
                vec![("Action", "Extract".into()), ("TargetFile", file(to)), ("SourceConnectionString", connection_string(o, database)?)]
            }
            Self::WithRows { database, .. } => {
                vec![("Action", "Export".into()), ("TargetFile", file(to)), ("SourceConnectionString", connection_string(o, database)?)]
            }
            Self::Create { file: from, database } => {
                let action = if ends_with(from, "bacpac") { "Import" } else { "Publish" };
                vec![("Action", action.into()), ("SourceFile", file(from)), ("TargetConnectionString", connection_string(o, database)?)]
            }
            Self::Script { file: from, database, .. } => vec![
                ("Action", "Script".into()),
                ("SourceFile", file(from)),
                ("TargetConnectionString", connection_string(o, database)?),
                ("OutputPath", file(to)),
            ],
        };
        Ok(lines.into_iter().map(|(k, v)| format!("/{k}:\"{v}\"\r\n")).collect())
    }

    /// The file that comes out of it.
    fn result(&self) -> Option<&Path> {
        match self {
            Self::Structure { file, .. } | Self::WithRows { file, .. } => Some(file),
            Self::Script { script, .. } => Some(script),
            Self::Create { .. } => None,
        }
    }

    /// Does it, which takes from some seconds to hours. A file that is there already is
    /// only replaced once the new one is complete. `Ok(false)` when it was stopped.
    pub fn run(&self, tool: &Path, o: &Options, progress: &DacProgress) -> Result<bool, String> {
        // Beside the real one and with its ending, because the program looks at that.
        let part = self
            .result()
            .map(|f| f.with_file_name(format!("~{}-{}", std::process::id(), f.file_name().unwrap_or_default().to_string_lossy())));
        let _part = part.clone().map(Gone);
        let parameters = Gone(own_file(&self.parameters(o, part.as_deref().unwrap_or(Path::new("")))?)?);
        let mut child = Command::new(tool)
            .arg(format!("@{}", parameters.0.display()))
            // Nothing about anybody is sent to Microsoft.
            .env("DACFX_TELEMETRY_OPTOUT", "true")
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(NO_WINDOW)
            .spawn()
            .map_err(|e| format!("{} could not be started: {e}", tool.display()))?;
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let ended = std::thread::scope(|s| {
            s.spawn(|| {
                for l in out.into_iter().flat_map(|o| BufReader::new(o).split(b'\n')).map_while(Result::ok) {
                    // It has read them once it speaks, so the password can go.
                    let _ = std::fs::remove_file(&parameters.0);
                    let l = String::from_utf8_lossy(&l).trim().to_string();
                    if !l.is_empty() {
                        *progress.line.lock().unwrap_or_else(PoisonError::into_inner) = l;
                    }
                }
            });
            let said = s.spawn(|| {
                let mut all = vec![];
                let _ = err.map(|mut e| e.read_to_end(&mut all));
                String::from_utf8_lossy(&all).into_owned()
            });
            let ended = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Ok(None) => {}
                    Err(e) => break Err(e.to_string()),
                }
                if progress.stop.load(Relaxed) {
                    let _ = child.kill();
                }
                std::thread::sleep(Duration::from_millis(40));
            };
            (ended, said.join().unwrap_or_default())
        });
        let (status, said) = (ended.0?, ended.1);
        if progress.stop.load(Relaxed) && !status.success() {
            return Ok(false);
        }
        if !status.success() {
            return Err(complaint(&said));
        }
        if let (Some(part), Some(to)) = (&part, self.result()) {
            std::fs::rename(part, to).map_err(|e| format!("{} could not be written: {e}", to.display()))?;
        }
        Ok(true)
    }
}

use std::os::windows::process::CommandExt as _;
/// It writes to a console, which nobody should see.
const NO_WINDOW: u32 = 0x0800_0000;

/// A file that goes away.
struct Gone(PathBuf);

impl Drop for Gone {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A new file in the user's own temp folder, which others cannot read.
fn own_file(text: &str) -> Result<PathBuf, String> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = std::env::temp_dir().join(format!("dac-{now}-{}-{}.txt", std::process::id(), NEXT.fetch_add(1, Relaxed)));
    // Never one that somebody else has put there.
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path);
    file.and_then(|mut f| f.write_all(text.as_bytes())).map_err(|e| format!("A file in the temp folder could not be written: {e}"))?;
    Ok(path)
}

/// What it says about a failure, without its stars and without saying it twice.
fn complaint(said: &str) -> String {
    let mut lines: Vec<&str> = vec![];
    for l in said.lines().map(|l| l.trim().trim_start_matches("*** ").trim()).filter(|l| !l.is_empty()) {
        if !lines.contains(&l) {
            lines.push(l);
        }
    }
    if lines.is_empty() { "SqlPackage failed and did not say why.".into() } else { lines.join("\n") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_told_what_to_do() {
        let mut o = Options::new(r"web\one");
        o.application = "x".into();
        let made = Dac::Structure { database: "Bob's".into(), file: "C:\\a b\\x.dacpac".into() };
        assert_eq!(
            made.parameters(&o, Path::new("C:\\a b\\~1-x.dacpac")).unwrap(),
            "/Action:\"Extract\"\r\n/TargetFile:\"C:\\a b\\~1-x.dacpac\"\r\n/SourceConnectionString:\"Server='web\\one';Database='Bob''s';\
             Integrated Security=true;Encrypt=true;TrustServerCertificate=false;Application Name='x'\"\r\n"
        );
        o.auth = Auth::Sql { user: "sa".into(), password: "a;b'c".into() };
        let create = |f: &str| Dac::Create { file: f.into(), database: "new".into() }.parameters(&o, Path::new("")).unwrap();
        assert!(create("x.BACPAC").starts_with("/Action:\"Import\"") && create("x.dacpac").starts_with("/Action:\"Publish\""));
        assert!(create("x.dacpac").contains("User ID='sa';Password='a;b''c'"));
        o.auth = Auth::Sql { user: "sa".into(), password: "a\"b".into() };
        assert!(made.parameters(&o, Path::new("x")).unwrap_err().contains("double quote"));
    }

    #[test]
    fn its_complaints_are_readable() {
        assert_eq!(
            complaint("*** Error extracting database:No.\r\n\r\nLogin failed.\r\nLogin failed.\r\n"),
            "Error extracting database:No.\nLogin failed."
        );
        assert_eq!(complaint("  "), "SqlPackage failed and did not say why.");
    }

    #[test]
    fn a_tool_that_is_not_there_is_no_disaster() {
        let e = Dac::Create { file: "x.dacpac".into(), database: "x".into() }
            .run(Path::new(r"C:\nowhere\sqlpackage.exe"), &Options::new("x"), &DacProgress::default())
            .unwrap_err();
        assert!(e.contains("could not be started"), "{e}");
    }
}
