//! Connections from other tools. Passwords are never taken, not even when a
//! file has them in plain text.

use crate::{Color, Encrypt, Profile};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use tds::Options;

/// What was found in a file.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Imported {
    pub profiles: Vec<Profile>,
    /// Names of those that were left out, and why.
    pub skipped: Vec<String>,
}

/// Files of other tools on this computer that may have connections.
pub fn known_files() -> Vec<PathBuf> {
    let Some(roaming) = std::env::var_os("APPDATA").map(PathBuf::from) else { return vec![] };
    let mut all: Vec<PathBuf> =
        ["azuredatastudio", "Code", "Code - Insiders"].iter().map(|t| roaming.join(t).join("User/settings.json")).collect();
    // One folder for each version of SSMS.
    for (root, below) in [("Microsoft/Microsoft SQL Server", "Tools/Shell"), ("Microsoft/SSMS", "")] {
        for version in std::fs::read_dir(roaming.join(root)).into_iter().flatten().flatten() {
            for file in std::fs::read_dir(version.path().join(below)).into_iter().flatten().flatten() {
                let name = file.file_name().to_string_lossy().to_lowercase();
                if name.starts_with("regsrvr") && name.ends_with(".xml") {
                    all.push(file.path());
                }
            }
        }
    }
    all.retain(|p| p.is_file());
    all
}

/// Reads registered servers of SSMS (`.regsrvr`, `RegSrvr.xml`), or settings of
/// Azure Data Studio and VS Code.
///
/// # Errors
/// When the text is neither.
pub fn import(text: &str) -> Result<Imported, String> {
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if text.starts_with('<') {
        return registered(text);
    }
    let settings: Value = serde_json::from_str(&plain_json(text))
        .map_err(|e| format!("This is neither a list of registered servers nor a settings file: {e}"))?;
    let mut out = Imported::default();
    for (connections, groups) in
        [("datasource.connections", "datasource.connectionGroups"), ("mssql.connections", "mssql.connectionGroups")]
    {
        let groups = Groups::read(settings.get(groups));
        for c in settings.get(connections).and_then(Value::as_array).into_iter().flatten() {
            // Azure Data Studio keeps the details one level deeper.
            let o = c.get("options").unwrap_or(c);
            let word = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
            let provider = c.get("providerName").and_then(Value::as_str).unwrap_or("MSSQL");
            let mut p = Profile { server: word("server"), database: word("database"), name: word("connectionName"), ..Default::default() };
            if p.name.is_empty() {
                p.name = word("profileName");
            }
            if let Some(port) = o.get("port").and_then(Value::as_u64).filter(|n| *n != 1433 && !p.server.contains(',')) {
                p.server = format!("{},{port}", p.server);
            }
            let title = p.title().to_string();
            if p.server.is_empty() || p.server.starts_with("{{") {
                // The template that VS Code puts into a new file.
                continue;
            }
            if !provider.eq_ignore_ascii_case("MSSQL") {
                out.skipped.push(format!("{title}: {provider} is not SQL Server"));
                continue;
            }
            match word("authenticationType").as_str() {
                "Integrated" => {}
                "SqlLogin" | "" => p.user = Some(word("user")),
                other => {
                    out.skipped.push(format!("{title}: signing in with {other} is not supported"));
                    continue;
                }
            }
            p.encryption = match o.get("encrypt") {
                Some(Value::Bool(false)) => Encrypt::Optional,
                Some(Value::String(s)) if s.eq_ignore_ascii_case("strict") => Encrypt::Strict,
                Some(Value::String(s)) if ["optional", "false", "no"].contains(&s.to_lowercase().as_str()) => Encrypt::Optional,
                _ => Encrypt::Mandatory,
            };
            p.trust_certificate = matches!(o.get("trustServerCertificate"), Some(Value::Bool(true)))
                || word("trustServerCertificate").eq_ignore_ascii_case("true");
            let id = c.get("groupId").or_else(|| o.get("groupId")).and_then(Value::as_str).unwrap_or("");
            (p.group, p.color) = groups.find(id);
            out.profiles.push(p);
        }
    }
    Ok(out)
}

/// Groups by their ID: name, group above, color.
struct Groups(HashMap<String, (String, String, Option<Color>)>);

impl Groups {
    fn read(v: Option<&Value>) -> Self {
        let one = |g: &Value| {
            let word = |k: &str| g.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            (word("id"), (word("name"), word("parentId"), Color::nearest(&word("color"))))
        };
        Self(v.and_then(Value::as_array).into_iter().flatten().map(one).collect())
    }

