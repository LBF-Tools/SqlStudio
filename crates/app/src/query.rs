//! One query tab: editor, connection, results and messages.

use crate::grid::Grid;
use crate::highlight;
use crate::{Execute, Stop, SwitchPane, ToggleResults};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, Position};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, resizable::resizable_panel, resizable::v_resizable};
use gpui_kit::*;
use session::{Engine, Info, Outcome, Script, Session, Update};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tds::{Error, Options};
use tokio::sync::mpsc::UnboundedReceiver;

/// Memory for one run's results before they go to a temp file.
const RESULT_MEMORY: usize = 256 << 20;
/// How often a running query repaints. Rows arrive much faster than that.
const REFRESH: Duration = Duration::from_millis(50);
/// How long the server may take to stop before we offer to disconnect.
const PATIENCE: Duration = Duration::from_secs(2);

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
    ConnectFailed { text: String, certificate: bool },
    Changed,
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

pub struct QueryTab {
    pub title: SharedString,
    pub options: Options,
    pub editor: Entity<EditorState>,
    engine: Rc<Engine>,
    session: Option<Session>,
    pub status: Status,
    pub database: String,
    pub in_transaction: bool,
    pub info: Option<Info>,
    /// Text typed since the tab opened.
    pub edited: bool,
    grids: Vec<Entity<Grid>>,
    /// Shared with the frame being drawn. A new run gets a new list.
    lines: Rc<RefCell<Vec<Line>>>,
    pane: Pane,
    show_results: bool,
    started: Option<Instant>,
    elapsed: Option<Duration>,
    /// When Stop was pressed, until the server confirms.
    stopping: Option<Instant>,
    outcome: Option<Outcome>,
    /// Waits for a new connection after the old one was lost.
    queued: Option<Script>,
    messages_focus: FocusHandle,
    _changes: Subscription,
}

impl EventEmitter<TabEvent> for QueryTab {}

