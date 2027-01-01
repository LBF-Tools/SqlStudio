//! One query tab: editor, connection, results and messages.

use crate::access_view::{AccessEvent, AccessView};
use crate::activity::{ActivityEvent, ActivityView};
use crate::ask::ask;
use crate::assist::Assist;
use crate::commands::*;
use crate::compare_view::{CompareEvent, CompareView, Side};
use crate::connect::Login;
use crate::designer::{DesignEvent, Designer};
use crate::diagram_view::{DiagramEvent, DiagramView};
use crate::edit::{self, Edit, Stops};
use crate::explorer::Dragged;
use crate::grid::{Grid, GridEvent, counted, grouped};
use crate::highlight;
use crate::jobs_view::{JobsEvent, JobsView};
use crate::picker::{self, Item};
use crate::plan_view::{Moment, PlanEvent, PlanView};
use crate::row_editor::{RowEditor, RowsEvent};
use crate::schemas_view::{SchemasEvent, SchemasView};
use crate::servers::{self, Target};
use crate::shared::{Shared, kept};
use crate::sqlcmd::{self, Other};
use crate::statistics::{Cost, Costs};
use crate::store_view::{StoreEvent, StoreView};
use crate::trace_view::{TraceView, TraceViewEvent};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::highlighter::{Diagnostic, DiagnosticSeverity};
use gpui_kit::component::input::{Editor, EditorState, Enter, InputEvent, Position, Rope, RopeExt as _};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, resizable::resizable_panel, resizable::v_resizable};
use gpui_kit::*;
use local::{Entry, Script as File};
use meta::{Definition, Mistake, Object, Server, Signature, World, definition, expand_star, signature};
use plan::Plan;
use results::{Area, Format, Job, ResultSet, View, write_excel};
use session::{Engine, Info, Many, Mode, Outcome, Script, Session, Step, Update};
use std::cell::RefCell;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tds::{Error, Work};
use tokio::sync::mpsc::UnboundedReceiver;
use tsql::RiskKind;

/// Memory for one run's results before they go to a temp file.
const RESULT_MEMORY: usize = 256 << 20;
/// How often a running query repaints. Rows arrive much faster than that.
const REFRESH: Duration = Duration::from_millis(50);
/// The same during the first moments, when somebody waits for the first rows.
const EARLY: Duration = Duration::from_millis(10);
/// How long the server may take to stop before we offer to disconnect.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long nobody types before the syntax is checked.
const PAUSE: Duration = Duration::from_millis(400);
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
    /// The script names a database whose objects are not known yet.
    NeedsDatabase(String),
    /// The names of this database should be read again.
    ReadNames,
    /// The user wants to see how an object is made.
    ShowObject {
        database: String,
        object: Object,
    },
    /// The user wants to see a whole value.
    OpenValue {
        title: String,
        text: String,
    },
    /// The user wants to see an execution plan that was a value in the results.
    OpenPlan {
        title: String,
        text: String,
        /// It is of a query that runs now, so nothing can be said about it yet.
        running: bool,
    },
    /// Plans of the same query for a new tab, each with what to call it.
    ComparePlans {
        title: String,
        plans: Vec<(String, String)>,
    },
    /// A script for a new tab beside this one.
    OpenScript(String),
    /// A query of ours for a new tab, which runs at once.
    OpenRows {
        database: String,
        sql: String,
    },
    /// The user wants to see how a result differs from another one.
    CompareResults,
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
    Plan,
    Statistics,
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

/// Shows the arguments of the call at the caret.
#[derive(Default)]
struct Help {
    /// From the first `(` until the caret leaves the call or Escape.
    wanted: bool,
    shown: Option<Signature>,
    work: Option<Task<()>>,
}

/// Something to run, and where.
#[derive(Clone, Default)]
struct Order {
    script: Script,
    /// Instead of the connection of the tab.
    servers: Vec<Target>,
    /// Servers that the script itself goes to.
    others: Vec<Other>,
}

impl From<Script> for Order {
    fn from(script: Script) -> Self {
        Self { script, ..Self::default() }
    }
}

impl Order {
    /// Everything that is sent to a server.
    fn sql(&self) -> String {
        let Some(steps) = &self.script.steps else { return self.script.text.clone() };
        let text = |s: &Step| if let Step::Run(p) = s { Some(p.text.clone()) } else { None };
        steps.iter().filter_map(text).collect::<Vec<_>>().join("\nGO\n")
    }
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
    /// Every run also asks for its plan.
    pub actual_plan: bool,
    /// Shows the plan of whatever runs, and how far it is.
    pub live_plan: bool,
    /// Ends when another one takes over.
    plan_watch: Option<Task<()>>,
    /// Plans of the last run as they came, until they are read.
    plan_texts: Vec<String>,
    plan_view: Option<Entity<PlanView>>,
    plan_events: Option<Subscription>,
    /// The last run was only for its plan.
    estimated: bool,
    /// The tab was opened for a plan rather than for its SQL.
    pub plan_first: bool,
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
    queued: Option<Order>,
    /// The text is a script for `sqlcmd`.
    pub sqlcmd: bool,
    /// Files that it includes are being read.
    preparing: Option<Task<()>>,
    /// What runs has commands of `sqlcmd`, and nobody turned that on.
    needs_sqlcmd: bool,
    /// A run on several servers, with its number.
    many: Option<(u64, Many)>,
    /// The connections that were chosen for the last one.
    servers: Vec<String>,
    /// What the last runs cost, if somebody wants to know.
    costs: Option<Costs>,
    cost_grid: Option<Entity<Grid>>,
    work: Work,
    /// Messages that are errors.
    errors: usize,
    /// The connection ended while nothing was running.
    went_away: bool,
    ran: Option<Ran>,
    /// The running script may change objects.
    changes_objects: bool,
    export: Option<(Arc<Job>, u64)>,
    /// Places left to fill in after a snippet.
    stops: Stops,
    assist: Rc<Assist>,
    /// Knows the server that the script is for.
    server: Option<Arc<Server>>,
    help: Help,
    /// The revision and the caret that were last looked at.
    seen: (u64, usize),
    /// Suggestions wait for this database. With the revision that needs it.
    waiting: Option<(String, u64)>,
    checking: Option<Task<()>>,
    mistakes: Vec<Mistake>,
    /// The text that has these mistakes.
    checked: Rope,
    messages_focus: FocusHandle,
    /// Edits the rows of a table instead of SQL.
    rows: Option<(Entity<RowEditor>, Subscription)>,
    /// Shows what a server is doing instead of SQL.
    activity: Option<(Entity<ActivityView>, Subscription)>,
    /// Shows the jobs of a server instead.
    jobs: Option<(Entity<JobsView>, Subscription)>,
    /// Shows what the server is asked instead.
    trace: Option<(Entity<TraceView>, Subscription)>,
    /// Shows how tables belong together instead.
    diagram: Option<(Entity<DiagramView>, Subscription)>,
    /// Shows how two results differ instead.
    comparison: Option<(Entity<CompareView>, Subscription)>,
    /// Shows how two databases differ instead.
    schemas: Option<(Entity<SchemasView>, Subscription)>,
    /// Shows who may do what instead.
    access: Option<(Entity<AccessView>, Subscription)>,
    /// What the results came out of. `None` if that was on other servers.
    source: Option<String>,
    /// Designs a table instead.
    design: Option<(Entity<Designer>, Subscription)>,
    /// Shows which queries took the most time instead.
    store: Option<(Entity<StoreView>, Subscription)>,
    _changes: [Subscription; 2],
    grid_events: Vec<Subscription>,
}

impl EventEmitter<TabEvent> for QueryTab {}

