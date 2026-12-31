//! What a server is doing: its sessions, who waits for whom, and their SQL.
//! Looks again every few seconds, but only while somebody can see it.

use crate::ask::ask;
use crate::grid::{Grid, GridEvent};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, resizable::resizable_panel, resizable::v_resizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use meta::{Activity, Server, Session, SessionText, Show, session_rows};
use session::Engine;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const PAUSE: Duration = Duration::from_secs(5);

pub enum ActivityEvent {
    /// The status bar has news.
    Changed,
    /// A script for a new tab.
    Open(String),
    /// The plan of a query that runs, with the rows counted so far.
    Plan {
        title: String,
        text: String,
    },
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

pub struct ActivityView {
    engine: Rc<Engine>,
    server: Arc<Server>,
    production: bool,
    show: Show,
    /// Looks again by itself.
    automatic: bool,
    /// It was drawn since it last looked, so somebody can see it.
    seen: bool,
    reading: bool,
    error: Option<String>,
    activity: Option<Activity>,
    /// Those in the grid, in the order of its rows.
    sessions: Vec<Session>,
    grid: Option<Entity<Grid>>,
    chosen: Option<Session>,
    detail: Option<SessionText>,
    /// Counts questions about a session, so that a late answer is not shown for
    /// another one.
    asked: u64,
    text: Entity<EditorState>,
    focus: FocusHandle,
    grid_events: Option<Subscription>,
    /// How often it asked the server.
    #[cfg(test)]
    pub reads: usize,
}

impl EventEmitter<ActivityEvent> for ActivityView {}

impl ActivityView {
    pub fn new(engine: Rc<Engine>, server: Arc<Server>, production: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| {
            let mut e = EditorState::new(window, cx).language("sql").line_number(true);
            e.set_highlighter_factory(crate::highlight::factory(), cx);
            e
        });
        let mut a = Self {
            engine,
            server,
            production,
            show: Show::default(),
            automatic: true,
            seen: true,
            reading: false,
            error: None,
            activity: None,
            sessions: vec![],
            grid: None,
            chosen: None,
            detail: None,
            asked: 0,
            text,
            focus: cx.focus_handle(),
            grid_events: None,
            #[cfg(test)]
            reads: 0,
        };
        a.read(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(PAUSE).await;
                let there = this.update_in(cx, |a, window, cx| {
                    if a.automatic && std::mem::take(&mut a.seen) && !a.is_paused(cx) {
                        a.read(window, cx);
                    }
                });
                if there.is_err() {
                    return; // the tab was closed
                }
            }
        })
        .detach();
        a
    }

    /// New rows would take away what somebody is about to copy.
    fn is_paused(&self, cx: &App) -> bool {
        self.grid.as_ref().is_some_and(|g| g.read(cx).is_selecting())
    }

    pub fn status(&self, cx: &App) -> String {
        let Some(a) = &self.activity else {
            return if self.error.is_some() { "The sessions could not be read" } else { "Reading the sessions..." }.into();
        };
        let part = |n: usize, what: &str| (n > 0).then(|| format!("{n} {what}"));
        let count = |f: &dyn Fn(&&Session) -> bool| a.sessions.iter().filter(f).count();
        let all = a.sessions.len();
        let parts = [
            Some(format!("{all} {}", if all == 1 { "session" } else { "sessions" })),
            part(count(&|s| s.elapsed_ms.is_some()), "running"),
            part(count(&|s| s.blocked_by != 0), "waiting for others"),
        ];
        let how = match () {
            () if self.error.is_some() => "Not updated any more",
            () if !self.automatic => "Updated with F5",
            () if self.is_paused(cx) => "Waits while several cells are selected",
            () => "Updated every 5 seconds",
        };
        format!("{}. {how}", parts.into_iter().flatten().collect::<Vec<_>>().join(", "))
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.grid {
            Some(g) => g.update(cx, |g, cx| g.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    // ---- Reading -------------------------------------------------------------------

    pub fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.reading, true) {
            return;
        }
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let server = self.server.clone();
        let work = self.engine.spawn(async move { server.activity().await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |a, window, cx| {
                a.reading = false;
                match done {
                    Ok(new) => {
                        a.error = None;
                        a.activity = Some(new);
                        a.fill(window, cx);
                    }
                    // Trying again by itself could lock an account whose
                    // password was changed.
                    Err(e) => a.error = Some(e.to_string()),
                }
                a.automatic &= a.error.is_none();
                cx.emit(ActivityEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.emit(ActivityEvent::Changed);
    }

    /// Puts what was read into the grid.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = &self.activity else { return };
        let old = std::mem::replace(&mut self.sessions, a.shown(self.show));
        let set = session_rows(&self.sessions);
        if let Some(g) = &self.grid {
            let new = &self.sessions;
            let same = |r: u64| {
                let s = old.get(usize::try_from(r).ok()?)?;
                new.iter().position(|n| n.id == s.id && n.since == s.since).map(|i| i as u64)
            };
            g.update(cx, |g, cx| g.replace(set, same, cx));
        } else {
            let grid = cx.new(|cx| {
                let mut g = Grid::new(set, cx);
                g.of_sessions = true;
                g
            });
            self.grid_events = Some(cx.subscribe_in(&grid, window, |a, _, e: &GridEvent, window, cx| match e {
                GridEvent::Moved => a.choose(window, cx),
                GridEvent::Failed(text) => cx.emit(ActivityEvent::Notice { text: text.clone(), error: true }),
                GridEvent::Note(text) => cx.emit(ActivityEvent::Notice { text: text.clone(), error: false }),
                GridEvent::Open { title, text } => cx.emit(ActivityEvent::Value { title: title.clone(), text: text.clone() }),
                GridEvent::Edited => {}
                GridEvent::Changed => {
                    cx.emit(ActivityEvent::Changed);
                    cx.notify();
                }
            }));
            if self.focus.is_focused(window) {
                grid.update(cx, |g, cx| g.focus(window, cx));
            }
            self.grid = Some(grid);
        }
        self.choose(window, cx);
    }

    /// Reads the SQL of the session that is chosen now.
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.grid.as_ref().and_then(|g| g.read(cx).chosen()).and_then(|r| usize::try_from(r).ok());
        let now = row.and_then(|r| self.sessions.get(r)).cloned();
        let same = matches!((&now, &self.chosen), (Some(a), Some(b)) if a.id == b.id && a.since == b.since);
        self.chosen = now;
        self.asked += 1;
        if !same {
            self.show_text(None, window, cx);
        }
        cx.notify();
        let sees_all = self.activity.as_ref().is_some_and(|a| a.sees_all);
        let Some(s) = self.chosen.clone().filter(|_| sees_all) else { return };
        let (server, number) = (self.server.clone(), self.asked);
        let work = self.engine.spawn(async move { server.session_text(&s).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |a, window, cx| {
                if a.asked == number {
                    // If it fails, the list will say why the next time.
                    a.show_text(done.ok().flatten(), window, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_text(&mut self, detail: Option<SessionText>, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail == detail {
            return;
        }
        let (text, statement) = detail.as_ref().map(|d| (d.text.clone(), d.statement.clone())).unwrap_or_default();
        self.detail = detail;
        self.text.update(cx, |e, cx| {
            // Setting the same text again would scroll back to its beginning.
            if *e.text() != text {
                e.set_value(text, window, cx);
            }
            // Scrolls there. Setting the caret as well would take the keyboard from
            // the list.
            if let Some(r) = statement {
                e.set_selected_range(r, cx);
            }
        });
    }

    fn set_show(&mut self, show: Show, window: &mut Window, cx: &mut Context<Self>) {
        self.show = show;
        self.fill(window, cx);
        cx.notify();
    }

    fn set_automatic(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.automatic = on;
        if on {
            self.read(window, cx);
        }
        cx.emit(ActivityEvent::Changed);
        cx.notify();
    }

    /// Opens the plan of what the chosen session runs now.
    fn open_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.chosen.clone() else { return };
        let (server, id) = (self.server.clone(), s.id);
        let work = self.engine.spawn(async move { server.live_plan(&s).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update(cx, |_, cx| {
                cx.emit(match done {
                    Ok(Some(text)) => ActivityEvent::Plan { title: format!("Session {id} so far"), text },
                    Ok(None) => {
                        let text = format!("Session {id} runs nothing that has a plan, or the server is older than 2016.");
                        ActivityEvent::Notice { text, error: false }
                    }
                    Err(e) => ActivityEvent::Notice { text: format!("The plan could not be read: {e}"), error: true },
                });
            });
        })
        .detach();
    }

    // ---- Ending a session ------------------------------------------------------------

    pub fn end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.chosen.clone() else {
            cx.emit(ActivityEvent::Notice { text: "Choose a session first.".into(), error: false });
            return;
        };
        if !self.activity.as_ref().is_some_and(|a| a.may_end) {
            let text = "This login may not end sessions. It needs the permission ALTER ANY CONNECTION.".into();
            cx.emit(ActivityEvent::Notice { text, error: false });
            return;
        }
        let place = &self.server.options().server;
        let mut lines = vec![if self.production { format!("PRODUCTION: {place}") } else { place.clone() }, s.who()];
        if !s.statement.is_empty() {
            lines.push(s.statement.chars().take(200).collect());
        }
        lines.push(if s.open_transactions > 0 {
            "Its open transaction will be rolled back. That can take as long as its work took.".into()
        } else {
            "What it is doing will be undone, and its connection is gone.".into()
        });
        let me = cx.entity().downgrade();
        ask(format!("End session {}?", s.id), lines, "End session", window, cx, move |window, cx| {
            let _ = me.update(cx, |a, cx| a.end_now(s.clone(), window, cx));
        });
    }

    fn end_now(&mut self, s: Session, window: &mut Window, cx: &mut Context<Self>) {
        let (server, id) = (self.server.clone(), s.id);
        let work = self.engine.spawn(async move { server.end_session(&s).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |a, window, cx| {
                cx.emit(match done {
                    Ok(()) => ActivityEvent::Notice { text: format!("Session {id} was ended."), error: false },
                    Err(e) => ActivityEvent::Notice { text: format!("Session {id} could not be ended: {e}"), error: true },
                });
                a.read(window, cx);
            });
        })
        .detach();
    }

    // ---- Drawing -----------------------------------------------------------------------

    /// One line about everybody who holds up others.
    fn blocking(&self) -> Option<String> {
        let a = self.activity.as_ref()?;
        let one = |s: &Session| format!("Session {} ({}) holds up {}", s.id, s.who(), s.blocks);
        let all: Vec<String> = a.blockers().take(3).map(one).collect();
        let more = a.blockers().count().saturating_sub(all.len());
        let more = if more > 0 { format!(", and {more} more") } else { String::new() };
        (!all.is_empty()).then(|| format!("{}{more}.", all.join("; ")))
    }

    fn details(&self, cx: &mut Context<Self>) -> AnyElement {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let quiet = |t: &str| div().p_3().text_sm().text_color(muted).child(t.to_string()).into_any_element();
        let Some(s) = &self.chosen else { return quiet("Choose a session to see its SQL.") };
        let mut about = vec![format!("Session {}: {}", s.id, s.who())];
        about.extend(s.waits_for().map(|w| format!("waits for {w}")));
        let detail = self.detail.as_ref();
        about.extend(detail.and_then(|d| d.transaction_since.as_ref()).map(|t| format!("transaction open since {t}")));
        about.extend(detail.filter(|d| d.cut).map(|_| "only the beginning of its SQL is here".to_string()));
        let has_text = detail.is_some_and(|d| !d.text.is_empty());
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .text_sm()
            .child(div().flex_1().min_w_0().truncate().child(about.join(", ")))
            .child(
                Button::new("open-plan")
                    .debug_selector(|| "open-plan".into())
                    .icon(Icon::new(IconName::Workflow))
                    .label("Its plan so far")
                    .small()
                    .ghost()
                    .disabled(s.elapsed_ms.is_none())
                    .on_click(cx.listener(|a, _, window, cx| a.open_plan(window, cx))),
            )
            .child(
                Button::new("open-sql")
                    .icon(Icon::new(IconName::FileCode))
                    .label("Open as a query")
                    .small()
                    .ghost()
                    .disabled(!has_text)
                    .on_click(cx.listener(|a, _, _, cx| {
                        // What was sent has the values in it.
                        if let Some(d) = &a.detail {
                            cx.emit(ActivityEvent::Open(d.sent.clone().unwrap_or_else(|| d.text.clone())));
                        }
                    })),
            )
            .child(
                Button::new("end-session")
                    .debug_selector(|| "end-session".into())
                    .icon(Icon::new(IconName::Close))
                    .label("End session...")
                    .small()
                    .danger()
                    .on_click(cx.listener(|a, _, window, cx| a.end(window, cx))),
            );
        let sent = detail.and_then(|d| d.sent.as_ref()).map(|t| {
            let line: String = t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(500).collect();
            div().flex_none().px_3().py_1().text_xs().text_color(muted).truncate().child(format!("Sent as: {line}"))
        });
        let sees_all = self.activity.as_ref().is_some_and(|a| a.sees_all);
        let text = match detail {
            Some(_) if has_text => Editor::new(&self.text)
                .readonly(true)
                .h(relative(1.0))
                .bordered(false)
                .font_family("Consolas")
                .text_size(px(13.0))
                .into_any_element(),
            _ if !sees_all => quiet("This login may not see the SQL of sessions."),
            Some(_) => quiet("The server has no SQL of this session any more."),
            None => quiet("Reading its SQL..."),
        };
        div().size_full().flex().flex_col().child(bar).children(sent).child(div().flex_1().min_h_0().child(text)).into_any_element()
    }

    #[cfg(test)]
    pub fn grid(&self) -> Option<&Entity<Grid>> {
        self.grid.as_ref()
    }
    #[cfg(test)]
    pub fn shown(&self) -> &[Session] {
        &self.sessions
    }
    #[cfg(test)]
    pub fn is_reading(&self) -> bool {
        self.reading
    }
    /// The SQL that is shown, and the part of it that is marked.
    #[cfg(test)]
    pub fn shown_sql(&self, cx: &App) -> (String, String) {
        let e = self.text.read(cx);
        (e.text().to_string(), e.text().slice(e.selected_range()).to_string())
    }
}

impl Render for ActivityView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.seen = true;
        let (muted, border, danger, warning) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger, cx.theme().warning);
        let choice = |id: &'static str, show: Show, cx: &mut Context<Self>| {
            let b = Button::new(id).label(id).small().aria_selected(self.show == show);
            let b = if self.show == show { b.secondary() } else { b.ghost() };
            b.on_click(cx.listener(move |a, _, window, cx| a.set_show(show, window, cx)))
        };
        let automatic = self.automatic;
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .child(choice("Busy", Show::Busy, cx))
            .child(choice("Waiting", Show::Blocked, cx))
            .child(choice("All sessions", Show::All, cx))
            .child(div().flex_1())
            .child({
                let b = Button::new("automatic").icon(Icon::new(IconName::Timer)).label("Every 5 seconds").small().aria_selected(automatic);
                let b = if automatic { b.secondary() } else { b.ghost() };
                b.on_click(cx.listener(move |a, _, window, cx| a.set_automatic(!automatic, window, cx)))
            })
            .child(
                Button::new("read-again")
                    .icon(Icon::new(IconName::RefreshCw))
                    .label("Read again")
                    .tooltip("Read again (F5)")
                    .small()
                    .ghost()
                    .on_click(cx.listener(|a, _, window, cx| a.read(window, cx))),
            );
        let line = |t: String, color| div().flex_none().px_3().py_1().text_sm().text_color(color).child(t);
        let limited = self.activity.as_ref().is_some_and(|a| !a.sees_all);
        let nothing = (self.sessions.is_empty() && !limited).then_some(match self.show {
            Show::All => "Nobody else is connected.",
            Show::Busy => "Nothing is running, and no transaction is open.",
            Show::Blocked => "Nobody waits for anybody.",
        });
        let list = match &self.grid {
            None if self.error.is_some() => div().into_any_element(),
            None => div().p_3().text_color(muted).child("Reading the sessions...").into_any_element(),
            Some(g) => div()
                .size_full()
                .flex()
                .flex_col()
                .children(nothing.map(|t| div().flex_none().p_3().text_color(muted).child(t)))
                .child(div().flex_1().min_h_0().child(g.clone()))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .child(bar)
            .children(self.error.clone().map(|e| line(format!("{e} Press F5 to try again."), danger)))
            .children(self.blocking().map(|t| line(t, warning).debug_selector(|| "blocking".into())))
            .when(limited, |d| {
                d.child(
                    line(
                        "The server does not show this login who else is connected. For that it needs the permission VIEW SERVER STATE."
                            .into(),
                        muted,
                    )
                    .debug_selector(|| "limited".into()),
                )
            })
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("activity")
                        .child(resizable_panel().child(list))
                        .child(resizable_panel().size(px(220.0)).child(self.details(cx))),
                ),
            )
    }
}
