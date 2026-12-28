//! Who may do what: logins and server roles, or the users and roles of a database,
//! and the permissions each was given.
//!
//! Every change is one statement, which can be shown before it runs.

use crate::rows::{Row, Table, quote, text_literal};
use crate::server::Server;
use results::{Column, ResultSet, Storage, Type};
use std::collections::HashMap;
use std::sync::Arc;
use tds::{Cancel, Error, Event};

/// Somebody who can be given a permission.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Principal {
    pub id: i32,
    pub name: String,
    /// Such as `SQL login`, `Windows user` or `role`.
    pub kind: String,
    pub is_role: bool,
    /// It came with the server and cannot be removed.
    pub fixed: bool,
    pub disabled: bool,
    /// The login of a user.
    pub login: String,
    /// A user whose login is gone, for example after a restore on another server.
    pub orphan: bool,
    /// The database that a login begins in, or the schema of a user.
    pub begins_in: String,
    /// The roles it is a member of, without `public`, which has everybody.
    pub roles: Vec<String>,
}

/// What a permission is about.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Securable {
    /// The server or the database as a whole.
    All,
    Schema(String),
    /// Schema and name, and a column if it is only for that.
    Object(String, String, Option<String>),
    Type(String, String),
    Login(String),
    /// Something that we do not write. It can be seen but not changed here.
    Other(String),
}

impl Securable {
    /// For people.
    pub fn title(&self) -> String {
        match self {
            Self::All => "everything here".into(),
            Self::Schema(s) => format!("schema {s}"),
            Self::Object(s, o, None) => format!("{s}.{o}"),
            Self::Object(s, o, Some(c)) => format!("{s}.{o}, column {c}"),
            Self::Type(s, t) => format!("type {s}.{t}"),
            Self::Login(l) => format!("login {l}"),
            Self::Other(o) => o.clone(),
        }
    }

    /// ` ON SCHEMA::[x]`
    fn sql(&self) -> String {
        match self {
            Self::All | Self::Other(_) => String::new(),
            Self::Schema(s) => format!(" ON SCHEMA::{}", quote(s)),
            Self::Object(s, o, c) => {
                let column = c.as_ref().map(|c| format!(" ({})", quote(c))).unwrap_or_default();
                format!(" ON OBJECT::{}.{}{column}", quote(s), quote(o))
            }
            Self::Type(s, t) => format!(" ON TYPE::{}.{}", quote(s), quote(t)),
            Self::Login(l) => format!(" ON LOGIN::{}", quote(l)),
        }
    }

    /// What `sys.fn_builtin_permissions` calls it.
    fn class(&self, server: bool) -> &'static str {
        match self {
            Self::All if server => "SERVER",
            Self::All | Self::Other(_) => "DATABASE",
            Self::Schema(_) => "SCHEMA",
            Self::Object(..) => "OBJECT",
            Self::Type(..) => "TYPE",
            Self::Login(_) => "LOGIN",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Permission {
    /// `GRANT`, `DENY` or `GRANT_WITH_GRANT_OPTION`.
    pub state: String,
    pub name: String,
    pub on: Securable,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Give {
    Grant,
    Deny,
    Revoke,
}

/// One change, for a server or for a database.
#[derive(Clone, PartialEq, Eq)]
pub enum AccessChange {
    /// A user for a login, or one without.
    NewUser {
        name: String,
        login: Option<String>,
    },
    NewRole {
        name: String,
        server: bool,
    },
    /// Without a password it is one of Windows.
    NewLogin {
        name: String,
        password: Option<String>,
    },
    Password {
        login: String,
        password: String,
    },
    Enable {
        login: String,
        on: bool,
    },
    /// Connects a user to a login again.
    Reconnect {
        user: String,
        login: String,
    },
    Remove {
        principal: Principal,
        server: bool,
    },
    Member {
        role: String,
        name: String,
        add: bool,
        server: bool,
    },
    Permission {
        give: Give,
        name: String,
        on: Securable,
        to: String,
        with_grant: bool,
    },
}

/// Passwords do not belong into messages, wherever they end up.
impl std::fmt::Debug for AccessChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.shown())
    }
}

