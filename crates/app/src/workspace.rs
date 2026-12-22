//! The main window: toolbar, tabs and status bar.

use crate::connect::{ConnectForm, FormEvent};
use crate::query::{QueryTab, Status, TabEvent};
use crate::{CloseTab, NewConnection, NewQuery, NextTab, PreviousTab, Start, ToggleTheme};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, Theme, ThemeMode, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use session::{Engine, Outcome};
use std::rc::Rc;
use tds::Options;

pub struct Workspace {
    engine: Rc<Engine>,
    form: Entity<ConnectForm>,
    tabs: Vec<Entity<QueryTab>>,
    active: usize,
    /// The connection screen covers the tabs.
    connecting: bool,
    /// A tab opened from the form; it goes away again if it cannot connect.
    trying: Option<Entity<QueryTab>>,
    opened: u32,
    focus: FocusHandle,
    start: Start,
    subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(engine: Engine, start: Start, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = cx.new(|cx| ConnectForm::new(window, cx));
        let events = cx.subscribe_in(&form, window, |w: &mut Self, _, FormEvent::Connect(o): &FormEvent, window, cx| {
            w.try_connect(o.clone(), window, cx)
        });
        form.update(cx, |f, cx| f.focus(window, cx));
        let mut w = Self {
            engine: Rc::new(engine),
            form,
            tabs: vec![],
            active: 0,
            connecting: true,
            trying: None,
            opened: 0,
            focus: cx.focus_handle(),
            start,
            subscriptions: vec![events],
        };
        if let Some(o) = w.start.options.clone() {
            w.try_connect(o, window, cx);
        }
        w
    }

    fn current(&self) -> Option<&Entity<QueryTab>> {
        if self.connecting { None } else { self.tabs.get(self.active) }
    }

    fn make_tab(&mut self, o: Options, text: String, window: &mut Window, cx: &mut Context<Self>) -> Entity<QueryTab> {
        self.opened += 1;
        let title = SharedString::from(format!("Query {}", self.opened));
        let engine = self.engine.clone();
        let tab = cx.new(|cx| QueryTab::new(title, o, text, engine, window, cx));
        self.subscriptions.push(cx.subscribe_in(&tab, window, Self::tab_event));
        tab
    }

    fn try_connect(&mut self, o: Options, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.start.text.take().unwrap_or_default();
        self.trying = Some(self.make_tab(o, text, window, cx));
        cx.notify();
    }

    fn tab_event(&mut self, tab: &Entity<QueryTab>, e: &TabEvent, window: &mut Window, cx: &mut Context<Self>) {
        let trying = self.trying.as_ref() == Some(tab);
        match e {
            TabEvent::Connected if trying => {
                self.trying = None;
                let o = tab.read(cx).options.clone();
                self.form.update(cx, |f, cx| f.succeeded(&o, cx));
                self.tabs.push(tab.clone());
                self.activate(self.tabs.len() - 1, window, cx);
                if std::mem::take(&mut self.start.run) {
                    tab.update(cx, |t, cx| t.execute(cx));
                }
            }
            TabEvent::ConnectFailed { text, certificate } if trying => {
                self.start.text = Some(tab.read(cx).editor.read(cx).value().to_string()).filter(|t| !t.is_empty());
                self.trying = None;
                self.form.update(cx, |f, cx| f.failed(text.clone(), *certificate, cx));
            }
            _ => {}
        }
        cx.notify();
    }

    fn activate(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.connecting = false;
        self.active = i.min(self.tabs.len().saturating_sub(1));
        match self.tabs.get(self.active) {
            Some(t) => t.read(cx).editor.clone().update(cx, |e, cx| e.focus(window, cx)),
            None => {
                self.connecting = true;
                self.form.update(cx, |f, cx| f.focus(window, cx));
            }
        }
        cx.notify();
    }

