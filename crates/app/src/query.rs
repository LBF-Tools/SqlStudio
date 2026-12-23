//! One query tab: editor, connection, results and messages.

use crate::ask::ask;
use crate::commands::*;
use crate::connect::Login;
use crate::edit::{self, Edit, Stops};
use crate::explorer::Dragged;
use crate::grid::{Grid, GridEvent, grouped};
use crate::highlight;
use crate::shared::Shared;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, Position};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, resizable::resizable_panel, resizable::v_resizable};
use gpui_kit::*;
use local::{Entry, Script as File};
use results::{Area, Format, Job, ResultSet, View, write_excel};
use session::{Engine, Info, Outcome, Script, Session, Update};
use std::cell::RefCell;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tds::Error;
use tokio::sync::mpsc::UnboundedReceiver;
use tsql::RiskKind;

/// Memory for one run's results before they go to a temp file.
const RESULT_MEMORY: usize = 256 << 20;
/// How often a running query repaints. Rows arrive much faster than that.
const REFRESH: Duration = Duration::from_millis(50);
/// How long the server may take to stop before we offer to disconnect.
const PATIENCE: Duration = Duration::from_secs(2);
/// Results shown as text stop here; an export has no limit.
const TEXT_ROWS: u64 = 100_000;
const TEXT_BYTES: usize = 5 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Connecting,
    Ready,
    Running,
    /// Never connected, or the connection is gone.
    Offline,
}

