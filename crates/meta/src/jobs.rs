//! The jobs of SQL Server Agent: what they do, how they went, and starting one.
//!
//! Everything comes from the procedures in `msdb`, because whoever is only in one
//! of the `SQLAgent...` roles may call them but not read the tables.

use crate::rows::{Row, Table};
use crate::server::Server;
use results::{Column, ResultSet, Storage, Type};
use std::sync::Arc;
use tds::Error;

/// How a run or a step of it ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum JobOutcome {
    Failed,
    Succeeded,
    /// A step that is tried again.
    Retry,
    Stopped,
    Running,
    #[default]
    Unknown,
}

impl JobOutcome {
    fn of(n: Option<i64>) -> Self {
        match n {
            Some(0) => Self::Failed,
            Some(1) => Self::Succeeded,
            Some(2) => Self::Retry,
            Some(3) => Self::Stopped,
            Some(4) => Self::Running,
            _ => Self::Unknown,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Failed => "Failed",
            Self::Succeeded => "Succeeded",
            Self::Retry => "Tried again",
            Self::Stopped => "Stopped",
            Self::Running => "Running",
            Self::Unknown => "",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub category: String,
    pub owner: String,
    pub description: String,
    /// What it does now, such as `Running, step 2 (load)`. `None` when nothing.
    pub doing: Option<String>,
    pub last: JobOutcome,
    pub last_run: Option<String>,
    pub next_run: Option<String>,
    /// The master server that sent it here. Only there it can be changed.
    pub master: Option<String>,
    /// This is the master server, and the job runs on others.
    pub sent_out: bool,
}

/// Whether anything can run at all.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Agent {
    Runs,
    Stopped,
    /// Express has none.
    Missing,
    /// Not everybody may ask.
    #[default]
    Unknown,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct JobStep {
    pub number: i64,
    pub name: String,
    /// Such as `TSQL`, `CmdExec`, `PowerShell` or `SSIS`.
    pub kind: String,
    pub database: String,
    pub command: String,
    pub then: String,
    pub otherwise: String,
}

/// One line of the history: a whole run, or a step of it.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct JobRun {
    /// `None` for the whole run.
    pub step: Option<(i64, String)>,
    pub at: String,
    pub seconds: i64,
    pub outcome: JobOutcome,
    pub message: String,
}

/// Another server that runs a job of this one, and how it went there.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct JobTarget {
    pub server: String,
    pub last: JobOutcome,
    pub last_run: Option<String>,
    pub message: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct JobDetails {
    pub steps: Vec<JobStep>,
    /// Each in a sentence of the server.
    pub schedules: Vec<String>,
    /// The latest first. A run comes before its steps, and these in their order.
    pub history: Vec<JobRun>,
    /// More than that is not shown.
    pub cut: bool,
    /// Where a job of a master server runs. This server itself is not among them.
    pub targets: Vec<JobTarget>,
}

/// Lines of history that are kept.
const MOST: usize = 5_000;

impl Server {
    pub async fn jobs(&self) -> Result<(Agent, Vec<Job>), Error> {
        let mut lease = self.lease("msdb").await?;
        // It says no to whoever may not see the state of the server.
        let agent = match lease.query(AGENT).await {
            Ok(t) => match t.first().and_then(Table::first).map(|r| (r.number("edition"), r.maybe("status"))) {
                Some((4, None)) => Agent::Missing,
                Some((_, Some(s))) => {
                    if s == "4" {
                        Agent::Runs
                    } else {
                        Agent::Stopped
                    }
                }
                _ => Agent::Unknown,
            },
            Err(Error::Server(_)) => Agent::Unknown,
            Err(e) => return Err(e),
        };
        let me = lease.query("SELECT CONVERT(nvarchar(128), SERVERPROPERTY('ServerName')) AS name;").await?;
        let me = me.first().and_then(Table::first).map(|r| r.text("name")).unwrap_or_default();
        let t = lease.query("EXEC dbo.sp_help_job;").await?;
        let mut jobs: Vec<Job> = t.first().map(|t| t.rows().map(|r| job(r, &me)).collect()).unwrap_or_default();
        jobs.sort_by_cached_key(|j| (j.doing.is_none(), j.name.to_lowercase()));
        Ok((agent, jobs))
    }