    /// Another tab on the same server and database.
    fn new_query(&mut self, _: &NewQuery, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.tabs.get(self.active) else { return };
        let (mut o, database) = (t.read(cx).options.clone(), t.read(cx).database.clone());
        o.database = database;
        let tab = self.make_tab(o, String::new(), window, cx);
        self.tabs.push(tab);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn close(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(i) else { return };
        let t = tab.read(cx);
        let text = t.edited && !t.editor.read(cx).value().trim().is_empty();
        let mut losses = vec![];
        if t.in_transaction {
            losses.push("It has an open transaction, which will be rolled back.");
        }
        if t.status == Status::Running {
            losses.push("Its query is still running and will be cancelled.");
        }
        if text {
            losses.push("Its text is not saved and will be lost.");
        }
        if losses.is_empty() {
            self.remove(i, window, cx);
            return;
        }
        let (id, title, why, me) = (tab.entity_id(), format!("Close {}?", t.title), losses.join(" "), cx.entity());
        window.open_alert_dialog(cx, move |d, _, _| {
            let me = me.clone();
            d.confirm().title(title.clone()).description(why.clone()).ok_text("Close").on_ok(move |_, window, cx| {
                me.update(cx, |w, cx| {
                    if let Some(i) = w.tabs.iter().position(|t| t.entity_id() == id) {
                        w.remove(i, window, cx);
                    }
                });
                true
            })
        });
    }

    fn remove(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.remove(i); // dropping the tab disconnects it
        let next = if i < self.active { self.active - 1 } else { self.active };
        self.activate(next, window, cx);
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.current().map(|t| t.read(cx).status);
        let running = status == Some(Status::Running);
        let act = |id: &'static str, tip: &'static str| Button::new(id).label(id).tooltip(tip).small().ghost();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(act("Connect", "New connection (Ctrl+Shift+N)").on_click(|_, w, cx| w.dispatch_action(Box::new(NewConnection), cx)))
            .child(
                act("New query", "New query on this connection (Ctrl+N)")
                    .disabled(self.tabs.is_empty())
                    .on_click(|_, w, cx| w.dispatch_action(Box::new(NewQuery), cx)),
            )
            .child(div().w(px(1.0)).h(px(16.0)).bg(cx.theme().border))
            .child(
                Button::new("execute")
                    .label("Execute")
                    .tooltip("Run the selection, or everything (F5)")
                    .small()
                    .primary()
                    .disabled(status.is_none() || running || status == Some(Status::Connecting))
                    .on_click(cx.listener(|w, _, _, cx| {
                        if let Some(t) = w.current().cloned() {
                            t.update(cx, |t, cx| t.execute(cx));
                        }
                    })),
            )
            .child(act("Stop", "Cancel the query (Alt+Break or Shift+Esc)").disabled(!running).on_click(cx.listener(|w, _, _, cx| {
                if let Some(t) = w.current().cloned() {
                    t.update(cx, |t, _| t.stop());
                }
            })))
            .child(div().flex_1())
            .child(act("Theme", "Switch between dark and light").on_click(|_, w, cx| w.dispatch_action(Box::new(ToggleTheme), cx)))
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tabs.iter().enumerate().map(|(i, t)| {
            let t = t.read(cx);
            let mark = if t.in_transaction {
                " (open transaction)"
            } else if t.edited {
                " *"
            } else {
                ""
            };
            let close = Button::new(("close", i)).label("x").xsmall().ghost().on_click(cx.listener(move |w, _, window, cx| {
                cx.stop_propagation();
                w.close(i, window, cx);
            }));
            Tab::new().label(format!("{}{mark}", t.title)).suffix(close)
        });
        TabBar::new("tabs")
            .children(tabs)
            .selected_index(if self.connecting { usize::MAX } else { self.active })
            .on_click(cx.listener(|w, i: &usize, window, cx| w.activate(*i, window, cx)))
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_4()
            .px_3()
            .h(px(26.0))
            .text_xs()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_color(muted);
        let Some(tab) = self.current() else { return bar.child("Not connected") };
        let t = tab.read(cx);
        let state = match (t.status, t.outcome()) {
            (Status::Connecting, _) => "Connecting...",
            (Status::Running, _) => "Running...",
            (Status::Offline, _) => "Disconnected",
            (_, Some(Outcome::Completed)) => "Completed",
            (_, Some(Outcome::Errors)) => "Completed with errors",
            (_, Some(Outcome::Cancelled)) => "Cancelled",
            _ => "Ready",
        };
        let version = t.info.as_ref().and_then(|i| i.version).map(|(a, b, c)| format!("{a}.{b}.{c}"));
        let user = if let tds::Auth::Sql { user, .. } = &t.options.auth { user.clone() } else { "Windows sign-in".into() };
        let encrypted = t.info.as_ref().is_some_and(|i| i.encrypted);
        bar.child(state)
            .when(t.in_transaction, |b| b.child(div().text_color(cx.theme().warning).child("Open transaction")))
            .child(div().flex_1())
            .children(t.row_count(cx).map(|n| format!("{n} {}", if n == 1 { "row" } else { "rows" })))
            .children(t.elapsed().map(|e| {
                format!("{:02}:{:02}:{:02}.{:03}", e.as_secs() / 3600, e.as_secs() / 60 % 60, e.as_secs() % 60, e.subsec_millis())
            }))
            .child(t.database.clone())
            .child(user)
            .child(format!("{}{}", t.options.server, version.map(|v| format!(" ({v})")).unwrap_or_default()))
            .child(if encrypted { "Encrypted" } else { "Not encrypted" })
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.current() {
            Some(t) => t.clone().into_any_element(),
            None => self.form.clone().into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(px(13.0))
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::new_query))
            .on_action(cx.listener(|w, _: &NewConnection, window, cx| {
                w.connecting = true;
                w.form.update(cx, |f, cx| f.focus(window, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|w, _: &CloseTab, window, cx| {
                if w.connecting && !w.tabs.is_empty() { w.activate(w.active, window, cx) } else { w.close(w.active, window, cx) }
            }))
            .on_action(cx.listener(|w, _: &NextTab, window, cx| {
                if !w.tabs.is_empty() {
                    w.activate((w.active + 1) % w.tabs.len(), window, cx)
                }
            }))
            .on_action(cx.listener(|w, _: &PreviousTab, window, cx| {
                if !w.tabs.is_empty() {
                    w.activate((w.active + w.tabs.len() - 1) % w.tabs.len(), window, cx)
                }
            }))
            .on_action(cx.listener(|_, _: &ToggleTheme, window, cx| {
                let mode = if cx.theme().is_dark() { ThemeMode::Light } else { ThemeMode::Dark };
                Theme::change(mode, Some(window), cx);
            }))
            .child(self.toolbar(cx))
            .when(!self.tabs.is_empty(), |d| d.child(self.tab_bar(cx)))
            .child(div().flex_1().min_h_0().child(content))
            .child(self.status_bar(cx))
    }
}

/// These run against `TEST_SQL_SERVER`, or the project's LocalDB.
#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit as gpui;
    // GPUI exports a macro of the same name through the glob above.
    use std::prelude::v1::test;
    use std::time::{Duration, Instant};
    use tds::Encryption;

    fn open<'a>(text: &str, run: bool, cx: &'a mut TestAppContext) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::keys(cx);
        });
        let mut o = Options::new(std::env::var("TEST_SQL_SERVER").unwrap_or(r"(localdb)\SqlStudioDev".into()));
        (o.database, o.encryption, o.connect_timeout) = ("tempdb".into(), Encryption::Optional, 60);
        let start = Start { options: Some(o), text: Some(text.into()), run, bench: None };
        let window = cx.add_window(|window, cx| {
            gpui_kit::component::Root::new(cx.new(|cx| Workspace::new(Engine::new().unwrap(), start, window, cx)), window, cx)
        });
        let w = window.read_with(cx, |r, _| r.view().clone().downcast::<Workspace>().unwrap()).unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        wait(&w, cx, |w, _| !w.tabs.is_empty());
        (w, cx)
    }

    /// Lets the network threads work until something is true.
    fn wait(w: &Entity<Workspace>, cx: &mut VisualTestContext, done: impl Fn(&Workspace, &App) -> bool) {
        let start = Instant::now();
        loop {
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
            if w.read_with(cx, |w, cx| done(w, cx)) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn idle(w: &Workspace, cx: &App) -> bool {
        let t = w.tabs[w.active].read(cx);
        t.status != Status::Running && t.outcome().is_some()
    }
    fn messages(w: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
        w.read_with(cx, |w, cx| w.tabs[w.active].read(cx).message_text())
    }

    #[gpui::test]
    fn f5_runs_everything_or_the_selection(cx: &mut TestAppContext) {
        let (w, cx) = open("PRINT 'one'\nPRINT 'two'", false, cx);
        cx.simulate_keystrokes("f5");
        wait(&w, cx, idle);
        assert_eq!(messages(&w, cx), ["one", "two"]);
        // Select the second line only.
        cx.simulate_keystrokes("ctrl-end shift-home f5");
        wait(&w, cx, |w, cx| idle(w, cx) && w.tabs[0].read(cx).message_text().len() == 1);
        assert_eq!(messages(&w, cx), ["two"]);
    }

    #[gpui::test]
    fn every_execute_shortcut_works_in_the_editor(cx: &mut TestAppContext) {
        let (w, cx) = open("WAITFOR DELAY '00:00:00.2'", false, cx);
        for key in ["f5", "ctrl-e", "alt-x"] {
            cx.simulate_keystrokes(key);
            assert_eq!(w.read_with(cx, |w, cx| w.tabs[0].read(cx).status), Status::Running, "{key}");
            wait(&w, cx, idle);
        }
    }

    #[gpui::test]
    fn a_query_can_be_stopped_from_the_keyboard(cx: &mut TestAppContext) {
        let (w, cx) = open("WAITFOR DELAY '00:00:30'", true, cx);
        assert_eq!(w.read_with(cx, |w, cx| w.tabs[0].read(cx).status), Status::Running);
        cx.simulate_keystrokes("shift-escape");
        wait(&w, cx, idle);
        assert_eq!(messages(&w, cx), ["Query was cancelled."]);
    }

    #[gpui::test]
    fn stopping_midway_keeps_the_rows_that_arrived(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT a.object_id, a.name FROM sys.all_columns a CROSS JOIN sys.all_columns b", true, cx);
        let rows = |w: &Workspace, cx: &App| w.tabs[0].read(cx).row_count(cx).unwrap_or(0);
        wait(&w, cx, |w, cx| rows(w, cx) > 100_000);
        cx.simulate_keystrokes("shift-escape");
        wait(&w, cx, idle);
        w.read_with(cx, |w, cx| {
            let t = w.tabs[0].read(cx);
            assert_eq!((t.outcome(), t.status), (Some(Outcome::Cancelled), Status::Ready));
            let (set, mut text) = (t.first_result(cx).unwrap(), String::new());
            assert!(set.is_finished() && set.rows() > 100_000);
            assert_eq!(set.text(set.rows() - 1, 0, 50, &mut text), results::Cell::Value);
            assert!(text.parse::<i32>().is_ok(), "{text}");
        });
    }

    #[gpui::test]
    fn results_and_state_reach_the_window(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT TOP 5 name FROM sys.all_objects; SELECT 1 a; USE master; BEGIN TRAN", true, cx);
        wait(&w, cx, idle);
        w.read_with(cx, |w, cx| {
            let t = w.tabs[0].read(cx);
            assert_eq!((t.row_count(cx), t.database.as_str(), t.in_transaction), (Some(6), "master", true));
        });
        // A new query opens beside it, on the database this one moved to.
        cx.simulate_keystrokes("ctrl-n");
        wait(&w, cx, |w, cx| w.tabs.len() == 2 && w.tabs[1].read(cx).status == Status::Ready);
        assert_eq!(w.read_with(cx, |w, cx| (w.active, w.tabs[1].read(cx).database.clone())), (1, "master".into()));
        // An empty tab closes at once. One with an open transaction asks first.
        cx.simulate_keystrokes("ctrl-f4");
        cx.run_until_parked();
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 1);
        cx.simulate_keystrokes("ctrl-f4");
        cx.run_until_parked();
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 1);
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
    }

    #[gpui::test]
    fn a_lost_connection_is_reported_and_replaced(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1 a", false, cx);
        // The strongest error a user can raise also ends the connection.
        w.read_with(cx, |w, _| w.tabs[0].clone()).update_in(cx, |t, window, cx| {
            t.editor.update(cx, |e, cx| e.set_value("RAISERROR('bye', 20, 1) WITH LOG", window, cx));
            t.execute(cx);
        });
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).status == Status::Offline);
        assert!(messages(&w, cx).last().unwrap().contains("connection was lost"));
        w.read_with(cx, |w, _| w.tabs[0].clone()).update_in(cx, |t, window, cx| {
            t.editor.update(cx, |e, cx| e.set_value("SELECT 1 a", window, cx));
            t.execute(cx);
        });
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).outcome() == Some(Outcome::Completed));
        assert!(messages(&w, cx)[0].starts_with("Connected again."), "{:?}", messages(&w, cx));
    }
}