impl AccessChange {
    /// The statement as it is sent.
    fn sql(&self) -> String {
        self.write(text_literal)
    }

    /// The statement for people, without the password.
    pub fn shown(&self) -> String {
        self.write(|_| "'***'".into())
    }

    fn write(&self, secret: impl Fn(&str) -> String) -> String {
        let role = |server: bool| if server { "SERVER ROLE" } else { "ROLE" };
        match self {
            Self::NewUser { name, login: Some(l) } => format!("CREATE USER {} FOR LOGIN {};", quote(name), quote(l)),
            Self::NewUser { name, login: None } => format!("CREATE USER {} WITHOUT LOGIN;", quote(name)),
            Self::NewRole { name, server } => format!("CREATE {} {};", role(*server), quote(name)),
            Self::NewLogin { name, password: Some(p) } => format!("CREATE LOGIN {} WITH PASSWORD = {};", quote(name), secret(p)),
            Self::NewLogin { name, password: None } => format!("CREATE LOGIN {} FROM WINDOWS;", quote(name)),
            Self::Password { login, password } => format!("ALTER LOGIN {} WITH PASSWORD = {};", quote(login), secret(password)),
            Self::Enable { login, on } => format!("ALTER LOGIN {} {};", quote(login), if *on { "ENABLE" } else { "DISABLE" }),
            Self::Reconnect { user, login } => format!("ALTER USER {} WITH LOGIN = {};", quote(user), quote(login)),
            Self::Remove { principal, server } => {
                let what = match (principal.is_role, server) {
                    (true, _) => role(*server),
                    (false, true) => "LOGIN",
                    (false, false) => "USER",
                };
                format!("DROP {what} {};", quote(&principal.name))
            }
            Self::Member { role: r, name, add, server } => {
                format!("ALTER {} {} {} MEMBER {};", role(*server), quote(r), if *add { "ADD" } else { "DROP" }, quote(name))
            }
            Self::Permission { give, name, on, to, with_grant } => {
                // The name comes from the server's own list, but better be sure.
                let name: String = name.chars().filter(|c| c.is_ascii_alphabetic() || *c == ' ').collect();
                let (on, to) = (on.sql(), quote(to));
                match give {
                    Give::Grant => format!("GRANT {name}{on} TO {to};"),
                    Give::Deny => format!("DENY {name}{on} TO {to};"),
                    // What was passed on goes as well, or the server refuses.
                    Give::Revoke => format!("REVOKE {name}{on} FROM {to}{};", if *with_grant { " CASCADE" } else { "" }),
                }
            }
        }
    }
}

