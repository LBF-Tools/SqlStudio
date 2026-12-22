//! Connection settings and ADO.NET connection strings.

use std::fmt;

#[derive(Clone, PartialEq, Eq)]
pub enum Auth {
    Windows,
    Sql { user: String, password: String },
}

impl fmt::Debug for Auth {
    /// Never shows the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Auth::Windows => f.write_str("Windows"),
            Auth::Sql { user, .. } => write!(f, "Sql({user})"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Encryption {
    /// Encrypts only the login, unless the server insists on more.
    Optional,
    #[default]
    Mandatory,
    /// TDS 8. Needs SQL Server 2022 or later.
    Strict,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Options {
    /// `host`, `host\instance`, `host,port` or `(localdb)\name`.
    pub server: String,
    /// Empty means the login's default database.
    pub database: String,
    pub auth: Auth,
    pub encryption: Encryption,
    pub trust_certificate: bool,
    /// Seconds.
    pub connect_timeout: u32,
    pub application: String,
    /// Use the session settings of a .NET application instead of those of SSMS,
    /// so that queries get the same cached plans as the application.
    pub like_application: bool,
}

impl Options {
    pub fn new(server: impl Into<String>) -> Self {
        Self {
            server: server.into(),
            database: String::new(),
            auth: Auth::Windows,
            encryption: Encryption::default(),
            trust_certificate: false,
            connect_timeout: 15,
            application: "SQL client".into(),
            like_application: false,
        }
    }

    /// Reads an ADO.NET connection string. Also returns the keywords that were
    /// not understood, so the user can be told.
    pub fn parse(text: &str) -> Result<(Self, Vec<String>), ParseError> {
        let mut o = Self::new("");
        let (mut user, mut password, mut windows, mut ignored) = (None, None, None, vec![]);
        for (key, value) in pairs(text)? {
            let k: String = key.to_ascii_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
            match k.as_str() {
                "server" | "datasource" | "address" | "addr" | "networkaddress" => o.server = value,
                "database" | "initialcatalog" => o.database = value,
                "userid" | "uid" | "user" | "username" => user = Some(value),
                "password" | "pwd" => password = Some(value),
                "integratedsecurity" | "trusted_connection" => {
                    windows = Some(value.eq_ignore_ascii_case("sspi") || flag(&key, &value)?);
                }
                "encrypt" => {
                    o.encryption = match value.to_ascii_lowercase().as_str() {
                        "strict" => Encryption::Strict,
                        "mandatory" => Encryption::Mandatory,
                        "optional" => Encryption::Optional,
                        _ if flag(&key, &value)? => Encryption::Mandatory,
                        _ => Encryption::Optional,
                    }
                }
                "trustservercertificate" => o.trust_certificate = flag(&key, &value)?,
                "connecttimeout" | "connectiontimeout" | "timeout" => {
                    o.connect_timeout = value.parse().map_err(|_| ParseError(format!("\"{value}\" is not a number of seconds")))?;
                }
                "applicationname" | "app" => o.application = value,
                _ => ignored.push(key),
            }
        }
        if o.server.is_empty() {
            return Err(ParseError("The connection string has no server".into()));
        }
        if windows != Some(true)
            && let Some(user) = user
        {
            o.auth = Auth::Sql { user, password: password.unwrap_or_default() };
        }
        Ok((o, ignored))
    }
}

/// Safe to show: never contains the connection string itself.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

fn flag(key: &str, value: &str) -> Result<bool, ParseError> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => Ok(true),
        "false" | "no" | "0" => Ok(false),
        _ => Err(ParseError(format!("{key} must be true or false"))),
    }
}

/// Splits `key=value;key="va;lue"`. Quotes are doubled to appear inside a value.
fn pairs(text: &str) -> Result<Vec<(String, String)>, ParseError> {
    let mut out = vec![];
    let mut rest = text.trim_start_matches([';', ' ', '\r', '\n', '\t']);
    while !rest.is_empty() {
        let (key, after) = rest.split_once('=').ok_or_else(|| ParseError("A keyword has no value".into()))?;
        let after = after.trim_start();
        let (value, next) = match after.chars().next() {
            Some(q @ ('"' | '\'')) => {
                let (mut v, mut it) = (String::new(), after[1..].char_indices().peekable());
                let end = loop {
                    match it.next() {
                        Some((_, c)) if c == q && it.peek().is_some_and(|n| n.1 == q) => {
                            it.next();
                            v.push(q);
                        }
                        Some((i, c)) if c == q => break i + 2,
                        Some((_, c)) => v.push(c),
                        None => return Err(ParseError(format!("The value of {} has no closing quote", key.trim()))),
                    }
                };
                (v, after[end..].trim_start())
            }
            _ => {
                let end = after.find(';').unwrap_or(after.len());
                (after[..end].trim().to_string(), &after[end..])
            }
        };
        out.push((key.trim().to_string(), value));
        rest = next.trim_start_matches([';', ' ', '\r', '\n', '\t']);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ado_net_strings() {
        let (o, ignored) = Options::parse(
            r#"Data Source=.\SQL2019; Initial Catalog = Sales ;User ID=app;Password="p;w""=d";Encrypt=false;TrustServerCertificate=True;MultipleActiveResultSets=true;"#,
        )
        .unwrap();
        assert_eq!((o.server.as_str(), o.database.as_str()), (r".\SQL2019", "Sales"));
        assert_eq!(o.auth, Auth::Sql { user: "app".into(), password: "p;w\"=d".into() });
        assert_eq!((o.encryption, o.trust_certificate), (Encryption::Optional, true));
        assert_eq!(ignored, ["MultipleActiveResultSets"]);
        assert!(!format!("{o:?}").contains("p;w"), "the password must not leak");
    }

    #[test]
    fn windows_sign_in_wins_over_a_user() {
        let (o, _) = Options::parse("Server=x;Integrated Security=SSPI;User ID=a").unwrap();
        assert_eq!((o.auth, o.encryption), (Auth::Windows, Encryption::Mandatory));
    }

    #[test]
    fn explains_mistakes() {
        for bad in ["", "Database=a", "Server", "Server=a;Password='x", "Server=a;Encrypt=maybe", "Server=a;Connect Timeout=soon"] {
            assert!(Options::parse(bad).is_err(), "{bad}");
        }
    }
}
