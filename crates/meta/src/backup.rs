//! Backups of databases, and databases from backups.
//!
//! Nothing here overwrites by itself: a backup is added to its file, and a
//! database that exists is only replaced when that was asked for.

use crate::rows::{Table, quote, text_literal};
use crate::server::Server;
use results::Storage;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use tds::{Cancel, Connection, Error, Event};

/// How far a backup or restore is, and a way to stop it.
#[derive(Debug, Default)]
pub struct Work {
    pub percent: AtomicU32,
    pub cancel: Cancel,
}

/// What a dialog needs to know before it asks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupFacts {
    /// Where the server puts backups when nobody says otherwise.
    pub folder: Option<String>,
    /// Express editions refuse it.
    pub can_compress: bool,
    /// Without the log since the last backup there is nothing to back up of it.
    pub keeps_log: bool,
    pub may_backup: bool,
    /// When the last full backup ended, not counting copies.
    pub last_full: Option<String>,
    /// The time on the server, for the name of a file: `2026-12-27 23:10`.
    pub now: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BackupKind {
    #[default]
    Full,
    /// What has changed since the last full one.
    Differential,
    Log,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Backup {
    pub database: String,
    pub kind: BackupKind,
    /// A path on the server.
    pub file: String,
    /// Leaves the order of the regular backups alone.
    pub copy_only: bool,
    pub compress: bool,
    /// Reads it again afterwards.
    pub verify: bool,
}

impl Backup {
    pub fn script(&self) -> String {
        let (what, file) = (if self.kind == BackupKind::Log { "LOG" } else { "DATABASE" }, text_literal(&self.file));
        // Adding is the server's own default. It is written down, because the
        // other choice would lose what is in the file.
        let mut with = vec!["NOINIT", "CHECKSUM"];
        if self.kind == BackupKind::Differential {
            with.insert(0, "DIFFERENTIAL");
        } else if self.copy_only {
            with.insert(0, "COPY_ONLY");
        }
        if self.compress {
            with.push("COMPRESSION");
        }
        let mut sql = format!("BACKUP {what} {} TO DISK = {file}\n    WITH {}, STATS = 5;\nGO\n", quote(&self.database), with.join(", "));
        if self.verify {
            // The file may have others in it, so the newest of this database is meant.
            let _ = write!(
                sql,
                "DECLARE @position int = (SELECT TOP (1) s.position FROM msdb.dbo.backupset s JOIN msdb.dbo.backupmediafamily f ON f.media_set_id = s.media_set_id\n    \
                 WHERE s.database_name = {} AND f.physical_device_name = {file} ORDER BY s.backup_set_id DESC);\n\
                 RESTORE VERIFYONLY FROM DISK = {file} WITH FILE = @position, CHECKSUM, STATS = 5;\nGO\n",
                text_literal(&self.database)
            );
        }
        sql
    }
}

/// One backup in a file.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct BackupSet {
    pub position: i64,
    pub kind: Option<BackupKind>,
    pub database: String,
    pub server: String,
    pub finished: String,
    pub bytes: i64,
    pub copy_only: bool,
    /// Major version of the server that made it.
    pub version: i64,
    first: u128,
    last: u128,
    checkpoint: u128,
    /// The checkpoint of the full backup that a differential one needs.
    base: u128,
}

/// A file of the database that is in a backup.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct BackupFile {
    pub name: String,
    pub path: String,
    pub is_log: bool,
    pub bytes: i64,
}

