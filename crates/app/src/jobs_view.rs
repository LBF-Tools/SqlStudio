//! The jobs of SQL Server Agent: a list, and the history and steps of one.

use crate::ask::ask;
use crate::grid::{Grid, GridEvent, grouped};
use crate::shared::kept;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, resizable::resizable_panel, resizable::v_resizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use meta::{Agent, Job, JobDetails, JobOutcome, JobTarget, Server, history_rows, job_rows, step_rows};
use session::Engine;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// How often it is read again while a job runs.
const PAUSE: Duration = Duration::from_secs(3);

/// Lines about other servers, so that the history keeps its room.
const MOST_TARGETS: usize = 5;

/// How a job of a master server went on one of the others.
fn told(t: &JobTarget) -> String {
    let Some(at) = &t.last_run else { return format!("Runs on {}. It has not reported anything yet.", t.server) };
    let message = if t.message.trim().is_empty() { String::new() } else { format!(". {}", t.message.trim()) };
    format!("Runs on {}. Last run {at}: {}{message}", t.server, if t.last.name().is_empty() { "not known how" } else { t.last.name() })
}

pub enum JobsEvent {
    /// The status bar has news.
    Changed,
    /// A whole value of a list.
    Value {
        title: String,
        text: String,
    },
    Notice {
        text: String,
        error: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    History,
    Steps,
}

pub struct JobsView {
    engine: Rc<Engine>,
    server: Arc<Server>,
    production: bool,
    reading: bool,
    /// It was drawn since it was read, so somebody looks at it.
    seen: bool,
    error: Option<String>,
    agent: Agent,
    jobs: Vec<Job>,
    grid: Option<Entity<Grid>>,
    chosen: Option<Job>,
    /// Counts questions about one job, so that an old answer is not used.
    asked: u64,
    details: Option<Result<JobDetails, String>>,
    part: Part,
    part_grid: Option<Entity<Grid>>,
    /// A job was just told to start or stop. The Agent takes a moment, so the list
    /// is read once more even if nothing seems to run.
    unsettled: bool,
    focus: FocusHandle,
    events: Vec<Subscription>,
}

impl EventEmitter<JobsEvent> for JobsView {}

impl JobsView {
    pub fn new(engine: Rc<Engine>, server: Arc<Server>, production: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut v = Self {
            engine,
            server,
            production,
            reading: false,
            seen: false,
            error: None,
            agent: Agent::Unknown,
            jobs: vec![],
            grid: None,
            chosen: None,
            asked: 0,
            details: None,
            part: Part::History,
            part_grid: None,
            unsettled: false,
            focus: cx.focus_handle(),
            events: vec![],
        };
        v.read(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(PAUSE).await;
                let there = this.update_in(cx, |v, window, cx| {
                    let busy = v.unsettled || v.jobs.iter().any(|j| j.doing.is_some());
                    // After an error, only somebody who presses F5 tries again.
                    if busy && v.error.is_none() && std::mem::take(&mut v.seen) && !v.is_selecting(cx) {
                        v.unsettled = false;
                        v.read(window, cx);
                    }
                });
                if there.is_err() {
                    return; // the tab was closed
                }
            }
        })
        .detach();
        v
    }

    /// New rows would take away what somebody is about to copy.
    fn is_selecting(&self, cx: &App) -> bool {
        self.grid.iter().chain(&self.part_grid).any(|g| g.read(cx).is_selecting())
    }

    pub fn status(&self) -> String {
        if self.error.is_some() {
            return "The jobs could not be read".into();
        }
        if self.grid.is_none() {
            return "Reading the jobs...".into();
        }
        let part = |n: usize, what: &str| if n > 0 { format!(", {n} {what}") } else { String::new() };
        let running = self.jobs.iter().filter(|j| j.doing.is_some()).count();
        let failed = self.jobs.iter().filter(|j| j.last == JobOutcome::Failed).count();
        let n = self.jobs.len();
        format!(
            "{n} {}{}{}. F5 reads again",
            if n == 1 { "job" } else { "jobs" },
            part(running, "running"),
            part(failed, "failed the last time")
        )
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.grid {
            Some(g) => g.update(cx, |g, cx| g.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    pub fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.reading, true) {
            return;
        }
        let server = self.server.clone();
        let work = self.engine.spawn(async move { server.jobs().await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                v.reading = false;
                match done {
                    Ok((agent, jobs)) => {
                        (v.agent, v.error) = (agent, None);
                        v.fill(jobs, window, cx);
                    }
                    Err(e) => v.error = Some(e.to_string()),
                }
                cx.emit(JobsEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.emit(JobsEvent::Changed);
        cx.notify();
    }

    fn fill(&mut self, jobs: Vec<Job>, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.jobs, jobs);
        let set = job_rows(&self.jobs);
        if let Some(g) = &self.grid {
            let new = &self.jobs;
            let same = |r: u64| {
                let id = &old.get(usize::try_from(r).ok()?)?.id;
                new.iter().position(|j| j.id == *id).map(|i| i as u64)
            };
            g.update(cx, |g, cx| g.replace(set, same, cx));
        } else {
            let grid = cx.new(|cx| Grid::new(set, cx));
            self.events.push(cx.subscribe_in(&grid, window, |v, _, e: &GridEvent, window, cx| {
                if matches!(e, GridEvent::Moved) {
                    v.choose(false, window, cx);
                } else {
                    v.pass_on(e, cx);
                }
            }));
            if self.focus.is_focused(window) {
                grid.update(cx, |g, cx| g.focus(window, cx));
            }
            self.grid = Some(grid);
        }
        self.choose(true, window, cx);
    }

    fn pass_on(&self, e: &GridEvent, cx: &mut Context<Self>) {
        match e {
            GridEvent::Failed(text) => cx.emit(JobsEvent::Notice { text: text.clone(), error: true }),
            GridEvent::Note(text) => cx.emit(JobsEvent::Notice { text: text.clone(), error: false }),
            GridEvent::Open { title, text } => cx.emit(JobsEvent::Value { title: title.clone(), text: text.clone() }),
            GridEvent::Edited | GridEvent::Moved => {}
            GridEvent::Changed => {
                cx.emit(JobsEvent::Changed);
                cx.notify();
            }
        }
    }

    /// Reads more about the job that is chosen now.
    fn choose(&mut self, again: bool, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.grid.as_ref().and_then(|g| g.read(cx).chosen()).and_then(|r| usize::try_from(r).ok());
        let now = row.and_then(|r| self.jobs.get(r)).cloned();
        let same = now.as_ref().map(|j| &j.id) == self.chosen.as_ref().map(|j| &j.id);
        self.chosen = now;
        cx.notify();
        if same && !again {
            return;
        }
        if !same {
            (self.details, self.part_grid) = (None, None);
        }
        self.asked += 1;
        let Some(id) = self.chosen.as_ref().map(|j| j.id.clone()) else { return };
        let (server, number) = (self.server.clone(), self.asked);
        let work = self.engine.spawn(async move { server.job_details(&id).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                if v.asked == number {
                    let done = done.map_err(|e| e.to_string());
                    if v.details.as_ref() != Some(&done) {
                        v.details = Some(done);
                        v.fill_part(window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn show_part(&mut self, part: Part, window: &mut Window, cx: &mut Context<Self>) {
        self.part = part;
        self.part_grid = None;
        self.fill_part(window, cx);
    }

    fn fill_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let Some(Ok(d)) = &self.details else {
            self.part_grid = None;
            return;
        };
        let set = if self.part == Part::History { history_rows(&d.history) } else { step_rows(&d.steps) };
        if let Some(g) = &self.part_grid {
            // New lines of the history come on top, so the place is counted from below.
            let (old, new) = (g.read(cx).set().rows(), set.rows());
            return g.update(cx, |g, cx| g.replace(set, |r| (r + new).checked_sub(old), cx));
        }
        let grid = cx.new(|cx| Grid::new(set, cx));
        // The one of the list stays, that of the part before goes.
        self.events.truncate(1);
        self.events.push(cx.subscribe_in(&grid, window, |v, _, e: &GridEvent, _, cx| v.pass_on(e, cx)));
        self.part_grid = Some(grid);
    }

    // ---- Starting and stopping ---------------------------------------------------------

    fn ask_to(&mut self, start: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(j) = self.chosen.clone() else { return };
        let place = &self.server.options().server;
        let mut lines = vec![if self.production { format!("PRODUCTION: {place}") } else { place.clone() }];
        if !j.description.trim().is_empty() {
            lines.push(j.description.chars().take(200).collect());
        }
        lines.push(if start {
            "It begins now, with its first step, whatever its schedule says.".into()
        } else {
            "The step that runs now is broken off, and the ones after it do not run. What was done before stays.".into()
        });
        if j.sent_out {
            lines.push(
                "This job belongs to other servers: each of them is told, and does it when it asks for its orders the next time.".into(),
            );
        }
        if start && !j.enabled {
            lines.push("This job is turned off, so it only runs when somebody starts it.".into());
        }
        let me = cx.entity().downgrade();
        let (title, yes) = if start { (format!("Start {}?", j.name), "Start job") } else { (format!("Stop {}?", j.name), "Stop job") };
        ask(title, lines, yes, window, cx, move |window, cx| {
            let _ = me.update(cx, |v, cx| v.do_it(j.clone(), start, window, cx));
        });
    }

    fn do_it(&mut self, j: Job, start: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (server, id) = (self.server.clone(), j.id.clone());
        let work = self.engine.spawn(async move { if start { server.start_job(&id).await } else { server.stop_job(&id).await } });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                let text = match &done {
                    Ok(()) if start => format!("{} was told to start.", j.name),
                    Ok(()) => format!("{} was told to stop.", j.name),
                    Err(e) => format!("{} could not be {}: {e}", j.name, if start { "started" } else { "stopped" }),
                };
                cx.emit(JobsEvent::Notice { text, error: done.is_err() });
                if done.is_ok() {
                    v.unsettled = true;
                    v.read(window, cx);
                }
            });
        })
        .detach();
    }

    // ---- Drawing -----------------------------------------------------------------------

    fn about(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (muted, border, danger) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger);
        let line = |t: String, color| div().flex_none().px_3().py_1().text_sm().text_color(color).child(t);
        let Some(j) = &self.chosen else {
            return line("Choose a job to see how it went.".into(), muted).into_any_element();
        };
        let runs = j.doing.is_some();
        let part = |v: &Self, part: Part, id: &'static str, cx: &mut Context<Self>| {
            let b = Button::new(id).label(id).small().aria_selected(v.part == part);
            let b = if v.part == part { b.secondary() } else { b.ghost() };
            b.on_click(cx.listener(move |v, _, window, cx| v.show_part(part, window, cx)))
        };
        let name = match &j.doing {
            Some(d) => format!("{}: {d}", j.name),
            None => j.name.clone(),
        };
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .child(part(self, Part::History, "History", cx))
            .child(part(self, Part::Steps, "Steps", cx))
            .child(div().flex_1().min_w_0().px_2().truncate().text_sm().child(name))
            .child(
                div().debug_selector(|| "job-start".into()).child(
                    Button::new("job-start")
                        .icon(Icon::new(if runs { IconName::Square } else { IconName::Play }))
                        .label(if runs { "Stop job..." } else { "Start job..." })
                        .small()
                        .ghost()
                        .on_click(cx.listener(move |v, _, window, cx| v.ask_to(!runs, window, cx))),
                ),
            );
        let details = match &self.details {
            None => vec![line("Reading...".into(), muted)],
            Some(Err(e)) => vec![line(e.clone(), danger)],
            Some(Ok(d)) if self.part == Part::Steps => {
                let mut all: Vec<Div> = d.schedules.iter().map(|s| line(s.clone(), muted)).collect();
                if all.is_empty() {
                    all.push(line("It has no schedule, so it only runs when somebody starts it.".into(), muted));
                }
                all
            }
            Some(Ok(d)) if d.history.is_empty() => vec![line("There is no history of it.".into(), muted)],
            Some(Ok(d)) if d.cut => vec![line(format!("Only the last {} lines are shown.", grouped(d.history.len() as u64)), muted)],
            Some(Ok(_)) => vec![],
        };
        let mut places = vec![];
        if let Some(m) = &j.master {
            places.push(line(format!("The master server {m} sent this job. It can only be changed there."), muted));
        }
        if let Some(Ok(d)) = &self.details {
            // Where it failed comes first, because not all of them may fit.
            let (bad, good): (Vec<_>, Vec<_>) = d.targets.iter().partition(|t| t.last == JobOutcome::Failed);
            let all = bad.into_iter().chain(good).map(|t| line(told(t), if t.last == JobOutcome::Failed { danger } else { muted }));
            places.extend(all.take(MOST_TARGETS));
            if d.targets.len() > MOST_TARGETS {
                places.push(line(format!("It runs on {} servers in all.", d.targets.len()), muted));
            }
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .children(places)
            .children(details)
            .children(self.part_grid.as_ref().map(|g| div().flex_1().min_h_0().child(kept(g, window))))
            .into_any_element()
    }

    #[cfg(test)]
    pub fn grid(&self) -> Option<&Entity<Grid>> {
        self.grid.as_ref()
    }
    #[cfg(test)]
    pub fn is_reading(&self) -> bool {
        self.reading || (self.chosen.is_some() && self.details.is_none())
    }
    #[cfg(test)]
    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }
    #[cfg(test)]
    pub fn details(&self) -> Option<&JobDetails> {
        self.details.as_ref()?.as_ref().ok()
    }
    #[cfg(test)]
    pub fn part_rows(&self, cx: &App) -> Option<u64> {
        self.part_grid.as_ref().map(|g| g.read(cx).set().rows())
    }
    #[cfg(test)]
    pub fn show_steps(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_part(Part::Steps, window, cx);
    }
}

impl Render for JobsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.seen = true;
        let (muted, border, danger) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger);
        let line = |t: &str, color| div().flex_none().px_3().py_1().text_sm().text_color(color).child(t.to_string());
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .child(div().flex_1().px_1().text_sm().child("Jobs of SQL Server Agent"))
            .child(
                Button::new("jobs-read")
                    .icon(Icon::new(IconName::RefreshCw))
                    .label("Read again")
                    .tooltip("Read again (F5)")
                    .small()
                    .ghost()
                    .disabled(self.reading)
                    .on_click(cx.listener(|v, _, window, cx| v.read(window, cx))),
            );
        let agent = match self.agent {
            Agent::Missing => Some("This is an Express edition, which has no SQL Server Agent. Jobs can be kept here, but they never run."),
            Agent::Stopped => Some("SQL Server Agent does not run on this server, so no job starts."),
            Agent::Runs | Agent::Unknown => None,
        };
        let body = match &self.grid {
            None => line(if self.error.is_some() { "" } else { "Reading the jobs..." }, muted).into_any_element(),
            Some(g) => {
                let empty = self.jobs.is_empty() && !self.reading;
                let list = div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .when(empty, |d| d.child(line("There are no jobs here, or none that this login may see.", muted)))
                    .child(div().flex_1().min_h_0().child(kept(g, window)));
                v_resizable("jobs")
                    .child(resizable_panel().child(list))
                    .child(resizable_panel().child(self.about(window, cx)))
                    .into_any_element()
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .child(bar)
            .children(self.error.as_ref().map(|e| line(&format!("{e} Press F5 to try again."), danger)))
            .children(agent.map(|t| line(t, muted)))
            .child(div().flex_1().min_h_0().child(body))
    }
}