    pub async fn job_details(&self, job: &str) -> Result<JobDetails, Error> {
        let id = guid(job);
        let mut lease = self.lease("msdb").await?;
        let steps = lease.query(&format!("EXEC dbo.sp_help_jobstep @job_id = '{id}';")).await?;
        let schedules = lease.query(&format!("EXEC dbo.sp_help_jobschedule @job_id = '{id}', @include_description = 1;")).await?;
        let history = lease.query(&format!("EXEC dbo.sp_help_jobhistory @job_id = '{id}', @mode = 'FULL';")).await?;
        let targets = match lease.query(&format!("EXEC dbo.sp_help_jobserver @job_id = '{id}', @show_last_run_details = 1;")).await {
            // 0 is this server.
            Ok(t) => t.first().map(|t| t.rows().filter(|r| r.number("server_id") != 0).map(target).collect()).unwrap_or_default(),
            // Whoever may see the job may not see this on every version. The rest is worth more.
            Err(Error::Server(_)) => vec![],
            Err(e) => return Err(e),
        };
        let steps: Vec<JobStep> = steps.first().map(|t| t.rows().map(step).collect()).unwrap_or_default();
        let sentence = |r: Row<'_>| {
            let off = if r.flag("enabled") { "" } else { " (turned off)" };
            format!("{}{off}: {}", r.text("schedule_name"), r.text("schedule_description"))
        };
        let schedules = schedules.first().map(|t| t.rows().map(sentence).collect()).unwrap_or_default();
        let mut lines = history.first().map(|t| t.rows().take(MOST + 1).map(run).collect::<Vec<_>>()).unwrap_or_default();
        let cut = lines.len() > MOST;
        lines.truncate(MOST);
        Ok(JobDetails { steps, schedules, history: in_order(lines), cut, targets })
    }

    /// Asks the Agent to start a job. It goes on after this returns.
    pub async fn start_job(&self, job: &str) -> Result<(), Error> {
        let mut lease = self.lease("msdb").await?;
        lease.query(&format!("EXEC dbo.sp_start_job @job_id = '{}';", guid(job))).await.map(|_| ())
    }

    pub async fn stop_job(&self, job: &str) -> Result<(), Error> {
        let mut lease = self.lease("msdb").await?;
        lease.query(&format!("EXEC dbo.sp_stop_job @job_id = '{}';", guid(job))).await.map(|_| ())
    }
}

/// Only what can be in one, wherever it came from.
fn guid(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_hexdigit() || *c == '-').collect()
}

/// Who sent a job here, if that was not this server. The name may be cut off.
fn master(from: &str, me: &str) -> Option<String> {
    let (from, me) = (from.trim(), me.to_lowercase());
    let here = from.is_empty() || from.eq_ignore_ascii_case("(local)") || me.is_empty() || me == from.to_lowercase();
    (!here && !(from.chars().count() == 30 && me.starts_with(&from.to_lowercase()))).then(|| from.to_string())
}

fn target(r: Row<'_>) -> JobTarget {
    let last_run = moment(r.number("last_run_date"), r.number("last_run_time"));
    JobTarget {
        server: r.text("server_name"),
        last: if last_run.is_some() { JobOutcome::of(Some(r.number("last_run_outcome"))) } else { JobOutcome::Unknown },
        last_run,
        message: r.text("last_outcome_message"),
    }
}