pub enum TabEvent {
    Connected,
    ConnectFailed {
        text: String,
        certificate: bool,
    },
    /// Something is waiting to run, but there is no connection or no password.
    NeedsConnection,
    /// The status bar has news.
    Changed,
    /// The tab moved to another database.
    DatabaseChanged,
    /// A script ran that may have added, changed or removed objects.
    ObjectsChanged,
    /// The text changed, so it should be kept safe.
    Edited,
    /// The user wants to see a whole value.
    OpenValue {
        title: String,
        text: String,
    },
    /// Something to tell the user outside of the results.
    Notice {
        text: String,
        error: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Results,
    Messages,
}

struct Line {
    text: SharedString,
    error: bool,
    /// Editor line to jump to, from 1.
    goto: Option<u32>,
}

/// A connection being tried. The tab keeps its old one until this works.
struct Candidate {
    number: u64,
    session: Session,
    login: Login,
}

/// The script that is running, for the history.
struct Ran {
    time: u64,
    server: String,
    database: String,
    sql: String,
}

/// Results as text, in a read-only editor.
struct TextResults {
    editor: Entity<EditorState>,
    /// The editor holds the results of the last run.
    ready: bool,
    /// Replacing it stops a slow one from coming back later.
    work: Option<Task<()>>,
}

pub struct QueryTab {
    pub title: SharedString,
    /// The file on disk, once there is one.
    pub file: Option<File>,
    pub login: Option<Login>,
    pub editor: Entity<EditorState>,
    engine: Rc<Engine>,
    session: Option<Session>,
    /// Number of the session in use, and of the last one made.
    current: u64,
    made: u64,
    candidate: Option<Candidate>,
    pub status: Status,
    pub database: String,
    pub in_transaction: bool,
    pub info: Option<Info>,
    /// The text differs from the file, or was typed in a tab without one.
    pub edited: bool,
    /// Counts changes, so that saving can tell whether more was typed.
    pub revision: u64,
    pub like_application: bool,
    as_text: bool,
    grids: Vec<Entity<Grid>>,
    /// How many message lines came before each grid.
    grids_at: Vec<usize>,
    active_grid: usize,
    text_results: Option<TextResults>,
    window: AnyWindowHandle,
    /// Shared with the frame being drawn. A new run gets a new list.
    lines: Rc<RefCell<Vec<Line>>>,
    pane: Pane,
    show_results: bool,
    started: Option<Instant>,
    elapsed: Option<Duration>,
    /// When Stop was pressed, until the server confirms.
    stopping: Option<Instant>,
    outcome: Option<Outcome>,
    /// Waits for a connection.
    queued: Option<Script>,
    ran: Option<Ran>,
    /// The running script may change objects.
    changes_objects: bool,
    export: Option<(Arc<Job>, u64)>,
    /// Places left to fill in after a snippet.
    stops: Stops,
    messages_focus: FocusHandle,
    _changes: Subscription,
    grid_events: Vec<Subscription>,
}

impl EventEmitter<TabEvent> for QueryTab {}

impl QueryTab {
    /// Makes a tab without a connection.
    pub fn new(title: SharedString, text: String, engine: Rc<Engine>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx).language("sql").line_number(true).default_value(text);
            e.set_highlighter_factory(highlight::factory(), cx);
            e
        });
        let changes = cx.subscribe(&editor, |t: &mut Self, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                t.changed(cx);
            }
        });
        Self {
            title,
            file: None,
            login: None,
            editor,
            engine,
            session: None,
            current: 0,
            made: 0,
            candidate: None,
            status: Status::Offline,
            database: String::new(),
            in_transaction: false,
            info: None,
            edited: false,
            revision: 0,
            like_application: false,
            as_text: false,
            grids: vec![],
            grids_at: vec![],
            active_grid: 0,
            text_results: None,
            window: window.window_handle(),
            lines: Rc::default(),
            pane: Pane::Messages,
            show_results: false,
            started: None,
            elapsed: None,
            stopping: None,
            outcome: None,
            queued: None,
            ran: None,
            changes_objects: false,
            export: None,
            stops: Stops::default(),
            messages_focus: cx.focus_handle(),
            _changes: changes,
            grid_events: vec![],
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        self.edited = true;
        cx.emit(TabEvent::Edited);
        cx.notify();
    }

    pub fn focus_editor(&self, window: &mut Window, cx: &mut App) {
        self.editor.update(cx, |e, cx| e.focus(window, cx));
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text().to_string()
    }

    /// Connects and then runs all of the text. For our own statements only,
    /// because nothing is asked first.
    pub fn connect_and_run(&mut self, login: Login, cx: &mut Context<Self>) {
        self.queued = Some(self.selected(cx));
        self.connect(login, cx);
    }

    /// Puts text where it was dropped, or at the caret.
    fn drop_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let at = window.mouse_position();
        self.editor.update(cx, |e, cx| {
            let (offset, _) = e.index_for_mouse_position(at);
            e.set_selected_range(offset..offset, cx);
            e.replace(text, window, cx);
            e.focus(window, cx);
        });
    }

    /// Remembers where to connect without doing it.
    pub fn set_login(&mut self, login: Login) {
        self.database.clone_from(&login.profile.database);
        self.login = Some(login);
    }

    pub fn is_production(&self) -> bool {
        self.login.as_ref().is_some_and(|l| l.profile.production)
    }

    // ---- Connection ----------------------------------------------------------

    /// Connects. A connection the tab already has stays until the new one works.
    pub fn connect(&mut self, login: Login, cx: &mut Context<Self>) {
        let same = self.login.as_ref().is_some_and(|l| l.profile.server == login.profile.server);
        // After a lost connection, go back to the database the tab was on.
        let database = if same && self.session.is_none() { self.database.clone() } else { String::new() };
        let mut options = login.options(&database);
        options.like_application = self.like_application;
        let (session, updates) = self.engine.open(options, RESULT_MEMORY);
        self.made += 1;
        if self.login.is_none() {
            // Known from the start, so that a crash while connecting keeps it.
            self.set_login(login.clone());
        }
        self.candidate = Some(Candidate { number: self.made, session, login });
        if self.session.is_none() {
            self.status = Status::Connecting;
        }
        self.listen(self.made, updates, cx);
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    fn listen(&self, number: u64, mut updates: UnboundedReceiver<Update>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(first) = updates.recv().await {
                let alive = this.update(cx, |t, cx| {
                    // Everything that has already arrived costs one repaint.
                    let mut next = Some(first);
                    while let Some(u) = next {
                        t.receive(number, u, cx);
                        next = updates.try_recv().ok();
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return; // the tab was closed
                }
            }
        })
        .detach();
    }

    fn receive(&mut self, number: u64, u: Update, cx: &mut Context<Self>) {
        if self.session.is_some() && number == self.current {
            self.apply(u, cx);
            return;
        }
        // Not in use yet, or replaced since.
        let Some(c) = self.candidate.take_if(|c| c.number == number) else { return };
        match u {
            Update::Connected(info) => {
                self.current = number;
                self.session = Some(c.session); // the old one disconnects
                self.login = Some(c.login);
                self.info = Some(info);
                self.status = Status::Ready;
                self.in_transaction = false;
                cx.emit(TabEvent::Connected);
                if let Some(script) = self.queued.take() {
                    let again = self.outcome == Some(Outcome::Lost);
                    self.start(script, cx);
                    if again {
                        self.say("Connected again. Temp tables, settings and open transactions from before are gone.", false, None);
                    }
                }
            }
            Update::ConnectFailed(e) => {
                self.queued = None;
                if self.session.is_none() {
                    self.status = Status::Offline;
                    self.say(&e.to_string(), true, None);
                    self.show(Pane::Messages);
                }
                cx.emit(TabEvent::ConnectFailed { text: e.to_string(), certificate: matches!(e, Error::Tls(_)) });
            }
            _ => self.candidate = Some(c),
        }
        cx.emit(TabEvent::Changed);
    }

    fn apply(&mut self, u: Update, cx: &mut Context<Self>) {
        match u {
            Update::Connected(_) | Update::ConnectFailed(_) | Update::Started => {}
            Update::Results(set) => {
                let (n, grid) = (self.grids.len(), cx.new(|cx| Grid::new(set, cx)));
                self.grid_events.push(cx.subscribe(&grid, move |t: &mut Self, _, e: &GridEvent, cx| t.grid_event(n, e, cx)));
                self.grids.push(grid);
                self.grids_at.push(self.lines.borrow().len());
                if self.grids.len() == 1 {
                    self.show(Pane::Results);
                }
            }
            Update::RowsAffected(n) => self.say(&format!("({n} {} affected)", if n == 1 { "row" } else { "rows" }), false, None),
            Update::Message(n) => {
                let error = n.message.is_error();
                if let Some(h) = n.heading() {
                    self.say(&h, true, n.editor_line);
                }
                self.say(&n.message.text, error, n.editor_line);
            }
            Update::State { database, in_transaction } => {
                if self.database != database {
                    self.database = database;
                    cx.emit(TabEvent::DatabaseChanged);
                }
                self.in_transaction = in_transaction;
            }
            Update::Refused(text) => cx.emit(TabEvent::Notice { text, error: true }),
            Update::Finished { outcome, elapsed } => self.finished(outcome, elapsed, cx),
        }
        cx.emit(TabEvent::Changed);
    }

    fn finished(&mut self, outcome: Outcome, elapsed: Duration, cx: &mut Context<Self>) {
        self.status = if outcome == Outcome::Lost { Status::Offline } else { Status::Ready };
        self.elapsed = Some(elapsed);
        self.started = None;
        self.stopping = None;
        self.outcome = Some(outcome);
        if let Some(r) = self.ran.take() {
            let outcome = match outcome {
                Outcome::Completed => "completed",
                Outcome::Errors => "errors",
                Outcome::Cancelled => "cancelled",
                Outcome::Lost => "lost",
            };
            let e = Entry {
                time: r.time,
                server: r.server,
                database: r.database,
                milliseconds: elapsed.as_millis() as u64,
                rows: self.row_count(cx),
                outcome: outcome.into(),
                sql: r.sql,
            };
            Shared::record(e, cx);
        }
        match outcome {
            Outcome::Cancelled => self.say("Query was cancelled.", true, None),
            Outcome::Lost => {
                self.session = None;
                self.in_transaction = false;
                self.say("The connection was lost. Running a query connects again.", true, None);
            }
            Outcome::Completed if self.lines.borrow().is_empty() => self.say("Commands completed successfully.", false, None),
            _ => {}
        }
        if std::mem::take(&mut self.changes_objects) {
            cx.emit(TabEvent::ObjectsChanged);
        }
        for g in &self.grids {
            g.update(cx, |g, cx| g.finished(cx));
        }
        if self.grids.is_empty() || matches!(outcome, Outcome::Errors | Outcome::Lost) {
            self.show(Pane::Messages);
        }
        if self.as_text {
            self.write_text(cx);
        }
    }

    fn grid_event(&mut self, n: usize, e: &GridEvent, cx: &mut Context<Self>) {
        self.active_grid = n;
        match e {
            GridEvent::Changed => cx.emit(TabEvent::Changed),
            GridEvent::Failed(text) => cx.emit(TabEvent::Notice { text: text.clone(), error: true }),
            GridEvent::Open { title, text } => cx.emit(TabEvent::OpenValue { title: title.clone(), text: text.clone() }),
        }
    }

    fn say(&mut self, text: &str, error: bool, goto: Option<u32>) {
        let mut lines = self.lines.borrow_mut();
        lines.extend(text.lines().map(|l| Line { text: l.to_string().into(), error, goto }));
        if text.is_empty() {
            lines.push(Line { text: "".into(), error, goto });
        }
    }

    fn show(&mut self, pane: Pane) {
        self.pane = pane;
        self.show_results = true;
    }

    /// Asks the server whether a transaction is open. `None` when there is
    /// nobody to ask, or a query is still running.
    pub fn ask_for_transaction(&self) -> Option<tokio::sync::oneshot::Receiver<bool>> {
        self.session.as_ref().filter(|_| self.status == Status::Ready).map(Session::has_transaction)
    }

    pub fn use_database(&mut self, name: &str, cx: &mut Context<Self>) {
        match &self.session {
            Some(s) => s.run_quietly(format!("USE [{}]", name.replace(']', "]]"))),
            None => self.database = name.into(),
        }
        cx.emit(TabEvent::Changed);
    }

    pub fn toggle_like_application(&mut self, cx: &mut Context<Self>) {
        self.like_application = !self.like_application;
        if let Some(s) = &self.session {
            s.run_quietly(format!("SET ARITHABORT {}", if self.like_application { "OFF" } else { "ON" }));
        }
        let text = if self.like_application {
            "Queries now run with the settings of a .NET application, so they get the same plans as it does."
        } else {
            "Queries now run with the settings of SSMS."
        };
        cx.emit(TabEvent::Notice { text: text.into(), error: false });
        cx.emit(TabEvent::Changed);
    }

    // ---- Running -------------------------------------------------------------

    /// The selection, or everything when nothing is selected.
    fn selected(&self, cx: &App) -> Script {
        let e = self.editor.read(cx);
        let (text, range) = (e.text().to_string(), e.selected_range());
        if range.is_empty() { Script { text, first_line: Some(0), parse_only: false } } else { part(&text, range) }
    }

    pub fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request(self.selected(cx), window, cx);
    }

    pub fn execute_statement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let script = {
            let e = self.editor.read(cx);
            let text = e.text().to_string();
            tsql::statement_at(&text, e.cursor()).map(|r| part(&text, r))
        };
        if let Some(s) = script {
            self.request(s, window, cx);
        }
    }

    pub fn parse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request(Script { parse_only: true, ..self.selected(cx) }, window, cx);
    }

    /// Runs SQL bound to a key, with the name or selection put in.
    fn run_shortcut(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (selection, name) = {
            let e = self.editor.read(cx);
            let (text, range) = (e.text().to_string(), e.selected_range());
            let selection = text[range.clone()].trim().to_string();
            let name = if range.is_empty() { tsql::name_at(&text, e.cursor()).map(str::to_string) } else { Some(selection.clone()) };
            (selection, name.filter(|n| !n.is_empty()))
        };
        let name = name.map(|n| format!("N'{}'", n.replace('\'', "''"))).unwrap_or_default();
        let text = sql.replace("{name}", &name).replace("{selection}", &selection);
        self.request(Script { text, first_line: None, parse_only: false }, window, cx);
    }

    /// Runs a script, after a question if it would change more than was meant.
    fn request(&mut self, script: Script, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Running | Status::Connecting) || script.text.trim().is_empty() {
            return;
        }
        let production = self.is_production();
        let warn = Shared::settings(cx).warn_unsafe || production;
        let risks: Vec<String> = if script.parse_only || !warn { vec![] } else { tsql::risks(&script.text) }
            .into_iter()
            .filter_map(|r| match r.kind {
                RiskKind::UpdateAll => Some(format!("UPDATE {} has no WHERE, so it changes every row.", r.name)),
                RiskKind::DeleteAll => Some(format!("DELETE {} has no WHERE, so it deletes every row.", r.name)),
                RiskKind::Truncate if production => Some(format!("TRUNCATE TABLE {} deletes every row.", r.name)),
                RiskKind::Drop if production => Some(format!("DROP {} removes it for good.", r.name)),
                _ => None,
            })
            .collect();
        if risks.is_empty() {
            self.go(script, cx);
            return;
        }
        const SHOWN: usize = 5;
        let server = self.login.as_ref().map(|l| l.profile.server.clone()).unwrap_or_default();
        let place = format!("{}{server}, {}", if production { "PRODUCTION: " } else { "" }, self.database);
        let mut lines = vec![place];
        lines.extend(risks.iter().take(SHOWN).cloned());
        if risks.len() > SHOWN {
            lines.push(format!("And {} more.", risks.len() - SHOWN));
        }
        let me = cx.entity().downgrade();
        ask("Run this?", lines, "Run anyway", window, cx, move |_, cx| {
            let _ = me.update(cx, |t, cx| t.go(script.clone(), cx));
        });
    }

    fn go(&mut self, script: Script, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Running | Status::Connecting) {
            return;
        }
        if self.session.is_some() {
            self.start(script, cx);
            return;
        }
        self.queued = Some(script);
        match self.login.clone().filter(|l| !l.lacks_password()) {
            Some(login) => self.connect(login, cx),
            None => cx.emit(TabEvent::NeedsConnection),
        }
    }

    /// The user gave up on connecting, so nothing waits any more.
    pub fn forget_queued(&mut self) {
        self.queued = None;
    }

    fn start(&mut self, script: Script, cx: &mut Context<Self>) {
        let ran = self.login.as_ref().filter(|l| !l.profile.no_history && !script.parse_only).map(|l| Ran {
            time: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            server: l.profile.server.clone(),
            database: self.database.clone(),
            sql: script.text.trim().into(),
        });
        let changes_objects = !script.parse_only && tsql::changes_objects(&script.text);
        if !self.session.as_ref().is_some_and(|s| s.run(script)) {
            return;
        }
        self.changes_objects = changes_objects;
        self.ran = ran;
        self.grids.clear();
        self.grid_events.clear();
        self.grids_at.clear();
        self.active_grid = 0;
        if let Some(t) = &mut self.text_results {
            (t.ready, t.work) = (false, None);
        }
        self.lines = Rc::default();
        self.outcome = None;
        self.elapsed = None;
        self.started = Some(Instant::now());
        self.status = Status::Running;
        self.show_results = true;
        cx.emit(TabEvent::Changed);
        cx.notify();
        // Shows arriving rows and the clock, and watches for Alt+Break.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH).await;
                let running = this.update(cx, |t, cx| {
                    cx.notify();
                    cx.emit(TabEvent::Changed);
                    if t.status == Status::Running && break_pressed() && cx.active_window().is_some() {
                        t.stop();
                    }
                    t.status == Status::Running
                });
                if !running.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Asks the server to stop. If it has not answered after a while, asking
    /// again gives up the connection.
    pub fn stop(&mut self) {
        if let Some((job, _)) = &self.export {
            job.stop.store(true, Relaxed);
        }
        let Some(s) = self.session.as_ref().filter(|_| self.status == Status::Running) else { return };
        match self.stopping {
            Some(asked) if asked.elapsed() >= PATIENCE => s.disconnect(),
            Some(_) => {}
            None => {
                s.cancel();
                self.stopping = Some(Instant::now());
            }
        }
    }

    /// What the status bar says while a query runs.
    pub fn progress(&self) -> &'static str {
        match self.stopping {
            Some(asked) if asked.elapsed() >= PATIENCE => "Waiting for the server to undo its work. Press Stop again to disconnect",
            Some(_) => "Stopping...",
            None => "Running...",
        }
    }

    /// How far an export is, for the status bar.
    pub fn exporting(&self) -> Option<String> {
        self.export.as_ref().map(|(job, total)| format!("Exporting {} of {} rows", grouped(job.rows_done.load(Relaxed)), grouped(*total)))
    }

    /// Totals and filters of the grid used last.
    pub fn grid_status(&self, cx: &App) -> Option<String> {
        self.grids.get(self.active_grid).filter(|_| self.pane == Pane::Results && !self.as_text)?.read(cx).status()
    }

    pub fn elapsed(&self) -> Option<Duration> {
        self.started.map(|s| s.elapsed()).or(self.elapsed)
    }

    pub fn row_count(&self, cx: &App) -> Option<u64> {
        (!self.grids.is_empty()).then(|| self.grids.iter().map(|g| g.read(cx).set().rows()).sum())
    }

    pub fn outcome(&self) -> Option<Outcome> {
        self.outcome
    }

    #[cfg(test)]
    pub fn message_text(&self) -> Vec<String> {
        self.lines.borrow().iter().map(|l| l.text.to_string()).collect()
    }

    #[cfg(test)]
    pub fn shown_text(&self, cx: &App) -> Option<String> {
        self.text_results.as_ref().filter(|t| t.ready).map(|t| t.editor.read(cx).text().to_string())
    }

    #[cfg(test)]
    pub fn is_sorted(&self, cx: &App) -> bool {
        self.grids.first().is_some_and(|g| g.read(cx).view().is_arranged())
    }

    #[cfg(test)]
    pub fn first_result(&self, cx: &App) -> Option<Arc<ResultSet>> {
        self.grids.first().map(|g| g.read(cx).set().clone())
    }

    fn goto(&mut self, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| {
            e.set_cursor_position(Position { line: line.saturating_sub(1), character: 0 }, window, cx);
            e.focus(window, cx);
        });
    }

    // ---- Editing -------------------------------------------------------------

    fn edit(&mut self, e: Option<Edit>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = e else { return };
        self.editor.update(cx, |ed, cx| {
            ed.set_selected_range(e.range, cx);
            ed.replace(e.text, window, cx);
            ed.set_selected_range(e.select, cx);
        });
    }

    fn with_selection(&mut self, f: impl Fn(&str, &std::ops::Range<usize>) -> Option<Edit>, window: &mut Window, cx: &mut Context<Self>) {
        let e = self.editor.read(cx);
        let edit = f(&e.text().to_string(), &e.selected_range());
        self.edit(edit, window, cx);
    }

    /// Tab: goes to the next place of a snippet, or expands one. Otherwise the
    /// editor gets its Tab.
    fn tab_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, caret, plain) = {
            let e = self.editor.read(cx);
            let plain = e.focus_handle(cx).is_focused(window) && e.selected_range().is_empty() && e.selections().len() == 1;
            (e.text().to_string(), e.cursor(), plain)
        };
        if let Some(places) = self.stops.next(text.len(), caret) {
            self.go_to_places(places, cx);
            return;
        }
        let found = if plain { edit::expand(&text, caret, &Shared::settings(cx).snippets()) } else { None };
        let Some((e, stops)) = found else {
            cx.propagate();
            return;
        };
        let len = text.len() - e.range.len() + e.text.len();
        self.stops = stops;
        let caret = e.select.end;
        self.edit(Some(e), window, cx);
        if let Some(places) = self.stops.next(len, caret) {
            self.go_to_places(places, cx);
        }
    }

    fn go_to_places(&self, places: Vec<usize>, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.set_selections(places.into_iter().map(|p| (p..p, false)).collect(), cx));
    }

    // ---- Results as text and files --------------------------------------------

    fn show_as(&mut self, text: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.as_text = text;
        if text && self.text_results.is_none() {
            let editor = cx.new(|cx| EditorState::new(window, cx).soft_wrap(false));
            self.text_results = Some(TextResults { editor, ready: false, work: None });
        }
        if self.outcome.is_some() && self.text_results.as_ref().is_some_and(|t| text && !t.ready) {
            self.write_text(cx);
        }
        if !self.grids.is_empty() {
            self.show(Pane::Results);
        }
        cx.notify();
    }

    /// Lays out messages and results as SSMS does with results to text.
    fn write_text(&mut self, cx: &mut Context<Self>) {
        enum Part {
            Lines(String),
            Rows(Arc<ResultSet>),
        }
        let (mut parts, mut from) = (vec![], 0);
        let lines = self.lines.borrow();
        let join = |l: &[Line]| l.iter().map(|l| format!("{}\r\n", l.text)).collect::<String>();
        for (g, at) in self.grids.iter().zip(&self.grids_at) {
            parts.push(Part::Lines(join(&lines[from..*at])));
            parts.push(Part::Rows(g.read(cx).set().clone()));
            from = *at;
        }
        parts.push(Part::Lines(join(&lines[from..])));
        drop(lines);
        let work = cx.background_executor().spawn(async move {
            let (mut out, mut left) = (vec![], TEXT_ROWS);
            for p in parts {
                match p {
                    Part::Lines(l) => out.extend_from_slice(l.as_bytes()),
                    Part::Rows(set) => {
                        let view = View::new(set);
                        let Some(all) = Area::all(&view) else { continue };
                        let rows = (all.rows.end() + 1).min(left);
                        left -= rows;
                        if rows > 0 && out.len() < TEXT_BYTES {
                            let area = Area { rows: 0..=rows - 1, ..all.clone() };
                            let _ = results::write(&view, &area, Format::Aligned, true, &mut out, &Job::default());
                        }
                        if rows < all.rows.end() + 1 {
                            let _ = write!(
                                out,
                                "(Showing {} of {} rows. Export the results to get all of them.)\r\n",
                                grouped(rows),
                                grouped(all.rows.end() + 1)
                            );
                        }
                        out.extend_from_slice(b"\r\n");
                    }
                }
            }
            let mut text = String::from_utf8_lossy(&out).into_owned();
            if text.len() > TEXT_BYTES {
                text.truncate(text.floor_char_boundary(TEXT_BYTES));
                text.push_str("\r\n(The text is too long to show the rest. Export the results to get all of them.)");
            }
            text
        });
        let window = self.window;
        let show = cx.spawn(async move |this, cx| {
            let text = work.await;
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |t, cx| {
                    if let Some(r) = &mut t.text_results {
                        r.ready = true;
                        r.editor.update(cx, |e, cx| e.set_value(text, window, cx));
                    }
                    cx.notify();
                })
            });
        });
        if let Some(t) = &mut self.text_results {
            t.work = Some(show);
        }
    }

    /// Asks where to, then writes the grid used last as it is shown. The file's
    /// ending decides the format.
    fn save_results(&mut self, ending: &'static str, cx: &mut Context<Self>) {
        let Some(grid) = self.grids.get(self.active_grid) else {
            cx.emit(TabEvent::Notice { text: "There are no results to export.".into(), error: false });
            return;
        };
        if self.export.is_some() || self.status == Status::Running {
            cx.emit(TabEvent::Notice { text: "Wait until the query or the export has finished.".into(), error: false });
            return;
        }
        let view = grid.read(cx).view().clone();
        let Some(area) = Area::all(&view) else {
            cx.emit(TabEvent::Notice { text: "The result has no rows to export.".into(), error: false });
            return;
        };
        let asked = cx.prompt_for_new_path(&self.folder(), Some(&format!("Results.{ending}")));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut path))) = asked.await else { return };
            if path.extension().is_none() {
                path.set_extension(ending);
            }
            let (job, rows) = (Arc::new(Job::default()), area.rows.end() + 1);
            let started = this.update(cx, |t, cx| {
                t.export = Some((job.clone(), rows));
                cx.emit(TabEvent::Changed);
            });
            if started.is_err() {
                return;
            }
            let (to, name) = (path.clone(), path.display().to_string());
            let mut work = cx.background_executor().spawn(async move { export_to(&view, &area, &to, &job) });
            let done = loop {
                let tick = cx.background_executor().timer(Duration::from_millis(200));
                match done_or(&mut work, tick).await {
                    Some(done) => break done,
                    None => {
                        let _ = this.update(cx, |_, cx| cx.emit(TabEvent::Changed));
                    }
                }
            };
            let _ = this.update(cx, |t, cx| {
                t.export = None;
                let (text, error) = match done {
                    Ok(notes) => (format!("Saved {} {} to {name}.{notes}", grouped(rows), if rows == 1 { "row" } else { "rows" }), false),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                        ("The export was stopped, and no file was written.".into(), false)
                    }
                    Err(e) => (format!("The results could not be saved to {name}: {e}"), true),
                };
                cx.emit(TabEvent::Notice { text, error });
                cx.emit(TabEvent::Changed);
            });
        })
        .detach();
    }

    /// Where file dialogs start: beside the tab's file, or in Documents.
    pub fn folder(&self) -> PathBuf {
        let beside = self.file.as_ref().and_then(|f| f.path.parent()).map(Path::to_path_buf);
        let documents = || std::env::var_os("USERPROFILE").map(|p| Path::new(&p).join("Documents")).filter(|p| p.is_dir());
        beside.filter(|p| p.is_dir()).or_else(documents).unwrap_or_default()
    }

    // ---- Drawing -------------------------------------------------------------

    fn results(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(t) = self.text_results.as_ref().filter(|t| self.as_text && t.ready) {
            let editor = Editor::new(&t.editor).readonly(true).h(relative(1.0)).bordered(false);
            return div().size_full().child(editor.font_family("Consolas").text_size(px(13.0))).into_any_element();
        }
        match self.grids.as_slice() {
            [] => {
                let text = if self.status == Status::Running { "Waiting for the first rows..." } else { "No results" };
                div().p_3().text_color(cx.theme().muted_foreground).child(text).into_any_element()
            }
            _ if self.as_text => {
                let text = if self.status == Status::Running {
                    "The text appears when the query has finished..."
                } else {
                    "Preparing the text..."
                };
                div().p_3().text_color(cx.theme().muted_foreground).child(text).into_any_element()
            }
            [one] => one.clone().into_any_element(),
            many => {
                // SSMS stacks result sets, and so do we.
                let each = many.iter().map(|g| {
                    let rows = g.read(cx).set().rows().clamp(3, 12) as f32;
                    div().h(px(40.0 + rows * 22.0)).flex_none().border_b_1().border_color(cx.theme().border).child(g.clone())
                });
                div().id("grids").size_full().overflow_y_scroll().children(each).into_any_element()
            }
        }
    }

    fn messages(&self, cx: &mut Context<Self>) -> AnyElement {
        let lines = self.lines.clone();
        let me = cx.entity().downgrade();
        let (fore, danger, hover) = (cx.theme().foreground, cx.theme().danger, cx.theme().list_hover);
        let copy = lines.clone();
        let count = lines.borrow().len();
        let list = uniform_list("messages", count, move |range, _, _| {
            let lines = lines.borrow();
            range
                .map(|i| {
                    let (l, me) = (&lines[i], me.clone());
                    let row = div()
                        .id(i)
                        .px_3()
                        .h(px(20.0))
                        .whitespace_nowrap()
                        .text_color(if l.error { danger } else { fore })
                        .child(l.text.clone());
                    match l.goto {
                        Some(n) => row.cursor_pointer().hover(|s| s.bg(hover)).on_click(move |_, window, cx| {
                            let _ = me.update(cx, |t, cx| t.goto(n, window, cx));
                        }),
                        None => row,
                    }
                })
                .collect::<Vec<_>>()
        });
        div()
            .size_full()
            .py_1()
            .key_context("Messages")
            .track_focus(&self.messages_focus)
            .font_family("Consolas")
            .text_size(px(13.0))
            .on_action(move |_: &Copy, _, cx| {
                let lines = copy.borrow();
                let all: Vec<&str> = lines.iter().map(|l| l.text.as_ref()).collect();
                cx.write_to_clipboard(ClipboardItem::new_string(all.join("\r\n")));
            })
            .child(list.size_full().with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained))
            .into_any_element()
    }

    fn editor_element(&self, cx: &App) -> Editor {
        let s = Shared::settings(cx);
        // Points to pixels, as everywhere in Windows.
        let size = px((s.editor_font_size * 4.0 / 3.0).clamp(8.0, 60.0));
        Editor::new(&self.editor).h(relative(1.0)).bordered(false).font_family(s.editor_font.clone()).text_size(size)
    }

    fn pane_button(&self, pane: Pane, label: String, cx: &mut Context<Self>) -> Button {
        let id = if pane == Pane::Results { "results" } else { "messages" };
        let b = Button::new(id).label(label).small().on_click(cx.listener(move |t, _, _, cx| {
            t.show(pane);
            cx.notify();
        }));
        if self.pane == pane { b.secondary() } else { b.ghost() }
    }

    fn pass_to_grid(&self, action: &dyn Action, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(g) = self.grids.get(self.active_grid) {
            let focus = g.read(cx).focus_handle();
            focus.dispatch_action(action, window, cx);
        }
    }

    fn switch_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let in_editor = self.editor.read(cx).focus_handle(cx).contains_focused(window, cx);
        if !in_editor || !self.show_results {
            self.focus_editor(window, cx);
        } else if let (Pane::Results, true, Some(t)) = (self.pane, self.as_text, &self.text_results) {
            t.editor.update(cx, |e, cx| e.focus(window, cx));
        } else if let (Pane::Results, Some(g)) = (self.pane, self.grids.get(self.active_grid)) {
            g.update(cx, |g, cx| g.focus(window, cx));
        } else {
            window.focus(&self.messages_focus, cx);
        }
    }
}