impl Server {
    /// Everybody, of a database or without one of the server.
    pub async fn principals(&self, database: Option<&str>) -> Result<Vec<Principal>, Error> {
        let mut lease = self.lease(database.unwrap_or("master")).await?;
        let t = lease.query(if database.is_some() { USERS } else { LOGINS }).await?;
        let [all, members] = t.as_slice() else { return Ok(vec![]) };
        let mut roles: HashMap<i32, Vec<String>> = HashMap::new();
        for r in members.rows() {
            roles.entry(r.number("member") as i32).or_default().push(r.text("role"));
        }
        let one = |r: Row<'_>| {
            let id = r.number("id") as i32;
            Principal {
                id,
                name: r.text("name"),
                kind: r.text("kind"),
                is_role: r.flag("is_role"),
                fixed: r.flag("fixed"),
                disabled: r.flag("disabled"),
                login: r.text("login"),
                orphan: r.flag("orphan"),
                begins_in: r.text("begins_in"),
                roles: roles.remove(&id).unwrap_or_default(),
            }
        };
        Ok(all.rows().map(one).collect())
    }

    /// What somebody was given by name. What comes from roles is not here.
    pub async fn permissions(&self, database: Option<&str>, principal: i32) -> Result<Vec<Permission>, Error> {
        let mut lease = self.lease(database.unwrap_or("master")).await?;
        let t = lease.query_object(if database.is_some() { GIVEN } else { GIVEN_ON_SERVER }, principal).await?;
        let one = |r: Row<'_>| {
            let (schema, name) = (r.text("schema_name"), r.text("name"));
            let on = match r.text("class").as_str() {
                "DATABASE" | "SERVER" => Securable::All,
                "SCHEMA" => Securable::Schema(name),
                "OBJECT_OR_COLUMN" => Securable::Object(schema, name, r.maybe("column_name")),
                "TYPE" => Securable::Type(schema, name),
                "SERVER_PRINCIPAL" if !r.flag("is_role") => Securable::Login(name),
                other => Securable::Other(format!("{} {name}", other.to_lowercase().replace('_', " ")).trim().into()),
            };
            Permission { state: r.text("state"), name: r.text("permission"), on }
        };
        Ok(t.first().map(|t| t.rows().map(one).collect()).unwrap_or_default())
    }

    /// Permissions that can be given on something, in the order of their names.
    pub async fn permission_names(&self, database: Option<&str>, on: &Securable) -> Result<Vec<String>, Error> {
        let mut lease = self.lease(database.unwrap_or("master")).await?;
        let sql = format!(
            "SELECT permission_name AS name FROM sys.fn_builtin_permissions('{}') ORDER BY permission_name;",
            on.class(database.is_none())
        );
        let t = lease.query(&sql).await?;
        Ok(t.first().map(|t: &Table| t.rows().map(|r| r.text("name")).collect()).unwrap_or_default())
    }

    /// Schemas that something can be given on.
    pub async fn schema_names(&self, database: &str) -> Result<Vec<String>, Error> {
        let mut lease = self.lease(database).await?;
        // Those of the fixed roles are only there for old programs.
        let t = lease.query("SELECT name FROM sys.schemas WHERE schema_id < 16384 AND name NOT IN ('sys', 'INFORMATION_SCHEMA', 'guest') ORDER BY name;").await?;
        Ok(t.first().map(|t: &Table| t.rows().map(|r| r.text("name")).collect()).unwrap_or_default())
    }

    pub async fn change_access(&self, database: Option<&str>, change: &AccessChange) -> Result<(), Error> {
        let mut lease = self.lease(database.unwrap_or("master")).await?;
        let events = lease.connection()?.run_quietly(&change.sql(), &Cancel::default()).await?;
        // Permissions of oneself, `sa` and `dbo` cannot be changed. The server only
        // mentions that, as if everything went well.
        const NOT_FOR_THEM: u32 = 4624;
        let refused =
            events.into_iter().find_map(|e| if let Event::Message(m) = e { (m.number == NOT_FOR_THEM).then_some(m) } else { None });
        refused.map_or(Ok(()), |m| Err(Error::Server(vec![m])))
    }
}

/// People as rows for a grid.
pub fn principal_rows(all: &[Principal], server: bool) -> Arc<ResultSet> {
    let names: &[&str] =
        if server { &["Name", "Kind", "Roles", "Begins in", "State"] } else { &["Name", "Kind", "Roles", "Login", "Schema", "State"] };
    let column = |n: &&str| Column { name: (*n).into(), type_name: String::new(), ty: Type::Text, nullable: false };
    let (set, mut w) = ResultSet::new(names.iter().map(column).collect(), Arc::new(Storage::new(64 << 20)));
    for p in all {
        let state = if p.disabled {
            "Disabled"
        } else if p.orphan {
            "Its login is gone"
        } else {
            ""
        };
        let roles = p.roles.join(", ");
        let cells: Vec<&str> = if server {
            vec![&p.name, &p.kind, &roles, &p.begins_in, state]
        } else {
            vec![&p.name, &p.kind, &roles, &p.login, &p.begins_in, state]
        };
        cells.iter().enumerate().for_each(|(i, c)| w.str(i, c));
        // Far too little for the disk.
        let _ = w.end_row();
    }
    drop(w);
    set
}