fn job(r: Row<'_>, me: &str) -> Job {
    let step = r.text("current_execution_step");
    let at = if step.is_empty() || step.starts_with("0 ") { String::new() } else { format!(", step {step}") };
    let doing = match r.number("current_execution_status") {
        1 => Some(format!("Running{at}")),
        2 => Some(format!("Waiting for a thread{at}")),
        3 => Some(format!("Waiting to try again{at}")),
        5 => Some("Suspended".into()),
        6 => Some(format!("Waiting for a step{at}")),
        7 => Some("Finishing".into()),
        _ => None,
    };
    let last_run = moment(r.number("last_run_date"), r.number("last_run_time"));
    Job {
        id: r.text("job_id"),
        name: r.text("name"),
        enabled: r.flag("enabled"),
        category: r.text("category"),
        owner: r.text("owner"),
        description: r.text("description"),
        doing,
        // For one that never ran, the server says 5, and older ones say 0.
        last: if last_run.is_some() { JobOutcome::of(Some(r.number("last_run_outcome"))) } else { JobOutcome::Unknown },
        last_run,
        next_run: moment(r.number("next_run_date"), r.number("next_run_time")),
        master: master(&r.text("originating_server"), me),
        sent_out: r.number("type") == 2,
    }
}

fn step(r: Row<'_>) -> JobStep {
    let next = |action: i64, step: i64| match action {
        1 => "End, succeeded".to_string(),
        2 => "End, failed".into(),
        3 => "Next step".into(),
        4 => format!("Step {step}"),
        _ => String::new(),
    };
    JobStep {
        number: r.number("step_id"),
        name: r.text("step_name"),
        kind: r.text("subsystem"),
        database: r.text("database_name"),
        command: r.text("command"),
        then: next(r.number("on_success_action"), r.number("on_success_step_id")),
        otherwise: next(r.number("on_fail_action"), r.number("on_fail_step_id")),
    }
}

fn run(r: Row<'_>) -> JobRun {
    let step = r.number("step_id");
    JobRun {
        step: (step > 0).then(|| (step, r.text("step_name"))),
        at: moment(r.number("run_date"), r.number("run_time")).unwrap_or_default(),
        seconds: seconds(r.number("run_duration")),
        outcome: JobOutcome::of(r.maybe("run_status").and_then(|s| s.parse().ok())),
        message: r.text("message"),
    }
}

/// The server gives the last line first. It writes a run down when it is over, so
/// that line comes before its steps, which are the wrong way round.
fn in_order(lines: Vec<JobRun>) -> Vec<JobRun> {
    let mut out: Vec<JobRun> = Vec::with_capacity(lines.len());
    let mut from = 0;
    for l in lines {
        if l.step.is_none() {
            out[from..].reverse();
            out.push(l);
            from = out.len();
        } else {
            out.push(l);
        }
    }
    out[from..].reverse();
    out
}

/// `20261228` and `23000` are half past two at night. 0 is never.
fn moment(date: i64, time: i64) -> Option<String> {
    (date > 0).then(|| {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            date / 10_000,
            date / 100 % 100,
            date % 100,
            time / 10_000,
            time / 100 % 100,
            time % 100
        )
    })
}

/// `13005` is an hour, 30 minutes and 5 seconds.
fn seconds(duration: i64) -> i64 {
    duration / 10_000 * 3600 + duration / 100 % 100 * 60 + duration % 100
}

/// `1:30:05`, or `12 s`.
fn long(seconds: i64) -> String {
    match seconds {
        s if s < 60 => format!("{s} s"),
        s => format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
    }
}

/// Texts as rows for a grid.
fn rows<const N: usize>(columns: [&str; N], lines: impl Iterator<Item = [String; N]>) -> Arc<ResultSet> {
    let column = |n: &str| Column { name: n.into(), type_name: String::new(), ty: Type::Text, nullable: false };
    let (set, mut w) = ResultSet::new(columns.map(column).into(), Arc::new(Storage::new(64 << 20)));
    for l in lines {
        l.iter().enumerate().for_each(|(c, t)| w.str(c, t));
        // Far too little for the disk.
        let _ = w.end_row();
    }
    drop(w);
    set
}