impl QueryTab {
    pub fn new(
        title: SharedString,
        options: Options,
        text: String,
        engine: Rc<Engine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx).language("sql").line_number(true).default_value(text);
            e.set_highlighter_factory(highlight::factory(), cx);
            e
        });
        let changes = cx.subscribe(&editor, |t: &mut Self, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) && !t.edited {
                t.edited = true;
                cx.emit(TabEvent::Changed);
            }
        });
        let mut t = Self {
            title,
            database: options.database.clone(),
            options,
            editor,
            engine,
            session: None,
            status: Status::Offline,
            in_transaction: false,
            info: None,
            edited: false,
            grids: vec![],
            lines: Rc::default(),
            pane: Pane::Messages,
            show_results: false,
            started: None,
            elapsed: None,
            stopping: None,
            outcome: None,
            queued: None,
            messages_focus: cx.focus_handle(),
            _changes: changes,
        };
        t.connect(cx);
        t
    }

    pub fn focus_editor(&self, window: &mut Window, cx: &mut App) {
        self.editor.update(cx, |e, cx| e.focus(window, cx));
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let mut options = self.options.clone();
        if !self.database.is_empty() {
            options.database.clone_from(&self.database);
        }
        let (session, updates) = self.engine.open(options, RESULT_MEMORY);
        self.session = Some(session);
        self.status = Status::Connecting;
        self.listen(updates, cx);
    }

    fn listen(&self, mut updates: UnboundedReceiver<Update>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Some(first) = updates.recv().await {
                let alive = this.update(cx, |t, cx| {
                    // Everything that has already arrived costs one repaint.
                    let mut next = Some(first);
                    while let Some(u) = next {
                        t.apply(u, cx);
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

    fn apply(&mut self, u: Update, cx: &mut Context<Self>) {
        match u {
            Update::Connected(info) => {
                self.info = Some(info);
                self.status = Status::Ready;
                cx.emit(TabEvent::Connected);
                if let Some(script) = self.queued.take() {
                    self.start(script, cx);
                    self.say("Connected again. Temp tables, settings and open transactions from before are gone.", false, None);
                }
            }
            Update::ConnectFailed(e) => {
                self.status = Status::Offline;
                self.session = None;
                self.queued = None;
                self.say(&e.to_string(), true, None);
                self.show(Pane::Messages);
                cx.emit(TabEvent::ConnectFailed { text: e.to_string(), certificate: matches!(e, Error::Tls(_)) });
            }
            Update::Started => {}
            Update::Results(set) => {
                self.grids.push(cx.new(|cx| Grid::new(set, cx)));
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
                self.database = database;
                self.in_transaction = in_transaction;
            }
            Update::Finished { outcome, elapsed } => {
                self.status = if outcome == Outcome::Lost { Status::Offline } else { Status::Ready };
                self.elapsed = Some(elapsed);
                self.started = None;
                self.stopping = None;
                self.outcome = Some(outcome);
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
                if self.grids.is_empty() || matches!(outcome, Outcome::Errors | Outcome::Lost) {
                    self.show(Pane::Messages);
                }
            }
        }
        cx.emit(TabEvent::Changed);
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

    // ---- Running -------------------------------------------------------------

    /// Runs the selection, or everything when nothing is selected.
    pub fn execute(&mut self, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Running | Status::Connecting) {
            return;
        }
        let (text, range) = {
            let e = self.editor.read(cx);
            (e.text().to_string(), e.selected_range())
        };
        let script = if range.is_empty() {
            Script { text, first_line: 0 }
        } else {
            let first_line = text[..range.start].matches('\n').count() as u32;
            Script { text: text[range].to_string(), first_line }
        };
        if script.text.trim().is_empty() {
            return;
        }
        if self.session.is_none() {
            self.queued = Some(script);
            self.connect(cx);
            cx.notify();
            return;
        }
        self.start(script, cx);
    }

    fn start(&mut self, script: Script, cx: &mut Context<Self>) {
        if !self.session.as_ref().is_some_and(|s| s.run(script)) {
            return;
        }
        self.grids.clear();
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
    pub fn first_result(&self, cx: &App) -> Option<std::sync::Arc<results::ResultSet>> {
        self.grids.first().map(|g| g.read(cx).set().clone())
    }

    fn goto(&mut self, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| {
            e.set_cursor_position(Position { line: line.saturating_sub(1), character: 0 }, window, cx);
            e.focus(window, cx);
        });
    }

    // ---- Drawing -------------------------------------------------------------

    fn results(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.grids.as_slice() {
            [] => {
                let text = if self.status == Status::Running { "Waiting for the first rows..." } else { "No results" };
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
            .on_action(move |_: &crate::Copy, _, cx| {
                let lines = copy.borrow();
                let all: Vec<&str> = lines.iter().map(|l| l.text.as_ref()).collect();
                cx.write_to_clipboard(ClipboardItem::new_string(all.join("\r\n")));
            })
            .child(list.size_full().with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained))
            .into_any_element()
    }

    fn pane_button(&self, pane: Pane, label: String, cx: &mut Context<Self>) -> Button {
        let id = if pane == Pane::Results { "results" } else { "messages" };
        let b = Button::new(id).label(label).small().on_click(cx.listener(move |t, _, _, cx| {
            t.show(pane);
            cx.notify();
        }));
        if self.pane == pane { b.secondary() } else { b.ghost() }
    }

    fn switch_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let in_editor = self.editor.read(cx).focus_handle(cx).contains_focused(window, cx);
        if !in_editor || !self.show_results {
            self.focus_editor(window, cx);
        } else if let (Pane::Results, Some(g)) = (self.pane, self.grids.first()) {
            g.update(cx, |g, cx| g.focus(window, cx));
        } else {
            window.focus(&self.messages_focus, cx);
        }
    }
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
        let editor = div().size_full().child(Editor::new(&self.editor).h(relative(1.0)).bordered(false));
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
        div()
            .size_full()
            .key_context("Query")
            .on_action(cx.listener(|t, _: &Execute, _, cx| t.execute(cx)))
            .on_action(cx.listener(|t, _: &Stop, _, _| t.stop()))
            .on_action(cx.listener(|t, _: &ToggleResults, _, cx| {
                t.show_results = !t.show_results;
                cx.notify();
            }))
            .on_action(cx.listener(|t, _: &SwitchPane, window, cx| t.switch_pane(window, cx)))
            .child(body)
    }
}