pub fn permission_rows(all: &[Permission]) -> Arc<ResultSet> {
    let column = |n: &str| Column { name: n.into(), type_name: String::new(), ty: Type::Text, nullable: false };
    let (set, mut w) = ResultSet::new(["Given", "Permission", "On"].map(column).into(), Arc::new(Storage::new(64 << 20)));
    for p in all {
        w.str(
            0,
            match p.state.as_str() {
                "DENY" => "Denied",
                "GRANT_WITH_GRANT_OPTION" => "Granted, may pass it on",
                _ => "Granted",
            },
        );
        w.str(1, &p.name);
        w.str(2, &p.on.title());
        let _ = w.end_row();
    }
    drop(w);
    set
}

const LOGINS: &str = "\
SELECT p.principal_id AS id, p.name, CASE p.type WHEN 'S' THEN 'SQL login' WHEN 'U' THEN 'Windows user' WHEN 'G' THEN 'Windows group' WHEN 'R' THEN 'role' \
    ELSE LOWER(REPLACE(p.type_desc, '_', ' ')) END AS kind, CASE WHEN p.type = 'R' THEN 1 ELSE 0 END AS is_role, \
    CASE WHEN p.is_fixed_role = 1 OR p.principal_id IN (1, 2) THEN 1 ELSE 0 END AS fixed, p.is_disabled AS disabled, '' AS login, 0 AS orphan, p.default_database_name AS begins_in
FROM sys.server_principals p WHERE p.type IN ('S', 'U', 'G', 'R', 'E', 'X') AND p.name NOT LIKE '##%' ORDER BY is_role, p.name;
SELECT m.member_principal_id AS member, r.name AS role FROM sys.server_role_members m JOIN sys.server_principals r ON r.principal_id = m.role_principal_id ORDER BY r.name;";

const USERS: &str = "\
SELECT p.principal_id AS id, p.name, CASE p.type WHEN 'S' THEN CASE p.authentication_type WHEN 0 THEN 'user without login' WHEN 2 THEN 'user with password' ELSE 'SQL user' END \
    WHEN 'U' THEN 'Windows user' WHEN 'G' THEN 'Windows group' WHEN 'R' THEN 'role' WHEN 'A' THEN 'application role' \
    ELSE LOWER(REPLACE(p.type_desc, '_', ' ')) END AS kind, CASE WHEN p.type IN ('R', 'A') THEN 1 ELSE 0 END AS is_role, \
    CASE WHEN p.is_fixed_role = 1 OR p.principal_id < 5 THEN 1 ELSE 0 END AS fixed, 0 AS disabled, \
    CASE WHEN p.type IN ('S', 'U', 'G') AND p.authentication_type <> 0 THEN SUSER_SNAME(p.sid) END AS login, \
    CASE WHEN p.authentication_type = 1 AND SUSER_SNAME(p.sid) IS NULL THEN 1 ELSE 0 END AS orphan, p.default_schema_name AS begins_in
FROM sys.database_principals p WHERE p.name NOT IN ('sys', 'INFORMATION_SCHEMA') AND p.name NOT LIKE '##%' ORDER BY is_role, p.name;
SELECT m.member_principal_id AS member, r.name AS role FROM sys.database_role_members m JOIN sys.database_principals r ON r.principal_id = m.role_principal_id ORDER BY r.name;";