    /// `Work / Tests`, and the color of the nearest group that has one.
    fn find(&self, id: &str) -> (String, Option<Color>) {
        let (mut names, mut color, mut id) = (vec![], None, id.to_string());
        // A file that somebody edited may have groups inside of themselves.
        for _ in 0..10 {
            let Some((name, above, c)) = self.0.get(&id).filter(|g| !g.0.eq_ignore_ascii_case("ROOT")) else { break };
            names.insert(0, name.clone());
            color = color.or(*c);
            id.clone_from(above);
        }
        (names.join(" / "), color)
    }
}

/// Settings files may have comments and a comma after the last item.
fn plain_json(text: &str) -> String {
    let (mut out, mut chars) = (String::with_capacity(text.len()), text.chars().peekable());
    let mut inside = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                inside = !inside;
                out.push(c);
            }
            '\\' if inside => {
                out.push(c);
                out.extend(chars.next());
            }
            '/' if !inside && chars.peek() == Some(&'/') => while chars.next_if(|c| *c != '\n').is_some() {},
            '/' if !inside && chars.peek() == Some(&'*') => {
                let mut last = ' ';
                chars.next();
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            ']' | '}' if !inside => {
                let end = out.trim_end().len();
                if out[..end].ends_with(',') {
                    out.truncate(end - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Servers registered in SSMS. The groups are in the address of each one:
/// `/RegisteredServersStore/ServerGroup/DatabaseEngineServerGroup/ServerGroup/Work`.
fn registered(text: &str) -> Result<Imported, String> {
    let d = markup::Document::read(text);
    let mut out = Imported::default();
    let mut any = false;
    for e in (0..d.elements.len()).filter(|e| d.elements[*e].name == "RegisteredServer") {
        any = true;
        let below = |name: &str| d.child(e, name).map(|c| markup::unescape(d.elements[c].text).into_owned()).unwrap_or_default();
        let (name, server) = (below("Name"), below("ServerName"));
        let title = if name.is_empty() { server.clone() } else { name.clone() };
        let kind = below("ServerType");
        if !kind.is_empty() && kind != "DatabaseEngine" {
            out.skipped.push(format!("{title}: {kind} is not a database engine"));
            continue;
        }
        let string = below("ConnectionStringWithEncryptedPassword");
        // The password in it is encrypted for the user who registered the
        // server. A profile has no place for one, so it ends here.
        let parsed = Options::parse(&string).ok().map(|(o, _)| Profile::from_options(&o));
        let mut p = parsed.unwrap_or_default();
        if !server.is_empty() {
            p.server.clone_from(&server);
        }
        if p.server.is_empty() {
            out.skipped.push(format!("{title}: it has no server name"));
            continue;
        }
        p.name = if name.eq_ignore_ascii_case(&p.server) { String::new() } else { name };
        p.group = d.child(e, "Parent").map(|c| group_of(&d, c)).unwrap_or_default();
        out.profiles.push(p);
    }
    if any { Ok(out) } else { Err("There are no registered servers in this file.".into()) }
}

fn group_of(d: &markup::Document, parent: usize) -> String {
    let address = (parent..d.elements.len())
        .take_while(|i| *i == parent || d.elements[*i].parent.is_some_and(|p| p as usize >= parent))
        .find(|i| d.elements[*i].name == "Uri");
    let text = address.map(|i| markup::unescape(d.elements[i].text).into_owned()).unwrap_or_default();
    let mut names = vec![];
    let mut parts = text.split('/');
    while let Some(p) = parts.next() {
        if p == "ServerGroup" {
            names.extend(parts.next().filter(|n| *n != "DatabaseEngineServerGroup").map(plain));
        }
    }
    names.join(" / ")
}

/// `My%20group` as `My group`.
fn plain(address: &str) -> String {
    let (b, mut out, mut i) = (address.as_bytes(), vec![], 0);
    while i < b.len() {
        let code = (b[i] == b'%').then(|| address.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8(out).unwrap_or_else(|_| address.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_of_vs_code_and_azure_data_studio() {
        let i = import(
            r##"{
            // my settings
            "editor.fontSize": 12, /* "mssql.connections": [ */
            "url": "http://x//y",
            "datasource.connectionGroups": [
                { "name": "ROOT", "id": "r" },
                { "name": "Work", "id": "w", "parentId": "r", "color": "#A1634D" },
                { "name": "Tests", "id": "t", "parentId": "w" },
            ],
            "datasource.connections": [
                { "options": { "server": "srv1", "database": "Shop", "authenticationType": "SqlLogin", "user": "web", "password": "secret", "connectionName": "Shop test", "encrypt": "false", "trustServerCertificate": true }, "groupId": "t", "providerName": "MSSQL" },
                { "options": { "server": "pg" }, "providerName": "PGSQL" },
                { "options": { "server": "cloud", "authenticationType": "AzureMFA" }, "providerName": "MSSQL" },
            ],
            "mssql.connections": [
                { "server": "{{put-server-name-here}}" },
                { "server": ".\\SQLEXPRESS", "authenticationType": "Integrated", "profileName": "Local", "encrypt": "Strict", },
                { "server": "10.0.0.5", "port": 1444, "user": "sa", "encrypt": true, "password": "secret" }
            ]
        }"##,
        )
        .unwrap();
        let shown: Vec<String> = i
            .profiles
            .iter()
            .map(|p| {
                format!(
                    "{}|{}|{}|{:?}|{:?}|{}|{}",
                    p.name,
                    p.server,
                    p.database,
                    p.user.as_deref(),
                    p.encryption,
                    p.trust_certificate,
                    p.group
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                "Shop test|srv1|Shop|Some(\"web\")|Optional|true|Work / Tests",
                "Local|.\\SQLEXPRESS||None|Strict|false|",
                "|10.0.0.5,1444||Some(\"sa\")|Mandatory|false|"
            ]
        );
        assert!(i.profiles[0].color.is_some());
        let near = |t: &str| Color::nearest(t).map(Color::name);
        assert_eq!(
            ["#7048E8", "#1C7ED6", "#2F9E44", "#888", "#8A8A8A", "pink"].map(near),
            [Some("Purple"), Some("Blue"), Some("Green"), None, Some("Gray"), None]
        );
        assert_eq!(i.skipped, ["pg: PGSQL is not SQL Server", "cloud: signing in with AzureMFA is not supported"]);
        assert!(!format!("{i:?}").contains("secret"), "passwords are never taken");
        assert_eq!(import("{}"), Ok(Imported::default()));
        assert!(import("hello").is_err());
    }

    #[test]
    fn registered_servers_of_ssms() {
        let one = |name: &str, server: &str, group: &str, kind: &str, string: &str| {
            format!(
                "<document><data><RegisteredServers:RegisteredServer xmlns:RegisteredServers=\"r\"><RegisteredServers:Parent><sfc:Reference><sml:Uri>/RegisteredServersStore/ServerGroup/DatabaseEngineServerGroup{group}</sml:Uri></sfc:Reference></RegisteredServers:Parent>\
                 <RegisteredServers:Name type=\"string\">{name}</RegisteredServers:Name><RegisteredServers:Description type=\"string\" /><RegisteredServers:ServerName type=\"string\">{server}</RegisteredServers:ServerName>\
                 <RegisteredServers:ServerType type=\"ServerType\">{kind}</RegisteredServers:ServerType><RegisteredServers:ConnectionStringWithEncryptedPassword type=\"string\">{string}</RegisteredServers:ConnectionStringWithEncryptedPassword></RegisteredServers:RegisteredServer></data></document>"
            )
        };
        let text = format!(
            "<?xml version=\"1.0\"?>\n<model>{}{}{}</model>",
            one(
                "Shop &amp; more",
                "srv1",
                "/ServerGroup/Work/ServerGroup/Tests%20100%",
                "DatabaseEngine",
                "data source=srv1;user id=web;password=AQAAANCMnd8;initial catalog=Shop;encrypt=False;trust server certificate=True"
            ),
            one("srv2", "srv2", "", "DatabaseEngine", "data source=srv2;integrated security=True"),
            one("cube", "olap", "", "AnalysisServices", ""),
        );
        let i = import(&text).unwrap();
        let shown: Vec<String> = i
            .profiles
            .iter()
            .map(|p| format!("{}|{}|{}|{:?}|{:?}|{}", p.name, p.server, p.database, p.user.as_deref(), p.encryption, p.group))
            .collect();
        assert_eq!(shown, ["Shop & more|srv1|Shop|Some(\"web\")|Optional|Work / Tests 100%", "|srv2||None|Mandatory|"]);
        assert_eq!(i.skipped, ["cube: AnalysisServices is not a database engine"]);
        assert!(!format!("{i:?}").contains("AQAAANCMnd8"));
        assert!(import("<other/>").is_err());
    }
}
