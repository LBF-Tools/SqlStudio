//! What a server is asked, as it happens.

use crate::grid::{Grid, GridEvent, grouped};
use crate::shared::kept;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, resizable::resizable_panel, resizable::v_resizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use meta::{Server, TRACE_SQL, TraceEvent, TraceFilter, trace_rows, write_events};
use results::Writer;
use session::Engine;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tds::Cancel;
use tokio::sync::mpsc::unbounded_channel;

/// A trace that somebody forgot ends here, at about 1 GB on the disk.
const MOST: u64 = 1_000_000;

/// Traces that are on a server now. They have to go before this program does.
static RUNNING: Mutex<Vec<(u64, Cancel)>> = Mutex::new(vec![]);

fn running() -> std::sync::MutexGuard<'static, Vec<(u64, Cancel)>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends every trace, and waits a moment for the servers to do it. One that does
/// not answer is not worth more; the next trace there cleans up.
pub fn end_all() {
    const PATIENCE: Duration = Duration::from_millis(700);
    running().iter().for_each(|r| r.1.cancel());
    let begun = Instant::now();
    while !running().is_empty() && begun.elapsed() < PATIENCE {
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub enum TraceViewEvent {
    /// The status bar has news.
    Changed,
    /// A script for a new tab.
    Open(String),
    /// A whole value of the list.
    Value {
        title: String,
        text: String,
    },
    Notice {
        text: String,
        error: bool,
    },
}

enum News {
    Started,
    Events(Vec<TraceEvent>, u64),
    Ended(Option<String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Off,
    Starting,
    On,
    Stopping,
}

pub struct TraceView {
    engine: Rc<Engine>,
    server: Arc<Server>,
    production: bool,
    database: Entity<InputState>,
    application: Entity<InputState>,
    login: Entity<InputState>,
    at_least: Entity<InputState>,
    /// Queries, errors and deadlocks.
    kinds: [bool; 3],
    state: State,
    stop: Option<Cancel>,
    /// Counts traces, so that news of an old one are not taken for a new one.
    number: u64,
    writer: Option<Writer>,
    lost: u64,
    error: Option<String>,
    grid: Option<Entity<Grid>>,
    grid_events: Option<Subscription>,
    text: Entity<EditorState>,
}

impl EventEmitter<TraceViewEvent> for TraceView {}

impl Drop for TraceView {
    fn drop(&mut self) {
        if let Some(s) = &self.stop {
            s.cancel();
        }
    }
}

impl TraceView {
    pub fn new(engine: Rc<Engine>, server: Arc<Server>, production: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = |hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let (database, application, login, at_least) = (field("Every database"), field("Every program"), field("Every login"), field("0"));
        let text = cx.new(|cx| {
            let mut e = EditorState::new(window, cx).language("sql").line_number(true);
            e.set_highlighter_factory(crate::highlight::factory(), cx);
            e
        });
        Self {
            engine,
            server,
            production,
            database,
            application,
            login,
            at_least,
            kinds: [true; 3],
            state: State::Off,
            stop: None,
            number: 0,
            writer: None,
            lost: 0,
            error: None,
            grid: None,
            grid_events: None,
            text,
        }
    }

    pub fn status(&self, cx: &App) -> String {
        let seen = self.grid.as_ref().map_or(0, |g| g.read(cx).set().rows());
        let lost = if self.lost > 0 { format!(", {} more were lost", grouped(self.lost)) } else { String::new() };
        let count = format!("{} {}{lost}", grouped(seen), if seen == 1 { "event" } else { "events" });
        match self.state {
            State::Starting => "Starting the trace...".into(),
            State::On => format!("Watching: {count}"),
            State::Stopping => "Stopping the trace...".into(),
            State::Off if self.grid.is_some() => format!("Not watching: {count}"),
            State::Off => "Not watching. F5 starts".into(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.grid {
            Some(g) => g.update(cx, |g, cx| g.focus(window, cx)),
            None => self.database.update(cx, |d, cx| d.focus(window, cx)),
        }
    }

    fn filter(&self, cx: &App) -> Result<TraceFilter, String> {
        let text = |f: &Entity<InputState>| f.read(cx).value().trim().to_string();
        let long = text(&self.at_least);
        let at_least = if long.is_empty() { Ok(0) } else { long.parse::<u32>() };
        let [queries, errors, deadlocks] = self.kinds;
        if !(queries || errors || deadlocks) {
            return Err("Choose at least one of queries, errors and deadlocks.".into());
        }
        Ok(TraceFilter {
            database: text(&self.database),
            application: text(&self.application),
            login: text(&self.login),
            at_least: at_least.map_err(|_| format!("\"{long}\" is not a number of milliseconds."))?,
            queries,
            errors,
            deadlocks,
        })
    }

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != State::Off {
            return;
        }
        cx.notify();
        let filter = match self.filter(cx) {
            Ok(f) => f,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        let stop = Cancel::default();
        (self.state, self.error, self.lost, self.stop) = (State::Starting, None, 0, Some(stop.clone()));
        self.number += 1;
        let (tell, mut news) = unbounded_channel();
        let server = self.server.clone();
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        running().push((id, stop.clone()));
        // It goes on to its end even when the tab is gone, and that is the point.
        drop(self.engine.spawn(async move {
            /// Also when something in there fails.
            struct Done(u64);
            impl Drop for Done {
                fn drop(&mut self) {
                    running().retain(|r| r.0 != self.0);
                }
            }
            let _done = Done(id);
            let ended = match server.start_trace(&filter).await {
                Ok(t) => {
                    let _ = tell.send(News::Started);
                    let events = tell.clone();
                    t.run(stop, move |e, lost| drop(events.send(News::Events(e, lost)))).await
                }
                Err(e) => Err(e),
            };
            let _ = tell.send(News::Ended(ended.err().map(|e| e.to_string())));
        }));
        let number = self.number;
        cx.spawn_in(window, async move |this, cx| {
            while let Some(n) = news.recv().await {
                let there = this.update_in(cx, |v, window, cx| {
                    if v.number == number {
                        v.take(n, window, cx);
                    }
                });
                if there.is_err() {
                    return; // the tab was closed
                }
            }
        })
        .detach();
        cx.emit(TraceViewEvent::Changed);
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = self.stop.as_ref().filter(|_| matches!(self.state, State::On | State::Starting)) {
            s.cancel();
            self.state = State::Stopping;
            cx.emit(TraceViewEvent::Changed);
            cx.notify();
        }
    }

    fn take(&mut self, n: News, window: &mut Window, cx: &mut Context<Self>) {
        match n {
            News::Started => {
                if self.state == State::Starting {
                    self.state = State::On;
                }
                self.new_grid(window, cx);
            }
            News::Events(events, lost) => {
                self.lost += lost;
                let (Some(w), Some(g)) = (&mut self.writer, self.grid.clone()) else { return };
                let before = g.read(cx).set().rows();
                if let Err(e) = write_events(w, &events) {
                    self.error = Some(format!("The events could not be written to the temp folder: {e}"));
                    self.stop(cx);
                }
                g.update(cx, |g, cx| g.grew(before, cx));
                if before + events.len() as u64 >= MOST && self.state == State::On {
                    self.stop(cx);
                    let text = format!("The trace was stopped after {} events.", grouped(MOST));
                    cx.emit(TraceViewEvent::Notice { text, error: false });
                }
            }
            News::Ended(error) => {
                (self.state, self.stop, self.writer) = (State::Off, None, None);
                self.error = error.or(self.error.take());
                if let Some(g) = &self.grid {
                    g.update(cx, |g, cx| {
                        g.finished(cx);
                        cx.notify();
                    });
                }
            }
        }
        cx.emit(TraceViewEvent::Changed);
        cx.notify();
    }

    fn new_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (set, writer) = trace_rows();
        let grid = cx.new(|cx| Grid::new(set, cx));
        self.grid_events = Some(cx.subscribe_in(&grid, window, |v, _, e: &GridEvent, window, cx| match e {
            GridEvent::Moved => v.show_chosen(window, cx),
            GridEvent::Failed(text) => cx.emit(TraceViewEvent::Notice { text: text.clone(), error: true }),
            GridEvent::Note(text) => cx.emit(TraceViewEvent::Notice { text: text.clone(), error: false }),
            GridEvent::Open { title, text } => cx.emit(TraceViewEvent::Value { title: title.clone(), text: text.clone() }),
            GridEvent::Edited => {}
            GridEvent::Changed => {
                cx.emit(TraceViewEvent::Changed);
                cx.notify();
            }
        }));
        (self.grid, self.writer) = (Some(grid), Some(writer));
        self.text.update(cx, |e, cx| e.set_value("", window, cx));
    }

    /// The whole SQL of the event that is chosen now.
    fn show_chosen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(g) = &self.grid else { return };
        let g = g.read(cx);
        let sql = g.chosen().and_then(|r| g.set().full_text(r, TRACE_SQL).ok().flatten()).unwrap_or_default();
        self.text.update(cx, |e, cx| {
            if *e.text() != sql {
                e.set_value(sql, window, cx);
            }
        });
        cx.notify();
    }

    fn filters(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let on = self.state != State::Off;
        let field = |label: &'static str, f: &Entity<InputState>, width: f32| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().flex_none().text_sm().text_color(muted).child(label))
                .child(div().w(px(width)).child(Input::new(f).small().disabled(on)))
        };
        let kind = |i: usize, label: &'static str, cx: &mut Context<Self>| {
            let b = Button::new(label).label(label).small().aria_selected(self.kinds[i]);
            let b = if self.kinds[i] { b.secondary() } else { b.ghost() };
            b.on_click(cx.listener(move |v, _, _, cx| {
                if v.state == State::Off {
                    v.kinds[i] = !v.kinds[i];
                    cx.notify();
                }
            }))
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .gap_y_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div().debug_selector(|| "trace-start".into()).child(match self.state {
                    State::Off => Button::new("start")
                        .icon(Icon::new(IconName::Play))
                        .label("Start")
                        .small()
                        .primary()
                        .on_click(cx.listener(|v, _, window, cx| v.start(window, cx))),
                    _ => Button::new("stop")
                        .icon(Icon::new(IconName::Square))
                        .label("Stop")
                        .small()
                        .outline()
                        .on_click(cx.listener(|v, _, _, cx| v.stop(cx))),
                }),
            )
            .child(field("Database", &self.database, 130.0))
            .child(field("Program", &self.application, 130.0))
            .child(field("Login", &self.login, 130.0))
            .child(field("At least ms", &self.at_least, 60.0))
            .child(div().flex().gap_1().child(kind(0, "Queries", cx)).child(kind(1, "Errors", cx)).child(kind(2, "Deadlocks", cx)))
    }

    #[cfg(test)]
    pub fn grid(&self) -> Option<&Entity<Grid>> {
        self.grid.as_ref()
    }
    #[cfg(test)]
    pub fn is_on(&self) -> bool {
        self.state == State::On
    }
    #[cfg(test)]
    pub fn is_off(&self) -> bool {
        self.state == State::Off
    }
    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    #[cfg(test)]
    pub fn shown_sql(&self, cx: &App) -> String {
        self.text.read(cx).text().to_string()
    }
    #[cfg(test)]
    pub fn set_filter(&self, application: &str, at_least: &str, window: &mut Window, cx: &mut App) {
        for (f, t) in [(&self.application, application), (&self.at_least, at_least)] {
            f.update(cx, |f, cx| f.set_value(t.to_string(), window, cx));
        }
    }
}

/// How many traces of this program are on a server now.
#[cfg(test)]
pub fn count() -> usize {
    running().len()
}

impl Render for TraceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border, danger, warning) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger, cx.theme().warning);
        let line = |t: String, color| div().flex_none().px_3().py_1().text_sm().text_color(color).child(t);
        let body = match &self.grid {
            None => div()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .text_color(muted)
                .child("Shows every query that the server is asked from now on, with its time, and errors and deadlocks as they happen.")
                .child("A part of a name is enough in the fields above. The server keeps a small trace in its memory while this runs, and it goes away with this tab.")
                .into_any_element(),
            Some(g) => {
                let text = Editor::new(&self.text).readonly(true).h(relative(1.0)).bordered(false).font_family("Consolas").text_size(px(13.0));
                let bar = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(border)
                    .child(div().flex_1().px_1().text_sm().text_color(muted).child("The whole SQL of the chosen event"))
                    .child(
                        Button::new("trace-open")
                            .icon(Icon::new(IconName::FileCode)).label("Open as a query")
                            .small()
                            .ghost()
                            .on_click(cx.listener(|v, _, _, cx| cx.emit(TraceViewEvent::Open(v.text.read(cx).text().to_string())))),
                    );
                let details = div().size_full().flex().flex_col().child(bar).child(div().flex_1().min_h_0().child(text));
                v_resizable("trace")
                    .child(resizable_panel().child(div().size_full().child(kept(g, window))))
                    .child(resizable_panel().size(px(200.0)).child(details))
                    .into_any_element()
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.filters(cx))
            .when(self.production && self.state == State::Off, |d| {
                d.child(line("This is a production server. Watching everything costs a busy one some speed, so choose a database, a program or a time.".into(), warning))
            })
            .children(self.error.clone().map(|e| line(e, danger)))
            .when(self.lost > 0, |d| {
                d.child(line(format!("{} events came too fast and were lost. With a filter there would be fewer.", grouped(self.lost)), warning))
            })
            .child(div().flex_1().min_h_0().child(body))
    }
}