pub fn job_rows(jobs: &[Job]) -> Arc<ResultSet> {
    rows(
        ["Job", "Now", "Last run", "Last outcome", "Next run", "Turned on", "Category", "Owner", "Description"],
        jobs.iter().map(|j| {
            [
                j.name.clone(),
                j.doing.clone().unwrap_or_default(),
                j.last_run.clone().unwrap_or_default(),
                j.last.name().into(),
                j.next_run.clone().unwrap_or_default(),
                if j.enabled { "Yes" } else { "No" }.into(),
                j.category.clone(),
                j.owner.clone(),
                j.description.clone(),
            ]
        }),
    )
}

pub fn history_rows(history: &[JobRun]) -> Arc<ResultSet> {
    rows(
        ["Started", "Step", "Outcome", "Time", "Message"],
        history.iter().map(|r| {
            let step = r.step.as_ref().map_or("The whole job".into(), |(n, name)| format!("   {n} {name}"));
            [r.at.clone(), step, r.outcome.name().into(), long(r.seconds), r.message.clone()]
        }),
    )
}

pub fn step_rows(steps: &[JobStep]) -> Arc<ResultSet> {
    rows(
        ["Step", "Name", "Kind", "Database", "Command", "If it succeeds", "If it fails"],
        steps.iter().map(|s| {
            [
                s.number.to_string(),
                s.name.clone(),
                s.kind.clone(),
                s.database.clone(),
                s.command.clone(),
                s.then.clone(),
                s.otherwise.clone(),
            ]
        }),
    )
}

const AGENT: &str = "SELECT CONVERT(int, SERVERPROPERTY('EngineEdition')) AS edition, \
    (SELECT MIN(s.status) FROM sys.dm_server_services s WHERE s.servicename LIKE N'SQL Server Agent%') AS status;";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_the_agent_are_times() {
        assert_eq!(moment(20261228, 23005).as_deref(), Some("2026-12-28 02:30:05"));
        assert_eq!(moment(20261228, 0).as_deref(), Some("2026-12-28 00:00:00"));
        assert_eq!(moment(0, 0), None);
        assert_eq!((seconds(13005), seconds(1_000_000), seconds(7)), (5405, 360_000, 7));
        assert_eq!((long(5405), long(7), long(60)), ("1:30:05".into(), "7 s".into(), "0:01:00".into()));
        assert_eq!(guid("7a15'; DROP TABLE x--"), "7a15DABE--");
    }

    #[test]
    fn only_another_server_is_a_master() {
        for here in ["", "(local)", "box\\one", "BOX\\ONE"] {
            assert_eq!(master(here, "BOX\\One"), None, "{here}");
        }
        assert_eq!(master("BOX", "BOX\\ONE").as_deref(), Some("BOX"));
        let long = "a-computer-with-a-long-name\\and-an-instance";
        assert_eq!(master(&long[..30], long), None);
        // Nobody told us who we are, so nothing is claimed.
        assert_eq!(master("BOX", ""), None);
    }

    #[test]
    fn a_run_comes_before_its_steps() {
        let line = |step: i64, at: &str| JobRun { step: (step > 0).then(|| (step, "s".into())), at: at.into(), ..Default::default() };
        // As the server gives it. The newest run is not over yet.
        let got = in_order(vec![line(2, "c"), line(1, "c"), line(0, "b"), line(3, "b"), line(1, "b"), line(0, "a"), line(0, "0")]);
        let short: Vec<String> = got.iter().map(|r| format!("{}{}", r.at, r.step.as_ref().map_or(0, |s| s.0))).collect();
        assert_eq!(short, ["c1", "c2", "b0", "b1", "b3", "a0", "00"]);
    }
}