const GIVEN: &str = "\
SELECT p.state_desc AS state, p.permission_name AS permission, p.class_desc AS class, 0 AS is_role, \
    CASE p.class WHEN 1 THEN OBJECT_SCHEMA_NAME(p.major_id) WHEN 6 THEN (SELECT s.name FROM sys.types t JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE t.user_type_id = p.major_id) END AS schema_name, \
    CASE p.class WHEN 1 THEN OBJECT_NAME(p.major_id) WHEN 3 THEN SCHEMA_NAME(p.major_id) WHEN 4 THEN USER_NAME(p.major_id) WHEN 6 THEN TYPE_NAME(p.major_id) END AS name, \
    CASE WHEN p.class = 1 AND p.minor_id > 0 THEN COL_NAME(p.major_id, p.minor_id) END AS column_name
FROM sys.database_permissions p WHERE p.grantee_principal_id = @id AND p.state <> 'R' ORDER BY p.class, schema_name, name, column_name, p.permission_name;";

const GIVEN_ON_SERVER: &str = "\
SELECT p.state_desc AS state, p.permission_name AS permission, p.class_desc AS class, CASE WHEN o.type = 'R' THEN 1 ELSE 0 END AS is_role, \
    CONVERT(sysname, NULL) AS schema_name, o.name, CONVERT(sysname, NULL) AS column_name
FROM sys.server_permissions p LEFT JOIN sys.server_principals o ON p.class = 101 AND o.principal_id = p.major_id
WHERE p.grantee_principal_id = @id AND p.state <> 'R' ORDER BY p.class, o.name, p.permission_name;";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_change_is_a_statement() {
        let p = |is_role| Principal { name: "a]b".into(), is_role, ..Default::default() };
        let perm = |give, on, with_grant| AccessChange::Permission { give, name: "SELECT; DROP".into(), on, to: "ann".into(), with_grant };
        for (change, sql) in [
            (AccessChange::NewUser { name: "ann".into(), login: Some("CO\\ann".into()) }, "CREATE USER [ann] FOR LOGIN [CO\\ann];"),
            (AccessChange::NewUser { name: "app".into(), login: None }, "CREATE USER [app] WITHOUT LOGIN;"),
            (AccessChange::NewRole { name: "r".into(), server: true }, "CREATE SERVER ROLE [r];"),
            (AccessChange::NewLogin { name: "x".into(), password: Some("o'k".into()) }, "CREATE LOGIN [x] WITH PASSWORD = N'o''k';"),
            (AccessChange::NewLogin { name: "CO\\x".into(), password: None }, "CREATE LOGIN [CO\\x] FROM WINDOWS;"),
            (AccessChange::Enable { login: "x".into(), on: false }, "ALTER LOGIN [x] DISABLE;"),
            (AccessChange::Reconnect { user: "u".into(), login: "l".into() }, "ALTER USER [u] WITH LOGIN = [l];"),
            (AccessChange::Remove { principal: p(false), server: false }, "DROP USER [a]]b];"),
            (AccessChange::Remove { principal: p(false), server: true }, "DROP LOGIN [a]]b];"),
            (AccessChange::Remove { principal: p(true), server: false }, "DROP ROLE [a]]b];"),
            (
                AccessChange::Member { role: "db_owner".into(), name: "u".into(), add: true, server: false },
                "ALTER ROLE [db_owner] ADD MEMBER [u];",
            ),
            (perm(Give::Grant, Securable::All, false), "GRANT SELECT DROP TO [ann];"),
            (perm(Give::Deny, Securable::Schema("s".into()), false), "DENY SELECT DROP ON SCHEMA::[s] TO [ann];"),
            (
                perm(Give::Revoke, Securable::Object("s".into(), "t".into(), Some("c".into())), true),
                "REVOKE SELECT DROP ON OBJECT::[s].[t] ([c]) FROM [ann] CASCADE;",
            ),
        ] {
            assert_eq!(change.sql(), sql);
        }
        let secret = AccessChange::Password { login: "x".into(), password: "hunter2".into() };
        assert_eq!((secret.shown().as_str(), format!("{secret:?}")), ("ALTER LOGIN [x] WITH PASSWORD = '***';", secret.shown()));
        assert!(secret.sql().contains("hunter2"));
    }
}