/// A part of the editor's text, which knows its line.
fn part(text: &str, range: std::ops::Range<usize>) -> Script {
    let first_line = text[..range.start].matches('\n').count() as u32;
    Script { text: text[range].to_string(), first_line: Some(first_line), parse_only: false }
}

/// Waits for the work or the timer, whichever is first.
async fn done_or<T: Unpin + 'static>(work: &mut Task<T>, tick: Task<()>) -> Option<T> {
    use std::future::Future as _;
    use std::pin::Pin;
    use std::task::Poll;
    let mut tick = tick;
    std::future::poll_fn(|c| {
        if let Poll::Ready(v) = Pin::new(&mut *work).poll(c) {
            return Poll::Ready(Some(v));
        }
        Pin::new(&mut tick).poll(c).map(|()| None)
    })
    .await
}

/// Writes beside the file and swaps it in at the end, so that a stopped export
/// leaves nothing behind. Returns what the format could not hold.
fn export_to(view: &View, area: &Area, path: &Path, job: &Job) -> std::io::Result<String> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    let temporary = path.with_file_name(name);
    let written = (|| {
        let mut out = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&temporary)?);
        let ending = path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        let mut notes = String::new();
        let format = match ending.as_str() {
            "xlsx" => {
                let n = write_excel(view, area, &mut out, job)?;
                if n.sheets > 1 {
                    notes += &format!(" It took {} sheets.", n.sheets);
                }
                for (count, text) in [
                    (n.numbers_as_text, "numbers were kept as text, because Excel holds only 15 digits"),
                    (n.cut, "texts were cut at 32,767 characters, the most Excel can hold"),
                    (n.shortened_times, "times were shortened to milliseconds"),
                ] {
                    if count > 0 {
                        notes += &format!(" {} {text}.", grouped(count));
                    }
                }
                None
            }
            "json" => Some(Format::Json),
            "md" => Some(Format::Markdown),
            "sql" => Some(Format::Insert),
            "txt" | "rpt" => Some(Format::Aligned),
            "tsv" => Some(Format::Tabs),
            _ => Some(Format::Csv),
        };
        if let Some(f) = format {
            if f != Format::Json {
                // Without this mark, Excel misreads everything but English.
                out.write_all("\u{feff}".as_bytes())?;
            }
            results::write(view, area, f, true, &mut out, job)?;
        }
        out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_all()?;
        Ok(notes)
    })();
    let done = written.and_then(|notes| std::fs::rename(&temporary, path).map(|()| notes));
    if done.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    done
}