impl QueryTab {
    /// Makes a tab without a connection.
    pub fn new(title: SharedString, text: String, engine: Rc<Engine>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let assist = Assist::new(cx.weak_entity());
        let editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx).language("sql").line_number(true).folding(true).default_value(text);
            e.set_highlighter_factory(highlight::factory(), cx);
            assist.attach(&mut e);
            e
        });
        let changes = cx.subscribe(&editor, |t: &mut Self, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                t.changed(cx);
            }
        });
        let moves = cx.observe(&editor, |t: &mut Self, _, cx| t.caret_moved(cx));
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
            actual_plan: false,
            live_plan: false,
            plan_watch: None,
            plan_texts: vec![],
            plan_view: None,
            plan_events: None,
            estimated: false,
            plan_first: false,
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
            sqlcmd: false,
            preparing: None,
            needs_sqlcmd: false,
            many: None,
            servers: vec![],
            costs: None,
            cost_grid: None,
            work: Work::default(),
            errors: 0,
            went_away: false,
            ran: None,
            changes_objects: false,
            export: None,
            stops: Stops::default(),
            assist,
            server: None,
            help: Help::default(),
            seen: (0, 0),
            waiting: None,
            checking: None,
            mistakes: vec![],
            checked: Rope::new(),
            messages_focus: cx.focus_handle(),
            rows: None,
            activity: None,
            jobs: None,
            trace: None,
            diagram: None,
            comparison: None,
            schemas: None,
            access: None,
            source: None,
            design: None,
            store: None,
            _changes: [changes, moves],
            grid_events: vec![],
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        self.edited = true;
        self.mistakes.clear();
        self.check_soon(cx);
        cx.emit(TabEvent::Edited);
        cx.notify();
    }

    /// Makes this a tab for the rows of a table.
    pub fn edit_rows(&mut self, server: Arc<Server>, database: String, id: i32, window: &mut Window, cx: &mut Context<Self>) {
        let (engine, production) = (self.engine.clone(), self.is_production());
        let rows = cx.new(|cx| RowEditor::new(engine, server, database, id, production, window, cx));
        let events = cx.subscribe(&rows, |t, _, e: &RowsEvent, cx| {
            cx.emit(match e {
                RowsEvent::Changed => TabEvent::Changed,
                RowsEvent::Applied => TabEvent::Changed,
                RowsEvent::Open(text) => TabEvent::OpenScript(text.clone()),
                RowsEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
            let _ = t;
            cx.notify();
        });
        self.rows = Some((rows, events));
    }

    pub fn rows(&self) -> Option<&Entity<RowEditor>> {
        self.rows.as_ref().map(|r| &r.0)
    }

    /// Makes this a tab for the sessions of a server.
    pub fn show_activity(&mut self, server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) {
        let (engine, production) = (self.engine.clone(), self.is_production());
        let view = cx.new(|cx| ActivityView::new(engine, server, production, window, cx));
        let events = cx.subscribe(&view, |_, _, e: &ActivityEvent, cx| {
            cx.emit(match e {
                ActivityEvent::Changed => TabEvent::Changed,
                ActivityEvent::Open(text) => TabEvent::OpenScript(text.clone()),
                ActivityEvent::Plan { title, text } => TabEvent::OpenPlan { title: title.clone(), text: text.clone(), running: true },
                ActivityEvent::Value { title, text } => TabEvent::OpenValue { title: title.clone(), text: text.clone() },
                ActivityEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
        });
        self.activity = Some((view, events));
    }

    /// Makes this a tab for the jobs of a server.
    pub fn show_jobs(&mut self, server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) {
        let (engine, production) = (self.engine.clone(), self.is_production());
        let view = cx.new(|cx| JobsView::new(engine, server, production, window, cx));
        let events = cx.subscribe(&view, |_, _, e: &JobsEvent, cx| {
            cx.emit(match e {
                JobsEvent::Changed => TabEvent::Changed,
                JobsEvent::Value { title, text } => TabEvent::OpenValue { title: title.clone(), text: text.clone() },
                JobsEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
        });
        self.jobs = Some((view, events));
    }

    /// Makes this a tab for the queries that a server gets.
    pub fn show_trace(&mut self, server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) {
        let (engine, production) = (self.engine.clone(), self.is_production());
        let view = cx.new(|cx| TraceView::new(engine, server, production, window, cx));
        let events = cx.subscribe(&view, |_, _, e: &TraceViewEvent, cx| {
            cx.emit(match e {
                TraceViewEvent::Changed => TabEvent::Changed,
                TraceViewEvent::Open(text) => TabEvent::OpenScript(text.clone()),
                TraceViewEvent::Value { title, text } => TabEvent::OpenValue { title: title.clone(), text: text.clone() },
                TraceViewEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
        });
        self.trace = Some((view, events));
    }

    /// Makes this a tab for the tables of a database as a picture.
    pub fn show_diagram(&mut self, server: Arc<Server>, database: String, table: Option<i32>, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        self.database.clone_from(&database);
        let view = cx.new(|cx| DiagramView::new(engine, server, database, table, window, cx));
        let events = cx.subscribe(&view, |t, _, e: &DiagramEvent, cx| {
            let database = t.database.clone();
            cx.emit(match e {
                DiagramEvent::Changed => TabEvent::Changed,
                DiagramEvent::Script(o) => TabEvent::ShowObject { database, object: o.clone() },
                DiagramEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
        });
        self.diagram = Some((view, events));
    }

    /// Makes this a tab for the differences of two results.
    pub fn show_comparison(&mut self, sides: [Side; 2], window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| CompareView::new(sides, window, cx));
        let events = cx.subscribe(&view, |_, _, e: &CompareEvent, cx| {
            cx.emit(match e {
                CompareEvent::Changed => TabEvent::Changed,
                CompareEvent::Value { title, text } => TabEvent::OpenValue { title: title.clone(), text: text.clone() },
                CompareEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
        });
        self.comparison = Some((view, events));
    }

    /// Makes this a tab for the differences of two databases.
    pub fn show_schemas(&mut self, first: meta::schemas::Place, second: meta::schemas::Place, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let view = cx.new(|cx| SchemasView::new(engine, first, second, window, cx));
        let events = cx.subscribe(&view, |_, _, e: &SchemasEvent, cx| {
            cx.emit(match e {
                SchemasEvent::Changed => TabEvent::Changed,
                SchemasEvent::Open(text) => TabEvent::OpenScript(text.clone()),
                SchemasEvent::Value { title, text } => TabEvent::OpenValue { title: title.clone(), text: text.clone() },
                SchemasEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
        });
        self.schemas = Some((view, events));
    }

    /// Makes this a tab for the users of a database, or for the logins of a server.
    pub fn show_access(&mut self, server: Arc<Server>, database: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let (engine, production) = (self.engine.clone(), self.is_production());
        if let Some(d) = &database {
            self.database.clone_from(d);
        }
        let view = cx.new(|cx| AccessView::new(engine, server, database, production, window, cx));
        let events = cx.subscribe(&view, |_, _, e: &AccessEvent, cx| {
            cx.emit(match e {
                AccessEvent::Changed => TabEvent::Changed,
                AccessEvent::Value { title, text } => TabEvent::OpenValue { title: title.clone(), text: text.clone() },
                AccessEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
        });
        self.access = Some((view, events));
    }

    pub fn access(&self) -> Option<&Entity<AccessView>> {
        self.access.as_ref().map(|a| &a.0)
    }

    pub fn schemas(&self) -> Option<&Entity<SchemasView>> {
        self.schemas.as_ref().map(|s| &s.0)
    }

    pub fn comparison(&self) -> Option<&Entity<CompareView>> {
        self.comparison.as_ref().map(|c| &c.0)
    }

    /// Every finished result, and which of them is the current one.
    pub fn all_results(&self, cx: &App) -> (Vec<Arc<ResultSet>>, usize) {
        let all = self.grids.iter().map(|g| g.read(cx).set().clone()).collect::<Vec<_>>();
        if all.iter().all(|s| s.is_finished()) { (all, self.active_grid) } else { (vec![], 0) }
    }

    /// Looks for rows of other tables that belong to the chosen row.
    fn follow_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let say = |text: &str, cx: &mut Context<Self>| cx.emit(TabEvent::Notice { text: text.into(), error: false });
        let chosen = self.grids.get(self.active_grid).and_then(|g| {
            let g = g.read(cx);
            Some((g.set().clone(), g.chosen()?, g.chosen_column()))
        });
        let Some((set, row, column)) = chosen else { return say("Choose a row of a result first.", cx) };
        let (Some(script), Some(login)) = (self.source.clone(), self.login.clone()) else {
            return say("That works only for results of this tab's own server.", cx);
        };
        let server = self.server.clone().unwrap_or_else(|| Server::new(login.options(""), None));
        let names: Vec<String> = set.columns().iter().map(|c| c.name.clone()).collect();
        let database = self.database.clone();
        let work = self.engine.spawn(async move { server.jumps(&database, &script, &names).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |t, window, cx| {
                let jumps = match done {
                    Ok(Some(j)) => j,
                    Ok(None) => return say("The server does not say which table these rows come from. That is so for temporary tables and for calculated values.", cx),
                    Err(e) => return cx.emit(TabEvent::Notice { text: format!("The foreign keys could not be read: {e}"), error: true }),
                };
                let nothing = jumps.is_empty();
                // The values of the row as SQL. NULL refers to nothing.
                let value = |c: usize| set.full_text(row, c).ok().flatten().map(|v| results::literal(&set.columns()[c], &v));
                let mut found: Vec<(meta::Jump, Vec<String>)> =
                    jumps.into_iter().filter_map(|j| Some((j.on.iter().map(|c| value(c.1)).collect::<Option<Vec<_>>>()?, j)).map(|(v, j)| (j, v))).collect();
                if found.is_empty() {
                    return say(
                        if nothing { "No foreign key leads from these columns to another table." } else { "The row has no value there, so nothing belongs to it." },
                        cx,
                    );
                }
                // What the chosen cell is about comes first.
                found.sort_by_key(|(j, _)| !j.on.iter().any(|c| c.1 == column));
                if let [(j, values)] = found.as_slice() {
                    return cx.emit(TabEvent::OpenRows { database: j.database.clone(), sql: j.sql(values) });
                }
                let items = found
                    .into_iter()
                    .map(|(j, values)| {
                        let on: Vec<String> = j.on.iter().zip(&values).map(|(c, v)| format!("{} = {v}", c.0)).collect();
                        let how = if j.outward { "refers to" } else { "is referred to by" };
                        Item { label: format!("{how} {}", j.title()).into(), detail: on.join(", ").into(), value: (j.database.clone(), j.sql(&values)) }
                    })
                    .collect();
                let me = cx.entity().downgrade();
                let choose = move |(database, sql): (String, String), _: &mut Window, cx: &mut App| {
                    let _ = me.update(cx, |_, cx| cx.emit(TabEvent::OpenRows { database, sql }));
                };
                let _ = t;
                picker::open("The row...", items, None, choose, window, cx);
            });
        })
        .detach();
    }

    pub fn diagram(&self) -> Option<&Entity<DiagramView>> {
        self.diagram.as_ref().map(|d| &d.0)
    }

    pub fn trace(&self) -> Option<&Entity<TraceView>> {
        self.trace.as_ref().map(|t| &t.0)
    }

    pub fn jobs(&self) -> Option<&Entity<JobsView>> {
        self.jobs.as_ref().map(|j| &j.0)
    }

    /// Makes this a tab for the design of a table.
    pub fn design_table(&mut self, server: Arc<Server>, database: String, id: Option<i32>, window: &mut Window, cx: &mut Context<Self>) {
        let (engine, production) = (self.engine.clone(), self.is_production());
        self.database.clone_from(&database);
        let view = cx.new(|cx| Designer::new(engine, server, database, id, production, window, cx));
        let events = cx.subscribe(&view, |t, _, e: &DesignEvent, cx| {
            cx.emit(match e {
                DesignEvent::Changed => TabEvent::Changed,
                DesignEvent::Applied { title } => {
                    t.title = format!("{title} (design)").into();
                    TabEvent::ObjectsChanged
                }
                DesignEvent::Open(text) => TabEvent::OpenScript(text.clone()),
                DesignEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
        });
        self.design = Some((view, events));
    }

    pub fn design(&self) -> Option<&Entity<Designer>> {
        self.design.as_ref().map(|d| &d.0)
    }

    /// Makes this a tab for the queries that Query Store remembers.
    pub fn show_top_queries(&mut self, server: Arc<Server>, database: String, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        self.database.clone_from(&database);
        let view = cx.new(|cx| StoreView::new(engine, server, database, window, cx));
        let events = cx.subscribe(&view, |_, _, e: &StoreEvent, cx| {
            cx.emit(match e {
                StoreEvent::Changed => TabEvent::Changed,
                StoreEvent::Open(text) => TabEvent::OpenScript(text.clone()),
                StoreEvent::Plans { title, plans } => TabEvent::ComparePlans { title: title.clone(), plans: plans.clone() },
                StoreEvent::Value { title, text } => TabEvent::OpenValue { title: title.clone(), text: text.clone() },
                StoreEvent::Notice { text, error } => TabEvent::Notice { text: text.clone(), error: *error },
            });
        });
        self.store = Some((view, events));
    }

    pub fn store(&self) -> Option<&Entity<StoreView>> {
        self.store.as_ref().map(|s| &s.0)
    }

    /// What was changed here and not sent to the server.
    pub fn not_applied(&self, cx: &App) -> Option<&'static str> {
        if self.rows().is_some_and(|r| r.read(cx).pending(cx) > 0) {
            return Some("It has changed rows that were not applied. They will be lost.");
        }
        self.design().filter(|d| d.read(cx).has_changes(cx)).map(|_| "Its design was not applied. It will be lost.")
    }

    pub fn is_applying(&self, cx: &App) -> bool {
        self.rows().is_some_and(|r| r.read(cx).is_applying()) || self.design().is_some_and(|d| d.read(cx).is_applying())
    }

    pub fn activity(&self) -> Option<&Entity<ActivityView>> {
        self.activity.as_ref().map(|a| &a.0)
    }

    /// Whether this is an ordinary tab, with SQL in it.
    pub fn has_text(&self) -> bool {
        self.rows.is_none()
            && self.activity.is_none()
            && self.jobs.is_none()
            && self.trace.is_none()
            && self.diagram.is_none()
            && self.comparison.is_none()
            && self.schemas.is_none()
            && self.access.is_none()
            && self.design.is_none()
            && self.store.is_none()
    }

    #[cfg(test)]
    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.editor.read(cx).focus_handle(cx).contains_focused(window, cx)
    }

    pub fn focus_editor(&self, window: &mut Window, cx: &mut App) {
        if let Some(s) = self.store().cloned() {
            s.update(cx, |s, cx| s.focus(window, cx));
            return;
        }
        if let Some(j) = self.jobs().cloned() {
            j.update(cx, |j, cx| j.focus(window, cx));
            return;
        }
        if let Some(t) = self.trace().cloned() {
            t.update(cx, |t, cx| t.focus(window, cx));
            return;
        }
        if let Some(d) = self.diagram().cloned() {
            d.update(cx, |d, cx| d.focus(window, cx));
            return;
        }
        if let Some(c) = self.comparison().cloned() {
            c.update(cx, |c, cx| c.focus(window, cx));
            return;
        }
        if let Some(s) = self.schemas().cloned() {
            s.update(cx, |s, cx| s.focus(window, cx));
            return;
        }
        if let Some(a) = self.access().cloned() {
            a.update(cx, |a, cx| a.focus(window, cx));
            return;
        }
        if let Some(d) = self.design().cloned() {
            d.update(cx, |d, cx| d.focus(window, cx));
            return;
        }
        if let Some(a) = self.activity().cloned() {
            a.update(cx, |a, cx| a.focus(window, cx));
            return;
        }
        if let Some(r) = self.rows().cloned() {
            r.update(cx, |r, cx| r.focus(window, cx));
            return;
        }
        self.editor.update(cx, |e, cx| e.focus(window, cx));
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text().to_string()
    }

    /// Connects and then runs all of the text. For our own statements only,
    /// because nothing is asked first.
    pub fn connect_and_run(&mut self, login: Login, cx: &mut Context<Self>) {
        self.queued = Some(self.selected(cx).into());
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
        let ours = self.session.is_some() && number == self.current;
        if ours || self.many.as_ref().is_some_and(|m| m.0 == number) {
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
                let went_away = std::mem::take(&mut self.went_away);
                cx.emit(TabEvent::Connected);
                if let Some(job) = self.queued.take() {
                    let again = self.outcome == Some(Outcome::Lost) || went_away;
                    self.start(job, cx);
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
            Update::Plan(xml) => self.plan_texts.push(xml),
            Update::RowsAffected(n) => self.say(&format!("({n} {} affected)", if n == 1 { "row" } else { "rows" }), false, None),
            Update::Message(n) => {
                let error = n.message.is_error();
                self.errors += usize::from(error);
                // Another file is not in the editor.
                let goto = n.line.filter(|_| n.file.is_none());
                if let Some(h) = n.heading() {
                    self.say(&h, true, goto);
                }
                self.say(&n.message.text, error, goto);
            }
            Update::State { database, in_transaction } => {
                if self.database != database {
                    self.database = database;
                    cx.emit(TabEvent::DatabaseChanged);
                }
                self.in_transaction = in_transaction;
            }
            Update::Statistics(w) => self.work = w,
            Update::WentAway if self.status == Status::Running && self.many.is_none() => {
                self.say("The connection was gone already, so nothing was run.", true, None);
                self.finished(Outcome::Lost, Duration::ZERO, cx);
            }
            Update::WentAway => {
                (self.session, self.went_away) = (None, true);
                // A run on other servers goes on.
                if self.many.is_none() {
                    self.status = Status::Offline;
                }
                let undone = if std::mem::take(&mut self.in_transaction) { " The server undoes the open transaction." } else { "" };
                self.say(&format!("The connection was lost.{undone} Running a query connects again."), true, None);
            }
            Update::Refused(text) => cx.emit(TabEvent::Notice { text, error: true }),
            Update::Finished { outcome, elapsed } => self.finished(outcome, elapsed, cx),
        }
        cx.emit(TabEvent::Changed);
    }

    fn finished(&mut self, outcome: Outcome, elapsed: Duration, cx: &mut Context<Self>) {
        self.many = None;
        self.status = if outcome == Outcome::Lost || self.session.is_none() { Status::Offline } else { Status::Ready };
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
        if self.needs_sqlcmd && outcome == Outcome::Errors {
            self.say("This script has commands of sqlcmd, such as :setvar. For them, turn on SQLCMD mode in the menu Query.", false, None);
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
        if outcome != Outcome::Lost
            && let Some(c) = &mut self.costs
        {
            c.add(Cost { work: self.work, results: self.grids.len(), elapsed });
            self.show_costs(cx);
        }
        if let Some(v) = &self.plan_view {
            v.update(cx, |v, cx| v.ended(cx));
        }
        self.read_plans(cx);
    }

    /// Reads the plans of the run in the background and shows them.
    fn read_plans(&mut self, cx: &mut Context<Self>) {
        let texts = std::mem::take(&mut self.plan_texts);
        if texts.is_empty() {
            return;
        }
        let work = cx
            .background_executor()
            .spawn(async move { texts.iter().filter_map(|t| Plan::parse(t).ok()).map(Arc::new).collect::<Vec<_>>() });
        let lines = self.lines.clone();
        cx.spawn(async move |this, cx| {
            let plans = work.await;
            let _ = this.update(cx, |t, cx| {
                // Unless another run has started since.
                if Rc::ptr_eq(&t.lines, &lines) {
                    t.show_plans(plans, t.estimated, cx);
                }
            });
        })
        .detach();
    }

    /// Shows plans, and brings them to the front if `now`.
    pub fn show_plans(&mut self, plans: Vec<Arc<Plan>>, now: bool, cx: &mut Context<Self>) {
        let view = cx.new(|cx| PlanView::new(plans, cx));
        self.use_plan_view(view, now, cx);
    }

    /// Shows several plans side by side, each with what to call it.
    pub fn compare_plans(&mut self, plans: Vec<(String, Arc<Plan>)>, cx: &mut Context<Self>) {
        let view = cx.new(|cx| PlanView::compare(plans, cx));
        self.use_plan_view(view, true, cx);
    }

    /// Asks for a plan file and shows it beside the plan here.
    fn compare_with_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.plan_view.is_none() {
            cx.emit(TabEvent::Notice { text: "There is no plan here yet. Ctrl+L shows the estimated one.".into(), error: false });
            return;
        }
        let asked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = asked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |t, cx| t.compare_with(&path, cx));
        })
        .detach();
    }

    pub fn compare_with(&mut self, path: &Path, cx: &mut Context<Self>) {
        let path = path.to_path_buf();
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let work =
            cx.background_executor().spawn(async move { File::open(&path).map_err(|e| e.to_string()).and_then(|(_, t)| Plan::parse(&t)) });
        cx.spawn(async move |this, cx| {
            let plan = work.await;
            let _ = this.update(cx, |t, cx| match (plan, &t.plan_view) {
                (Ok(p), Some(v)) if p.statements.iter().any(|s| !s.nodes.is_empty()) => {
                    v.update(cx, |v, cx| v.compare_with(name, Arc::new(p), cx));
                    cx.notify();
                }
                (Ok(_), _) => cx.emit(TabEvent::Notice { text: format!("{name} has no operators in it."), error: false }),
                (Err(e), _) => cx.emit(TabEvent::Notice { text: format!("{name} could not be opened: {e}"), error: true }),
            });
        })
        .detach();
    }

    fn use_plan_view(&mut self, view: Entity<PlanView>, now: bool, cx: &mut Context<Self>) {
        if view.read(cx).is_empty() {
            return;
        }
        self.plan_events =
            Some(cx.subscribe(&view, |_, _, PlanEvent::Open(text): &PlanEvent, cx| cx.emit(TabEvent::OpenScript(text.clone()))));
        self.plan_view = Some(view);
        if now {
            self.show(Pane::Plan);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn plan_view(&self) -> Option<&Entity<PlanView>> {
        self.plan_view.as_ref()
    }
    #[cfg(test)]
    pub fn shows_plan(&self) -> bool {
        self.show_results && self.pane == Pane::Plan
    }

    fn save_plan(&self, cx: &mut Context<Self>) {
        let Some(plan) = self.plan_view.as_ref().and_then(|v| v.read(cx).plan()) else {
            cx.emit(TabEvent::Notice { text: "There is no plan to save. Ctrl+L makes one.".into(), error: false });
            return;
        };
        let asked = cx.prompt_for_new_path(&self.folder(), Some("Plan.sqlplan"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut path))) = asked.await else { return };
            if path.extension().is_none() {
                path.set_extension("sqlplan");
            }
            let to = path.clone();
            let saved = cx.background_executor().spawn(async move { local::write_utf16(&to, &plan.to_file()) }).await;
            let _ = this.update(cx, |_, cx| {
                let (text, error) = match saved {
                    Ok(()) => (format!("Saved the plan to {}.", path.display()), false),
                    Err(e) => (format!("The plan could not be saved to {}: {e}", path.display()), true),
                };
                cx.emit(TabEvent::Notice { text, error });
            });
        })
        .detach();
    }

    fn grid_event(&mut self, n: usize, e: &GridEvent, cx: &mut Context<Self>) {
        self.active_grid = n;
        match e {
            GridEvent::Changed => cx.emit(TabEvent::Changed),
            GridEvent::Failed(text) => cx.emit(TabEvent::Notice { text: text.clone(), error: true }),
            GridEvent::Note(text) => cx.emit(TabEvent::Notice { text: text.clone(), error: false }),
            GridEvent::Edited | GridEvent::Moved => {}
            GridEvent::Open { title, text } if text.trim_start_matches('\u{feff}').trim_start().starts_with("<ShowPlanXML") => {
                cx.emit(TabEvent::OpenPlan { title: title.clone(), text: text.clone(), running: false });
            }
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
        if range.is_empty() { Script { text, first_line: Some(0), ..Script::default() } } else { part(&text, range) }
    }

    pub fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // There F5 and the button read again.
        if let Some(r) = self.rows().cloned() {
            return r.update(cx, |r, cx| r.read(window, cx));
        }
        if let Some(a) = self.activity().cloned() {
            return a.update(cx, |a, cx| a.read(window, cx));
        }
        if let Some(s) = self.store().cloned() {
            return s.update(cx, |s, cx| s.read(window, cx));
        }
        if let Some(j) = self.jobs().cloned() {
            return j.update(cx, |j, cx| j.read(window, cx));
        }
        if let Some(t) = self.trace().cloned() {
            return t.update(cx, |t, cx| t.start(window, cx));
        }
        if let Some(d) = self.diagram().cloned() {
            return d.update(cx, |d, cx| d.read(cx));
        }
        if let Some(s) = self.schemas().cloned() {
            return s.update(cx, |s, cx| s.read(window, cx));
        }
        if let Some(a) = self.access().cloned() {
            return a.update(cx, |a, cx| a.read(window, cx));
        }
        if self.design.is_some() || self.comparison.is_some() {
            return;
        }
        self.request(self.selected(cx), window, cx);
    }

    /// Asks how the script would be run. Nothing runs.
    pub fn estimate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request(Script { mode: Mode::Estimate, ..self.selected(cx) }, window, cx);
    }

    pub fn execute_statement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let script = {
            let e = self.editor.read(cx);
            let text = e.text().to_string();
            // A command belongs to no statement.
            let at = if self.sqlcmd { tsql::sqlcmd::without_commands(&text) } else { text.clone() };
            tsql::statement_at(&at, e.cursor()).map(|r| part(&text, r))
        };
        if let Some(s) = script {
            self.request(s, window, cx);
        }
    }

    pub fn parse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request(Script { mode: Mode::Check, ..self.selected(cx) }, window, cx);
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
        self.request(Script { text, ..Script::default() }, window, cx);
    }

    /// Lets somebody choose servers, and runs the selection or everything there.
    fn run_on_servers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let script = self.selected(cx);
        if matches!(self.status, Status::Running | Status::Connecting) || script.text.trim().is_empty() {
            return;
        }
        let me = cx.entity().downgrade();
        let then = move |servers: Vec<Target>, window: &mut Window, cx: &mut App| {
            let _ = me.update(cx, |t, cx| {
                t.servers = servers.iter().map(|s| s.1.profile.id.clone()).collect();
                t.request(Order { servers, ..script.clone().into() }, window, cx);
            });
        };
        if let Err(text) = servers::open(&self.servers, then, window, cx) {
            cx.emit(TabEvent::Notice { text, error: false });
        }
    }

    pub fn toggle_sqlcmd(&mut self, cx: &mut Context<Self>) {
        self.sqlcmd = !self.sqlcmd;
        // Its commands are no SQL, so they would all be underlined.
        (self.checking, self.mistakes) = (None, vec![]);
        self.underline(cx);
        self.check_soon(cx);
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    /// Works a script for `sqlcmd` out, and then goes on with it. Files can be on
    /// the network, so that happens in the background.
    fn prepare(&mut self, mut job: Order, window: &mut Window, cx: &mut Context<Self>) {
        let first_line = job.script.first_line.unwrap_or(0);
        let r = sqlcmd::Request {
            text: job.script.text.clone(),
            first_line,
            before: self.text(cx).split_inclusive('\n').take(first_line as usize).collect(),
            file: self.file.as_ref().map(|f| f.path.clone()),
            login: self.login.clone(),
            database: self.database.clone(),
            folder: cx.global::<Shared>().folder.clone(),
        };
        let work = cx.background_executor().spawn(async move { sqlcmd::prepare(&r) });
        self.preparing = Some(cx.spawn_in(window, async move |this, cx| {
            let done = work.await;
            let _ = this.update_in(cx, |t, window, cx| {
                t.preparing = None;
                match done {
                    Ok((steps, others)) => {
                        (job.script.steps, job.others) = (Some(steps), others);
                        t.request(job, window, cx);
                    }
                    Err(p) if t.status != Status::Running => {
                        t.forget_run();
                        (t.errors, t.outcome) = (1, Some(Outcome::Errors));
                        let place = p.at.file.as_ref().map(|f| format!(" of {f}")).unwrap_or_default();
                        let goto = p.at.file.is_none().then_some(p.at.line + 1);
                        t.say(&format!("Line {}{place}", p.at.line + 1), true, goto);
                        t.say(&p.text, true, goto);
                        t.say("Nothing was run.", false, None);
                        t.show(Pane::Messages);
                        cx.emit(TabEvent::Changed);
                        cx.notify();
                    }
                    Err(_) => {}
                }
            });
        }));
    }

    /// Runs a script, after a question if it would change more than was meant.
    fn request(&mut self, job: impl Into<Order>, window: &mut Window, cx: &mut Context<Self>) {
        let job = job.into();
        if matches!(self.status, Status::Running | Status::Connecting) || job.script.text.trim().is_empty() {
            return;
        }
        // What we made ourselves has no such commands.
        if self.sqlcmd && job.script.steps.is_none() && job.script.first_line.is_some() {
            return self.prepare(job, window, cx);
        }
        let marked = |on: bool, name: &str| format!("{}{name}", if on { "PRODUCTION: " } else { "" });
        let elsewhere =
            job.servers.iter().map(|(name, l)| (l.profile.production, name)).chain(job.others.iter().map(|o| (o.production, &o.name)));
        let elsewhere: Vec<(bool, String)> = elsewhere.map(|(p, n)| (p, marked(p, n))).collect();
        let here = job.servers.is_empty();
        let production = (here && self.is_production()) || elsewhere.iter().any(|e| e.0);
        let warn = Shared::settings(cx).warn_unsafe || production;
        let risks: Vec<String> = if !job.script.mode.runs() || !warn { vec![] } else { tsql::risks(&job.sql()) }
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
            self.go(job, cx);
            return;
        }
        const SHOWN: usize = 5;
        let server = self.login.as_ref().map(|l| l.profile.server.clone()).unwrap_or_default();
        let mut lines = vec![];
        if here {
            lines.push(format!("{}, {}", marked(self.is_production(), &server), self.database));
        }
        lines.extend(elsewhere.iter().take(SHOWN).map(|e| e.1.clone()));
        if elsewhere.len() > SHOWN {
            let more = elsewhere[SHOWN..].iter().filter(|e| e.0).count();
            let of_them = if more > 0 { format!(", {more} of them in PRODUCTION") } else { String::new() };
            lines.push(format!("And {} more servers{of_them}.", elsewhere.len() - SHOWN));
        }
        lines.extend(risks.iter().take(SHOWN).cloned());
        if risks.len() > SHOWN {
            lines.push(format!("And {} more.", risks.len() - SHOWN));
        }
        let me = cx.entity().downgrade();
        ask("Run this?", lines, "Run anyway", window, cx, move |_, cx| {
            let _ = me.update(cx, |t, cx| t.go(job.clone(), cx));
        });
    }

    fn go(&mut self, job: Order, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Running | Status::Connecting) {
            return;
        }
        if self.session.is_some() || !job.servers.is_empty() {
            self.start(job, cx);
            return;
        }
        self.queued = Some(job);
        match self.login.clone().filter(|l| !l.lacks_password()) {
            Some(login) => self.connect(login, cx),
            None => cx.emit(TabEvent::NeedsConnection),
        }
    }

    /// The user gave up on connecting, so nothing waits any more.
    pub fn forget_queued(&mut self) {
        self.queued = None;
    }

    fn start(&mut self, mut job: Order, cx: &mut Context<Self>) {
        let here = job.servers.is_empty();
        if job.script.mode == Mode::Run && self.actual_plan && here {
            job.script.mode = Mode::RunWithPlan;
        }
        let (estimated, runs) = (job.script.mode == Mode::Estimate, job.script.mode.runs());
        let secret = job.others.iter().any(|o| o.no_history) || job.servers.iter().any(|s| s.1.profile.no_history);
        let place = if here {
            self.login.as_ref().filter(|l| !l.profile.no_history).map(|l| (l.profile.server.clone(), self.database.clone()))
        } else {
            Some((job.servers.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(", "), String::new()))
        };
        let ran = place.filter(|_| runs && !secret).map(|(server, database)| Ran {
            time: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            server,
            database,
            sql: job.script.text.trim().into(),
        });
        // The tree shows the server of the tab, so only that one matters.
        let sql = job.sql();
        // Of other servers nobody could ask later where the rows came from.
        let source = (here && job.others.is_empty()).then(|| sql.clone());
        let changes_objects = runs && here && tsql::changes_objects(&sql);
        self.needs_sqlcmd = job.script.steps.is_none() && job.script.first_line.is_some() && tsql::sqlcmd::has_commands(&job.script.text);
        if !here {
            let targets = job.servers.into_iter().map(|(name, login)| (name, login.options(""))).collect();
            let (many, updates) = self.engine.run_on_many(targets, job.script, RESULT_MEMORY);
            self.made += 1;
            self.many = Some((self.made, many));
            self.listen(self.made, updates, cx);
        } else if !self.session.as_ref().is_some_and(|s| s.run(job.script)) {
            return;
        }
        self.forget_run();
        self.source = source;
        self.changes_objects = changes_objects;
        self.ran = ran;
        self.estimated = estimated;
        self.started = Some(Instant::now());
        self.status = Status::Running;
        self.show_results = true;
        if self.live_plan && runs && here {
            self.watch_plan(cx);
        }
        cx.emit(TabEvent::Changed);
        cx.notify();
        // Shows arriving rows and the clock, and watches for Alt+Break.
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            loop {
                let pause = if started.elapsed() < Duration::from_secs(1) { EARLY } else { REFRESH };
                cx.background_executor().timer(pause).await;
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

    /// Takes away what the last run left.
    fn forget_run(&mut self) {
        (self.errors, self.work) = (0, Work::default());
        self.plan_texts.clear();
        (self.plan_view, self.plan_events) = (None, None);
        if matches!(self.pane, Pane::Plan | Pane::Statistics) {
            self.pane = Pane::Messages;
        }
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
    }

    /// Turns the plan of a running query on or off, also in the middle of one.
    fn toggle_live_plan(&mut self, cx: &mut Context<Self>) {
        self.live_plan = !self.live_plan;
        if self.live_plan && self.status == Status::Running {
            self.watch_plan(cx);
        }
        cx.emit(TabEvent::Changed);
    }

    /// Looks every second how far the query is, over another connection, because
    /// this one is busy. A quick query is over before the first look.
    fn watch_plan(&mut self, cx: &mut Context<Self>) {
        const EVERY: Duration = Duration::from_secs(1);
        let number = self.info.as_ref().map_or(0, |i| i.number);
        let Some(login) = self.login.clone().filter(|_| number > 0) else { return };
        // Otherwise one would wait for a picture that never comes.
        let year = match self.info.as_ref().and_then(|i| i.version).map(|v| v.0) {
            Some(..=12) => Some("SQL Server 2014 and older cannot show the plan of a query while it runs."),
            Some(13 | 14) if !self.actual_plan => Some(
                "SQL Server 2016 and 2017 only count while the query brings its plan along. Turn on \"Include the actual plan\" (Ctrl+M) and run it again.",
            ),
            _ => None,
        };
        if let Some(text) = year {
            cx.emit(TabEvent::Notice { text: text.into(), error: false });
            return;
        }
        let (server, engine, lines) = (Server::new(login.options(""), None), self.engine.clone(), self.lines.clone());
        self.plan_watch = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let wanted = |t: &Self| t.live_plan && t.status == Status::Running && Rc::ptr_eq(&t.lines, &lines);
                if !this.update(cx, |t, _| wanted(t)).unwrap_or(false) {
                    return;
                }
                let s = server.clone();
                let Ok(answer) = engine.spawn(async move { s.live_plan_of(number).await }).await else { return };
                let text = match answer {
                    Ok(Some(t)) => t,
                    Ok(None) => continue, // between two statements
                    Err(e) => {
                        let _ = this.update(cx, |t, cx| {
                            t.live_plan = false;
                            let text = format!("The plan cannot be shown while it runs: {e} That needs the permission VIEW SERVER STATE.");
                            cx.emit(TabEvent::Notice { text, error: false });
                        });
                        return;
                    }
                };
                let plan = cx.background_executor().spawn(async move { Plan::parse(&text).map(|p| Arc::new(p.while_running())) }).await;
                let Ok(plan) = plan else { continue };
                let _ = this.update(cx, |t, cx| {
                    // It may have ended while this was read.
                    if wanted(t) && plan.statements.iter().any(|s| !s.nodes.is_empty()) {
                        t.show_live(plan, cx);
                    }
                });
            }
        }));
    }

    fn show_live(&mut self, plan: Arc<Plan>, cx: &mut Context<Self>) {
        if let Some(v) = self.plan_view.as_ref().filter(|v| v.read(cx).moment() == Moment::Running) {
            v.update(cx, |v, cx| v.count_on(plan, cx));
            return;
        }
        let view = cx.new(|cx| PlanView::running(plan, cx));
        self.use_plan_view(view, true, cx);
    }

    /// One look at the query of somebody else.
    pub fn show_live_once(&mut self, plan: Arc<Plan>, cx: &mut Context<Self>) {
        self.show_live(plan, cx);
        if let Some(v) = &self.plan_view {
            v.update(cx, |v, cx| v.ended(cx));
        }
    }

    /// Asks the server to stop. If it has not answered after a while, asking
    /// again gives up the connection.
    pub fn stop(&mut self) {
        if let Some((job, _)) = &self.export {
            job.stop.store(true, Relaxed);
        }
        if self.status != Status::Running {
            return;
        }
        if let Some((_, many)) = &self.many {
            match self.stopping {
                Some(asked) if asked.elapsed() >= PATIENCE => many.disconnect(),
                Some(_) => {}
                None => {
                    many.cancel();
                    self.stopping = Some(Instant::now());
                }
            }
            return;
        }
        let Some(s) = &self.session else { return };
        match self.stopping {
            Some(asked) if asked.elapsed() >= PATIENCE => s.disconnect(),
            Some(_) => {}
            None => {
                s.cancel();
                self.stopping = Some(Instant::now());
            }
        }
    }

    pub fn with_statistics(&self) -> bool {
        self.costs.is_some()
    }

    /// Turned off and on again, it begins from nothing.
    fn toggle_statistics(&mut self, cx: &mut Context<Self>) {
        self.costs = if self.costs.is_some() { None } else { Some(Costs::default()) };
        self.cost_grid = None;
        if self.pane == Pane::Statistics {
            self.pane = Pane::Messages;
        }
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    fn show_costs(&mut self, cx: &mut Context<Self>) {
        let Some(c) = &self.costs else { return };
        let set = c.table();
        let grid = cx.new(|cx| Grid::new(set, cx));
        grid.update(cx, |g, cx| g.finished(cx));
        self.cost_grid = Some(grid);
    }

    #[cfg(test)]
    pub fn cost_grid(&self) -> Option<&Entity<Grid>> {
        self.cost_grid.as_ref()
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

    /// Where the grid is scrolled to.
    pub fn shown_place(&self, cx: &App) -> Option<(u64, f64)> {
        self.grids.get(self.active_grid).map(|g| g.read(cx).shown_place())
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

    /// How often the first grid was drawn.
    #[cfg(test)]
    pub fn grid_drawn(&self, cx: &App) -> usize {
        self.grids[0].read(cx).drawn
    }

    #[cfg(test)]
    pub fn is_sorted(&self, cx: &App) -> bool {
        self.grids.first().is_some_and(|g| g.read(cx).view().is_arranged())
    }

    #[cfg(test)]
    pub fn first_grid(&self) -> Option<&Entity<Grid>> {
        self.grids.first()
    }

    /// The first cell of every result.
    #[cfg(test)]
    pub fn grids_text(&self, cx: &App) -> Vec<String> {
        self.grids.iter().map(|g| g.read(cx).set().full_text(0, 0).ok().flatten().unwrap_or_default()).collect()
    }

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
        if self.editor.read(cx).completion_menu_state().open {
            window.dispatch_action(Box::new(Enter { secondary: false, shift: false }), cx);
            return;
        }
        if let Some(places) = self.stops.next(text.len(), caret) {
            self.go_to_places(places, cx);
            return;
        }
        // Tab behind a `*` writes out the columns.
        if plain && let Some((range, text)) = expand_star(&text, caret, &self.assist.world()) {
            let end = range.start + text.len();
            self.edit(Some(Edit { range, text, select: end..end }), window, cx);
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

    /// Lays out the selected lines, or everything.
    fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let e = self.editor.read(cx);
        match edit::format(&e.text().to_string(), &e.selected_range()) {
            Ok(e) => self.edit(e, window, cx),
            Err(why) => cx.emit(TabEvent::Notice { text: why.into(), error: false }),
        }
    }

    // ---- What is known about the script -----------------------------------------

    /// Takes over what is known about the server now.
    pub fn set_world(&mut self, (world, server): (World, Option<Arc<Server>>), cx: &mut Context<Self>) {
        let ready =
            |(name, revision): &(String, u64)| *revision == self.revision && world.others.iter().any(|o| o.0.eq_ignore_ascii_case(name));
        let ready = self.waiting.as_ref().is_some_and(ready);
        let old = self.assist.set_world(world);
        // Freeing many thousands of names takes a while, so not here.
        cx.background_executor().spawn(async move { drop(old) }).detach();
        let first = self.server.is_none() && server.is_some();
        self.server = server;
        if first {
            self.check_soon(cx);
        }
        if ready {
            self.waiting = None;
            let (editor, window) = (self.editor.clone(), self.window);
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    if editor.read(cx).focus_handle(cx).is_focused(window) {
                        editor.update(cx, |e, cx| e.show_completions(window, cx));
                    }
                });
            });
        }
    }

    pub fn need_database(&mut self, name: String, asked: bool, cx: &mut Context<Self>) {
        let new = self.waiting.as_ref().is_none_or(|w| w.0 != name);
        self.waiting = Some((name.clone(), self.revision));
        if new || asked {
            cx.emit(TabEvent::NeedsDatabase(name));
        }
    }

    /// Goes to where the name at a place is made.
    pub fn follow(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let world = self.assist.world();
        match definition(&self.text(cx), at, &world) {
            Some(Definition::Here(r)) => self.editor.update(cx, |e, cx| {
                let start = e.text().offset_to_position(r.start);
                e.set_cursor_position(start, window, cx); // scrolls there
                e.set_selected_range(r, cx);
            }),
            Some(Definition::Object(_, o)) if ["sys", "INFORMATION_SCHEMA"].iter().any(|s| o.schema.eq_ignore_ascii_case(s)) => {
                cx.emit(TabEvent::Notice { text: format!("{} is part of SQL Server.", o.title()), error: false });
            }
            Some(Definition::Object(database, object)) => {
                cx.emit(TabEvent::ShowObject { database: database.unwrap_or_else(|| self.database.clone()), object });
            }
            None => cx.emit(TabEvent::Notice { text: "Nothing is known about this name.".into(), error: false }),
        }
    }

    fn caret_moved(&mut self, cx: &mut Context<Self>) {
        let e = self.editor.read(cx);
        let now = (self.revision, e.cursor());
        if now == self.seen {
            return;
        }
        let typed = now.0 != self.seen.0 && now.1 > 0;
        self.seen = now;
        let before = e.text().chars_at(now.1).reversed().next();
        if !typed && !self.mistakes.is_empty() {
            self.underline(cx);
        }
        if typed && self.assist.automatic.get() && matches!(before, Some('(' | ',' | ' ')) {
            self.look_for_call(before == Some(' '), cx);
        } else if self.help.wanted {
            self.look_for_call(false, cx);
        }
    }

    /// Finds the call at the caret. A space only counts for a procedure.
    fn look_for_call(&mut self, only_exec: bool, cx: &mut Context<Self>) {
        let (world, text, caret) = (self.assist.world(), self.editor.read(cx).text().clone(), self.seen.1);
        let was_wanted = self.help.wanted;
        self.help.work = Some(cx.spawn(async move |this, cx| {
            let find = async move { signature(&text.to_string(), caret, &world) };
            let found = cx.background_executor().spawn(find).await;
            let _ = this.update(cx, |t, cx| {
                let shown = found.filter(|s| was_wanted || !only_exec || s.exec);
                t.help.wanted = shown.is_some();
                if t.help.shown != shown {
                    t.help.shown = shown;
                    cx.notify();
                }
            });
        }));
    }

    fn show_help(&mut self, cx: &mut Context<Self>) {
        self.seen = (self.revision, self.editor.read(cx).cursor());
        self.help.wanted = true;
        self.look_for_call(false, cx);
    }

    /// Asks the server about the syntax once nobody has typed for a moment.
    fn check_soon(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone().filter(|_| Shared::settings(cx).check_syntax && !self.sqlcmd) else { return };
        let (engine, revision) = (self.engine.clone(), self.revision);
        self.checking = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let Ok((text, database)) = this.update(cx, |t, cx| (t.editor.read(cx).text().clone(), t.database.clone())) else { return };
            let checked = text.clone();
            let found = engine.spawn(async move { server.check(&database, &text.to_string()).await }).await;
            // Without an answer nothing is known, and that is no reason to complain.
            let Ok(Ok(mistakes)) = found else { return };
            let _ = this.update(cx, |t, cx| {
                if t.revision == revision {
                    (t.mistakes, t.checked) = (mistakes, checked);
                    t.underline(cx);
                }
            });
        }));
    }

    /// Underlines the mistakes, except where the caret is: that is not a
    /// mistake but something unfinished.
    fn underline(&self, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| {
            let (text, caret) = (e.text().clone(), e.cursor());
            if text != self.checked {
                return;
            }
            let here = |m: &Mistake| {
                m.range.start <= caret && (caret <= m.range.end || text.slice(m.range.end..caret).chars().all(char::is_whitespace))
            };
            let shown: Vec<&Mistake> = self.mistakes.iter().filter(|m| !here(m)).collect();
            let Some(all) = e.diagnostics_mut() else { return };
            if all.iter().map(|d| d.range.start).eq(shown.iter().map(|m| m.range.start)) {
                return;
            }
            all.reset(&text);
            for m in shown {
                let range = text.offset_to_position(m.range.start)..text.offset_to_position(m.range.end);
                all.push(Diagnostic::new(range, m.text.clone()).with_severity(DiagnosticSeverity::Error));
            }
            cx.notify();
        });
    }

    /// Texts that are underlined, for tests.
    #[cfg(test)]
    pub fn underlined(&self, cx: &App) -> Vec<String> {
        let e = self.editor.read(cx);
        let text = e.text();
        let all = e.diagnostics().into_iter().flat_map(|d| d.iter());
        all.map(|d| text.slice(d.range.clone()).to_string()).collect()
    }

    #[cfg(test)]
    pub fn help(&self) -> Option<&Signature> {
        self.help.shown.as_ref()
    }

    /// The arguments of a call, right above the line that is being written.
    fn help_element(&self, window: &Window, cx: &App) -> Option<AnyElement> {
        let s = self.help.shown.as_ref()?;
        let e = self.editor.read(cx);
        if !e.focus_handle(cx).is_focused(window) {
            return None;
        }
        let caret = e.range_to_bounds(&(e.cursor()..e.cursor()))?;
        let theme = cx.theme();
        let quiet = |t: String| div().text_color(theme.muted_foreground).child(t);
        let mut line =
            div().flex().flex_wrap().child(div().child(s.name.clone())).child(quiet(if s.exec { "\u{a0}".into() } else { "(".into() }));
        for (i, p) in s.parameters.iter().enumerate() {
            let last = i + 1 == s.parameters.len();
            let text = format!("{p}{}", if last { "" } else { ",\u{a0}" });
            line = line.child(if i == s.active {
                div().text_color(theme.blue).font_weight(FontWeight::BOLD).child(text)
            } else {
                quiet(text)
            });
        }
        if s.parameters.is_empty() {
            line = line.child(quiet("no arguments".into()));
        }
        if !s.exec {
            line = line.child(quiet(")".into()));
        }
        let look = div().debug_selector(|| "parameter-help".into()).max_w(px(640.0)).px_2().py_1().text_sm().rounded(theme.radius);
        let look =
            look.border_1().border_color(theme.border).bg(theme.popover).text_color(theme.popover_foreground).shadow_md().child(line);
        // The suggestions open below the line.
        let at = anchored().anchor(Anchor::BottomLeft).position(caret.origin - point(px(0.0), px(4.0))).snap_to_window();
        Some(deferred(at.child(look)).into_any_element())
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

    fn results(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(t) = self.text_results.as_ref().filter(|t| self.as_text && t.ready) {
            let editor = Editor::new(&t.editor).readonly(true).h(relative(1.0)).bordered(false);
            return div().size_full().child(editor.font_family("Consolas").text_size(px(13.0))).into_any_element();
        }
        // While rows arrive, only the tab hears of them.
        let running = self.status == Status::Running;
        let shown = |g: &Entity<Grid>| if running { g.clone().into_any_element() } else { kept(g, window) };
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
            [one] => shown(one),
            many => {
                // SSMS stacks result sets, and so do we.
                let each = many.iter().map(|g| {
                    let rows = g.read(cx).set().rows().clamp(3, 12) as f32;
                    div().h(px(40.0 + rows * 22.0)).flex_none().border_b_1().border_color(cx.theme().border).child(shown(g))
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
                        .role(Role::ListItem)
                        .aria_label(l.text.clone())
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
            .id("message-list")
            .role(Role::List)
            .aria_label(format!("Messages, {count} lines"))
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
        self.assist.automatic.set(s.suggest);
        // Points to pixels, as everywhere in Windows.
        let size = px((s.editor_font_size * 4.0 / 3.0).clamp(8.0, 60.0));
        Editor::new(&self.editor).h(relative(1.0)).bordered(false).font_family(s.editor_font.clone()).text_size(size)
    }

    fn pane_button(&self, pane: Pane, label: String, cx: &mut Context<Self>) -> Button {
        let (id, icon) = match pane {
            Pane::Results => ("results", IconName::Rows3),
            Pane::Messages => ("messages", if self.errors > 0 { IconName::CircleAlert } else { IconName::MessageSquareText }),
            Pane::Plan => ("plan", IconName::Workflow),
            Pane::Statistics => ("statistics", IconName::Timer),
        };
        let b = Button::new(id).icon(Icon::new(icon)).label(label).small().on_click(cx.listener(move |t, _, _, cx| {
            t.show(pane);
            cx.notify();
        }));
        if self.pane == pane { b.secondary() } else { b.ghost() }
    }

    fn pass_to_grid(&self, action: &dyn Action, window: &mut Window, cx: &mut Context<Self>) {
        let costs = self.cost_grid.as_ref().filter(|_| self.pane == Pane::Statistics);
        if let Some(g) = costs.or(self.grids.get(self.active_grid)) {
            let focus = g.read(cx).focus_handle();
            focus.dispatch_action(action, window, cx);
        }
    }

    fn switch_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let in_editor = self.editor.read(cx).focus_handle(cx).contains_focused(window, cx);
        if !in_editor || !self.show_results {
            self.focus_editor(window, cx);
        } else if let (Pane::Statistics, Some(g)) = (self.pane, &self.cost_grid) {
            g.update(cx, |g, cx| g.focus(window, cx));
        } else if let (Pane::Plan, Some(v)) = (self.pane, &self.plan_view) {
            v.update(cx, |v, cx| v.focus(window, cx));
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
    Script { text: text[range].to_string(), first_line: Some(first_line), ..Script::default() }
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
                for (count, one, many, text) in [
                    (n.numbers_as_text, "number was", "numbers were", "kept as text, because Excel holds only 15 digits"),
                    (n.cut, "text was", "texts were", "cut at 32,767 characters, the most Excel can hold"),
                    (n.shortened_times, "time was", "times were", "shortened to milliseconds"),
                ] {
                    if count > 0 {
                        notes += &format!(" {} {text}.", counted(count, one, many));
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(s) = self.store().cloned() {
            let read = s.clone();
            return div()
                .size_full()
                .key_context("Query")
                .on_action(move |_: &Execute, window, cx| read.update(cx, |s, cx| s.read(window, cx)))
                .child(s)
                .into_any_element();
        }
        if let Some(a) = self.access().cloned() {
            let read = a.clone();
            return div()
                .size_full()
                .key_context("Query")
                .on_action(move |_: &Execute, window, cx| read.update(cx, |a, cx| a.read(window, cx)))
                .child(a)
                .into_any_element();
        }
        if let Some(s) = self.schemas().cloned() {
            let (read, stop) = (s.clone(), s.clone());
            return div()
                .size_full()
                .key_context("Query")
                .on_action(move |_: &Execute, window, cx| read.update(cx, |s, cx| s.read(window, cx)))
                .on_action(move |_: &Stop, _, cx| stop.update(cx, |s, cx| s.stop(cx)))
                .child(s)
                .into_any_element();
        }
        if let Some(c) = self.comparison().cloned() {
            return div().size_full().key_context("Query").child(c).into_any_element();
        }
        if let Some(d) = self.diagram().cloned() {
            let read = d.clone();
            return div()
                .size_full()
                .key_context("Query")
                .on_action(move |_: &Execute, _, cx| read.update(cx, |d, cx| d.read(cx)))
                .child(d)
                .into_any_element();
        }
        if let Some(t) = self.trace().cloned() {
            let (start, stop) = (t.clone(), t.clone());
            return div()
                .size_full()
                .key_context("Query")
                .on_action(move |_: &Execute, window, cx| start.update(cx, |t, cx| t.start(window, cx)))
                .on_action(move |_: &Stop, _, cx| stop.update(cx, |t, cx| t.stop(cx)))
                .child(t)
                .into_any_element();
        }
        if let Some(j) = self.jobs().cloned() {
            let read = j.clone();
            return div()
                .size_full()
                .key_context("Query")
                .on_action(move |_: &Execute, window, cx| read.update(cx, |j, cx| j.read(window, cx)))
                .child(j)
                .into_any_element();
        }
        if let Some(d) = self.design().cloned() {
            // Not a query: there Tab would look for a snippet.
            let (apply, discard) = (d.clone(), d.clone());
            return div()
                .size_full()
                .key_context("Design")
                .on_action(move |_: &ApplyChanges, window, cx| apply.update(cx, |d, cx| d.preview(window, cx)))
                .on_action(move |_: &DiscardChanges, window, cx| discard.update(cx, |d, cx| d.discard(window, cx)))
                .child(d)
                .into_any_element();
        }
        if let Some(a) = self.activity().cloned() {
            let (read, end) = (a.clone(), a.clone());
            return div()
                .size_full()
                .key_context("Query")
                .on_action(move |_: &Execute, window, cx| read.update(cx, |a, cx| a.read(window, cx)))
                .on_action(move |_: &EndSession, window, cx| end.update(cx, |a, cx| a.end(window, cx)))
                .child(a)
                .into_any_element();
        }
        if let Some(r) = self.rows().cloned() {
            let (read, apply, discard) = (r.clone(), r.clone(), r.clone());
            return div()
                .size_full()
                .key_context("Query")
                .on_action(move |_: &Execute, window, cx| read.update(cx, |r, cx| r.read(window, cx)))
                .on_action(move |_: &ApplyChanges, window, cx| apply.update(cx, |r, cx| r.preview(window, cx)))
                .on_action(move |_: &DiscardChanges, window, cx| discard.update(cx, |r, cx| r.discard(window, cx)))
                .child(r)
                .into_any_element();
        }
        let editor = div()
            .size_full()
            .capture_key_down(cx.listener(|t, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" && t.help.wanted {
                    t.help = Help::default();
                    cx.notify();
                }
            }))
            .children(self.help_element(window, cx))
            .debug_selector(|| "editor".into())
            .on_drop(cx.listener(|t, d: &Dragged, window, cx| t.drop_text(d.0.to_string(), window, cx)))
            .child(self.editor_element(cx));
        let body = if self.show_results {
            let errors = self.errors;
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
                .child(self.pane_button(Pane::Messages, messages, cx))
                .children(self.plan_view.clone().map(|v| {
                    let n = v.read(cx).len();
                    self.pane_button(Pane::Plan, if n > 1 { format!("Plan ({n})") } else { "Plan".into() }, cx)
                }))
                .children(self.cost_grid.is_some().then(|| self.pane_button(Pane::Statistics, "Statistics".into(), cx)))
                .child(div().flex_1())
                .children((self.pane == Pane::Results && !self.grids.is_empty()).then(|| {
                    let find = Button::new("find-results").icon(Icon::new(IconName::Search)).accessibility_label("Find in the results");
                    let find = find.tooltip("Find in the results (Ctrl+F)").small().ghost().on_click(cx.listener(|t, _, window, cx| {
                        t.pass_to_grid(&FindInResults, window, cx);
                    }));
                    let export =
                        Button::new("export").icon(Icon::new(IconName::Download)).label("Export").small().ghost().dropdown_caret(true);
                    div().flex().gap_1().child(find).child(export.dropdown_menu(|menu, _, _| {
                        menu.menu("Excel...", Box::new(ExportExcel))
                            .menu("CSV...", Box::new(ExportCsv))
                            .menu("JSON...", Box::new(ExportJson))
                            .separator()
                            .menu("Compare with another result...", Box::new(CompareResults))
                    }))
                }));
            let content = match (self.pane, &self.plan_view) {
                (Pane::Statistics, _) => self.cost_grid.as_ref().map_or_else(|| self.messages(cx), |g| kept(g, window)),
                (Pane::Results, _) => self.results(window, cx),
                (Pane::Plan, Some(v)) => v.clone().into_any_element(),
                _ => self.messages(cx),
            };
            let pane = div().size_full().flex().flex_col().child(bar).child(div().flex_1().min_h_0().child(content));
            // For a plan from a file, the plan is what counts.
            let (id, top) = if self.plan_first { ("plan-file", resizable_panel().size(px(150.0))) } else { ("query", resizable_panel()) };
            v_resizable(id).child(top.child(editor)).child(resizable_panel().child(pane)).into_any_element()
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
            .on_action(cx.listener(|t, _: &EstimatedPlan, window, cx| t.estimate(window, cx)))
            .on_action(cx.listener(|t, _: &ActualPlan, _, cx| {
                t.actual_plan = !t.actual_plan;
                cx.emit(TabEvent::Changed);
            }))
            .on_action(cx.listener(|t, _: &LivePlan, _, cx| t.toggle_live_plan(cx)))
            .on_action(cx.listener(|t, _: &SavePlan, _, cx| t.save_plan(cx)))
            .on_action(cx.listener(|t, _: &ComparePlan, window, cx| t.compare_with_file(window, cx)))
            .on_action(cx.listener(|t, _: &ClientStatistics, _, cx| t.toggle_statistics(cx)))
            .on_action(cx.listener(|t, _: &SqlcmdMode, _, cx| t.toggle_sqlcmd(cx)))
            .on_action(cx.listener(|t, _: &RunOnServers, window, cx| t.run_on_servers(window, cx)))
            .on_action(cx.listener(|t, s: &RunShortcut, window, cx| t.run_shortcut(&s.sql, window, cx)))
            .on_action(cx.listener(|t, _: &LikeApplication, _, cx| t.toggle_like_application(cx)))
            .on_action(cx.listener(|t, _: &Comment, window, cx| t.with_selection(edit::comment, window, cx)))
            .on_action(cx.listener(|t, _: &Uncomment, window, cx| t.with_selection(edit::uncomment, window, cx)))
            .on_action(cx.listener(|t, _: &UpperCase, window, cx| t.with_selection(|s, r| edit::change_case(s, r, true), window, cx)))
            .on_action(cx.listener(|t, _: &LowerCase, window, cx| t.with_selection(|s, r| edit::change_case(s, r, false), window, cx)))
            .on_action(cx.listener(|t, _: &ExpandSnippet, window, cx| t.tab_key(window, cx)))
            .on_action(cx.listener(|t, _: &FormatSql, window, cx| t.format(window, cx)))
            .on_action(cx.listener(|t, _: &FoldAll, _, cx| t.editor.update(cx, |e, cx| e.fold_all(cx))))
            .on_action(cx.listener(|t, _: &UnfoldAll, _, cx| t.editor.update(cx, |e, cx| e.unfold_all(cx))))
            .on_action(cx.listener(|t, _: &Suggest, window, cx| t.editor.update(cx, |e, cx| e.show_completions(window, cx))))
            .on_action(cx.listener(|t, _: &ParameterInfo, _, cx| t.show_help(cx)))
            .on_action(cx.listener(|t, _: &QuickInfo, window, cx| t.editor.update(cx, |e, cx| e.show_hover(window, cx))))
            .on_action(cx.listener(|t, _: &GoToDefinition, window, cx| t.follow(t.editor.read(cx).cursor(), window, cx)))
            .on_action(cx.listener(|_, _: &RefreshNames, _, cx| cx.emit(TabEvent::ReadNames)))
            .on_action(cx.listener(|t, _: &ResultsToGrid, window, cx| t.show_as(false, window, cx)))
            .on_action(cx.listener(|t, _: &ResultsToText, window, cx| t.show_as(true, window, cx)))
            .on_action(cx.listener(|t, _: &FollowKey, window, cx| t.follow_row(window, cx)))
            .on_action(cx.listener(|_, _: &CompareResults, _, cx| cx.emit(TabEvent::CompareResults)))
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
            .into_any_element()
    }
}
