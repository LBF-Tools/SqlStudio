//! Makes a script for `sqlcmd` ready to run: reads the files it includes, and
//! finds out how to reach the servers it names.

use crate::connect::Login;
use profiles::{Profile, Profiles};
use session::Step;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tds::Options;
use tsql::sqlcmd::{self, Outside, Problem};

/// What is known when somebody wants to run it.
pub struct Request {
    pub text: String,
    pub first_line: u32,
    /// The script up to there.
    pub before: String,
    /// The script's own file.
    pub file: Option<PathBuf>,
    pub login: Option<Login>,
    pub database: String,
    /// Where the saved connections are.
    pub folder: PathBuf,
}

/// Another server that a run goes to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Other {
    pub name: String,
    pub production: bool,
    pub no_history: bool,
}

/// Reads files, so it is not for the thread of the window.
pub fn prepare(r: &Request) -> Result<(Vec<Step>, Vec<Other>), Problem> {
    let profile = r.login.as_ref().map(|l| &l.profile);
    let variable = |name: &str| {
        let ours = match name.to_ascii_uppercase().as_str() {
            "SQLCMDSERVER" => profile.map(|p| p.server.clone()),
            "SQLCMDUSER" => Some(profile.and_then(|p| p.user.clone()).unwrap_or_default()),
            "SQLCMDDBNAME" => Some(r.database.clone()),
            "SQLCMDWORKSTATION" => std::env::var("COMPUTERNAME").ok(),
            _ => None,
        };
        ours.or_else(|| std::env::var(name).ok())
    };
    let file = |name: &str, from: Option<&str>| {
        let beside = from.map(Path::new).or(r.file.as_deref()).and_then(Path::parent);
        let path = match (Path::new(name), beside) {
            (p, _) if p.is_absolute() => p.to_path_buf(),
            (p, Some(b)) => b.join(p),
            _ => return Err("This script is not saved yet, so nobody knows where to look. Save it, or write the whole path.".into()),
        };
        let (_, text) = local::Script::open(&path).map_err(|e| e.to_string())?;
        Ok((Arc::from(path.to_string_lossy()), text))
    };
    let steps = sqlcmd::read(&r.text, r.first_line, &r.before, &Outside { variable: &variable, file: &file })?;
    // Without the list, a server is one that was never used.
    let saved = Profiles::load(&r.folder).ok();
    let (mut out, mut others) = (vec![], vec![]);
    for s in steps {
        out.push(match s {
            sqlcmd::Step::Run(p) => Step::Run(p),
            sqlcmd::Step::OnError { exit } => Step::OnError { exit },
            sqlcmd::Step::Connect { server, user, password, timeout, at } => {
                let (mut options, other) =
                    reach(&server, user, password, r.login.as_ref(), saved.as_ref()).map_err(|text| Problem { at: at.clone(), text })?;
                if let Some(t) = timeout.filter(|t| *t > 0) {
                    options.connect_timeout = t;
                }
                if !others.contains(&other) {
                    others.push(other);
                }
                Step::Connect { name: server, options: Box::new(options), at }
            }
        });
    }
    Ok((out, others))
}

/// How to connect to a server that a script names. Only the script says who signs
/// in, but encryption and marks are as for the saved connection.
fn reach(
    server: &str,
    user: Option<String>,
    password: Option<String>,
    login: Option<&Login>,
    saved: Option<&Profiles>,
) -> Result<(Options, Other), String> {
    let of_tab = login.map(|l| &l.profile);
    let known: Vec<&Profile> =
        of_tab.into_iter().chain(saved.iter().flat_map(|s| s.list())).filter(|p| p.server.eq_ignore_ascii_case(server)).collect();
    let same = known.iter().find(|p| p.user == user);
    let like = same.or(known.first());
    let profile = Profile {
        server: server.into(),
        user,
        encryption: like.map(|p| p.encryption).unwrap_or_default(),
        trust_certificate: like.is_some_and(|p| p.trust_certificate),
        production: known.iter().any(|p| p.production),
        no_history: known.iter().any(|p| p.no_history),
        ..Default::default()
    };
    let stored = || {
        let p = same?;
        match login {
            Some(l) if of_tab.is_some_and(|t| std::ptr::eq(t, *p)) => Some(l.password.clone()),
            _ => saved?.password(&p.id),
        }
    };
    let password = password.or_else(stored).unwrap_or_default();
    let other = Other { name: server.into(), production: profile.production, no_history: profile.no_history };
    let login = Login { profile, password };
    if login.lacks_password() {
        let user = login.profile.user.unwrap_or_default();
        return Err(format!("There is no password for {user} on {server}. Write -P and the password, or save the connection first."));
    }
    Ok((login.options(""), other))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tds::{Auth, Encryption};

    #[test]
    fn a_server_is_reached_as_it_was_saved() {
        let sql = |server: &str, user: Option<&str>| Profile {
            server: server.into(),
            user: user.map(Into::into),
            encryption: profiles::Encrypt::Strict,
            trust_certificate: true,
            production: true,
            database: "Shop".into(),
            ..Default::default()
        };
        let tab = Login { profile: sql("Web", Some("sa")), password: "x".into() };
        let ask = |server: &str, user: Option<&str>, password: Option<&str>| {
            reach(server, user.map(Into::into), password.map(Into::into), Some(&tab), None)
        };
        let (o, other) = ask("WEB", None, None).unwrap();
        assert_eq!((o.auth, o.encryption, o.trust_certificate), (Auth::Windows, Encryption::Strict, true));
        // The script did not name a database, so the server decides.
        assert_eq!((o.database.as_str(), other.production), ("", true));
        let (o, _) = ask("web", Some("sa"), None).unwrap();
        assert_eq!(o.auth, Auth::Sql { user: "sa".into(), password: "x".into() });
        assert!(ask("web", Some("bob"), None).unwrap_err().contains("no password for bob on web"));
        // Trust is for one server, never for another one.
        let (o, other) = ask("unknown", Some("bob"), Some("y")).unwrap();
        assert_eq!((o.encryption, o.trust_certificate, other.production), (Encryption::Mandatory, false, false));
    }
}