/// GPUI does not report the Break key, so look at the keyboard directly.
fn break_pressed() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CANCEL, VK_MENU, VK_PAUSE};
    // SAFETY: no pointers are involved. The low bit covers presses between checks.
    let (alt, pause, cancel) =
        unsafe { (GetAsyncKeyState(VK_MENU.0.into()), GetAsyncKeyState(VK_PAUSE.0.into()), GetAsyncKeyState(VK_CANCEL.0.into())) };
    alt < 0 && (pause != 0 || cancel != 0)
}

impl Render for QueryTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = div()
            .size_full()
            .debug_selector(|| "editor".into())
            .on_drop(cx.listener(|t, d: &Dragged, window, cx| t.drop_text(d.0.to_string(), window, cx)))
            .child(self.editor_element(cx));
        let body = if self.show_results {
            let errors = self.lines.borrow().iter().filter(|l| l.error && l.text.starts_with("Msg ")).count();
            let messages = if errors > 0 {
                format!("Messages ({errors} {})", if errors == 1 { "error" } else { "errors" })
            } else {
                "Messages".into()
            };
            let results = if self.grids.len() > 1 { format!("Results ({})", self.grids.len()) } else { "Results".into() };
            let bar = div()
                .flex()
                .flex_none()
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(self.pane_button(Pane::Results, results, cx))
                .child(self.pane_button(Pane::Messages, messages, cx));
            let content = if self.pane == Pane::Results { self.results(cx) } else { self.messages(cx) };
            let pane = div().size_full().flex().flex_col().child(bar).child(div().flex_1().min_h_0().child(content));
            v_resizable("query").child(resizable_panel().child(editor)).child(resizable_panel().child(pane)).into_any_element()
        } else {
            editor.into_any_element()
        };
        // A command for the grid, chosen in a menu while the editor has the focus.
        macro_rules! for_the_grid {
            ($d:expr, $($action:ident)*) => { $d$(.on_action(cx.listener(|t, a: &$action, window, cx| t.pass_to_grid(a, window, cx))))* };
        }
        let tab = for_the_grid!(
            div(),
            FindInResults ViewValue SortAscending SortDescending KeepValue DropValue ShowAllRows SelectAll
            Copy CopyWithHeaders CopyCsv CopyJson CopyMarkdown CopyInsert CopyInList
        );
        tab.size_full()
            .key_context("Query")
            .on_action(cx.listener(|t, _: &Execute, window, cx| t.execute(window, cx)))
            .on_action(cx.listener(|t, _: &ExecuteStatement, window, cx| t.execute_statement(window, cx)))
            .on_action(cx.listener(|t, _: &Parse, window, cx| t.parse(window, cx)))
            .on_action(cx.listener(|t, s: &RunShortcut, window, cx| t.run_shortcut(&s.sql, window, cx)))
            .on_action(cx.listener(|t, _: &LikeApplication, _, cx| t.toggle_like_application(cx)))
            .on_action(cx.listener(|t, _: &Comment, window, cx| t.with_selection(edit::comment, window, cx)))
            .on_action(cx.listener(|t, _: &Uncomment, window, cx| t.with_selection(edit::uncomment, window, cx)))
            .on_action(cx.listener(|t, _: &UpperCase, window, cx| t.with_selection(|s, r| edit::change_case(s, r, true), window, cx)))
            .on_action(cx.listener(|t, _: &LowerCase, window, cx| t.with_selection(|s, r| edit::change_case(s, r, false), window, cx)))
            .on_action(cx.listener(|t, _: &ExpandSnippet, window, cx| t.tab_key(window, cx)))
            .on_action(cx.listener(|t, _: &ResultsToGrid, window, cx| t.show_as(false, window, cx)))
            .on_action(cx.listener(|t, _: &ResultsToText, window, cx| t.show_as(true, window, cx)))
            .on_action(cx.listener(|t, _: &ExportCsv, _, cx| t.save_results("csv", cx)))
            .on_action(cx.listener(|t, _: &ExportExcel, _, cx| t.save_results("xlsx", cx)))
            .on_action(cx.listener(|t, _: &ExportJson, _, cx| t.save_results("json", cx)))
            .on_action(cx.listener(|t, _: &Stop, _, _| t.stop()))
            .on_action(cx.listener(|t, _: &ToggleResults, _, cx| {
                t.show_results = !t.show_results;
                cx.notify();
            }))
            .on_action(cx.listener(|t, _: &SwitchPane, window, cx| t.switch_pane(window, cx)))
            .child(body)
    }
}