/// Which backups have to be restored, in order, to get to one of them.
pub fn chain(sets: &[BackupSet], wanted: i64) -> Result<Vec<i64>, String> {
    let of = |p: i64| sets.iter().find(|s| s.position == p);
    let Some(goal) = of(wanted) else { return Err("This backup is not in the file.".into()) };
    let same = |s: &&BackupSet| s.database == goal.database && s.position <= wanted;
    let full_of =
        |d: &BackupSet| sets.iter().filter(same).find(|f| f.kind == Some(BackupKind::Full) && f.checkpoint == d.base).map(|f| f.position);
    match goal.kind {
        Some(BackupKind::Full) => Ok(vec![wanted]),
        Some(BackupKind::Differential) => full_of(goal)
            .map(|f| vec![f, wanted])
            .ok_or_else(|| "The full backup that this differential one needs is not in the file.".into()),
        Some(BackupKind::Log) => {
            const MISSING: &str = "Not all backups of the log from a full backup up to this one are in the file.";
            // The newest start from which every log follows without a gap.
            let starts = sets.iter().filter(same).filter(|s| matches!(s.kind, Some(BackupKind::Full | BackupKind::Differential)));
            for start in starts.collect::<Vec<_>>().into_iter().rev() {
                let mut all = match start.kind {
                    Some(BackupKind::Differential) => match full_of(start) {
                        Some(f) => vec![f, start.position],
                        None => continue,
                    },
                    _ => vec![start.position],
                };
                let mut reached = start.last;
                for l in sets.iter().filter(same).filter(|s| s.kind == Some(BackupKind::Log)) {
                    if l.last > reached && l.first <= reached {
                        all.push(l.position);
                        reached = l.last;
                    }
                }
                if all.last() == Some(&wanted) {
                    return Ok(all);
                }
            }
            Err(MISSING.into())
        }
        None => Err("Backups of single files can only be restored with a script of your own.".into()),
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Restore {
    /// A path on the server.
    pub file: String,
    /// Positions in the file and whether each is one of the log. See [`chain`].
    pub sets: Vec<(i64, bool)>,
    pub database: String,
    /// Names of the files in the backup, and where to put each.
    pub files: Vec<(String, String)>,
    /// Throws away the database that has this name now.
    pub replace: bool,
    /// Another backup will follow, so the database cannot be used yet.
    pub more_follow: bool,
}

impl Restore {
    pub fn script(&self) -> String {
        let (name, literal, file) = (quote(&self.database), text_literal(&self.database), text_literal(&self.file));
        let mut sql = "USE master;\nGO\n".to_string();
        if self.replace {
            let _ = write!(sql, "IF DB_ID({literal}) IS NOT NULL ALTER DATABASE {name} SET SINGLE_USER WITH ROLLBACK IMMEDIATE;\nGO\n");
        }
        for (i, (position, is_log)) in self.sets.iter().enumerate() {
            let last = i + 1 == self.sets.len();
            let mut with = vec![format!("FILE = {position}")];
            if i == 0 {
                with.extend(self.files.iter().map(|(n, to)| format!("MOVE {} TO {}", text_literal(n), text_literal(to))));
                if self.replace {
                    with.push("REPLACE".into());
                } else {
                    // Without this the server would write over a database of the
                    // same name, if its log is not kept, and say nothing.
                    let _ = writeln!(sql, "IF DB_ID({literal}) IS NOT NULL THROW 50000, 'There is a database with this name already.', 1;");
                }
            }
            with.push(if last && !self.more_follow { "RECOVERY" } else { "NORECOVERY" }.into());
            with.push("STATS = 5".into());
            let what = if *is_log { "LOG" } else { "DATABASE" };
            let _ = write!(sql, "RESTORE {what} {name} FROM DISK = {file}\n    WITH {};\nGO\n", with.join(",\n    "));
        }
        if self.replace && !self.more_follow {
            let _ = write!(sql, "ALTER DATABASE {name} SET MULTI_USER;\nGO\n");
        }
        sql
    }

    /// Opens the old database for everybody again if it was not replaced after
    /// all, for example because the file is damaged.
    fn undo(&self) -> Option<String> {
        let (name, literal) = (quote(&self.database), text_literal(&self.database));
        self.replace.then(|| {
            format!("IF EXISTS (SELECT 1 FROM sys.databases WHERE name = {literal} AND state = 0) ALTER DATABASE {name} SET MULTI_USER;")
        })
    }
}

/// The server opens the file, with its own rights and on its own computer. Its words do
/// not say so. The number of the Windows error is the same in every language.
fn explained(e: Error) -> Error {
    let Error::Server(mut m) = e else { return e };
    for m in m.iter_mut().filter(|m| m.number == 3201) {
        if m.text.contains(" 5(") {
            m.text.push_str(" It is the account the SQL Server runs under that must be allowed to use this folder and file.");
        } else if m.text.contains(" 3(") {
            m.text.push_str(" The folder has to be there on the computer of the server.");
        }
    }
    Error::Server(m)
}

impl Server {
    pub async fn backup_facts(&self, database: &str) -> Result<BackupFacts, Error> {
        let mut lease = self.lease(&self.options().database).await?;
        let t = lease.query(&FACTS.replace("$database", &text_literal(database))).await?;
        let mut facts = t
            .first()
            .and_then(Table::first)
            .map(|r| BackupFacts {
                folder: r.maybe("folder").filter(|f| !f.trim().is_empty()),
                can_compress: r.flag("can_compress"),
                keeps_log: r.flag("keeps_log"),
                may_backup: r.flag("may_backup"),
                last_full: None,
                now: r.text("now"),
            })
            .unwrap_or_default();
        // Not everybody may ask these two, and they are only good to know.
        if facts.folder.is_none()
            && let Ok(t) = lease.query(FOLDER).await
        {
            facts.folder = t.first().and_then(Table::first).and_then(|r| r.maybe("folder")).filter(|f| !f.trim().is_empty());
        }
        if let Ok(t) = lease.query(&LAST.replace("$database", &text_literal(database))).await {
            facts.last_full = t.first().and_then(Table::first).and_then(|r| r.maybe("finished"));
        }
        Ok(facts)
    }

    /// The backups in a file on the server.
    pub async fn backups_in(&self, file: &str) -> Result<Vec<BackupSet>, Error> {
        let mut lease = self.lease(&self.options().database).await?;
        let t = lease.query(&format!("RESTORE HEADERONLY FROM DISK = {};", text_literal(file))).await.map_err(explained)?;
        let number = |t: String| t.split('.').next().and_then(|t| t.parse().ok()).unwrap_or(0);
        let rows = t.iter().flat_map(Table::rows).map(|r| BackupSet {
            position: r.number("Position"),
            kind: match r.number("BackupType") {
                1 => Some(BackupKind::Full),
                2 => Some(BackupKind::Log),
                5 => Some(BackupKind::Differential),
                _ => None,
            },
            database: r.text("DatabaseName"),
            server: r.text("ServerName"),
            finished: r.text("BackupFinishDate").split('.').next().unwrap_or("").into(),
            bytes: r.number("BackupSize"),
            copy_only: r.flag("IsCopyOnly"),
            version: r.number("SoftwareVersionMajor"),
            first: number(r.text("FirstLSN")),
            last: number(r.text("LastLSN")),
            checkpoint: number(r.text("CheckpointLSN")),
            base: number(r.text("DifferentialBaseLSN")),
        });
        Ok(rows.collect())
    }

    /// The files a database of this backup has.
    pub async fn files_in(&self, file: &str, position: i64) -> Result<Vec<BackupFile>, Error> {
        let mut lease = self.lease(&self.options().database).await?;
        let t = lease.query(&format!("RESTORE FILELISTONLY FROM DISK = {} WITH FILE = {position};", text_literal(file))).await?;
        let rows = t.iter().flat_map(Table::rows).map(|r| BackupFile {
            name: r.text("LogicalName"),
            path: r.text("PhysicalName"),
            is_log: r.text("Type") == "L",
            bytes: r.number("Size"),
        });
        Ok(rows.collect())
    }

    /// Where the files of a new database go: beside those of others, named after
    /// the database.
    pub async fn places_for(&self, database: &str, files: &[BackupFile]) -> Result<Vec<(String, String)>, Error> {
        let mut lease = self.lease(&self.options().database).await?;
        let t = lease.query(FOLDERS).await?;
        let (data, log) = t.first().and_then(Table::first).map(|r| (r.text("data"), r.text("log"))).unwrap_or_default();
        Ok(places(database, files, &data, &log))
    }

    pub async fn back_up(&self, b: &Backup, work: &Work) -> Result<(), Error> {
        self.run_batches("master", &b.script(), work).await.map_err(explained)
    }

    /// If it is stopped or fails in the middle, the database stays unfinished,
    /// and the server says so in its list.
    pub async fn restore(&self, r: &Restore, work: &Work) -> Result<(), Error> {
        let done = self.run_batches("master", &r.script(), work).await.map_err(explained);
        if done.is_err()
            && let Some(undo) = r.undo()
            && let Ok(mut lease) = self.lease("master").await
        {
            let _ = lease.query(&undo).await;
        }
        done
    }

    /// Runs one batch after the other on a connection of its own, up to the
    /// first error.
    pub(crate) async fn run_batches(&self, database: &str, script: &str, work: &Work) -> Result<(), Error> {
        let mut o = self.options().clone();
        o.database = database.into();
        let (errors, percent) = (Arc::new(Mutex::new(vec![])), Arc::new(AtomicU32::new(0)));
        let (e, p) = (errors.clone(), percent.clone());
        let mut c = Connection::connect(&o, &work.cancel, move |event| {
            const PROGRESS: u32 = 3211;
            if let Event::Message(m) = event {
                if m.number == PROGRESS {
                    let n = m.text.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0);
                    p.store(n, Relaxed);
                } else if m.is_error() {
                    e.lock().unwrap_or_else(PoisonError::into_inner).push(m);
                }
            }
        })
        .await?;
        let storage = Arc::new(Storage::new(1 << 20));
        for b in tsql::batches(script, &tsql::lex(script)) {
            let sql = &script[b.text];
            if sql.trim().is_empty() {
                continue;
            }
            let mut run = std::pin::pin!(c.run(sql, &work.cancel, &storage));
            let done = loop {
                tokio::select! {
                    r = &mut run => break r,
                    () = tokio::time::sleep(std::time::Duration::from_millis(100)) => work.percent.store(percent.load(Relaxed), Relaxed),
                }
            };
            work.percent.store(percent.load(Relaxed), Relaxed);
            let failed = std::mem::take(&mut *errors.lock().unwrap_or_else(PoisonError::into_inner));
            if !failed.is_empty() {
                return Err(Error::Server(failed));
            }
            done?;
        }
        c.close().await;
        Ok(())
    }
}

fn places(database: &str, files: &[BackupFile], data: &str, log: &str) -> Vec<(String, String)> {
    // Windows does not allow these in the name of a file.
    let base: String = database.chars().map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
    let folder = |own: &str, path: &str| {
        let slash = if own.contains('/') || own.is_empty() && path.contains('/') { '/' } else { '\\' };
        // A server that does not say where: then where they were.
        let place =
            if own.trim().is_empty() { path.rsplit_once(['\\', '/']).map_or("", |p| p.0) } else { own.trim_end_matches(['\\', '/']) };
        format!("{place}{slash}")
    };
    let (mut rows, mut logs) = (0, 0);
    let one = |f: &BackupFile| {
        let count = if f.is_log { &mut logs } else { &mut rows };
        *count += 1;
        let number = if *count > 1 { format!("_{count}") } else { String::new() };
        let ending = match (f.is_log, *count) {
            (true, _) => "_log.ldf",
            (false, 1) => ".mdf",
            (false, _) => ".ndf",
        };
        let name = format!("{base}{number}{ending}");
        (f.name.clone(), format!("{}{name}", folder(if f.is_log { log } else { data }, &f.path)))
    };
    files.iter().map(one).collect()
}

const FACTS: &str = "\
SELECT CONVERT(nvarchar(4000), SERVERPROPERTY('InstanceDefaultBackupPath')) AS folder, \
    CASE WHEN CONVERT(nvarchar(200), SERVERPROPERTY('Edition')) LIKE '%Express%' OR CONVERT(nvarchar(200), SERVERPROPERTY('Edition')) LIKE 'Web%' \
        THEN 0 ELSE 1 END AS can_compress, \
    CASE WHEN d.recovery_model = 3 THEN 0 ELSE 1 END AS keeps_log, ISNULL(HAS_PERMS_BY_NAME(QUOTENAME(d.name), 'DATABASE', 'BACKUP DATABASE'), 0) AS may_backup, \
    CONVERT(char(16), GETDATE(), 120) AS now
FROM sys.databases d WHERE d.name = $database;";

const FOLDER: &str = "DECLARE @p nvarchar(4000); EXEC master.dbo.xp_instance_regread N'HKEY_LOCAL_MACHINE', \
    N'Software\\Microsoft\\MSSQLServer\\MSSQLServer', N'BackupDirectory', @p OUTPUT; SELECT @p AS folder;";

/// Not those of a database of the same name that is gone. The time of a backup
/// has no fractions of a second, that of the database has.
const LAST: &str = "\
SELECT CONVERT(char(16), MAX(b.backup_finish_date), 120) AS finished FROM msdb.dbo.backupset b JOIN sys.databases d ON d.name = b.database_name \
WHERE d.name = $database AND b.type = 'D' AND b.is_copy_only = 0 AND b.backup_finish_date >= DATEADD(second, -1, d.create_date);";

const FOLDERS: &str = "SELECT ISNULL(CONVERT(nvarchar(4000), SERVERPROPERTY('InstanceDefaultDataPath')), '') AS data, \
    ISNULL(CONVERT(nvarchar(4000), SERVERPROPERTY('InstanceDefaultLogPath')), '') AS log;";

#[cfg(test)]
mod tests {
    use super::*;

    fn set(position: i64, kind: BackupKind, first: u128, last: u128, checkpoint: u128, base: u128) -> BackupSet {
        BackupSet { position, kind: Some(kind), database: "d".into(), first, last, checkpoint, base, ..Default::default() }
    }

    #[test]
    fn a_backup_brings_those_it_needs() {
        use BackupKind::{Differential as D, Full as F, Log as L};
        let all = [
            set(1, F, 10, 20, 10, 0),
            set(2, L, 5, 30, 10, 0),
            set(3, D, 35, 40, 35, 10),
            set(4, L, 30, 50, 10, 0),
            set(5, L, 50, 60, 10, 0),
        ];
        assert_eq!(chain(&all, 1), Ok(vec![1]));
        assert_eq!(chain(&all, 3), Ok(vec![1, 3]));
        assert_eq!(chain(&all, 2), Ok(vec![1, 2]));
        // The differential one makes the logs before it unnecessary.
        assert_eq!(chain(&all, 5), Ok(vec![1, 3, 4, 5]));
        // One log is missing.
        let gap: Vec<_> = all.iter().filter(|s| s.position != 4).cloned().collect();
        assert!(chain(&gap, 5).unwrap_err().contains("Not all"));
        let no_full: Vec<_> = all.iter().filter(|s| s.position != 1).cloned().collect();
        assert!(chain(&no_full, 3).unwrap_err().contains("full backup"));
        assert!(chain(&all, 9).is_err());
    }

    #[test]
    fn scripts_never_overwrite_by_themselves() {
        let b = Backup { database: "a]b".into(), file: "C:\\it's.bak".into(), copy_only: true, verify: true, ..Default::default() };
        let s = b.script();
        assert!(
            s.starts_with("BACKUP DATABASE [a]]b] TO DISK = N'C:\\it''s.bak'\n    WITH COPY_ONLY, NOINIT, CHECKSUM, STATS = 5;"),
            "{s}"
        );
        assert!(s.contains("RESTORE VERIFYONLY") && !s.contains(" INIT") && !s.contains("COMPRESSION"));
        let d = Backup { kind: BackupKind::Differential, copy_only: true, ..b.clone() }.script();
        assert!(d.contains("WITH DIFFERENTIAL, NOINIT") && !d.contains("COPY_ONLY"), "the server refuses both together");
        let r = Restore { file: "f".into(), sets: vec![(1, false), (3, true)], database: "x".into(), ..Default::default() };
        let s = r.script();
        assert!(s.contains("IS NOT NULL THROW") && !s.contains("REPLACE") && !s.contains("SINGLE_USER"), "{s}");
        assert!(s.find("NORECOVERY").unwrap() < s.find("RESTORE LOG").unwrap() && s.contains("    RECOVERY,"), "{s}");
        let s = Restore { replace: true, ..r }.script();
        assert!(s.contains("REPLACE") && s.contains("SINGLE_USER") && s.contains("MULTI_USER") && !s.contains("THROW"), "{s}");
    }

    #[test]
    fn files_are_named_after_the_database() {
        let f = |name: &str, path: &str, is_log| BackupFile { name: name.into(), path: path.into(), is_log, bytes: 0 };
        let files = [f("a", "D:\\old\\a.mdf", false), f("b", "D:\\old\\b.ndf", false), f("l", "E:\\log\\a.ldf", true)];
        let to = |data, log| places("n:w", &files, data, log).into_iter().map(|p| p.1).collect::<Vec<_>>();
        assert_eq!(to("C:\\data\\", "C:\\log"), ["C:\\data\\n_w.mdf", "C:\\data\\n_w_2.ndf", "C:\\log\\n_w_log.ldf"]);
        assert_eq!(to("", ""), ["D:\\old\\n_w.mdf", "D:\\old\\n_w_2.ndf", "E:\\log\\n_w_log.ldf"]);
        assert_eq!(to("/var/opt/mssql/data/", "/var/opt/mssql/data/")[2], "/var/opt/mssql/data/n_w_log.ldf");
    }
}
