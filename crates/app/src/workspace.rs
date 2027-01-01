//! The main window: menu, toolbar, tabs and status bar.

#[path = "measure.rs"]
mod measure;

use crate::ask::{ask, notice};
use crate::commands::*;
use crate::compare_view::Side;
use crate::connect::{ConnectForm, FormEvent, Login, shade};
use crate::explorer::{Explorer, ExplorerEvent, What};
use crate::picker::{self, Item};
use crate::query::{QueryTab, Status, TabEvent};
use crate::shared::{Shared, kept};
use crate::{Start, viewer};
use gpui_kit::assets::IconName;
use gpui_kit::component::Selectable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{AppMenuBar, DropdownMenu as _};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Placement, Sizable as _, Theme, ThemeMode, TitleBar, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use local::{Draft, Drafts, Entry, Script as File};
use meta::{Object, Server};
use plan::Plan;
use profiles::Profile;
use session::{Engine, Outcome};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Unsaved text is written this long after the last change.
const SAFE_AFTER: Duration = Duration::from_millis(800);

/// A tab that is connecting because of the form.
struct Trying {
    tab: Entity<QueryTab>,
    /// It goes away again if it cannot connect.
    new: bool,
}

pub struct Workspace {
    engine: Rc<Engine>,
    form: Entity<ConnectForm>,
    menu: Entity<AppMenuBar>,
    explorer: Entity<Explorer>,
    tabs: Vec<Entity<QueryTab>>,
    active: usize,
    /// The connection screen covers the tabs.
    connecting: bool,
    /// The tab the connection screen is for, or `None` for a new one.
    target: Option<Entity<QueryTab>>,
    trying: Option<Trying>,
    opened: u32,
    focus: FocusHandle,
    start: Start,
    /// While the files of the command line open: the connection named there.
    named: Option<Option<Login>>,
    drafts: Option<Arc<Mutex<Drafts>>>,
    /// Waits for a pause in typing. Replacing it starts the wait again.
    keeping: Option<Task<()>>,
    /// The user has agreed to lose what closing the window ends.
    closing: bool,
    subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(engine: Engine, start: Start, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = cx.new(|cx| ConnectForm::new(window, cx));
        let events = cx.subscribe_in(&form, window, |w: &mut Self, _, e: &FormEvent, window, cx| match e {
            FormEvent::Connect(login) => w.try_connect(login.clone(), window, cx),
            FormEvent::Cancel => w.leave_form(window, cx),
        });
        let activated = cx.observe_window_activation(window, |w: &mut Self, window, cx| {
            if window.is_window_active() {
                w.refresh_settings(window, cx);
            }
        });
        let quit = cx.on_app_quit(|w: &mut Self, cx| {
            w.keep_now(cx);
            crate::trace_view::end_all();
            async {}
        });
        form.update(cx, |f, cx| f.focus(window, cx));
        let (drafts, left) = match Drafts::start(&cx.global::<Shared>().folder.join("tabs")) {
            Ok((d, left)) => (Some(Arc::new(Mutex::new(d))), left),
            Err(e) => {
                notice(format!("Unsaved text cannot be kept safe: {e}"), true, window, cx);
                (None, vec![])
            }
        };
        let engine = Rc::new(engine);
        let explorer = cx.new(|cx| Explorer::new(engine.clone(), window, cx));
        let asked = cx.subscribe_in(&explorer, window, Self::explorer_event);
        let mut w = Self {
            engine,
            explorer,
            form,
            menu: AppMenuBar::new(cx),
            tabs: vec![],
            active: 0,
            connecting: true,
            target: None,
            trying: None,
            opened: 0,
            focus: cx.focus_handle(),
            start,
            named: None,
            drafts,
            keeping: None,
            closing: false,
            subscriptions: vec![events, activated, quit, asked],
        };
        let me = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| me.update(cx, |w, cx| w.may_close(window, cx)).unwrap_or(true));
        std::mem::take(&mut w.start.problems).into_iter().for_each(|p| notice(p, true, window, cx));
        if !local::crash::fresh(&cx.global::<Shared>().folder).is_empty() {
            let text = "The app failed the last time. A report is on this computer and was not sent: Help > Reports about failures.";
            notice(text.into(), true, window, cx);
        }
        w.restore(left, window, cx);
        if let Some(file) = w.start.measure.take() {
            measure::start(file, window, cx);
        }
        let named = w.start.options.take().map(|o| w.form.read(cx).complete(Profile::from_options(&o)));
        let files = std::mem::take(&mut w.start.files);
        if files.is_empty() {
            if let Some(login) = named {
                w.try_connect(login, window, cx);
            }
            return w;
        }
        // Files go to the server that was named with them, never to that of a
        // tab left from last time.
        w.named = Some(named.clone());
        for f in &files {
            w.open_file(f, window, cx);
            // It may have been open last time, with another connection.
            if let (Some(login), Some(tab)) = (named.clone().filter(|l| !l.lacks_password()), w.current().cloned())
                && tab.read(cx).status == Status::Offline
            {
                tab.update(cx, |t, cx| t.connect(login, cx));
            }
        }
        w.named = None;
        if let (Some(login), Some(tab)) = (named, w.current().cloned()) {
            if login.lacks_password() {
                w.show_form(Some(tab), window, cx);
            } else {
                w.trying = Some(Trying { tab, new: false });
            }
        }
        w
    }

    /// The tree, once it knows which database the open tab is in.
    fn beside(&self, cx: &mut Context<Self>) -> Entity<Explorer> {
        let at = self.current().and_then(|t| {
            let t = t.read(cx);
            Some((t.login.clone()?, t.database.clone()))
        });
        self.explorer.update(cx, |e, _| e.stand_beside(at));
        self.explorer.clone()
    }

    fn current(&self) -> Option<&Entity<QueryTab>> {
        if self.connecting { None } else { self.tabs.get(self.active) }
    }

    fn make_tab(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) -> Entity<QueryTab> {
        self.opened += 1;
        let title = SharedString::from(format!("Query {}", self.opened));
        let engine = self.engine.clone();
        let tab = cx.new(|cx| QueryTab::new(title, text, engine, window, cx));
        self.subscriptions.push(cx.subscribe_in(&tab, window, Self::tab_event));
        tab
    }

    // ---- Connecting ----------------------------------------------------------

    fn try_connect(&mut self, login: Login, window: &mut Window, cx: &mut Context<Self>) {
        let (tab, new) = match self.target.clone() {
            Some(t) => (t, false),
            None => (self.make_tab(String::new(), window, cx), true),
        };
        tab.update(cx, |t, cx| t.connect(login, cx));
        self.trying = Some(Trying { tab, new });
        cx.notify();
    }

    /// Opens the connection screen for a new tab, or for one that has none.
    fn show_form(&mut self, target: Option<Entity<QueryTab>>, window: &mut Window, cx: &mut Context<Self>) {
        self.connecting = true;
        let title = target.as_ref().map(|t| t.read(cx).title.clone());
        let login = target.as_ref().and_then(|t| t.read(cx).login.clone());
        self.target = target;
        let can_cancel = !self.tabs.is_empty();
        self.form.update(cx, |f, cx| {
            (f.target, f.can_cancel) = (title, can_cancel);
            f.focus(window, cx);
            if let Some(l) = &login {
                f.show(l, window, cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn leave_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.target.take() {
            t.update(cx, |t, _| t.forget_queued());
        }
        if !self.tabs.is_empty() {
            self.activate(self.active, window, cx);
        }
    }

    fn tab_event(&mut self, tab: &Entity<QueryTab>, e: &TabEvent, window: &mut Window, cx: &mut Context<Self>) {
        let trying = self.trying.as_ref().is_some_and(|t| &t.tab == tab);
        match e {
            TabEvent::Connected => {
                let t = tab.read(cx);
                if let Some(login) = t.login.clone() {
                    let database = t.database.clone();
                    self.explorer.update(cx, |e, cx| e.connected(&login, &database, cx));
                    self.tell(tab, cx);
                }
                if trying {
                    self.trying = None;
                    self.target = None;
                    if let Some(login) = tab.read(cx).login.clone() {
                        self.form.update(cx, |f, cx| f.succeeded(&login, cx));
                    }
                    let at = self.tabs.iter().position(|t| t == tab).unwrap_or_else(|| {
                        self.tabs.push(tab.clone());
                        self.tabs.len() - 1
                    });
                    self.activate(at, window, cx);
                    if std::mem::take(&mut self.start.run) {
                        tab.update(cx, |t, cx| t.execute(window, cx));
                    }
                }
                self.keep_soon(cx);
            }
            TabEvent::ConnectFailed { text, certificate } if trying => {
                let new = self.trying.take().is_some_and(|t| t.new);
                if !new && !self.connecting {
                    self.show_form(Some(tab.clone()), window, cx);
                }
                self.form.update(cx, |f, cx| f.failed(text.clone(), *certificate, cx));
            }
            // The tab shows a failed attempt to connect again by itself.
            TabEvent::ConnectFailed { .. } | TabEvent::Changed => {}
            TabEvent::NeedsConnection => self.show_form(Some(tab.clone()), window, cx),
            TabEvent::Edited => self.keep_soon(cx),
            TabEvent::DatabaseChanged => {
                let t = tab.read(cx);
                if let Some(login) = t.login.clone() {
                    let database = t.database.clone();
                    self.explorer.update(cx, |e, cx| e.connected(&login, &database, cx));
                    self.tell(tab, cx);
                }
            }
            TabEvent::NeedsDatabase(name) => {
                if let Some(login) = tab.read(cx).login.clone() {
                    self.explorer.update(cx, |e, cx| e.need(&login, name, cx));
                }
            }
            TabEvent::ShowObject { database, object } => {
                if let Some(login) = tab.read(cx).login.clone() {
                    self.explorer.update(cx, |e, cx| e.show_definition(&login, database, object.clone(), window, cx));
                }
            }
            TabEvent::ObjectsChanged | TabEvent::ReadNames => {
                let t = tab.read(cx);
                if let Some(login) = t.login.clone() {
                    let database = t.database.clone();
                    self.explorer.update(cx, |e, cx| e.changed(&login, &database, cx));
                }
            }
            TabEvent::Notice { text, error } => notice(text.clone(), *error, window, cx),
            TabEvent::ComparePlans { title, plans } => self.compare_plans(title.clone(), plans.clone(), window, cx),
            TabEvent::OpenPlan { title, text, running } => self.open_plan(title.clone(), text.clone(), *running, window, cx),
            TabEvent::OpenScript(text) => {
                self.add_tab(text.clone(), window, cx);
            }
            TabEvent::OpenRows { database, sql } => {
                if let Some(login) = tab.read(cx).login.clone() {
                    self.open_script(&login, database, sql, true, window, cx);
                }
            }
            TabEvent::CompareResults => self.compare_results(tab, window, cx),
            TabEvent::OpenValue { title, text } => viewer::open(title.clone(), text.clone(), window, cx),
        }
        cx.notify();
    }

    fn choose_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.current().cloned() else { return };
        if !tab.read(cx).has_text() {
            notice(belongs(tab.read(cx)).into(), false, window, cx);
            return;
        }
        let Some(login) = tab.read(cx).login.clone().filter(|l| !l.lacks_password()) else {
            self.show_form(Some(tab), window, cx);
            return;
        };
        if tab.read(cx).status == Status::Running {
            notice("Wait until the query has finished to change the database.".into(), false, window, cx);
            return;
        }
        let server = Server::new(login.options(""), None);
        let names = self.engine.spawn(async move { server.databases().await });
        cx.spawn_in(window, async move |_, cx| {
            let Ok(names) = names.await else { return };
            let _ = cx.update(|window, cx| match names {
                Ok(rows) => {
                    let now = tab.read(cx).database.clone();
                    let names = rows.into_iter().filter(|d| d.closed.is_none()).map(|d| d.name);
                    let items = names.map(|n| Item {
                        detail: if n == now { "current".into() } else { "".into() },
                        label: n.clone().into(),
                        value: n,
                    });
                    let choose = move |name: String, _: &mut Window, cx: &mut App| tab.update(cx, |t, cx| t.use_database(&name, cx));
                    picker::open("Change database", items.collect(), None, choose, window, cx);
                }
                Err(e) => notice(format!("The databases could not be listed: {e}"), true, window, cx),
            });
        })
        .detach();
    }

    /// Tells a tab what is known about its server.
    fn tell(&self, tab: &Entity<QueryTab>, cx: &mut Context<Self>) {
        let t = tab.read(cx);
        if let Some(login) = &t.login {
            let known = self.explorer.read(cx).world(login, &t.database);
            tab.update(cx, |t, cx| t.set_world(known, cx));
        }
    }

    fn explorer_event(&mut self, _: &Entity<Explorer>, e: &ExplorerEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (login, database, text, run) = match e {
            ExplorerEvent::Open { login, database, text, run } => (login, database, text, run),
            ExplorerEvent::Edit { login, server, database, object } => {
                let tab = self.make_tab(String::new(), window, cx);
                let mut login = Login::clone(login);
                login.profile.database.clone_from(database);
                tab.update(cx, |t, cx| {
                    t.title = format!("{} (rows)", object.title()).into();
                    t.set_login(login);
                    t.edit_rows(server.clone(), database.clone(), object.id, window, cx);
                });
                self.tabs.push(tab);
                self.activate(self.tabs.len() - 1, window, cx);
                return;
            }
            ExplorerEvent::Design { login, server, database, object } => {
                let tab = self.make_tab(String::new(), window, cx);
                let mut login = Login::clone(login);
                login.profile.database.clone_from(database);
                tab.update(cx, |t, cx| {
                    t.title = object.as_ref().map_or("New table".into(), |o| format!("{} (design)", o.title())).into();
                    t.set_login(login);
                    t.design_table(server.clone(), database.clone(), object.as_ref().map(|o| o.id), window, cx);
                });
                self.tabs.push(tab);
                self.activate(self.tabs.len() - 1, window, cx);
                return;
            }
            ExplorerEvent::TopQueries { login, server, database } => {
                let tab = self.make_tab(String::new(), window, cx);
                let mut login = Login::clone(login);
                login.profile.database.clone_from(database);
                tab.update(cx, |t, cx| {
                    t.title = format!("Queries of {database}").into();
                    t.set_login(login);
                    t.show_top_queries(server.clone(), database.clone(), window, cx);
                });
                self.tabs.push(tab);
                self.activate(self.tabs.len() - 1, window, cx);
                return;
            }
            ExplorerEvent::Diagram { login, server, database, table } => {
                let tab = self.make_tab(String::new(), window, cx);
                let mut login = Login::clone(login);
                login.profile.database.clone_from(database);
                tab.update(cx, |t, cx| {
                    t.title = format!("Diagram of {}", table.as_ref().map_or(database.clone(), Object::title)).into();
                    t.set_login(login);
                    t.show_diagram(server.clone(), database.clone(), table.as_ref().map(|o| o.id), window, cx);
                });
                self.tabs.push(tab);
                self.activate(self.tabs.len() - 1, window, cx);
                return;
            }
            ExplorerEvent::Users { login, server, database } => {
                let tab = self.make_tab(String::new(), window, cx);
                let mut login = Login::clone(login);
                login.profile.database.clone_from(database);
                tab.update(cx, |t, cx| {
                    t.title = format!("Users of {database}").into();
                    t.set_login(login);
                    t.show_access(server.clone(), Some(database.clone()), window, cx);
                });
                self.tabs.push(tab);
                self.activate(self.tabs.len() - 1, window, cx);
                return;
            }
            ExplorerEvent::Compare { login, first, second } => {
                let tab = self.make_tab(String::new(), window, cx);
                let mut login = Login::clone(login);
                login.profile.database.clone_from(&second.database);
                tab.update(cx, |t, cx| {
                    t.title = format!("{} / {}", first.database, second.database).into();
                    // A script from here is for the second one.
                    t.set_login(login);
                    t.show_schemas(first.clone(), second.clone(), window, cx);
                });
                self.tabs.push(tab);
                self.activate(self.tabs.len() - 1, window, cx);
                return;
            }
            ExplorerEvent::Names => {
                self.tabs.iter().for_each(|t| self.tell(t, cx));
                return;
            }
        };
        self.open_script(login, database, text, *run, window, cx);
    }

    /// A tab with a script of ours in a database, which may run at once.
    fn open_script(&mut self, login: &Login, database: &str, text: &str, run: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.make_tab(text.to_string(), window, cx);
        let mut login = login.clone();
        login.profile.database = database.into();
        tab.update(cx, |t, cx| {
            // Such as one that was made by SqlPackage.
            t.sqlcmd = tsql::sqlcmd::has_commands(text);
            // Only what has more than a SELECT in it is worth a question.
            t.edited = !run && !text.is_empty();
            if run { t.connect_and_run(login, cx) } else { t.connect(login, cx) }
        });
        self.tabs.push(tab);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    /// Compares the current result of a tab with another one, from any tab.
    fn compare_results(&mut self, tab: &Entity<QueryTab>, window: &mut Window, cx: &mut Context<Self>) {
        let (mine, now) = tab.read(cx).all_results(cx);
        let Some(first) = mine.get(now).cloned() else {
            return notice("There is no finished result to compare. Run a query first.".into(), false, window, cx);
        };
        let name = |t: &QueryTab, n: usize, of: usize| if of > 1 { format!("{}, result {}", t.title, n + 1) } else { t.title.to_string() };
        let first = (name(tab.read(cx), now, mine.len()), first);
        let mut others: Vec<Item<Side>> = vec![];
        for t in &self.tabs {
            let all = t.read(cx).all_results(cx).0;
            for (n, set) in all.iter().enumerate().filter(|(_, s)| !Arc::ptr_eq(s, &first.1)) {
                let label = name(t.read(cx), n, all.len());
                let columns: Vec<&str> = set.columns().iter().map(|c| c.name.as_str()).take(6).collect();
                let detail = format!("{} rows: {}", crate::grid::grouped(set.rows()), columns.join(", "));
                others.push(Item { label: label.clone().into(), detail: detail.into(), value: (label, set.clone()) });
            }
        }
        match others.len() {
            0 => notice("There is no other result. Run the second query as well, in this tab or another one.".into(), false, window, cx),
            1 => self.show_comparison([first, others.remove(0).value], window, cx),
            _ => {
                let me = cx.entity().downgrade();
                let choose = move |other: Side, window: &mut Window, cx: &mut App| {
                    let _ = me.update(cx, |w, cx| w.show_comparison([first.clone(), other], window, cx));
                };
                picker::open("Compare with", others, None, choose, window, cx);
            }
        }
    }

    fn show_comparison(&mut self, sides: [Side; 2], window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.make_tab(String::new(), window, cx);
        tab.update(cx, |t, cx| {
            t.title = format!("{} / {}", sides[0].0, sides[1].0).into();
            t.show_comparison(sides, window, cx);
        });
        self.tabs.push(tab);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn show_explorer(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = Shared::set("object_explorer", on, cx) {
            notice(e, true, window, cx);
        }
        if !on && let Some(t) = self.current().cloned() {
            t.update(cx, |t, cx| t.focus_editor(window, cx));
        }
        cx.notify();
    }

    fn script(&mut self, what: What, window: &mut Window, cx: &mut Context<Self>) {
        self.explorer.update(cx, |e, cx| e.script(what, window, cx));
    }

    // ---- Tabs ----------------------------------------------------------------

    fn activate(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.connecting = false;
        self.active = i.min(self.tabs.len().saturating_sub(1));
        match self.tabs.get(self.active).cloned() {
            Some(t) => {
                window.set_window_title(&format!("{} - {}", t.read(cx).title, crate::APP_NAME));
                t.update(cx, |t, cx| t.focus_editor(window, cx));
            }
            None => {
                window.set_window_title(crate::APP_NAME);
                self.show_form(None, window, cx);
            }
        }
        self.keep_soon(cx);
        cx.notify();
    }

    /// Opens a tab about a whole server: the one chosen in the tree if the keyboard is
    /// there, or that of the current tab. There is one such tab for each server.
    fn show_server(&mut self, about: OfServer, window: &mut Window, cx: &mut Context<Self>) {
        let login = self.explorer.read(cx).server_at_hand(window, cx).or_else(|| self.current().and_then(|t| t.read(cx).login.clone()));
        let Some(login) = login else {
            notice("Connect to a server first.".into(), false, window, cx);
            return;
        };
        let same = |t: &Entity<QueryTab>| {
            let t = t.read(cx);
            let kind = match about {
                OfServer::Sessions => t.activity().is_some(),
                OfServer::Jobs => t.jobs().is_some(),
                OfServer::Queries => t.trace().is_some(),
                // Those of a database are about something else.
                OfServer::Logins => t.access().is_some_and(|a| a.read(cx).is_server()),
            };
            let there = t.login.as_ref().filter(|_| kind).map(|l| &l.profile);
            there.is_some_and(|p| p.server.eq_ignore_ascii_case(&login.profile.server) && p.user == login.profile.user)
        };
        if let Some(i) = self.tabs.iter().position(same) {
            self.activate(i, window, cx);
            return;
        }
        if login.lacks_password() {
            self.show_form(self.current().cloned(), window, cx);
            return;
        }
        let tab = self.make_tab(String::new(), window, cx);
        tab.update(cx, |t, cx| {
            let what = match about {
                OfServer::Sessions => "Activity",
                OfServer::Jobs => "Jobs",
                OfServer::Queries => "Queries",
                OfServer::Logins => "Logins",
            };
            t.title = format!("{what} of {}", login.profile.server).into();
            let server = Server::new(login.options(""), None);
            t.set_login(login);
            match about {
                OfServer::Sessions => t.show_activity(server, window, cx),
                OfServer::Jobs => t.show_jobs(server, window, cx),
                OfServer::Queries => t.show_trace(server, window, cx),
                OfServer::Logins => t.show_access(server, None, window, cx),
            }
        });
        self.tabs.push(tab);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    /// Another tab with the same connection.
    fn new_query(&mut self, _: &NewQuery, window: &mut Window, cx: &mut Context<Self>) {
        self.add_tab(String::new(), window, cx);
    }

    /// Adds a tab that connects like the current one, if that has a connection.
    fn add_tab(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) -> Entity<QueryTab> {
        let like = match &self.named {
            Some(named) => named.clone().map(|l| (l.clone(), l.profile.database, false)),
            None => {
                let now = self.tabs.get(self.active).map(|t| t.read(cx));
                now.and_then(|t| Some((t.login.clone()?, t.database.clone(), t.like_application)))
            }
        };
        let tab = self.make_tab(text, window, cx);
        if let Some((mut login, database, like_application)) = like {
            login.profile.database = database;
            tab.update(cx, |t, cx| {
                t.like_application = like_application;
                if login.lacks_password() { t.set_login(login) } else { t.connect(login, cx) }
            });
        }
        self.tabs.push(tab.clone());
        self.activate(self.tabs.len() - 1, window, cx);
        tab
    }

    /// Closes a tab, after questions about what would be lost.
    fn close(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        const PATIENCE: Duration = Duration::from_millis(1500);
        let Some(tab) = self.tabs.get(i).cloned() else { return };
        let Some(answer) = tab.read(cx).ask_for_transaction() else {
            let open = tab.read(cx).in_transaction;
            self.ask_to_close(tab, open, window, cx);
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let timer = cx.background_executor().timer(PATIENCE);
            let mut answer = std::pin::pin!(answer);
            let mut timer = std::pin::pin!(timer);
            let open = std::future::poll_fn(|c| {
                use std::{future::Future as _, task::Poll};
                match answer.as_mut().poll(c) {
                    Poll::Ready(r) => Poll::Ready(r.ok()),
                    Poll::Pending => timer.as_mut().poll(c).map(|()| None),
                }
            })
            .await;
            let _ = this.update_in(cx, |w, window, cx| {
                // Without an answer, believe what the connection last said.
                let open = open.unwrap_or(tab.read(cx).in_transaction);
                w.ask_to_close(tab, open, window, cx);
            });
        })
        .detach();
    }

    fn ask_to_close(&mut self, tab: Entity<QueryTab>, transaction: bool, window: &mut Window, cx: &mut Context<Self>) {
        let t = tab.read(cx);
        let mut losses = vec![];
        if transaction {
            losses.push("It has an open transaction, which will be rolled back.");
        }
        if t.status == Status::Running {
            losses.push("Its query is still running and will be cancelled.");
        }
        losses.extend(t.not_applied(cx));
        if t.is_applying(cx) {
            notice("Wait until the changes are applied.".into(), false, window, cx);
            return;
        }
        let unsaved = t.edited && (t.file.is_some() || !t.text(cx).trim().is_empty());
        if losses.is_empty() && !unsaved {
            self.remove(&tab, window, cx);
            return;
        }
        let (title, me) = (t.title.clone(), cx.entity().downgrade());
        if !unsaved {
            ask(format!("Close {title}?"), losses.iter().map(ToString::to_string).collect(), "Close", window, cx, move |window, cx| {
                let _ = me.update(cx, |w, cx| w.remove(&tab, window, cx));
            });
            return;
        }
        losses.insert(0, "Its text has not been saved.");
        let why = losses.join(" ");
        window.open_dialog(cx, move |d, _, _| {
            let act = |id: &'static str, save: Option<bool>| {
                let (me, tab) = (me.clone(), tab.clone());
                Button::new(id).label(id).on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = me.update(cx, |w, cx| match save {
                        Some(true) => w.save(tab.clone(), false, true, window, cx),
                        Some(false) => w.remove(&tab, window, cx),
                        None => {}
                    });
                })
            };
            d.title(format!("Save {title} before closing?")).w(px(460.0)).child(why.clone()).footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(act("Cancel", None).ghost())
                    .child(act("Don't save", Some(false)).outline())
                    .child(act("Save", Some(true)).primary()),
            )
        });
    }

    fn remove(&mut self, tab: &Entity<QueryTab>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.tabs.iter().position(|t| t == tab) else { return };
        self.tabs.remove(i); // dropping the tab disconnects it
        let next = if i < self.active { self.active - 1 } else { self.active };
        self.activate(next, window, cx);
    }

    /// Text is kept for the next start, so only work on servers is asked about.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.keep_now(cx);
        let count = |f: &dyn Fn(&QueryTab) -> bool| self.tabs.iter().filter(|t| f(t.read(cx))).count();
        let (open, running) = (count(&|t| t.in_transaction), count(&|t| t.status == Status::Running));
        let changed = count(&|t| t.not_applied(cx).is_some());
        let backup = crate::backup::is_running();
        if self.closing || open + running + changed == 0 && !backup {
            // Afterwards nobody is there to do it.
            crate::trace_view::end_all();
            return true;
        }
        let mut losses = vec![];
        let tabs = |n: usize| if n == 1 { "1 tab has".to_string() } else { format!("{n} tabs have") };
        if open > 0 {
            losses.push(format!("{} an open transaction, which will be rolled back.", tabs(open)));
        }
        if running > 0 {
            losses.push(format!("{} a running query, which will be cancelled.", tabs(running)));
        }
        if changed > 0 {
            losses.push(format!("{} changes that were not applied. They will be lost.", tabs(changed)));
        }
        if backup {
            losses.push("A backup or restore is running and will be broken off. A database that is being restored stays unusable.".into());
        }
        let me = cx.entity().downgrade();
        ask(format!("Close {}?", crate::APP_NAME), losses, "Close", window, cx, move |window, cx| {
            let _ = me.update(cx, |w, _| w.closing = true);
            crate::trace_view::end_all();
            window.remove_window();
        });
        false
    }

    // ---- Files ---------------------------------------------------------------

    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = asked.await else { return };
            let _ = this.update_in(cx, |w, window, cx| paths.iter().for_each(|p| w.open_file(p, window, cx)));
        })
        .detach();
    }

    pub fn open_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
        let same = |t: &Entity<QueryTab>| {
            let file = t.read(cx).file.as_ref().map(|f| f.path.to_string_lossy().to_lowercase());
            file.is_some_and(|f| f == path.to_string_lossy().to_lowercase())
        };
        if let Some(i) = self.tabs.iter().position(same) {
            self.activate(i, window, cx);
            return;
        }
        let is_plan = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("sqlplan"));
        match File::open(&path) {
            Ok((file, text)) if is_plan => {
                Shared::remember_file(&path, cx);
                self.open_plan(file.name(), text, false, window, cx);
            }
            Ok((file, text)) => {
                let tab = self.add_tab(text, window, cx);
                tab.update(cx, |t, _| {
                    t.title = file.name().into();
                    t.file = Some(file);
                });
                Shared::remember_file(&path, cx);
                self.activate(self.active, window, cx);
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    cx.update_global(|s: &mut Shared, _| s.recent.remove(&path));
                }
                notice(format!("{} could not be opened: {e}", path.display()), true, window, cx);
            }
        }
    }

    /// Shows several plans of one query in a new tab.
    fn compare_plans(&mut self, title: String, plans: Vec<(String, String)>, window: &mut Window, cx: &mut Context<Self>) {
        let read = move || plans.iter().filter_map(|(n, t)| Some((n.clone(), Arc::new(Plan::parse(t).ok()?)))).collect::<Vec<_>>();
        let work = cx.background_executor().spawn(async move { read() });
        cx.spawn_in(window, async move |this, cx| {
            let plans = work.await;
            let _ = this.update_in(cx, |w, window, cx| {
                let Some(sql) = plans.first().and_then(|p| p.1.statements.first()).map(|s| s.text.trim().to_string()) else {
                    return notice(format!("{title} could not be read."), true, window, cx);
                };
                let tab = w.add_tab(sql, window, cx);
                tab.update(cx, |t, cx| {
                    t.title = title.into();
                    t.plan_first = true;
                    t.compare_plans(plans, cx);
                });
                w.activate(w.active, window, cx);
            });
        })
        .detach();
    }

    /// Shows an execution plan in a new tab, below the SQL it is for.
    fn open_plan(&mut self, title: String, text: String, running: bool, window: &mut Window, cx: &mut Context<Self>) {
        let read = move || Plan::parse(&text).map(|p| if running { p.while_running() } else { p });
        let work = cx.background_executor().spawn(async move { read() });
        cx.spawn_in(window, async move |this, cx| {
            let plan = work.await;
            let _ = this.update_in(cx, |w, window, cx| {
                let plan = match plan {
                    Ok(p) if p.statements.iter().any(|s| !s.nodes.is_empty()) => p,
                    Ok(_) => return notice(format!("{title} has no operators in it."), false, window, cx),
                    Err(e) => return notice(format!("{title} could not be opened: {e}"), true, window, cx),
                };
                let sql: Vec<&str> = plan.statements.iter().map(|s| s.text.trim()).filter(|t| !t.is_empty()).collect();
                let tab = w.add_tab(sql.join("\n\n"), window, cx);
                tab.update(cx, |t, cx| {
                    t.title = title.into();
                    t.plan_first = true;
                    if running {
                        t.show_live_once(Arc::new(plan), cx);
                    } else {
                        t.show_plans(vec![Arc::new(plan)], true, cx);
                    }
                });
                w.activate(w.active, window, cx);
            });
        })
        .detach();
    }

    fn open_recent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = cx.global::<Shared>().recent.files().iter().map(|f| Item {
            label: f.file_name().unwrap_or_default().to_string_lossy().into_owned().into(),
            detail: f.parent().unwrap_or(f).display().to_string().into(),
            value: f.clone(),
        });
        let (items, me) = (items.collect(), cx.entity().downgrade());
        let choose = move |path: PathBuf, window: &mut Window, cx: &mut App| {
            let _ = me.update(cx, |w, cx| w.open_file(&path, window, cx));
        };
        picker::open("Open a recent file", items, None, choose, window, cx);
    }

    /// Saves a tab, asking for a name when it has none or `rename` is set.
    fn save(&mut self, tab: Entity<QueryTab>, rename: bool, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        // For rows, saving is applying the changes. The SQL is shown first.
        if let Some(r) = tab.read(cx).rows().cloned() {
            r.update(cx, |r, cx| r.preview(window, cx));
            return;
        }
        if let Some(d) = tab.read(cx).design().cloned() {
            d.update(cx, |d, cx| d.preview(window, cx));
            return;
        }
        if !tab.read(cx).has_text() {
            notice("There is nothing to save here. Ctrl+C copies what is selected.".into(), false, window, cx);
            return;
        }
        let t = tab.read(cx);
        if let Some(f) = t.file.clone().filter(|_| !rename) {
            if !f.changed_outside() {
                self.write_file(tab, f, close, window, cx);
                return;
            }
            let (me, name) = (cx.entity().downgrade(), f.name());
            let why = "Another program has changed or deleted this file since it was opened here. Saving replaces it with your text.";
            ask(format!("Replace {name}?"), vec![why.into()], "Replace", window, cx, move |window, cx| {
                let _ = me.update(cx, |w, cx| w.write_file(tab.clone(), f.clone(), close, window, cx));
            });
            return;
        }
        let name = if t.title.to_lowercase().ends_with(".sql") { t.title.to_string() } else { format!("{}.sql", t.title) };
        let asked = cx.prompt_for_new_path(&t.folder(), Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = asked.await else { return };
            let _ = this.update_in(cx, |w, window, cx| w.save_as(tab, path, close, window, cx));
        })
        .detach();
    }

    fn save_as(&mut self, tab: Entity<QueryTab>, mut path: PathBuf, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        let named = path.extension().is_some();
        if !named {
            path.set_extension("sql");
        }
        let file = match &tab.read(cx).file {
            Some(f) => f.renamed(path.clone()),
            None => File::new(path.clone()),
        };
        // Windows has asked about the name as typed, but not about ours.
        if !named && path.exists() {
            let me = cx.entity().downgrade();
            ask(format!("Replace {}?", file.name()), vec!["The file already exists.".into()], "Replace", window, cx, move |window, cx| {
                let _ = me.update(cx, |w, cx| w.write_file(tab.clone(), file.clone(), close, window, cx));
            });
            return;
        }
        self.write_file(tab, file, close, window, cx);
    }

    /// Writes off the UI thread, since the file may be on a slow network.
    fn write_file(&mut self, tab: Entity<QueryTab>, mut file: File, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (text, revision) = (tab.read(cx).text(cx), tab.read(cx).revision);
        let work = cx.background_executor().spawn(async move {
            let done = file.save(&text);
            (file, done)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (file, done) = work.await;
            let _ = this.update_in(cx, |w, window, cx| {
                match done {
                    Ok(switched) => {
                        if let Some(e) = switched {
                            let text =
                                format!("{} was saved as {}, because its old encoding cannot hold all of the text.", file.name(), e.name());
                            notice(text, false, window, cx);
                        }
                        Shared::remember_file(&file.path, cx);
                        let settings = file.path == cx.global::<Shared>().file.path;
                        tab.update(cx, |t, cx| {
                            t.title = file.name().into();
                            t.file = Some(file);
                            // Typing went on while the file was written.
                            t.edited = t.revision != revision;
                            cx.notify();
                        });
                        if settings {
                            w.refresh_settings(window, cx);
                        }
                        if close && !tab.read(cx).edited {
                            w.remove(&tab, window, cx);
                        } else if w.current() == Some(&tab) {
                            window.set_window_title(&format!("{} - {}", tab.read(cx).title, crate::APP_NAME));
                        }
                    }
                    Err(e) => notice(format!("{} could not be saved: {e}", file.path.display()), true, window, cx),
                }
                w.keep_soon(cx);
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Keeping tabs safe -----------------------------------------------------

    fn restore(&mut self, left: Vec<Draft>, window: &mut Window, cx: &mut Context<Self>) {
        let (mut active, mut missing) = (None, vec![]);
        for d in left {
            let (mut file, mut text) = (None, d.text);
            if let Some(path) = &d.path {
                match File::open(path) {
                    Ok((f, on_disk)) => {
                        if !d.edited {
                            text = on_disk;
                        }
                        file = Some(f);
                    }
                    // Unsaved text comes back even without its file.
                    Err(_) if d.edited => file = Some(File::new(path.clone())),
                    Err(_) => {
                        missing.push(path.display().to_string());
                        continue;
                    }
                }
            }
            let tab = self.make_tab(text, window, cx);
            let login = d.connection.map(|p| self.form.read(cx).complete(p));
            // "Query 7" must not be handed out again.
            if let Some(n) = d.title.strip_prefix("Query ").and_then(|n| n.parse::<u32>().ok()) {
                self.opened = self.opened.max(n);
            }
            tab.update(cx, |t, cx| {
                (t.title, t.file, t.edited) = (d.title.into(), file, d.edited);
                if let Some(l) = login {
                    t.set_login(l);
                }
                t.editor.update(cx, |e, cx| e.set_selected_range(d.caret..d.caret, cx));
            });
            if d.active {
                active = Some(self.tabs.len());
            }
            self.tabs.push(tab);
        }
        if !missing.is_empty() {
            notice(format!("No longer there, so not opened again: {}", missing.join(", ")), false, window, cx);
        }
        if !self.tabs.is_empty() {
            self.activate(active.unwrap_or(0), window, cx);
        }
    }

    fn keep_soon(&mut self, cx: &mut Context<Self>) {
        self.keeping = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAFE_AFTER).await;
            let Ok(Some((drafts, tabs))) = this.update(cx, |w, cx| w.tabs_to_keep(cx)) else { return };
            // Making the texts and writing them may take a while.
            cx.background_executor()
                .spawn(async move {
                    let tabs: Vec<Draft> = tabs.into_iter().map(|(d, text)| Draft { text: text.to_string(), ..d }).collect();
                    let _ = drafts.lock().unwrap_or_else(PoisonError::into_inner).save(&tabs);
                })
                .detach();
        }));
    }

    fn keep_now(&mut self, cx: &mut Context<Self>) {
        self.keeping = None;
        if let Some((drafts, tabs)) = self.tabs_to_keep(cx) {
            let tabs: Vec<Draft> = tabs.into_iter().map(|(d, text)| Draft { text: text.to_string(), ..d }).collect();
            let _ = drafts.lock().unwrap_or_else(PoisonError::into_inner).save(&tabs);
        }
    }

    #[expect(clippy::type_complexity, reason = "used twice, right above")]
    fn tabs_to_keep(&self, cx: &App) -> Option<(Arc<Mutex<Drafts>>, Vec<(Draft, gpui_kit::component::Rope)>)> {
        let drafts = self.drafts.clone()?;
        // Rows and sessions are not kept: they would be out of date by then.
        let tabs = self.tabs.iter().enumerate().filter(|(_, t)| t.read(cx).has_text()).map(|(i, tab)| {
            let t = tab.read(cx);
            let e = t.editor.read(cx);
            let connection = t.login.as_ref().map(|l| Profile { database: t.database.clone(), ..l.profile.clone() });
            let d = Draft {
                id: tab.entity_id().as_u64(),
                title: t.title.to_string(),
                path: t.file.as_ref().map(|f| f.path.clone()),
                edited: t.edited || (t.file.is_none() && e.text().len() > 0),
                connection,
                caret: e.cursor(),
                active: i == self.active,
                text: String::new(),
            };
            // Copying a rope copies a pointer.
            (d, e.text().clone())
        });
        Some((drafts, tabs.collect()))
    }

    // ---- History, commands, settings --------------------------------------------

    fn show_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        const MOST: usize = 200;
        let history = cx.global::<Shared>().history.clone();
        let search: picker::Search<Entry> = Rc::new(move |words, cx| {
            let history = history.clone();
            cx.background_executor().spawn(async move {
                let h = history.lock().unwrap_or_else(PoisonError::into_inner);
                let found = h.as_ref().map(|h| h.search(&words, MOST)).unwrap_or_default();
                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                found.into_iter().map(|e| history_item(e, now)).collect()
            })
        });
        let me = cx.entity().downgrade();
        let choose = move |e: Entry, window: &mut Window, cx: &mut App| {
            let _ = me.update(cx, |w, cx| {
                let tab = w.add_tab(e.sql.clone(), window, cx);
                tab.update(cx, |t, _| t.edited = true);
            });
        };
        picker::open("Search the history: words from the query, the server or the database", vec![], Some(search), choose, window, cx);
    }

    fn show_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &Shared::settings(cx).keys;
        let items = COMMANDS.iter().filter(|c| !c.menu.is_empty()).map(|c| {
            let own = keys.iter().find(|(_, id)| id.as_deref() == Some(c.id)).map(|(k, _)| k.as_str());
            let key = own.or_else(|| c.keys.iter().copied().find(|k| !keys.contains_key(*k)));
            Item {
                label: format!("{}: {}", c.menu, c.label.trim_end_matches("...")).into(),
                detail: shown_key(key.unwrap_or_default()).into(),
                value: c.action,
            }
        });
        let choose = |action: fn() -> Box<dyn Action>, window: &mut Window, cx: &mut App| window.dispatch_action(action(), cx);
        picker::open("Type a command", items.collect(), None, choose, window, cx);
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match cx.update_global(|s: &mut Shared, _| s.file.write_all_settings().map(|()| s.file.path.clone())) {
            Ok(path) => self.open_file(&path, window, cx),
            Err(e) => notice(e, true, window, cx),
        }
    }

    /// Takes over changes made to the settings file.
    fn refresh_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match cx.update_global(|s: &mut Shared, _| s.file.refresh()) {
            Ok(false) => {}
            Ok(true) => {
                crate::apply_theme(Some(window), cx);
                let settings = Shared::settings(cx).clone();
                let wrong = bind(&settings, cx);
                if !wrong.is_empty() {
                    notice(wrong.join(" "), true, window, cx);
                }
                cx.notify();
            }
            Err(e) => notice(e, true, window, cx),
        }
    }

    // ---- Drawing -------------------------------------------------------------
    /// Menu, search and the buttons of the window in one line.
    fn title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // In a small window only the picture of the search is left. The buttons of the
        // window must never be pushed out of it.
        let width = window.viewport_size().width;
        let small = width < px(SMALL);
        // What is left beside the menus and the three buttons. It is worked out, because
        // the line does not make its content smaller by itself.
        let room = (width - px(545.0)).min(px(340.0));
        let (muted, line, field, hover) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().background, cx.theme().list_hover);
        let search = div()
            .id("search-everything")
            .role(Role::Button)
            .aria_label("Find a command")
            .debug_selector(|| "search-everything".into())
            .flex()
            .items_center()
            .gap_2()
            .when(!small, |d| d.w(room))
            .flex_none()
            .overflow_hidden()
            .h(px(26.0))
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(line)
            .bg(field)
            .text_xs()
            .text_color(muted)
            .cursor_pointer()
            .hover(|s| s.bg(hover))
            .child(Icon::new(IconName::Search).xsmall())
            .when(!small, |d| {
                d.child(div().flex_1().min_w_0().truncate().child("What do you want to do?")).child(div().flex_none().child("Ctrl+Shift+P"))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|w, _, window, cx| w.show_palette(window, cx)));
        TitleBar::new().h(px(40.0)).bg(cx.theme().title_bar).child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .h_full()
                .gap_2()
                .pr_2()
                .text_size(px(13.0))
                .child(div().flex_none().text_color(cx.theme().primary).child(Icon::new(IconName::Database)))
                .child(div().flex_none().w(px(365.0)).child(self.menu.clone()))
                .child(div().flex_1().flex().justify_center().min_w_0().child(search)),
        )
    }

    /// The main views, always in the same place.
    fn rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let connected = self.current().is_some_and(|t| t.read(cx).login.is_some()) || self.explorer.read(cx).has_servers();
        let tree = Shared::settings(cx).object_explorer;
        // Which of them is in front.
        let front = self.current().filter(|_| !self.connecting).map(|t| {
            let t = t.read(cx);
            (t.activity().is_some(), t.trace().is_some(), t.jobs().is_some(), t.access().is_some_and(|a| a.read(cx).is_server()))
        });
        let (activity, trace, jobs, logins) = front.unwrap_or_default();
        let dark = cx.theme().is_dark();
        let item = |id: &'static str, icon: IconName, tip: &'static str, action: fn() -> Box<dyn Action>| {
            Button::new(id)
                .icon(Icon::new(icon))
                .accessibility_label(tip)
                .tooltip(tip)
                .tooltip_placement(Placement::Right)
                .ghost()
                .on_click(move |_, window, cx| window.dispatch_action(action(), cx))
        };
        div()
            .flex_none()
            .w(px(48.0))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .py_2()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                item("rail-tree", IconName::Database, "Servers and databases (F8)", || Box::new(ToggleExplorer))
                    .toggled(tree)
                    .selected(tree),
            )
            .child(item("rail-history", IconName::Clock, "Queries you ran before (Ctrl+Shift+H)", || Box::new(ShowHistory)))
            .child(div().w(px(20.0)).h(px(1.0)).my_1().bg(cx.theme().border))
            .child(
                item("rail-activity", IconName::Activity, "What the server is doing now (Ctrl+Alt+A)", || Box::new(ShowActivity))
                    .disabled(!connected)
                    .selected(activity),
            )
            .child(
                item("rail-trace", IconName::Radio, "Watch the queries of the server", || Box::new(ShowTrace))
                    .disabled(!connected)
                    .selected(trace),
            )
            .child(
                item("rail-jobs", IconName::CalendarClock, "Jobs of SQL Server Agent", || Box::new(ShowJobs))
                    .disabled(!connected)
                    .selected(jobs),
            )
            .child(
                item("rail-logins", IconName::Users, "Logins and server roles", || Box::new(ShowLogins))
                    .disabled(!connected)
                    .selected(logins),
            )
            .child(div().flex_1())
            .child(item(
                "rail-theme",
                if dark { IconName::Sun } else { IconName::Moon },
                if dark { "Light colors" } else { "Dark colors" },
                || Box::new(ToggleTheme),
            ))
            .child(item("rail-settings", IconName::Settings, "Settings", || Box::new(OpenSettings)))
    }

    /// What one does with a query. Other tabs have buttons of their own.
    fn toolbar(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let tab = self.current()?.read(cx);
        if !tab.has_text() || tab.design().is_some() {
            return None;
        }
        let busy = tab.status == Status::Running || tab.exporting().is_some();
        let line = || div().flex_none().w(px(1.0)).h(px(18.0)).mx_1().bg(cx.theme().border);
        // Words say more than pictures, as long as there is room for them.
        let width = window.viewport_size().width;
        let (roomy, small) = (width > px(1080.0), width < px(SMALL));
        // The keyboard may be in the tree, where the command means nothing.
        let act = |id: &'static str, icon: IconName, label: &'static str, tip: &'static str, action: fn() -> Box<dyn Action>| {
            let b = Button::new(id).icon(Icon::new(icon)).accessibility_label(tip).tooltip(tip).small().ghost();
            let b = if roomy { b.label(label) } else { b };
            b.on_click(cx.listener(move |w, _, window, cx| {
                if let Some(t) = w.current().cloned() {
                    t.update(cx, |t, cx| t.focus_editor(window, cx));
                }
                window.dispatch_action(action(), cx);
            }))
        };
        let run = if busy {
            Button::new("stop")
                .icon(Icon::new(IconName::Square))
                .label("Stop")
                .tooltip("Cancel the query (Alt+Break or Shift+Esc)")
                .small()
                .danger()
                .on_click(cx.listener(|w, _, _, cx| {
                    if let Some(t) = w.current().cloned() {
                        t.update(cx, |t, _| t.stop());
                    }
                }))
        } else {
            Button::new("execute")
                .icon(Icon::new(IconName::Play))
                .label("Run")
                .tooltip("Run the selection, or everything (F5)")
                .small()
                .primary()
                .disabled(!matches!(tab.status, Status::Ready | Status::Offline))
                .on_click(cx.listener(|w, _, window, cx| {
                    if let Some(t) = w.current().cloned() {
                        t.update(cx, |t, cx| t.execute(window, cx));
                    }
                }))
        };
        let server = tab.login.as_ref().map_or("Not connected".to_string(), |l| l.profile.title().to_string());
        let database = tab.login.is_some().then(|| if tab.database.is_empty() { "Default database".into() } else { tab.database.clone() });
        let (production, danger) = (tab.is_production(), cx.theme().danger);
        let more = Button::new("more")
            .icon(Icon::new(IconName::Ellipsis))
            .accessibility_label("More about running")
            .tooltip("More")
            .small()
            .ghost()
            .dropdown_menu(|menu, _, _| {
                menu.menu("Run the statement at the caret", Box::new(ExecuteStatement))
                    .menu("Check syntax without running", Box::new(Parse))
                    .menu("Run on several servers...", Box::new(RunOnServers))
                    .separator()
                    .menu("Show the plan while it runs", Box::new(LivePlan))
                    .menu("Include statistics of the run", Box::new(ClientStatistics))
                    .separator()
                    .menu("SQLCMD mode", Box::new(SqlcmdMode))
                    .menu("Run like my application (ARITHABORT OFF)", Box::new(LikeApplication))
                    .menu("Results to text", Box::new(ResultsToText))
                    .menu("Results to grid", Box::new(ResultsToGrid))
            });
        let left = div()
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap_1()
            .child(run)
            .child(line())
            .child(
                Button::new("server")
                    .icon(Icon::new(IconName::Server))
                    .when(!small, |b| b.label(server.clone()))
                    .accessibility_label(server)
                    .tooltip("Change the connection of this tab")
                    .small()
                    .ghost()
                    .when(production, |b| b.text_color(danger))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ChangeConnection), cx)),
            )
            .children(database.map(|name| {
                Button::new("database")
                    .icon(Icon::new(IconName::Database))
                    .label(name)
                    .tooltip("Change database (Ctrl+U)")
                    .small()
                    .ghost()
                    .dropdown_caret(true)
                    .on_click(cx.listener(|w, _, window, cx| w.choose_database(window, cx)))
            }))
            .child(line())
            .child(act("estimate", IconName::Workflow, "Estimate", "Show the estimated plan (Ctrl+L)", || Box::new(EstimatedPlan)))
            .child(
                act("actual", IconName::Route, "With plan", "Include the actual plan in each run (Ctrl+M)", || Box::new(ActualPlan))
                    .toggled(tab.actual_plan)
                    .selected(tab.actual_plan),
            )
            .child(act("format", IconName::WandSparkles, "Format", "Format the SQL (Ctrl+K, Ctrl+D)", || Box::new(FormatSql)));
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_2()
                .h(px(42.0))
                .border_b_1()
                .border_color(cx.theme().border)
                .child(left)
                .child(div().flex_none().debug_selector(|| "more".into()).child(more)),
        )
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let danger = cx.theme().danger;
        let tabs = self.tabs.iter().enumerate().map(|(i, t)| {
            let t = t.read(cx);
            let mark = if t.in_transaction {
                " (open transaction)"
            } else if t.edited {
                " \u{2022}"
            } else {
                ""
            };
            let close = Button::new(("close", i))
                .icon(Icon::new(IconName::Close))
                .accessibility_label(format!("Close {}", t.title))
                .xsmall()
                .ghost()
                .on_click(cx.listener(move |w, _, window, cx| {
                    cx.stop_propagation();
                    w.close(i, window, cx);
                }));
            // Red is for production, whatever color was chosen.
            let color = if t.is_production() { Some(danger) } else { t.login.as_ref().and_then(|l| l.profile.color).map(|c| shade(c, cx)) };
            Tab::new()
                .when_some(color, |b, color| b.prefix(div().pl_2().child(div().size(px(8.0)).rounded_full().bg(color))))
                .label(format!("{}{mark}", t.title))
                .aria_label(format!(
                    "{}{}{}",
                    t.title,
                    if t.edited && !t.in_transaction { ", not saved" } else { mark },
                    if t.is_production() { ", production" } else { "" }
                ))
                .suffix(close)
        });
        TabBar::new("tabs")
            .children(tabs)
            .selected_index(if self.connecting { usize::MAX } else { self.active })
            .suffix(
                div().px_1().child(
                    Button::new("new-tab")
                        .icon(Icon::new(IconName::Plus))
                        .accessibility_label("New query")
                        .tooltip("New query on this connection (Ctrl+N)")
                        .small()
                        .ghost()
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(NewQuery), cx)),
                ),
            )
            .on_click(cx.listener(|w, i: &usize, window, cx| w.activate(*i, window, cx)))
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger, on_danger) = (cx.theme().muted_foreground, cx.theme().danger, cx.theme().danger_foreground);
        let production = self.current().is_some_and(|t| t.read(cx).is_production());
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_4()
            .px_3()
            .h(px(28.0))
            .text_xs()
            .bg(cx.theme().status_bar)
            .border_t_1()
            .border_color(cx.theme().border)
            .text_color(if production { on_danger } else { muted })
            .when(production, |b| b.bg(danger).child(div().font_weight(FontWeight::BOLD).child("PRODUCTION")));
        let Some(tab) = self.current() else { return bar.child("Not connected") };
        let t = tab.read(cx);
        let exporting = t.exporting().or_else(|| t.rows().map(|r| r.read(cx).status(cx)));
        let exporting = exporting.or_else(|| t.activity().map(|a| a.read(cx).status(cx)));
        let exporting = exporting.or_else(|| t.design().map(|d| d.read(cx).status(cx)));
        let exporting = exporting.or_else(|| t.store().map(|s| s.read(cx).status()));
        let exporting = exporting.or_else(|| t.jobs().map(|j| j.read(cx).status()));
        let exporting = exporting.or_else(|| t.trace().map(|v| v.read(cx).status(cx)));
        let exporting = exporting.or_else(|| t.diagram().map(|d| d.read(cx).status()));
        let exporting = exporting.or_else(|| t.comparison().map(|c| c.read(cx).status()));
        let exporting = exporting.or_else(|| t.schemas().map(|s| s.read(cx).status()));
        let exporting = exporting.or_else(|| t.access().map(|a| a.read(cx).status()));
        let (good, bad, waiting, quiet) = (cx.theme().success, cx.theme().danger, cx.theme().primary, cx.theme().muted_foreground);
        let light = match (t.status, t.outcome()) {
            (Status::Connecting | Status::Running, _) => waiting,
            (Status::Offline, _) => quiet,
            (_, Some(Outcome::Errors)) => bad,
            (_, Some(Outcome::Cancelled)) => cx.theme().warning,
            _ => good,
        };
        let light = div().flex_none().size(px(7.0)).rounded_full().bg(if production { on_danger } else { light });
        let state = match (t.status, t.outcome()) {
            (Status::Connecting, _) => "Connecting...",
            (Status::Running, _) => t.progress(),
            (Status::Offline, _) if t.info.is_some() => "Disconnected",
            (Status::Offline, _) => "Not connected. Running a query connects.",
            (_, Some(Outcome::Completed)) => "Completed",
            (_, Some(Outcome::Errors)) => "Completed with errors",
            (_, Some(Outcome::Cancelled)) => "Cancelled",
            _ => "Ready",
        };
        let version = t.info.as_ref().and_then(|i| i.version).map(|(a, b, c)| format!("{a}.{b}.{c}"));
        let user = t.login.as_ref().map(|l| l.profile.user.clone().unwrap_or("Windows sign-in".into()));
        let encrypted = t.info.as_ref().map(|i| if i.encrypted { "Encrypted" } else { "Not encrypted" });
        let warning = if production { on_danger } else { cx.theme().warning };
        bar.child(div().flex().items_center().gap_2().child(light).child(exporting.unwrap_or_else(|| state.into())))
            .when(t.in_transaction, |b| b.child(div().text_color(warning).child("Open transaction")))
            .when(t.like_application, |b| b.child(div().text_color(warning).child("Settings of an application")))
            .when(t.actual_plan, |b| b.child("With actual plan"))
            .when(t.live_plan, |b| b.child("With the plan while it runs"))
            .when(t.with_statistics(), |b| b.child("With statistics"))
            .when(t.sqlcmd, |b| b.child("SQLCMD mode"))
            .child(div().flex_1())
            .children(t.grid_status(cx))
            .children(t.row_count(cx).map(|n| format!("{} {}", crate::grid::grouped(n), if n == 1 { "row" } else { "rows" })))
            .children(t.elapsed().map(|e| {
                format!("{:02}:{:02}:{:02}.{:03}", e.as_secs() / 3600, e.as_secs() / 60 % 60, e.as_secs() % 60, e.subsec_millis())
            }))
            .children(user)
            .children(t.login.as_ref().map(|l| format!("{}{}", l.profile.server, version.map(|v| format!(" ({v})")).unwrap_or_default())))
            .children(encrypted)
    }
}

/// Below this width, pictures have to do without words.
const SMALL: f32 = 760.0;

/// What a tab about a whole server shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OfServer {
    Sessions,
    Jobs,
    /// As they come in.
    Queries,
    Logins,
}

/// Why a tab without SQL cannot have another connection or database.
fn belongs(t: &QueryTab) -> &'static str {
    if t.schemas().is_some() {
        "This tab compares two databases. Choose others in the tree."
    } else if t.comparison().is_some() {
        "This tab only compares two results."
    } else if t.access().is_some() {
        "This tab is about who may do what. Open another one from the tree."
    } else if t.store().is_some() || t.diagram().is_some() {
        "This tab belongs to one database. Open another one from the tree."
    } else if t.activity().is_none() && t.jobs().is_none() && t.trace().is_none() {
        "This tab belongs to one table. Open another one from the tree."
    } else {
        "This tab is about the whole server. Open another one from the tree."
    }
}

fn about() -> String {
    format!(
        "**{} {}**\n\nA light, fast client for SQL Server. The licenses of all libraries in it are in `LICENSES.txt` in the program's folder.\n\n{}",
        crate::APP_NAME,
        crate::crash::VERSION,
        include_str!("../../../THIRD_PARTY_NOTICES.md")
            .replacen("# Third-party code", "### Third-party code", 1)
            .replace("\n## ", "\n#### ")
    )
}

fn history_item(e: Entry, now: u64) -> Item<Entry> {
    const SHOWN: usize = 200;
    let line = e.sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let label = line[..line.floor_char_boundary(SHOWN)].to_string();
    let ago = now.saturating_sub(e.time);
    let ago = match ago {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", ago / 60),
        3600..86_400 => format!("{} h ago", ago / 3600),
        _ => format!("{} days ago", ago / 86_400),
    };
    let failed = if e.outcome == "completed" { String::new() } else { format!("{}, ", e.outcome) };
    Item { label: label.into(), detail: format!("{failed}{}, {}, {ago}", e.database, e.server).into(), value: e }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.current() {
            Some(t) => t.clone().into_any_element(),
            None => self.form.clone().into_any_element(),
        };
        let work = div()
            .size_full()
            .flex()
            .flex_col()
            .when(!self.tabs.is_empty(), |d| d.child(self.tab_bar(cx)))
            .children(self.toolbar(window, cx))
            .child(div().flex_1().min_h_0().child(content));
        // An empty tree beside the first connection would only be in the way.
        let work = if Shared::settings(cx).object_explorer && (!self.connecting || self.explorer.read(cx).has_servers()) {
            h_resizable("main")
                .child(resizable_panel().size(px(280.0)).size_range(px(160.0)..px(900.0)).child(kept(&self.explorer, window)))
                .child(resizable_panel().child(work))
                .into_any_element()
        } else {
            work.into_any_element()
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
            .on_action(cx.listener(|w, _: &NewConnection, window, cx| w.show_form(None, window, cx)))
            .on_action(cx.listener(|w, _: &ChangeConnection, window, cx| {
                if let Some(t) = w.current().cloned() {
                    if !t.read(cx).has_text() {
                        notice(belongs(t.read(cx)).into(), false, window, cx);
                    } else if t.read(cx).status == Status::Running {
                        notice("Wait until the query has finished to change the connection.".into(), false, window, cx);
                    } else {
                        w.show_form(Some(t), window, cx);
                    }
                }
            }))
            .on_action(cx.listener(|w, _: &OpenFile, window, cx| w.choose_file(window, cx)))
            .on_action(cx.listener(|w, _: &OpenRecent, window, cx| w.open_recent(window, cx)))
            .on_action(cx.listener(|w, _: &Save, window, cx| {
                if let Some(t) = w.current().cloned() {
                    w.save(t, false, false, window, cx);
                }
            }))
            .on_action(cx.listener(|w, _: &SaveAs, window, cx| {
                if let Some(t) = w.current().cloned() {
                    w.save(t, true, false, window, cx);
                }
            }))
            .on_action(cx.listener(|w, _: &OpenSettings, window, cx| w.open_settings(window, cx)))
            .on_action(cx.listener(|w, _: &ChooseDatabase, window, cx| w.choose_database(window, cx)))
            .on_action(cx.listener(|w, _: &ShowHistory, window, cx| w.show_history(window, cx)))
            .on_action(cx.listener(|w, _: &ShowPalette, window, cx| w.show_palette(window, cx)))
            .on_action(cx.listener(
                |w, _: &CloseTab, window, cx| {
                    if w.connecting { w.leave_form(window, cx) } else { w.close(w.active, window, cx) }
                },
            ))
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
            .on_action(|_: &UserGuide, window, cx| {
                let guide = include_str!("../../../docs/USER_GUIDE.md");
                viewer::read("User guide", guide.trim_start_matches("# User guide"), window, cx)
            })
            .on_action(|_: &About, window, cx| viewer::read(format!("About {}", crate::APP_NAME), &about(), window, cx))
            .on_action(|_: &CheckUpdates, window, cx| crate::update::check(window, cx))
            .on_action(|_: &CrashReports, window, cx| {
                let folder = local::crash::folder(&cx.global::<Shared>().folder);
                if folder.is_dir() {
                    cx.open_with_system(&folder)
                } else {
                    notice("There are none. The app has not failed on this computer.".into(), false, window, cx)
                }
            })
            .on_action(cx.listener(|_, _: &ToggleTheme, window, cx| {
                let theme = if cx.theme().is_dark() { "light" } else { "dark" };
                if let Err(e) = Shared::set("theme", theme, cx) {
                    // Switch anyway, even if it cannot be remembered.
                    let mode = if cx.theme().is_dark() { ThemeMode::Light } else { ThemeMode::Dark };
                    Theme::change(mode, Some(window), cx);
                    notice(e, true, window, cx);
                } else {
                    crate::apply_theme(Some(window), cx);
                }
            }))
            .on_action(cx.listener(|w, _: &ToggleExplorer, window, cx| {
                let on = !Shared::settings(cx).object_explorer;
                w.show_explorer(on, window, cx);
            }))
            .on_action(cx.listener(|w, _: &ShowActivity, window, cx| w.show_server(OfServer::Sessions, window, cx)))
            .on_action(cx.listener(|w, _: &ShowJobs, window, cx| w.show_server(OfServer::Jobs, window, cx)))
            .on_action(cx.listener(|w, _: &ShowTrace, window, cx| w.show_server(OfServer::Queries, window, cx)))
            .on_action(cx.listener(|w, _: &ShowLogins, window, cx| w.show_server(OfServer::Logins, window, cx)))
            .on_action(cx.listener(|w, _: &ShowUsers, window, cx| w.beside(cx).update(cx, |e, cx| e.users(window, cx))))
            .on_action(cx.listener(|w, _: &FindObject, window, cx| {
                if !Shared::settings(cx).object_explorer {
                    w.show_explorer(true, window, cx);
                }
                w.explorer.update(cx, |e, cx| e.focus_search(window, cx));
            }))
            .on_action(cx.listener(|w, _: &SelectTop, window, cx| w.script(What::Top, window, cx)))
            .on_action(cx.listener(|w, _: &ScriptCreate, window, cx| w.script(What::Create, window, cx)))
            .on_action(cx.listener(|w, _: &ScriptAlter, window, cx| w.script(What::Alter, window, cx)))
            .on_action(cx.listener(|w, _: &ScriptDrop, window, cx| w.script(What::Drop, window, cx)))
            .on_action(cx.listener(|w, _: &ScriptSelect, window, cx| w.script(What::Select, window, cx)))
            .on_action(cx.listener(|w, _: &ScriptInsert, window, cx| w.script(What::Insert, window, cx)))
            .on_action(cx.listener(|w, _: &ScriptUpdate, window, cx| w.script(What::Update, window, cx)))
            .on_action(cx.listener(|w, _: &ScriptDelete, window, cx| w.script(What::Delete, window, cx)))
            .on_action(cx.listener(|w, _: &ScriptExecute, window, cx| w.script(What::Execute, window, cx)))
            .on_action(cx.listener(|w, _: &EditRows, window, cx| w.explorer.update(cx, |e, cx| e.edit_rows(window, cx))))
            .on_action(cx.listener(|w, _: &GenerateScripts, window, cx| w.beside(cx).update(cx, |e, cx| e.generate(window, cx))))
            .on_action(cx.listener(|w, _: &DesignTable, window, cx| w.beside(cx).update(cx, |e, cx| e.design(false, window, cx))))
            .on_action(cx.listener(|w, _: &NewTable, window, cx| w.beside(cx).update(cx, |e, cx| e.design(true, window, cx))))
            .on_action(cx.listener(|w, _: &ShowDiagram, window, cx| w.beside(cx).update(cx, |e, cx| e.diagram(window, cx))))
            .on_action(cx.listener(|w, _: &CompareSchemas, window, cx| w.beside(cx).update(cx, |e, cx| e.compare(window, cx))))
            .on_action(cx.listener(|w, _: &TopQueries, window, cx| w.beside(cx).update(cx, |e, cx| e.top_queries(window, cx))))
            .on_action(cx.listener(|w, _: &ImportFile, window, cx| w.beside(cx).update(cx, |e, cx| e.import(window, cx))))
            .on_action(cx.listener(|w, _: &BackUp, window, cx| w.beside(cx).update(cx, |e, cx| e.back_up(window, cx))))
            .on_action(cx.listener(|w, _: &RestoreBackup, window, cx| w.beside(cx).update(cx, |e, cx| e.restore(window, cx))))
            .on_action(cx.listener(|w, _: &DatabaseFiles, window, cx| w.beside(cx).update(cx, |e, cx| e.files(window, cx))))
            .on_action(cx.listener(|w, _: &QueryHere, window, cx| w.beside(cx).update(cx, |e, cx| e.query_here(window, cx))))
            .on_action(cx.listener(|w, _: &CopyName, _, cx| w.explorer.update(cx, |e, cx| e.copy_name(cx))))
            .on_action(cx.listener(|w, _: &RefreshExplorer, _, cx| w.explorer.update(cx, |e, cx| e.refresh(cx))))
            .on_action(cx.listener(|w, _: &Disconnect, _, cx| w.explorer.update(cx, |e, cx| e.disconnect(cx))))
            .map(|d| pass_to_tab(d, cx.entity().downgrade()))
            .on_drop(cx.listener(|w, files: &ExternalPaths, window, cx| files.paths().iter().for_each(|f| w.open_file(f, window, cx))))
            .child(self.title_bar(window, cx))
            .child(div().flex_1().min_h_0().flex().child(self.rail(cx)).child(div().flex_1().min_w_0().h_full().child(work)))
            .child(self.status_bar(cx))
    }
}

/// The menus and the search offer the commands of a query while the keyboard is in the
/// tree as well. They belong to the open tab then. This comes after all other actions
/// of the window, so it only gets what nobody took.
fn pass_to_tab(mut d: Div, w: WeakEntity<Workspace>) -> Div {
    let passing = Rc::new(Cell::new(false));
    for c in COMMANDS.iter().filter(|c| c.needs_tab() && !c.menu.is_empty()) {
        let (w, passing) = (w.clone(), passing.clone());
        d = d.on_boxed_action(&*(c.action)(), move |action, window, cx| {
            let tab = w.read_with(cx, |w, _| w.current().filter(|_| !w.connecting).cloned()).ok().flatten();
            // The tab did not take it either if it comes back here.
            if let (Some(t), false) = (tab, passing.get()) {
                t.update(cx, |t, cx| t.focus_editor(window, cx));
                if let Some(to) = window.focused(cx) {
                    passing.set(true);
                    to.dispatch_action(action, window, cx);
                    passing.set(false);
                    return;
                }
            }
            let needs = match c.menu {
                "Rows" => "rows that can be changed. Right-click a table and choose \"Edit rows\".",
                _ => "a query. Go to its tab, or open a new one with Ctrl+N.",
            };
            notice(format!("\"{}\" needs {needs}", c.label.trim_end_matches("...")), false, window, cx);
        });
    }
    d
}

/// These run against `TEST_SQL_SERVER`, or the project's LocalDB.
#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit as gpui;
    // GPUI exports a macro of the same name through the glob above.
    use std::prelude::v1::test;
    use std::time::{Duration, Instant};
    use tds::{Encryption, Options};

    /// A data folder that goes away with the test.
    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static NEXT: AtomicU32 = AtomicU32::new(0);
            static SWEEP: std::sync::Once = std::sync::Once::new();
            // A folder still in use when its test ends goes with a later run.
            SWEEP.call_once(|| {
                let old = |e: &std::fs::DirEntry| {
                    let age = e.metadata().and_then(|m| m.modified()).ok().and_then(|m| m.elapsed().ok());
                    e.file_name().to_string_lossy().starts_with("app-test-") && age.is_some_and(|a| a > Duration::from_secs(600))
                };
                for e in std::fs::read_dir(std::env::temp_dir()).unwrap().flatten().filter(old) {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            });
            // Windows uses process numbers again, so the time is part of the name.
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("app-test-{now}-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn file(&self, name: &str, text: &str) -> PathBuf {
            std::fs::write(self.0.join(name), text).unwrap();
            self.0.join(name)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn server() -> Options {
        let mut o = Options::new(std::env::var("TEST_SQL_SERVER").unwrap_or(r"(localdb)\SqlStudioDev".into()));
        // Another server may want a login. It is never written down here.
        if let (Ok(user), Ok(password)) = (std::env::var("TEST_SQL_USER"), std::env::var("TEST_SQL_PASSWORD")) {
            o.auth = tds::Auth::Sql { user, password };
        }
        (o.database, o.encryption, o.connect_timeout) = ("tempdb".into(), Encryption::Optional, 60);
        o
    }

    fn start<'a>(folder: &Folder, start: Start, cx: &'a mut TestAppContext) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            assert_eq!(Shared::load(folder.0.clone(), cx), None);
            assert_eq!(bind(&Shared::settings(cx).clone(), cx), [""; 0]);
            install_menus(cx);
        });
        let window = cx.add_window(|window, cx| {
            gpui_kit::component::Root::new(cx.new(|cx| Workspace::new(Engine::new().unwrap(), start, window, cx)), window, cx)
        });
        let w = window.read_with(cx, |r, _| r.view().clone().downcast::<Workspace>().unwrap()).unwrap();
        (w, VisualTestContext::from_window(window.into(), cx).into_mut())
    }

    fn open_in<'a>(folder: &Folder, text: &str, run: bool, cx: &'a mut TestAppContext) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        let (w, cx) = start(folder, Start { options: Some(server()), ..Default::default() }, cx);
        wait(&w, cx, |w, _| !w.connecting && !w.tabs.is_empty());
        set_text(&w, text, cx);
        if run {
            cx.simulate_keystrokes("f5");
        }
        (w, cx)
    }

    thread_local!(static FOLDERS: std::cell::RefCell<Vec<Folder>> = const { std::cell::RefCell::new(vec![]) });

    /// The folder goes away with the test's thread.
    fn open<'a>(text: &str, run: bool, cx: &'a mut TestAppContext) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        let folder = Folder::new();
        let r = open_in(&folder, text, run, cx);
        FOLDERS.with_borrow_mut(|f| f.push(folder));
        r
    }

    fn tab(w: &Entity<Workspace>, cx: &VisualTestContext) -> Entity<QueryTab> {
        w.read_with(cx, |w, _| w.tabs[w.active].clone())
    }
    fn set_text(w: &Entity<Workspace>, text: &str, cx: &mut VisualTestContext) {
        let e = tab(w, cx).read_with(cx, |t, _| t.editor.clone());
        e.update_in(cx, |e, window, cx| e.set_value(text.to_string(), window, cx));
    }
    fn text(w: &Entity<Workspace>, cx: &VisualTestContext) -> String {
        tab(w, cx).read_with(cx, |t, cx| t.text(cx))
    }
    fn dialog(cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        cx.update(|window, cx| window.has_active_dialog(cx))
    }
    fn wait_for_dialog(cx: &mut VisualTestContext) {
        let start = Instant::now();
        while !dialog(cx) {
            assert!(start.elapsed() < Duration::from_secs(60), "no dialog came");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    /// Presses and releases keys, because buttons act on the release.
    fn press(keys: &str, cx: &mut VisualTestContext) {
        for key in keys.split_whitespace() {
            let keystroke = Keystroke::parse_with_os(key, OperatingSystem::Windows).unwrap();
            cx.simulate_event(KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false });
            cx.simulate_event(KeyUpEvent { keystroke });
            cx.run_until_parked();
        }
    }
    /// The first cell of the first result.
    fn answer(w: &Entity<Workspace>, cx: &VisualTestContext) -> String {
        tab(w, cx).read_with(cx, |t, cx| t.first_result(cx).unwrap().full_text(0, 0).unwrap().unwrap_or("NULL".into()))
    }
    /// Runs a script and waits for its end.
    fn run(w: &Entity<Workspace>, text: &str, cx: &mut VisualTestContext) {
        set_text(w, text, cx);
        // In the tree, F5 is something else.
        let editor = tab(w, cx).read_with(cx, |t, _| t.editor.clone());
        editor.update_in(cx, |e, window, cx| e.focus(window, cx));
        cx.simulate_keystrokes("f5");
        wait(w, cx, idle);
    }

    /// Lets the network threads work until something is true.
    #[track_caller]
    fn wait(w: &Entity<Workspace>, cx: &mut VisualTestContext, done: impl Fn(&Workspace, &App) -> bool) {
        // Far more than anything needs. Making a database can wait long for its
        // turn when all test suites run at once.
        wait_for(60, w, cx, done);
    }
    #[track_caller]
    fn wait_for(seconds: u64, w: &Entity<Workspace>, cx: &mut VisualTestContext, done: impl Fn(&Workspace, &App) -> bool) {
        let start = Instant::now();
        loop {
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
            if w.read_with(cx, |w, cx| done(w, cx)) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(seconds), "timed out");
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
        wait(&w, cx, |w, _| w.tabs.len() == 1);
        assert!(!dialog(cx));
        cx.simulate_keystrokes("ctrl-f4");
        wait_for_dialog(cx);
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 1);
        press("tab enter", cx);
        wait(&w, cx, |w, _| w.tabs.is_empty() && w.connecting);
    }

    #[gpui::test]
    fn a_lost_connection_is_reported_and_replaced(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1 a", false, cx);
        // The strongest error a user can raise also ends the connection.
        set_text(&w, "RAISERROR('bye', 20, 1) WITH LOG", cx);
        cx.simulate_keystrokes("f5");
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).status == Status::Offline);
        assert!(messages(&w, cx).last().unwrap().contains("connection was lost"));
        set_text(&w, "SELECT 1 a", cx);
        cx.simulate_keystrokes("f5");
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).outcome() == Some(Outcome::Completed));
        assert!(messages(&w, cx)[0].starts_with("Connected again."), "{:?}", messages(&w, cx));
    }

    #[gpui::test]
    fn runs_the_statement_at_the_caret(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1\nSELECT 2 AS b\nSELECT 3", false, cx);
        cx.simulate_keystrokes("ctrl-home down ctrl-enter");
        wait(&w, cx, idle);
        assert_eq!((answer(&w, cx).as_str(), tab(&w, cx).read_with(cx, |t, cx| t.row_count(cx))), ("2", Some(1)));
        // Errors point at the right line even then.
        set_text(&w, "SELECT 1\n\nSELECT 1/0", cx);
        cx.simulate_keystrokes("ctrl-end ctrl-enter");
        wait(&w, cx, |w, cx| idle(w, cx) && w.tabs[0].read(cx).outcome() == Some(Outcome::Errors));
        assert_eq!(messages(&w, cx)[0], "Msg 8134, Level 16, State 1, Line 3");
    }

    #[gpui::test]
    fn checks_syntax_and_runs_nothing(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1\nGO\nSELECT FROM", false, cx);
        cx.simulate_keystrokes("ctrl-f5");
        wait(&w, cx, idle);
        tab(&w, cx).read_with(cx, |t, cx| assert_eq!((t.row_count(cx), t.outcome()), (None, Some(Outcome::Errors))));
    }

    #[gpui::test]
    fn alt_f1_describes_the_name_at_the_caret(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT * FROM sys.objects", false, cx);
        cx.simulate_keystrokes("ctrl-end alt-f1");
        wait(&w, cx, idle);
        assert_eq!(answer(&w, cx), "objects", "{:?}", messages(&w, cx));
    }

    #[gpui::test]
    fn asks_before_changing_every_row(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        let table = format!("dbo.ask_{}", std::process::id());
        run(&w, &format!("DROP TABLE IF EXISTS {table}; SELECT 1 a INTO {table}"), cx);
        let count = |cx: &mut VisualTestContext| {
            run(&w, &format!("SELECT COUNT(*) FROM {table}"), cx);
            answer(&w, cx)
        };
        for (key, left) in [("escape", "1"), ("enter", "1"), ("tab enter", "0")] {
            set_text(&w, &format!("DELETE {table}"), cx);
            cx.simulate_keystrokes("f5");
            assert!(dialog(cx));
            press(key, cx);
            let accepted = left == "0";
            wait(&w, cx, |w, cx| !accepted || idle(w, cx) && w.tabs[0].read(cx).message_text() == ["(1 row affected)"]);
            assert!(!dialog(cx));
            assert_eq!(count(cx), left, "after {key}");
        }
        // DROP only needs a question in production.
        run(&w, &format!("DROP TABLE {table}"), cx);
        tab(&w, cx).update(cx, |t, _| t.login.as_mut().unwrap().profile.production = true);
        set_text(&w, "DROP TABLE no_such_table", cx);
        cx.simulate_keystrokes("f5");
        assert!(dialog(cx));
    }

    #[gpui::test]
    fn files_are_opened_and_saved(cx: &mut TestAppContext) {
        let folder = Folder::new();
        let path = folder.file("a.sql", "SELECT 1\r\n");
        let (w, cx) = open_in(&folder, "", false, cx);
        w.update_in(cx, |w, window, cx| w.open_file(&path, window, cx));
        wait(&w, cx, |w, cx| w.tabs.len() == 2 && w.tabs[1].read(cx).status == Status::Ready);
        cx.simulate_keystrokes("ctrl-end");
        cx.simulate_input("SELECT 2");
        assert!(tab(&w, cx).read_with(cx, |t, _| t.edited && t.title == "a.sql"));
        cx.simulate_keystrokes("ctrl-s");
        wait(&w, cx, |w, cx| !w.tabs[1].read(cx).edited);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "SELECT 1\r\nSELECT 2");
        // The same file again is the same tab.
        w.update_in(cx, |w, window, cx| w.open_file(&path, window, cx));
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 2);
        // Someone else changed it: ask, and leave it alone on Escape.
        std::fs::write(&path, "theirs, longer than ours").unwrap();
        cx.simulate_input("x");
        cx.simulate_keystrokes("ctrl-s");
        assert!(dialog(cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs, longer than ours");
    }

    #[gpui::test]
    fn a_new_tab_asks_for_a_name(cx: &mut TestAppContext) {
        let folder = Folder::new();
        let (w, cx) = open_in(&folder, "SELECT 'سلام'", false, cx);
        cx.simulate_keystrokes("ctrl-s");
        let path = folder.0.join("named");
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).file.is_some());
        assert_eq!(std::fs::read_to_string(folder.0.join("named.sql")).unwrap(), "\u{feff}SELECT 'سلام'");
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.title.clone()), "named.sql");
        assert_eq!(cx.update(|_, cx| cx.global::<Shared>().recent.files().to_vec()), [folder.0.join("named.sql")]);
    }

    #[gpui::test]
    fn closing_unsaved_text_offers_to_save_it(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        cx.simulate_input("SELECT 1");
        cx.simulate_keystrokes("ctrl-w");
        wait_for_dialog(cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(text(&w, cx), "SELECT 1");
    }

    #[gpui::test]
    fn tabs_come_back_after_a_crash(cx: &mut TestAppContext) {
        let folder = Folder::new();
        let path = folder.file("on disk.sql", "SELECT 'file'");
        {
            let (w, cx) = open_in(&folder, "", false, cx);
            cx.simulate_input("SELECT 'typed'");
            w.update_in(cx, |w, window, cx| w.open_file(&path, window, cx));
            assert_eq!(w.read_with(cx, |w, cx| w.tabs[1].read(cx).status), Status::Connecting);
            // Written on its own, without closing anything.
            cx.executor().advance_clock(SAFE_AFTER * 2);
            cx.run_until_parked();
            w.update(cx, |w, _| (w.keeping, w.drafts) = (None, None));
        }
        let (w, cx) = start(&folder, Start::default(), cx);
        cx.run_until_parked();
        w.read_with(cx, |w, cx| {
            let of = |i: usize| w.tabs[i].read(cx);
            assert_eq!((w.tabs.len(), w.active, w.connecting), (2, 1, false));
            assert_eq!((of(0).text(cx).as_str(), of(0).edited), ("SELECT 'typed'", true));
            assert_eq!((of(1).text(cx).as_str(), of(1).edited, of(1).title.as_ref()), ("SELECT 'file'", false, "on disk.sql"));
            assert_eq!(of(0).status, Status::Offline, "nothing connects by itself");
        });
        // The connection is known, so running just works.
        cx.simulate_keystrokes("f5");
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).outcome() == Some(Outcome::Completed));
        assert_eq!(answer(&w, cx), "file");
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.database.clone()), "tempdb");
    }

    #[gpui::test]
    fn files_go_to_the_server_named_with_them(cx: &mut TestAppContext) {
        let folder = Folder::new();
        {
            let (w, cx) = open_in(&folder, "SELECT 'left from last time'", false, cx);
            w.update(cx, |w, cx| {
                w.tabs[0].update(cx, |t, _| t.login.as_mut().unwrap().profile.server = "another-server".into());
                w.keep_now(cx);
                w.drafts = None;
            });
        }
        let file = folder.file("run me.sql", "SELECT DB_NAME()");
        let mut named = server();
        named.database = "master".into();
        let again = || Start { options: Some(named.clone()), files: vec![file.clone()], run: true, ..Default::default() };
        let (w, cx) = start(&folder, again(), cx);
        wait(&w, cx, |w, cx| w.tabs.get(1).is_some_and(|t| t.read(cx).outcome().is_some()));
        assert_eq!(answer(&w, cx), "master");
        w.read_with(cx, |w, cx| {
            assert_eq!((w.tabs.len(), w.active, w.connecting), (2, 1, false));
            assert_eq!(w.tabs[0].read(cx).login.as_ref().unwrap().profile.server, "another-server");
            assert_eq!(w.tabs[0].read(cx).status, Status::Offline);
        });
        // The same once more, when the file is still open from last time.
        w.update(cx, |w, cx| {
            w.tabs[1].update(cx, |t, _| t.login.as_mut().unwrap().profile.server = "another-server".into());
            w.keep_now(cx);
            w.drafts = None;
        });
        let mut other = cx.cx.clone();
        let (w, cx) = start(&folder, again(), &mut other);
        wait(&w, cx, |w, cx| w.tabs.get(1).is_some_and(|t| t.read(cx).outcome().is_some()));
        assert_eq!((answer(&w, cx).as_str(), w.read_with(cx, |w, _| w.tabs.len())), ("master", 2));
    }

    #[gpui::test]
    fn a_tab_without_a_connection_asks_for_one_and_then_runs(cx: &mut TestAppContext) {
        let folder = Folder::new();
        let path = folder.file("a.sql", "SELECT 42");
        let (w, cx) = start(&folder, Start { files: vec![path], ..Default::default() }, cx);
        cx.run_until_parked();
        cx.simulate_keystrokes("f5");
        cx.run_until_parked();
        assert!(w.read_with(cx, |w, _| w.connecting && w.target.is_some()));
        w.update_in(cx, |w, window, cx| {
            let login = w.form.read(cx).complete(Profile::from_options(&server()));
            w.try_connect(login, window, cx)
        });
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).outcome().is_some());
        assert_eq!((answer(&w, cx).as_str(), w.read_with(cx, |w, _| (w.tabs.len(), w.connecting))), ("42", (1, false)));
    }

    #[gpui::test]
    fn changing_the_connection_keeps_the_old_one_until_the_new_one_works(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        run(&w, "SELECT 1 a INTO #mine", cx);
        let mut wrong = server();
        wrong.database = "no_such_database".into();
        w.update_in(cx, |w, window, cx| {
            w.show_form(Some(w.tabs[0].clone()), window, cx);
            w.try_connect(w.form.read(cx).complete(Profile::from_options(&wrong)), window, cx)
        });
        wait(&w, cx, |w, _| w.trying.is_none());
        w.update_in(cx, |w, window, cx| w.leave_form(window, cx));
        run(&w, "SELECT a FROM #mine", cx);
        assert_eq!(answer(&w, cx), "1");
        w.update_in(cx, |w, window, cx| {
            w.show_form(Some(w.tabs[0].clone()), window, cx);
            w.try_connect(w.form.read(cx).complete(Profile::from_options(&server())), window, cx)
        });
        wait(&w, cx, |w, _| w.trying.is_none());
        run(&w, "SELECT OBJECT_ID('tempdb..#mine')", cx);
        assert_eq!(answer(&w, cx), "NULL", "a new session");
    }

    #[gpui::test]
    fn the_database_can_be_changed(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        cx.simulate_keystrokes("ctrl-u");
        wait_for_dialog(cx);
        cx.simulate_input("mast");
        cx.simulate_keystrokes("enter");
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).database == "master");
        assert!(!dialog(cx));
    }

    #[gpui::test]
    fn runs_like_an_application_when_asked(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        const ASK: &str = "SELECT arithabort FROM sys.dm_exec_sessions WHERE session_id = @@SPID";
        for want in ["1", "0", "1"] {
            run(&w, ASK, cx);
            assert_eq!(answer(&w, cx), want);
            tab(&w, cx).update(cx, |t, cx| t.toggle_like_application(cx));
        }
    }

    #[gpui::test]
    fn queries_are_kept_in_the_history(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        run(&w, "SELECT 'find me'", cx);
        tab(&w, cx).update(cx, |t, _| t.login.as_mut().unwrap().profile.no_history = true);
        run(&w, "SELECT 'private'", cx);
        cx.run_until_parked();
        let history = cx.update(|_, cx| cx.global::<Shared>().history.clone());
        let all = history.lock().unwrap().as_ref().unwrap().search("", 10);
        assert_eq!(
            all.iter().map(|e| (e.sql.as_str(), e.rows, e.outcome.as_str())).collect::<Vec<_>>(),
            [("SELECT 'find me'", Some(1), "completed")]
        );
        // Choosing an entry opens it in a new tab.
        cx.simulate_keystrokes("ctrl-shift-h");
        assert!(dialog(cx));
        cx.simulate_input("find");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        wait(&w, cx, |w, _| w.tabs.len() == 2);
        assert_eq!(text(&w, cx), "SELECT 'find me'");
    }

    #[gpui::test]
    fn results_can_be_text(cx: &mut TestAppContext) {
        let (w, cx) = open("PRINT 'before'; SELECT 1 AS id, 'a' AS name; PRINT 'after'", false, cx);
        cx.simulate_keystrokes("ctrl-t f5");
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).shown_text(cx).is_some());
        let got = tab(&w, cx).read_with(cx, |t, cx| t.shown_text(cx).unwrap());
        assert_eq!(got.replace("\r\n", "\n"), "before\nid name\n-- ----\n 1 a\n\n(1 row affected)\nafter\n");
    }

    #[gpui::test]
    fn results_are_exported_as_shown(cx: &mut TestAppContext) {
        let folder = Folder::new();
        let (w, cx) = open_in(&folder, "SELECT n, REPLICATE('x', n) AS x FROM (VALUES (2), (1), (3)) v (n)", true, cx);
        wait(&w, cx, idle);
        cx.simulate_keystrokes("f6 ctrl-home");
        cx.dispatch_action(SortAscending);
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).is_sorted(cx));
        for (action, name) in [(Box::new(ExportCsv) as Box<dyn Action>, "r"), (Box::new(ExportExcel), "r2")] {
            cx.update(|window, cx| window.dispatch_action(action, cx));
            cx.run_until_parked();
            let path = folder.0.join(name);
            cx.simulate_new_path_selection(|_| Some(path));
            wait(&w, cx, |w, cx| w.tabs[0].read(cx).exporting().is_none());
        }
        assert_eq!(std::fs::read_to_string(folder.0.join("r.csv")).unwrap(), "\u{feff}n,x\r\n1,x\r\n2,xx\r\n3,xxx\r\n");
        assert!(std::fs::read(folder.0.join("r2.xlsx")).unwrap().starts_with(b"PK"));
        assert!(!std::fs::read_dir(&folder.0).unwrap().any(|f| f.unwrap().file_name().to_string_lossy().ends_with(".part")));
    }

    #[gpui::test]
    fn result_commands_work_from_the_editor(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT n FROM (VALUES (2), (1)) v (n)", true, cx);
        wait(&w, cx, idle);
        assert!(tab(&w, cx).update_in(cx, |t, window, cx| t.editor.focus_handle(cx).is_focused(window)));
        cx.dispatch_action(SortAscending);
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).is_sorted(cx));
        cx.dispatch_action(SelectAll);
        cx.dispatch_action(CopyInList);
        cx.run_until_parked();
        assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("(1, 2)"));
    }

    #[gpui::test]
    fn the_editor_has_its_commands(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        cx.simulate_input("ssf");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("T");
        assert_eq!(text(&w, cx), "SELECT * FROM T");
        cx.simulate_keystrokes("ctrl-k ctrl-c");
        assert_eq!(text(&w, cx), "--SELECT * FROM T");
        cx.simulate_keystrokes("ctrl-k ctrl-u ctrl-a ctrl-shift-l");
        assert_eq!(text(&w, cx), "select * from t");
        // Both places of one snippet are typed at once, then Tab goes on.
        set_text(&w, "", cx);
        cx.simulate_input("tmp");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("x");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("id int");
        assert_eq!(text(&w, cx), "DROP TABLE IF EXISTS #x;\nCREATE TABLE #x (\n    id int\n)");
        // Anywhere else, Tab is Tab.
        set_text(&w, "", cx);
        cx.simulate_keystrokes("tab");
        assert!(!text(&w, cx).is_empty() && text(&w, cx).trim().is_empty());
        cx.simulate_keystrokes("ctrl-z");
        assert_eq!(text(&w, cx), "");
    }

    #[gpui::test]
    fn every_command_can_be_found(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 7", false, cx);
        cx.simulate_keystrokes("ctrl-shift-p");
        assert!(dialog(cx));
        cx.simulate_input("query: execute");
        cx.simulate_keystrokes("enter");
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).outcome().is_some());
        assert_eq!(answer(&w, cx), "7");
        let mut ids: Vec<_> = COMMANDS.iter().map(|c| c.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), COMMANDS.len(), "ids are unique");
        let help = include_str!("../../../docs/SETTINGS.md");
        for c in COMMANDS {
            assert!(help.contains(&format!("| `{}` |", c.id)), "{} is missing in docs/SETTINGS.md", c.id);
        }
        assert_eq!(shown_key("ctrl-k ctrl-shift-f5"), "Ctrl+K, Ctrl+Shift+F5");
    }

    /// What a screen reader is told: role and label of everything.
    fn spoken(cx: &mut VisualTestContext) -> Vec<(String, String)> {
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let json = cx.update(|window, _| window.debug_a11y_tree_json()).unwrap();
        let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
        let word = |n: &serde_json::Value, k: &str| n["aria"][k].as_str().unwrap_or("").to_string();
        tree["nodes"].as_object().unwrap().values().map(|n| (word(n, "role"), word(n, "label"))).collect()
    }
    #[track_caller]
    fn says(cx: &mut VisualTestContext, role: &str, label: &str) {
        let all = spoken(cx);
        assert!(all.iter().any(|x| x.0 == role && x.1.starts_with(label)), "{role} {label} is not in {all:#?}");
    }

    #[gpui::test]
    fn a_screen_reader_hears_what_is_chosen(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        run(&w, "PRINT 'hello'; SELECT 5 AS id, CAST(NULL AS int) AS price UNION ALL SELECT 6, 7", cx);
        press("f6 ctrl-home", cx);
        says(cx, "Grid", "Results, 2 rows, 2 columns");
        says(cx, "GridCell", "5, id, row 1");
        press("right", cx);
        says(cx, "GridCell", "NULL, price, row 1");
        says(cx, "Button", "Close ");

        says(cx, "TreeItem", &format!("Database {name}"));
        cx.simulate_keystrokes("ctrl-l");
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).plan_view().is_some());
        let plan = tab(&w, cx).read_with(cx, |t, _| t.plan_view().cloned()).unwrap();
        plan.update_in(cx, |p, window, cx| p.focus(window, cx));
        press("home", cx);
        says(cx, "TreeItem", "Constant Scan, 100% of the cost, 2 rows");
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn blocks_can_be_folded(cx: &mut TestAppContext) {
        let (w, cx) = open("BEGIN\n  SELECT 1\nEND\nSELECT 2", false, cx);
        let palette = |name: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes("ctrl-shift-p");
            assert!(dialog(cx));
            cx.simulate_input(name);
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
        };
        palette("fold everything", cx);
        // The caret goes over what is folded away.
        cx.simulate_keystrokes("ctrl-home down end");
        let line = |cx: &mut VisualTestContext| tab(&w, cx).read_with(cx, |t, cx| t.editor.read(cx).cursor_position().line);
        assert!(line(cx) >= 2, "{}", line(cx));
        palette("unfold everything", cx);
        cx.simulate_keystrokes("ctrl-home down end");
        assert_eq!(line(cx), 1);
        assert_eq!(text(&w, cx), "BEGIN\n  SELECT 1\nEND\nSELECT 2");
    }

    #[gpui::test]
    fn help_and_contrast_are_there(cx: &mut TestAppContext) {
        let folder = Folder::new();
        folder.file("settings.json", r#"{"theme": "contrast"}"#);
        let (_, cx) = open_in(&folder, "", false, cx);
        cx.update(|window, cx| {
            crate::apply_theme(Some(window), cx);
            assert_eq!((cx.theme().background, cx.theme().foreground), (Hsla::from(rgb(0)), Hsla::from(rgb(0xFFFFFF))));
        });
        cx.simulate_keystrokes("f1");
        wait_for_dialog(cx);
        cx.simulate_keystrokes("escape");
        assert!(!dialog(cx));
        assert!(about().contains(crate::APP_NAME) && about().contains("MIT"));
    }

    /// Needs some minutes and a server of its own, which it stops and removes:
    /// `cargo test -p app -- --ignored fifty_tabs --nocapture`.
    #[gpui::test]
    #[ignore = "slow, and makes a LocalDB instance"]
    fn fifty_tabs_live_through_a_restart_of_the_server(cx: &mut TestAppContext) {
        const TABS: usize = 50;
        const NAME: &str = "AppSoakTest";
        let local_db = |args: &[&str]| {
            let out = std::process::Command::new("sqllocaldb").args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stdout));
        };
        // Left by a run that failed.
        for args in [&["stop", NAME, "-k"][..], &["delete", NAME]] {
            let _ = std::process::Command::new("sqllocaldb").args(args).output();
        }
        local_db(&["create", NAME, "-s"]);
        let folder = Folder::new();
        let mut o = Options::new(format!(r"(localdb)\{NAME}"));
        (o.database, o.encryption, o.connect_timeout) = ("tempdb".into(), Encryption::Optional, 60);
        let (w, cx) = start(&folder, Start { options: Some(o), ..Default::default() }, cx);
        wait(&w, cx, |w, _| !w.connecting && !w.tabs.is_empty());
        for i in 1..TABS {
            cx.simulate_keystrokes("ctrl-n");
            wait(&w, cx, |w, cx| w.tabs.len() == i + 1 && w.tabs[i].read(cx).status == Status::Ready);
        }
        let everywhere = |sql: &str, cx: &mut VisualTestContext| {
            for i in 0..TABS {
                w.update_in(cx, |w, window, cx| w.activate(i, window, cx));
                set_text(&w, sql, cx);
                cx.simulate_keystrokes("f5");
            }
        };
        let done = |w: &Workspace, cx: &App| w.tabs.iter().all(|t| t.read(cx).status != Status::Running && t.read(cx).outcome().is_some());
        let outcomes =
            |cx: &mut VisualTestContext| w.read_with(cx, |w, cx| w.tabs.iter().map(|t| t.read(cx).outcome()).collect::<Vec<_>>());
        let mut memory = vec![];
        let rounds = std::env::var("SOAK_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(12);
        for round in 0..rounds {
            everywhere("SELECT TOP 20000 a.object_id, a.name, b.name AS other FROM sys.all_columns a CROSS JOIN sys.all_objects b", cx);
            wait_for(300, &w, cx, done);
            assert_eq!(outcomes(cx), vec![Some(Outcome::Completed); TABS]);
            memory.push(crate::bench::private_mb());
            println!("round {round}: {} MB", memory[round]);
        }
        // The first rounds fill what is kept for later.
        if rounds > 5 {
            assert!(memory[rounds - 1] < memory[4] + memory[4] / 10 + 20, "memory grows: {memory:?}");
        }

        // Half of them are at work when the server goes away.
        for i in 0..TABS / 2 {
            w.update_in(cx, |w, window, cx| w.activate(i, window, cx));
            set_text(&w, "WAITFOR DELAY '00:05:00'", cx);
            cx.simulate_keystrokes("f5");
        }
        std::thread::sleep(Duration::from_secs(1));
        local_db(&["stop", NAME, "-k"]);
        // The idle ones notice it as well.
        wait_for(60, &w, cx, |w, cx| w.tabs.iter().all(|t| t.read(cx).status == Status::Offline));
        for i in 0..TABS {
            assert!(!w.read_with(cx, |w, cx| w.tabs[i].read(cx).text(cx)).is_empty(), "the text is still there");
        }
        // LocalDB starts again when somebody connects.
        everywhere("SELECT 7 AS n", cx);
        let began = Instant::now();
        wait_for(180, &w, cx, |w, cx| {
            let back = w.tabs.iter().filter(|t| t.read(cx).row_count(cx) == Some(1)).count();
            if began.elapsed() > Duration::from_secs(100) {
                let all: Vec<_> = w.tabs.iter().map(|t| (t.read(cx).status, t.read(cx).outcome(), t.read(cx).message_text())).collect();
                panic!("only {back} tabs are back: {all:#?}");
            }
            back == TABS && done(w, cx)
        });
        println!("all back after {:?}", began.elapsed());
        assert_eq!(outcomes(cx), vec![Some(Outcome::Completed); TABS]);
        println!("after the restart: {} MB", crate::bench::private_mb());
        w.update(cx, |w, _| w.tabs.clear());
        cx.run_until_parked();
        local_db(&["stop", NAME, "-k"]);
        local_db(&["delete", NAME]);
    }

    #[gpui::test]
    fn shortcuts_come_from_the_settings(cx: &mut TestAppContext) {
        let folder = Folder::new();
        folder.file("settings.json", r#"{"keys": {"f5": null, "f9": "execute"}, "query_shortcuts": {"ctrl-3": "SELECT {name} AS n"}}"#);
        let (w, cx) = open_in(&folder, "dbo.Orders", false, cx);
        cx.simulate_keystrokes("ctrl-home f5");
        cx.run_until_parked();
        assert!(tab(&w, cx).read_with(cx, |t, _| t.status == Status::Ready && t.outcome().is_none()));
        cx.simulate_keystrokes("ctrl-3");
        wait(&w, cx, idle);
        assert_eq!(answer(&w, cx), "dbo.Orders");
        // Mistakes are named, not fatal.
        let wrong = |json: &str, cx: &mut VisualTestContext| {
            let s: local::Settings = serde_json::from_str(json).unwrap();
            cx.update(|_, cx| bind(&s, cx))
        };
        assert_eq!(wrong(r#"{"keys": {"a-b": "execute", "f7": "fly"}}"#, cx).len(), 2);
    }

    #[gpui::test]
    fn work_on_the_server_is_not_lost_silently(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        assert!(w.update_in(cx, |w, window, cx| w.may_close(window, cx)));
        run(&w, "BEGIN TRAN", cx);
        assert!(!w.update_in(cx, |w, window, cx| w.may_close(window, cx)));
        assert!(dialog(cx));
    }

    #[track_caller]
    fn quiet(w: &Entity<Workspace>, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        wait(w, cx, |w, cx| !w.explorer.read(cx).is_reading());
    }
    fn tree(w: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
        w.read_with(cx, |w, cx| w.explorer.read(cx).shown_rows())
    }
    fn click(w: &Entity<Workspace>, name: &str, open: bool, cx: &mut VisualTestContext) {
        w.read_with(cx, |w, _| w.explorer.clone()).update(cx, |e, cx| e.click(name, open, cx));
        quiet(w, cx);
    }

    /// The first LocalDB 2017 forgets a backslash and wants its files in `C:\Users`, so it is
    /// told where they go (KB4096875). Everywhere else the server decides.
    fn new_database(name: &str) -> String {
        format!(
            "DECLARE @p nvarchar(400) = CONVERT(nvarchar(400), SERVERPROPERTY('InstanceDefaultDataPath')), @s nvarchar(max) = N'CREATE DATABASE {name}'; \
             IF @p NOT LIKE N'%[\\/]' SET @s += N' ON (NAME = {name}, FILENAME = ''' + @p + N'\\{name}.mdf'')'; EXEC(@s);"
        )
    }

    /// A database with a few objects. Returns its name.
    fn shop(cx: &mut TestAppContext) -> (String, Entity<Workspace>, &mut VisualTestContext) {
        let (w, cx) = open("", false, cx);
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let (now, n) =
            (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let name = format!("app_test_{now}_{n}");
        // First alone: otherwise, if it fails, the rest would end up in tempdb and
        // disturb every later run. Only one can copy `model` at a time.
        for _ in 0..5 {
            run(&w, &format!("{}\nGO\nUSE {name};", new_database(&name)), cx);
            if tab(&w, cx).read_with(cx, |t, _| t.database == name) {
                break;
            }
        }
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.database.clone()), name, "{:?}", messages(&w, cx));
        let script = "CREATE TABLE dbo.Orders (Id int IDENTITY PRIMARY KEY, Customer nvarchar(50) NULL);\n\
             INSERT dbo.Orders VALUES (N'One'), (N'Two');\nGO\nCREATE PROC dbo.GetOrders @Id int AS SELECT * FROM dbo.Orders WHERE Id = @Id;\nGO\n\
             CREATE VIEW dbo.Names AS SELECT Customer FROM dbo.Orders;";
        run(&w, script, cx);
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Completed), "{:?}", messages(&w, cx));
        quiet(&w, cx);
        (name, w, cx)
    }
    fn drop_shop(name: &str, w: &Entity<Workspace>, cx: &mut VisualTestContext) {
        run(w, &format!("USE master; ALTER DATABASE {name} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE {name}"), cx);
        assert_eq!(tab(w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Completed), "{:?}", messages(w, cx));
    }

    #[gpui::test]
    fn the_tree_shows_what_is_there_and_follows_changes(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        let rows = tree(&w, cx);
        assert!(
            rows[0].contains(&server().server) && rows.contains(&"  System databases".into()) && rows.contains(&format!("  {name}")),
            "{rows:#?}"
        );
        click(&w, &name, true, cx);
        click(&w, "Tables", true, cx);
        click(&w, "dbo.Orders", true, cx);
        let rows = tree(&w, cx);
        for want in [
            "    Tables (1)",
            "      dbo.Orders",
            "        Columns (2)",
            "          Id key, int, identity, not null",
            "          Customer nvarchar(50), null",
            "        Keys (1)",
            "    Procedures (1)",
        ] {
            assert!(rows.contains(&want.to_string()), "{want} is not in {rows:#?}");
        }
        // A script adds a table and a column: both appear without a refresh.
        run(&w, "CREATE TABLE dbo.Added (a int); ALTER TABLE dbo.Orders ADD Paid bit NULL", cx);
        quiet(&w, cx);
        let rows = tree(&w, cx);
        assert!(rows.contains(&"      dbo.Added".into()) && rows.contains(&"          Paid bit, null".into()), "{rows:#?}");
        drop_shop(&name, &w, cx);
        wait(&w, cx, |w, cx| !w.explorer.read(cx).shown_rows().contains(&format!("  {name}")));
    }

    #[gpui::test]
    fn objects_are_found_and_scripted(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        cx.simulate_keystrokes("ctrl-shift-o");
        cx.simulate_input("ord");
        quiet(&w, cx);
        assert_eq!(tree(&w, cx)[..2], ["dbo.Orders", "dbo.GetOrders"]);
        // Down the list and back, also past results in the same table.
        let count = tree(&w, cx).len() as u32;
        cx.simulate_keystrokes("enter");
        (0..count).for_each(|_| cx.simulate_keystrokes("down"));
        assert_eq!(w.read_with(cx, |w, cx| w.explorer.read(cx).selected_row()), count as usize - 1);
        cx.simulate_keystrokes("home");
        // The rows of the best match, in a tab of its own.
        cx.dispatch_action(SelectTop);
        wait(&w, cx, |w, cx| w.tabs.len() == 2 && w.tabs[1].read(cx).outcome().is_some());
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| (t.row_count(cx), t.database.clone(), t.edited)), (Some(2), name.clone(), false));
        for (object, action, want) in [
            ("dbo.GetOrders", Box::new(ScriptAlter) as Box<dyn Action>, "ALTER PROC dbo.GetOrders @Id int AS"),
            ("dbo.GetOrders", Box::new(ScriptExecute), "EXEC [dbo].[GetOrders]\n    @Id = /* int */;"),
            ("dbo.Orders", Box::new(ScriptCreate), "[Id] int IDENTITY(1, 1) NOT NULL"),
            ("dbo.Orders", Box::new(ScriptInsert), "INSERT INTO [dbo].[Orders] (\n    [Customer]\n)"),
            ("dbo.Orders", Box::new(ScriptDrop), "DROP TABLE [dbo].[Orders];"),
        ] {
            click(&w, object, false, cx);
            let before = w.read_with(cx, |w, _| w.tabs.len());
            cx.update(|window, cx| window.dispatch_action(action, cx));
            wait(&w, cx, |w, _| w.tabs.len() == before + 1);
            assert!(text(&w, cx).contains(want), "{want} is not in {}", text(&w, cx));
        }
        // What makes no sense is refused with a word, not with an error.
        click(&w, "dbo.Orders", false, cx);
        let before = w.read_with(cx, |w, _| w.tabs.len());
        cx.dispatch_action(ScriptExecute);
        cx.run_until_parked();
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), before);
        cx.dispatch_action(CopyName);
        assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("[dbo].[Orders]"));
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn enter_shows_a_found_object_in_the_tree(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        cx.simulate_keystrokes("ctrl-shift-o");
        cx.simulate_input("customer");
        quiet(&w, cx);
        assert_eq!(tree(&w, cx).len(), 2, "the column of the table and of the view");
        cx.simulate_keystrokes("enter enter");
        quiet(&w, cx);
        let rows = tree(&w, cx);
        assert!(rows.contains(&"          Customer nvarchar(50), null".into()) && rows.contains(&format!("  {name}")), "{rows:#?}");
        // The keyboard walks the tree from there.
        cx.simulate_keystrokes("left");
        assert!(!tree(&w, cx).contains(&"          Customer nvarchar(50), null".into()));
        cx.simulate_keystrokes("left left");
        assert!(!tree(&w, cx).contains(&"      dbo.Orders".into()));
        drop_shop(&name, &w, cx);
    }

    /// Types like a person: every key on its own.
    fn type_text(text: &str, cx: &mut VisualTestContext) {
        for c in text.chars() {
            cx.simulate_input(&c.to_string());
            cx.run_until_parked();
        }
    }
    fn menu(w: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
        tab(w, cx).read_with(cx, |t, cx| {
            let m = t.editor.read(cx).completion_menu_state();
            if m.open { m.items.iter().map(|i| i.label.clone()).collect() } else { vec![] }
        })
    }
    /// Columns are there, and the server's own names.
    #[track_caller]
    fn known(w: &Entity<Workspace>, cx: &mut VisualTestContext) {
        wait(w, cx, |w, cx| {
            let t = w.tabs[w.active].read(cx);
            let (known, _) = w.explorer.read(cx).world(t.login.as_ref().unwrap(), &t.database);
            known.current.is_some_and(|c| c.has_columns) && known.system.is_some()
        });
        quiet(w, cx);
    }

    #[gpui::test]
    fn names_are_suggested_while_typing(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        known(&w, cx);
        set_text(&w, "", cx);
        type_text("sel", cx);
        assert_eq!(menu(&w, cx), ["SELECT"]);
        press("tab", cx);
        assert_eq!(text(&w, cx), "SELECT");
        // A star, a table with Enter, and an alias that nothing gets in the way of.
        type_text(" * from ord", cx);
        assert_eq!(menu(&w, cx)[0], "Orders");
        press("enter", cx);
        type_text(" o", cx);
        assert_eq!(menu(&w, cx), Vec::<String>::new());
        press("enter", cx);
        type_text("where o.", cx);
        assert_eq!(menu(&w, cx), ["Id", "Customer"]);
        press("down enter", cx);
        type_text(" = 'x'", cx);
        assert_eq!(text(&w, cx), "SELECT * from dbo.Orders o\nwhere o.Customer = 'x'");
        // Escape closes the menu and Enter is a new line again.
        type_text(" an", cx);
        assert_eq!(menu(&w, cx)[0], "AND");
        press("escape enter", cx);
        assert!(text(&w, cx).ends_with("an\n"), "{:?}", text(&w, cx));
        // Going back into a word helps with it, and leaving it closes the menu.
        set_text(&w, "", cx);
        type_text("exec geto", cx);
        press("backspace", cx);
        assert_eq!(menu(&w, cx), ["GetOrders"]);
        type_text(" ", cx);
        assert_eq!(menu(&w, cx), Vec::<String>::new());
        // All columns of an INSERT, between the brackets that the editor makes.
        set_text(&w, "", cx);
        type_text("INSERT INTO dbo.Orders (", cx);
        assert_eq!(menu(&w, cx)[0], "All 1 column with VALUES");
        press("enter", cx);
        assert_eq!(text(&w, cx), "INSERT INTO dbo.Orders (Customer)\nVALUES (/* nvarchar(50) */)");
        // SQL Server's own, and another database.
        set_text(&w, "", cx);
        type_text("SELECT * FROM sys.dm_exec_ses", cx);
        assert_eq!(menu(&w, cx)[0], "dm_exec_sessions");
        set_text(&w, "", cx);
        type_text("SELECT * FROM msdb.dbo.backupse", cx);
        wait(&w, cx, |w, cx| {
            w.tabs[w.active].read(cx).editor.read(cx).completion_menu_state().items.iter().any(|i| i.label == "backupset")
        });
        // Pasting asks for nothing.
        set_text(&w, "", cx);
        cx.write_to_clipboard(ClipboardItem::new_string("SELECT * FROM dbo.O".into()));
        press("ctrl-v", cx);
        assert_eq!((text(&w, cx).as_str(), menu(&w, cx).len()), ("SELECT * FROM dbo.O", 0));
        // Asking for it does, also after something finished.
        press("ctrl-j", cx);
        assert_eq!(menu(&w, cx), ["Orders"]);
        press("escape", cx);
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn suggestions_can_be_turned_off(cx: &mut TestAppContext) {
        let folder = Folder::new();
        folder.file("settings.json", r#"{ "suggest": false, "check_syntax": false }"#);
        let (w, cx) = open_in(&folder, "", false, cx);
        type_text("sel", cx);
        assert_eq!(menu(&w, cx), Vec::<String>::new());
        press("ctrl-j", cx);
        assert_eq!(menu(&w, cx), ["SELECT"]);
        press("enter", cx);
        type_text(" FORM", cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(200));
        cx.run_until_parked();
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| t.underlined(cx)), Vec::<String>::new());
    }

    #[gpui::test]
    fn tab_writes_out_a_star(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        known(&w, cx);
        set_text(&w, " FROM dbo.Orders", cx);
        press("ctrl-home", cx);
        type_text("SELECT *", cx);
        press("tab", cx);
        assert_eq!(text(&w, cx), "SELECT Id, Customer FROM dbo.Orders");
        press("ctrl-z", cx);
        assert_eq!(text(&w, cx), "SELECT * FROM dbo.Orders");
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn arguments_are_shown_while_they_are_written(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        known(&w, cx);
        set_text(&w, "", cx);
        let help = |cx: &VisualTestContext| tab(&w, cx).read_with(cx, |t, _| t.help().map(|h| format!("{} {}", h.name, h.active)));
        type_text("SELECT DATEADD(", cx);
        assert_eq!(help(cx).as_deref(), Some("DATEADD 0"));
        assert!(cx.debug_bounds("parameter-help").is_some());
        press("escape escape", cx);
        assert_eq!(help(cx), None);
        type_text("day, 1", cx);
        assert_eq!(help(cx).as_deref(), Some("DATEADD 1"));
        type_text(", 2)", cx);
        assert_eq!(help(cx), None);
        set_text(&w, "", cx);
        type_text("EXEC dbo.GetOrders ", cx);
        assert_eq!(help(cx).as_deref(), Some("dbo.GetOrders 0"));
        type_text("1;", cx);
        assert_eq!(help(cx), None);
        // Details of a name, without the mouse.
        set_text(&w, "SELECT * FROM dbo.Orders", cx);
        press("ctrl-end ctrl-k ctrl-i", cx);
        assert!(tab(&w, cx).read_with(cx, |t, cx| t.editor.read(cx).hover_popover().is_some()));
        // In finished SQL it waits until it is asked for.
        set_text(&w, "SELECT ISNULL(1, 2)", cx);
        press("ctrl-home end left left", cx);
        assert_eq!(help(cx), None);
        press("ctrl-shift-space", cx);
        assert_eq!(help(cx).as_deref(), Some("ISNULL 1"));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn f12_goes_to_the_definition(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        known(&w, cx);
        set_text(&w, "DECLARE @Number int = 1;\nEXEC dbo.GetOrders @Number", cx);
        press("ctrl-end f12", cx);
        let chosen = tab(&w, cx).read_with(cx, |t, cx| t.editor.read(cx).selected_text().to_string());
        assert_eq!((chosen.as_str(), tab(&w, cx).read_with(cx, |t, cx| t.editor.read(cx).selected_range())), ("@Number", 8..15));
        press("down home right right right right right right right right right right f12", cx);
        wait(&w, cx, |w, _| w.tabs.len() == 2);
        assert!(text(&w, cx).contains("ALTER PROC dbo.GetOrders @Id int"), "{}", text(&w, cx));
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).status == Status::Ready);
        press("ctrl-f4", cx);
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn mistakes_are_underlined(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        quiet(&w, cx);
        type_text("SELECT * FORM x", cx);
        press("escape", cx);
        wait(&w, cx, |w, cx| w.tabs[w.active].read(cx).underlined(cx) == ["FORM"]);
        // Not while the caret is there: then it is only unfinished.
        press("left left", cx);
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| t.underlined(cx)), Vec::<String>::new());
        press("end", cx);
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| t.underlined(cx)), ["FORM"]);
        press("left", cx); // only a space behind it
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| t.underlined(cx)), Vec::<String>::new());
        set_text(&w, "SELECT 1", cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(200));
        cx.run_until_parked();
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| t.underlined(cx)), Vec::<String>::new());
    }

    fn plan_view(w: &Entity<Workspace>, cx: &VisualTestContext) -> Entity<crate::plan_view::PlanView> {
        tab(w, cx).read_with(cx, |t, _| t.plan_view().cloned().expect("no plan"))
    }

    #[gpui::test]
    fn ctrl_l_shows_the_estimated_plan(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT s.name FROM sys.schemas s ORDER BY LEN(s.name)", false, cx);
        press("ctrl-l", cx);
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).shows_plan());
        let v = plan_view(&w, cx);
        let operators = v.read_with(cx, |v, _| v.operators());
        assert!(operators.contains(&"Sort".to_string()), "{operators:?}");
        tab(&w, cx).read_with(cx, |t, cx| assert!(t.first_result(cx).is_none(), "nothing ran"));
        // Running it for real takes the plan away.
        press("f5", cx);
        wait(&w, cx, idle);
        assert!(tab(&w, cx).read_with(cx, |t, cx| t.plan_view().is_none() && t.first_result(cx).is_some()));
    }

    #[gpui::test]
    fn the_actual_plan_comes_with_the_results(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT s.name FROM sys.schemas s ORDER BY LEN(s.name)\nSELECT COUNT(*) AS n FROM sys.schemas", false, cx);
        press("ctrl-m f5", cx);
        wait(&w, cx, |w, cx| idle(w, cx) && w.tabs[0].read(cx).plan_view().is_some());
        // The results stay in front.
        assert!(tab(&w, cx).read_with(cx, |t, cx| !t.shows_plan() && t.first_result(cx).is_some()));
        assert_eq!(plan_view(&w, cx).read_with(cx, |v, _| v.len()), 2);
        press("ctrl-m f5", cx);
        wait(&w, cx, idle);
        assert!(tab(&w, cx).read_with(cx, |t, _| t.plan_view().is_none()), "it is off again");
    }

    /// The window has no other buttons to close it than those in our own line.
    #[gpui::test]
    fn a_small_window_keeps_its_buttons(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1 AS a", false, cx);
        for width in [640.0, 700.0, 759.0, 761.0, 800.0, 1000.0, 1920.0] {
            cx.simulate_resize(size(px(width), px(400.0)));
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let end = |name: &'static str, cx: &mut VisualTestContext| {
                let b = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}"));
                f32::from(b.origin.x + b.size.width)
            };
            // Three buttons of 34 stand behind the search.
            let search = end("search-everything", cx);
            assert!(search <= width - 102.0, "{width}: {search}");
            assert!(end("more", cx) <= width, "{width}");
        }
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 1);
    }

    #[gpui::test]
    fn commands_work_from_the_menu(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT COUNT(*) AS n FROM sys.schemas", false, cx);
        let choose = |y: f32, cx: &mut VisualTestContext| {
            cx.simulate_click(point(px(140.0), px(20.0)), Modifiers::none());
            cx.run_until_parked();
            cx.simulate_click(point(px(175.0), px(y)), Modifiers::none());
            cx.run_until_parked();
        };
        choose(143.0, cx);
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).shows_plan());
        choose(170.0, cx);
        assert!(tab(&w, cx).read_with(cx, |t, _| t.actual_plan));
        choose(54.0, cx);
        wait(&w, cx, |w, cx| idle(w, cx) && w.tabs[0].read(cx).plan_view().is_some());
    }

    /// They did nothing while the keyboard was in the tree.
    #[gpui::test]
    fn commands_of_a_query_work_from_the_tree(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1 AS a", false, cx);
        let notices = |cx: &mut VisualTestContext| cx.update(|window, cx| window.notifications(cx).len());
        let to_tree = |cx: &mut VisualTestContext| {
            cx.simulate_click(point(px(200.0), px(116.0)), Modifiers::none());
            cx.run_until_parked();
            let in_tab = tab(&w, cx).update_in(cx, |t, window, cx| t.has_keyboard(window, cx));
            assert!(!in_tab);
        };
        to_tree(cx);
        // From the search.
        press("ctrl-shift-p", cx);
        cx.simulate_input("actual plan");
        cx.run_until_parked();
        press("enter", cx);
        assert!(tab(&w, cx).read_with(cx, |t, _| t.actual_plan));
        // From the menu.
        to_tree(cx);
        cx.simulate_click(point(px(140.0), px(20.0)), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_click(point(px(175.0), px(170.0)), Modifiers::none());
        cx.run_until_parked();
        assert!(!tab(&w, cx).read_with(cx, |t, _| t.actual_plan));
        to_tree(cx);
        cx.dispatch_action(Execute);
        wait(&w, cx, idle);
        assert_eq!(answer(&w, cx), "1");
        // One for the rows of the result gets there too.
        to_tree(cx);
        cx.dispatch_action(SelectAll);
        cx.dispatch_action(CopyInList);
        assert_eq!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("(1)"));
        assert_eq!(notices(cx), 0);
        // What no tab can do is said, and only once.
        to_tree(cx);
        cx.dispatch_action(DeleteRows);
        cx.run_until_parked();
        assert_eq!(notices(cx), 1);
        set_text(&w, "", cx);
        cx.dispatch_action(CloseTab);
        wait(&w, cx, |w, _| w.tabs.is_empty());
        cx.run_until_parked();
        cx.dispatch_action(Execute);
        cx.run_until_parked();
        assert_eq!(notices(cx), 2);
    }

    fn plan_file(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../plan/tests/plans").join(name)
    }

    #[gpui::test]
    fn plan_files_open_and_can_be_moved_through(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        w.update_in(cx, |w, window, cx| w.open_file(&plan_file("spill_plan.sqlplan"), window, cx));
        wait(&w, cx, |w, cx| w.tabs.len() == 2 && w.tabs[1].read(cx).shows_plan());
        assert!(text(&w, cx).contains("LEFT JOIN"), "the SQL is there too");
        let v = plan_view(&w, cx);
        let selected = |cx: &VisualTestContext| v.read_with(cx, |v, _| v.selected());
        // A click selects, and the arrows go along the lines.
        let middle = v.read_with(cx, |v, _| v.middle(0));
        cx.simulate_click(middle, Modifiers::none());
        assert_eq!(selected(cx), Some(0));
        press("right right right down", cx);
        assert_eq!(selected(cx), Some(6));
        press("left left left left", cx);
        assert_eq!(selected(cx), Some(0));
        press("escape", cx);
        assert_eq!(selected(cx), None);
        // Dragging moves the picture and selects nothing.
        let ((x, y), zoom) = v.read_with(cx, |v, _| v.view());
        let from = cx.debug_bounds("plan-picture").unwrap().center();
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(from - point(px(120.0), px(30.0)), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(from - point(px(120.0), px(30.0)), MouseButton::Left, Modifiers::none());
        assert_eq!((v.read_with(cx, |v, _| v.view()), selected(cx)), (((x - 120.0, y - 30.0), zoom), None));
        // The wheel moves, and with Ctrl it zooms around the mouse.
        let wheel = |by: f32, modifiers, cx: &mut VisualTestContext| {
            cx.simulate_event(ScrollEvent {
                position: from,
                delta: ScrollDelta::Pixels(point(px(0.0), px(by))),
                modifiers,
                ..Default::default()
            });
            cx.run_until_parked();
        };
        wheel(-20.0, Modifiers::none(), cx);
        assert_eq!(v.read_with(cx, |v, _| v.view()).0.1, y - 50.0);
        wheel(20.0, Modifiers::control(), cx);
        assert!(v.read_with(cx, |v, _| v.view()).1 > zoom);
        // Saved and opened again it is the same, in the encoding of SSMS.
        let folder = Folder::new();
        let copy = folder.0.join("copy.sqlplan");
        cx.dispatch_action(SavePlan);
        cx.simulate_new_path_selection(|_| Some(copy.clone()));
        wait(&w, cx, |_, _| copy.exists());
        cx.run_until_parked();
        assert!(std::fs::read(&copy).unwrap().starts_with(&[0xFF, 0xFE]));
        w.update_in(cx, |w, window, cx| w.open_file(&copy, window, cx));
        wait(&w, cx, |w, cx| w.tabs.len() == 3 && w.tabs[2].read(cx).shows_plan());
        assert_eq!(plan_view(&w, cx).read_with(cx, |v, _| v.operators()), v.read_with(cx, |v, _| v.operators()));
        // Something else under that name is refused.
        let bad = folder.file("bad.sqlplan", "SELECT 1");
        w.update_in(cx, |w, window, cx| w.open_file(&bad, window, cx));
        cx.run_until_parked();
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 3);
    }

    #[gpui::test]
    fn a_plan_in_the_results_opens_as_a_plan(cx: &mut TestAppContext) {
        let xml = std::fs::read_to_string(plan_file("tvf_plan.sqlplan")).unwrap();
        let xml = &xml[xml.find("<ShowPlanXML").unwrap()..];
        let (w, cx) = open(&format!("SELECT CAST(N'{}' AS nvarchar(max)) AS query_plan", xml.replace('\'', "''")), true, cx);
        wait(&w, cx, idle);
        press("f6 ctrl-home enter", cx);
        wait(&w, cx, |w, cx| w.tabs.len() == 2 && w.tabs[1].read(cx).shows_plan());
    }

    #[gpui::test]
    fn a_thousand_operators_move_smoothly(cx: &mut TestAppContext) {
        let one = |i: usize| {
            format!(
                "<RelOp NodeId=\"{i}\" PhysicalOp=\"Hash Match\" LogicalOp=\"Inner Join\" EstimateRows=\"{i}\" EstimatedTotalSubtreeCost=\"{}\"><Hash>",
                2000 - i
            )
        };
        // Joins of joins: each has a table beside it.
        let open_tags: String = (0..500).map(|i| format!("{}{}</Hash></RelOp>", one(i * 2), one(i * 2 + 1))).collect();
        let xml = format!(
            "<ShowPlanXML><StmtSimple StatementId=\"1\" StatementText=\"SELECT 1\"><QueryPlan>{open_tags}{}</QueryPlan></StmtSimple></ShowPlanXML>",
            "</Hash></RelOp>".repeat(500)
        );
        let folder = Folder::new();
        let file = folder.file("large.sqlplan", &xml);
        let (w, cx) = open("", false, cx);
        w.update_in(cx, |w, window, cx| w.open_file(&file, window, cx));
        wait(&w, cx, |w, cx| w.tabs.len() == 2 && w.tabs[1].read(cx).shows_plan());
        let v = plan_view(&w, cx);
        assert_eq!(v.read_with(cx, |v, _| v.operators().len()), 1000);
        let at = cx.debug_bounds("plan-picture").unwrap().center();
        for (what, zoom_out) in [("at 100%", 0), ("all of it", 30)] {
            for _ in 0..zoom_out {
                cx.simulate_event(ScrollEvent {
                    position: at,
                    delta: ScrollDelta::Pixels(point(px(0.0), px(-20.0))),
                    modifiers: Modifiers::control(),
                    ..Default::default()
                });
            }
            cx.run_until_parked();
            let mut times: Vec<Duration> = (0..40)
                .map(|i| {
                    let step = if i % 2 == 0 { -15.0 } else { 14.0 };
                    let start = Instant::now();
                    cx.simulate_event(ScrollEvent {
                        position: at,
                        delta: ScrollDelta::Pixels(point(px(step), px(step))),
                        ..Default::default()
                    });
                    cx.update(|window, cx| window.draw(cx).clear(cx));
                    start.elapsed()
                })
                .collect();
            times.sort_unstable();
            println!("1,000 operators {what}: {:?} for a frame, worst {:?}", times[20], times[39]);
            assert!(times[20] < Duration::from_millis(100), "{:?}", times[20]);
        }
    }

    /// A table to edit: rows 1 to 3, with a note in the first.
    const GOODS: &str = "CREATE TABLE dbo.Goods (Id int IDENTITY PRIMARY KEY, Name nvarchar(20) NOT NULL, Price decimal(9, 2) NULL, Note nvarchar(max) NULL); \
        INSERT dbo.Goods VALUES (N'Apple', 1.5, N'one' + CHAR(13) + CHAR(10) + N'two'), (N'Pear', 2, NULL), (N'Plum', NULL, NULL)";
    const ALL_GOODS: &str = "SELECT STUFF((SELECT CONCAT('; ', Id, ' ', Name, ' ', ISNULL(CONVERT(varchar(20), Price), '-')) FROM dbo.Goods ORDER BY Id FOR XML PATH('')), 1, 2, '')";

    fn row_editor(w: &Entity<Workspace>, cx: &VisualTestContext) -> Entity<crate::row_editor::RowEditor> {
        tab(w, cx).read_with(cx, |t, _| t.rows().cloned().expect("not a tab with rows"))
    }
    fn row_grid(w: &Entity<Workspace>, cx: &VisualTestContext) -> Entity<crate::grid::Grid> {
        row_editor(w, cx).read_with(cx, |r, _| r.grid().cloned().expect("no grid"))
    }
    fn rows_ready(w: &Entity<Workspace>, cx: &mut VisualTestContext) {
        wait(w, cx, |w, cx| w.tabs[w.active].read(cx).rows().is_some_and(|r| r.read(cx).is_ready()));
    }
    /// Opens the rows of a table from the tree.
    fn edit_rows<'a>(table: &str, script: &str, cx: &'a mut TestAppContext) -> (String, Entity<Workspace>, &'a mut VisualTestContext) {
        let (name, w, cx) = shop(cx);
        run(&w, script, cx);
        quiet(&w, cx);
        click(&w, &name, true, cx);
        click(&w, "Tables", true, cx);
        click(&w, table, false, cx);
        cx.dispatch_action(EditRows);
        rows_ready(&w, cx);
        (name, w, cx)
    }
    /// What is in the table, asked by the first tab.
    fn stored(w: &Entity<Workspace>, sql: &str, cx: &mut VisualTestContext) -> String {
        let now = w.read_with(cx, |w, _| w.active);
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        run(w, sql, cx);
        let a = answer(w, cx);
        w.update_in(cx, |w, window, cx| w.activate(now, window, cx));
        cx.run_until_parked();
        a
    }
    fn press_button(name: &'static str, cx: &mut VisualTestContext) {
        wait_for_dialog(cx);
        cx.run_until_parked();
        let b = cx.debug_bounds(name).unwrap_or_else(|| panic!("no button {name}")).center();
        cx.simulate_click(b, Modifiers::none());
        cx.run_until_parked();
    }
    fn choose_cell(w: &Entity<Workspace>, at: (u64, usize), cx: &mut VisualTestContext) {
        row_grid(w, cx).update_in(cx, |g, window, cx| {
            g.focus(window, cx);
            g.select(at, cx);
        });
        cx.run_until_parked();
    }
    fn row_status(w: &Entity<Workspace>, cx: &VisualTestContext) -> String {
        row_editor(w, cx).read_with(cx, |r, cx| r.status(cx))
    }

    #[gpui::test]
    fn rows_are_edited_and_applied_after_a_preview(cx: &mut TestAppContext) {
        let (name, w, cx) = edit_rows("dbo.Goods", GOODS, cx);
        let before = "1 Apple 1.50; 2 Pear 2.00; 3 Plum -";
        // Typing replaces, Enter goes down, F2 keeps what is there, Tab goes right.
        choose_cell(&w, (0, 1), cx);
        type_text("Fig", cx);
        press("enter f2 end", cx);
        type_text("s", cx);
        press("tab", cx);
        type_text("2.25", cx);
        press("shift-tab", cx);
        assert_eq!(row_grid(&w, cx).read_with(cx, |g, _| g.selected_place()), (1, 1));
        assert_eq!(row_status(&w, cx), "2 changed");
        // A new row in the empty line, and one to delete.
        choose_cell(&w, (3, 1), cx);
        type_text("Kiwi", cx);
        press("enter", cx);
        choose_cell(&w, (2, 0), cx);
        press("ctrl-delete", cx);
        assert_eq!(row_status(&w, cx), "2 changed, 1 new, 1 to delete");
        assert_eq!(stored(&w, ALL_GOODS, cx), before, "nothing is sent yet");
        // Ctrl+S shows the SQL. Leaving it sends nothing.
        press("ctrl-s", cx);
        wait_for_dialog(cx);
        press("escape", cx);
        assert_eq!(stored(&w, ALL_GOODS, cx), before);
        choose_cell(&w, (0, 0), cx);
        press("ctrl-s", cx);
        press_button("apply", cx);
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).rows().unwrap().read(cx).pending(cx) == 0);
        rows_ready(&w, cx);
        // The keyboard is still there after the dialog.
        press("ctrl-tab", cx);
        assert_eq!(w.read_with(cx, |w, _| w.active), 0);
        press("ctrl-tab", cx);
        assert_eq!(stored(&w, ALL_GOODS, cx), "1 Fig 1.50; 2 Pears 2.25; 4 Kiwi -");
        assert_eq!(row_status(&w, cx), "No changes");
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn what_a_login_may_not_do_is_said_before_it_types(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        run(&w, GOODS, cx);
        let (guest, password) = (format!("app_guest_few_{}", std::process::id()), "aA1! ;x'y");
        let rights = format!(
            "CREATE LOGIN {guest} WITH PASSWORD = N'{}'; CREATE USER {guest} FOR LOGIN {guest}; GRANT SELECT ON dbo.Goods TO {guest}; \
             DENY SELECT ON dbo.Goods (Price) TO {guest}; GRANT UPDATE ON dbo.Goods (Name) TO {guest}",
            password.replace('\'', "''")
        );
        run(&w, &rights, cx);
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Completed), "{:?}", messages(&w, cx));
        let id: i32 = stored(&w, "SELECT OBJECT_ID('dbo.Goods')", cx).parse().unwrap();
        let few = Options { auth: tds::Auth::Sql { user: guest.clone(), password: password.into() }, ..server() };
        let few = Server::new(few, None);
        press("ctrl-n", cx);
        tab(&w, cx).update_in(cx, |t, window, cx| t.edit_rows(few.clone(), name.clone(), id, window, cx));
        rows_ready(&w, cx);
        let note = row_editor(&w, cx).read_with(cx, |r, _| r.note().to_string());
        assert_eq!(note, "Left out, because this login may not read them: Price.");
        // Three rows, and no empty one: it may not add any.
        assert_eq!(row_grid(&w, cx).read_with(cx, |g, _| g.shown_rows()), 3);
        for (at, keys) in [((0, 2), "x enter"), ((0, 2), "ctrl-0"), ((1, 0), "ctrl-delete")] {
            choose_cell(&w, at, cx);
            press(keys, cx);
            press("escape", cx);
            assert_eq!(row_status(&w, cx), "No changes", "{at:?} {keys}");
        }
        choose_cell(&w, (0, 1), cx);
        type_text("Fig", cx);
        press("enter ctrl-s", cx);
        press_button("apply", cx);
        wait(&w, cx, |w, cx| w.tabs[w.active].read(cx).rows().unwrap().read(cx).pending(cx) == 0);
        rows_ready(&w, cx);

        // The same login looks at who is connected.
        press("ctrl-n", cx);
        tab(&w, cx).update_in(cx, |t, window, cx| t.show_activity(few.clone(), window, cx));
        wait(&w, cx, |w, cx| !w.tabs[w.active].read(cx).activity().unwrap().read(cx).is_reading());
        cx.run_until_parked();
        assert!(cx.debug_bounds("limited").is_some(), "the list is empty, and says why");
        press("ctrl-w", cx);
        press("ctrl-w", cx);
        drop(few);
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        assert_eq!(stored(&w, "SELECT Name FROM dbo.Goods WHERE Id = 1", cx), "Fig");
        drop_shop(&name, &w, cx);
        for _ in 0..100 {
            run(&w, &format!("DROP LOGIN {guest}"), cx);
            if tab(&w, cx).read_with(cx, |t, _| t.outcome()) == Some(Outcome::Completed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Completed), "{:?}", messages(&w, cx));
    }

    #[gpui::test]
    fn a_click_chooses_the_cell_at_once(cx: &mut TestAppContext) {
        let (name, w, cx) = edit_rows("dbo.Goods", GOODS, cx);
        // The first click counts, wherever the keyboard was before.
        for (before, row) in [("grid", 0u64), ("palette", 1), ("search", 2)] {
            if before != "grid" {
                w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
                let tabs = w.read_with(cx, |w, _| w.tabs.len());
                if before == "search" {
                    press("ctrl-shift-o", cx);
                    type_text("goods", cx);
                    quiet(&w, cx);
                    let list = cx.debug_bounds("explorer-list").unwrap();
                    cx.simulate_click(list.origin + point(px(80.0), px(11.0)), Modifiers::none());
                    // The SQL editor beside it.
                    let editor = cx.debug_bounds("editor").unwrap().center();
                    cx.simulate_click(editor, Modifiers::none());
                    assert!(
                        tab(&w, cx).update_in(cx, |t, window, cx| t.editor.focus_handle(cx).is_focused(window)),
                        "the editor has the keyboard"
                    );
                    cx.simulate_click(list.origin + point(px(80.0), px(11.0)), Modifiers::none());
                } else {
                    click(&w, "dbo.Goods", false, cx);
                }
                press("ctrl-shift-p", cx);
                wait_for_dialog(cx);
                type_text("edit rows", cx);
                press("enter", cx);
                wait(&w, cx, |w, _| w.tabs.len() == tabs + 1);
                rows_ready(&w, cx);
            }
            let area = cx.debug_bounds("grid-cells").unwrap();
            cx.simulate_click(area.origin + point(px(150.0), px(26.0 + 22.0 * row as f32 + 11.0)), Modifiers::none());
            assert_eq!(row_grid(&w, cx).read_with(cx, |g, _| g.selected_place()), (row, 1), "after {before}");
            type_text("X", cx);
            press("enter", cx);
            assert_eq!(row_status(&w, cx), "1 changed", "after {before}");
        }
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn mistakes_stay_in_their_cell(cx: &mut TestAppContext) {
        let (name, w, cx) = edit_rows("dbo.Goods", GOODS, cx);
        let open = |cx: &VisualTestContext| row_grid(&w, cx).read_with(cx, |g, cx| g.open_text(cx));
        choose_cell(&w, (0, 2), cx);
        type_text("1.999", cx);
        press("enter", cx);
        assert_eq!(open(cx), Some(("1.999".into(), Some("Only 2 decimals fit. The server would round the rest.".into()))));
        // Nothing can be applied while it is wrong.
        row_editor(&w, cx).update_in(cx, |r, window, cx| r.preview(window, cx));
        assert!(!dialog(cx));
        press("backspace enter", cx);
        assert_eq!((open(cx), row_status(&w, cx)), (None, "1 changed".into()));
        // Escape keeps the old value, and an untouched NULL stays NULL.
        choose_cell(&w, (1, 1), cx);
        type_text("X", cx);
        press("escape", cx);
        choose_cell(&w, (1, 3), cx);
        press("f2 enter", cx);
        assert_eq!(row_status(&w, cx), "1 changed");
        // NULL has its own key, and only where it is allowed.
        choose_cell(&w, (1, 2), cx);
        press("ctrl-0", cx);
        choose_cell(&w, (1, 1), cx);
        press("ctrl-0", cx);
        // The identity is not ours to change.
        choose_cell(&w, (1, 0), cx);
        type_text("9", cx);
        assert_eq!((open(cx), row_status(&w, cx)), (None, "2 changed".into()));
        // Text from an input method, which has no key.
        choose_cell(&w, (0, 1), cx);
        row_grid(&w, cx).update_in(cx, |g, window, cx| g.replace_text_in_range(None, "سلام", window, cx));
        assert_eq!(open(cx), Some(("سلام".into(), None)));
        press("escape", cx);
        // One step back, and forward again.
        press("ctrl-z", cx);
        assert_eq!(row_status(&w, cx), "1 changed");
        press("ctrl-y ctrl-z ctrl-z", cx);
        assert_eq!(row_status(&w, cx), "No changes");
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn cells_are_copied_and_pasted(cx: &mut TestAppContext) {
        let (name, w, cx) = edit_rows("dbo.Goods", GOODS, cx);
        let clip = |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
        let paste = |text: &str, cx: &mut VisualTestContext| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.into()));
            press("ctrl-v", cx);
        };
        // A single value keeps its lines.
        choose_cell(&w, (0, 3), cx);
        press("ctrl-c", cx);
        assert_eq!(clip(cx), "one\r\ntwo");
        choose_cell(&w, (1, 3), cx);
        press("ctrl-v", cx);
        // A block from Excel goes on into new rows. The identity is left out.
        choose_cell(&w, (2, 0), cx);
        paste("7\tPrune\t3.5\r\n8\tQuince\tNULL\r\n", cx);
        assert_eq!(row_status(&w, cx), "2 changed, 1 new");
        // All or nothing: the second price is wrong.
        choose_cell(&w, (0, 2), cx);
        paste("5\r\nfive", cx);
        assert_eq!(row_status(&w, cx), "2 changed, 1 new");
        // Copies show the changes.
        choose_cell(&w, (2, 1), cx);
        press("shift-right shift-down ctrl-c", cx);
        assert_eq!(clip(cx), "Prune\t3.50\r\nQuince\tNULL");
        press("ctrl-s", cx);
        press_button("apply", cx);
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).rows().unwrap().read(cx).pending(cx) == 0);
        rows_ready(&w, cx);
        assert_eq!(stored(&w, ALL_GOODS, cx), "1 Apple 1.50; 2 Pear 2.00; 3 Prune 3.50; 4 Quince -");
        assert_eq!(stored(&w, "SELECT COUNT(*) FROM dbo.Goods WHERE Note = N'one' + CHAR(13) + CHAR(10) + N'two'", cx), "2");
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn long_values_open_in_a_window(cx: &mut TestAppContext) {
        let (name, w, cx) = edit_rows("dbo.Goods", GOODS, cx);
        choose_cell(&w, (0, 3), cx);
        press("enter", cx);
        wait_for_dialog(cx);
        press("ctrl-end", cx);
        type_text("!", cx);
        press_button("cell-set", cx);
        assert_eq!(row_status(&w, cx), "1 changed");
        press("ctrl-s", cx);
        press_button("apply", cx);
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).rows().unwrap().read(cx).pending(cx) == 0);
        rows_ready(&w, cx);
        assert_eq!(stored(&w, "SELECT COUNT(*) FROM dbo.Goods WHERE Note = N'one' + CHAR(13) + CHAR(10) + N'two!'", cx), "1");
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn a_conflict_writes_nothing_and_keeps_the_changes(cx: &mut TestAppContext) {
        let (name, w, cx) = edit_rows("dbo.Goods", GOODS, cx);
        choose_cell(&w, (0, 1), cx);
        type_text("Mine", cx);
        press("enter", cx);
        choose_cell(&w, (1, 1), cx);
        type_text("Mine", cx);
        press("enter", cx);
        stored(&w, "UPDATE dbo.Goods SET Price = 9 WHERE Id = 1; SELECT 1", cx);
        choose_cell(&w, (0, 0), cx);
        press("ctrl-s", cx);
        press_button("apply", cx);
        rows_ready(&w, cx);
        wait_for_dialog(cx);
        assert_eq!(stored(&w, ALL_GOODS, cx), "1 Apple 9.00; 2 Pear 2.00; 3 Plum -");
        // Read again: the changes are still there, on top of what is new.
        press_button("failed-read", cx);
        rows_ready(&w, cx);
        assert_eq!(row_status(&w, cx), "2 changed");
        press("ctrl-s", cx);
        press_button("apply", cx);
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).rows().unwrap().read(cx).pending(cx) == 0);
        rows_ready(&w, cx);
        assert_eq!(stored(&w, ALL_GOODS, cx), "1 Mine 9.00; 2 Mine 2.00; 3 Plum -");
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn changed_rows_are_not_lost_silently(cx: &mut TestAppContext) {
        let (name, w, cx) = edit_rows("dbo.Goods", GOODS, cx);
        // Without changes the tab just closes, and a filter reads other rows.
        row_editor(&w, cx).update_in(cx, |r, window, cx| {
            r.set_filter("Price IS NULL", window, cx);
            r.read(window, cx);
        });
        rows_ready(&w, cx);
        assert_eq!(row_grid(&w, cx).read_with(cx, |g, _| g.set().rows()), 1);
        choose_cell(&w, (0, 1), cx);
        type_text("X", cx);
        press("enter ctrl-w", cx);
        wait_for_dialog(cx);
        press("escape", cx);
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 2);
        assert!(!w.update_in(cx, |w, window, cx| w.may_close(window, cx)), "the window asks too");
        press("escape", cx);
        choose_cell(&w, (0, 0), cx);
        press("ctrl-z ctrl-w", cx);
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 1);
        assert!(!dialog(cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn tables_without_a_key_are_only_shown(cx: &mut TestAppContext) {
        let (name, w, cx) = edit_rows("dbo.Loose", "CREATE TABLE dbo.Loose (a int NULL); INSERT dbo.Loose VALUES (1), (1)", cx);
        choose_cell(&w, (0, 0), cx);
        type_text("5", cx);
        press("enter ctrl-0 ctrl-delete ctrl-s", cx);
        assert_eq!((row_status(&w, cx), dialog(cx)), ("No changes".into(), false));
        assert_eq!(row_grid(&w, cx).read_with(cx, |g, _| g.selected_place()), (0, 0), "there is no empty row below");
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn sql_is_formatted(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        set_text(&w, "select  a,b from   t -- all\nselect   2", cx);
        press("ctrl-k ctrl-d", cx);
        assert_eq!(text(&w, cx), "SELECT a, b FROM t -- all\nSELECT 2");
        press("ctrl-z", cx);
        assert_eq!(text(&w, cx), "select  a,b from   t -- all\nselect   2");
        // Only the selected line.
        press("ctrl-home shift-end ctrl-k ctrl-d", cx);
        assert_eq!(text(&w, cx), "SELECT a, b FROM t -- all\nselect   2");
        set_text(&w, ":setvar x 1\nselect   2", cx);
        press("ctrl-k ctrl-d", cx);
        assert_eq!(text(&w, cx), ":setvar x 1\nselect   2");
    }

    /// Runs in the current tab without waiting for the end.
    fn start_running(w: &Entity<Workspace>, sql: &str, cx: &mut VisualTestContext) {
        set_text(w, sql, cx);
        cx.dispatch_action(Execute);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn sessions_are_watched_and_ended(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        // One tab holds a lock, another waits for it.
        run(&w, "BEGIN TRAN; UPDATE dbo.Orders SET Customer = N'x' WHERE Id > 0;\nSELECT @@SPID AS a", cx);
        let first: i32 = answer(&w, cx).parse().unwrap();
        let holder = tab(&w, cx);
        cx.simulate_keystrokes("ctrl-n");
        wait(&w, cx, |w, cx| w.tabs.len() == 2 && w.tabs[1].read(cx).status == Status::Ready);
        let waiter = tab(&w, cx);
        run(&w, &format!("USE {name}; SELECT @@SPID AS a"), cx);
        let second: i32 = answer(&w, cx).parse().unwrap();
        let sql = "SELECT 1 AS before;\nDELETE dbo.Orders WHERE Id > (SELECT MIN(Id) FROM dbo.Orders)";
        start_running(&w, sql, cx);

        cx.simulate_keystrokes("ctrl-alt-a");
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 3);
        let view = tab(&w, cx).read_with(cx, |t, _| t.activity().cloned().unwrap());
        // It reads again until the lock is there. Other tests are busy too.
        let place = |cx: &VisualTestContext, id: i32| view.read_with(cx, |a, _| a.shown().iter().position(|s| s.id == id));
        let begun = Instant::now();
        loop {
            wait(&w, cx, |w, cx| w.tabs[2].read(cx).activity().is_some_and(|a| !a.read(cx).is_reading()));
            if view.read_with(cx, |a, _| a.shown().iter().any(|s| s.id == second && s.blocked_by == first)) {
                break;
            }
            assert!(begun.elapsed() < Duration::from_secs(60), "nobody waited");
            cx.simulate_keystrokes("f5");
        }
        assert_eq!(place(cx, second), place(cx, first).map(|i| i + 1));
        assert!(cx.debug_bounds("blocking").is_some(), "it says who holds up others");
        let status = view.read_with(cx, |a, cx| a.status(cx));
        assert!(status.contains("waiting for others. Updated every 5 seconds"), "{status}");

        // Its SQL, with the statement that waits.
        click_on_id(&view, second, cx);
        wait(&w, cx, |w, cx| !w.tabs[2].read(cx).activity().unwrap().read(cx).shown_sql(cx).0.is_empty());
        let shown = view.read_with(cx, |a, cx| a.shown_sql(cx));
        assert_eq!((shown.0.as_str(), shown.1.as_str()), (sql, sql.lines().nth(1).unwrap()));

        // Newer rows leave the choice where it is, also in another order.
        let grid = view.read_with(cx, |a, _| a.grid().cloned().unwrap());
        let chosen = |cx: &VisualTestContext| {
            let row = grid.read_with(cx, |g, _| g.chosen());
            row.map(|r| view.read_with(cx, |a, _| a.shown()[r as usize].id))
        };
        // The keyboard stays in the list while the SQL below changes.
        cx.simulate_keystrokes("up");
        assert_eq!(chosen(cx), Some(first), "one row further up");
        cx.dispatch_action(SortDescending);
        wait(&w, cx, |w, cx| w.tabs[2].read(cx).activity().unwrap().read(cx).grid().unwrap().read(cx).view().is_arranged());
        click_on_id(&view, second, cx);
        assert_eq!(chosen(cx), Some(second));
        cx.simulate_keystrokes("f5");
        wait(&w, cx, |w, cx| !w.tabs[2].read(cx).activity().unwrap().read(cx).is_reading());
        assert_eq!(chosen(cx), Some(second));
        assert!(grid.read_with(cx, |g, _| g.view().is_arranged()), "still sorted");

        // The same key goes to the same tab.
        cx.simulate_keystrokes("ctrl-tab ctrl-alt-a");
        assert_eq!(w.read_with(cx, |w, _| (w.tabs.len(), w.active)), (3, 2));

        // Nothing ends without a yes.
        click_on_id(&view, first, cx);
        assert_eq!(chosen(cx), Some(first));
        for (keys, ends) in [("enter", false), ("tab enter", true)] {
            let button = cx.debug_bounds("end-session").unwrap().center();
            cx.simulate_click(button, Modifiers::none());
            wait_for_dialog(cx);
            press(keys, cx);
            cx.run_until_parked();
            if !ends {
                assert_eq!(waiter.read_with(cx, |t, _| t.status), Status::Running, "the other still waits");
            }
        }
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).status == Status::Ready);
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).status == Status::Offline);
        assert!(!holder.read_with(cx, |t, _| t.in_transaction));

        // It has nothing to save, and closes without a question.
        cx.simulate_keystrokes("ctrl-w");
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 2);
        w.update_in(cx, |w, window, cx| w.activate(1, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn sessions_are_only_read_while_somebody_can_see_them(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1", false, cx);
        cx.simulate_keystrokes("ctrl-alt-a");
        let view = tab(&w, cx).read_with(cx, |t, _| t.activity().cloned().unwrap());
        let ready = |w: &Workspace, cx: &App| !w.tabs[1].read(cx).activity().unwrap().read(cx).is_reading();
        // Time goes on, and the server may answer.
        let after = |seconds: u64, cx: &mut VisualTestContext| {
            for _ in 0..seconds / 5 {
                cx.executor().advance_clock(Duration::from_secs(5));
                wait(&w, cx, ready);
            }
            view.read_with(cx, |a, _| a.reads)
        };
        wait(&w, cx, ready);
        let start = after(0, cx);
        assert!(after(20, cx) >= start + 4, "every 5 seconds");
        // Behind another tab it looks once more at most.
        cx.simulate_keystrokes("ctrl-tab");
        let hidden = after(5, cx);
        assert_eq!(after(60, cx), hidden);
        cx.simulate_keystrokes("ctrl-tab");
        assert!(after(10, cx) > hidden, "it goes on when it can be seen again");
        // Rows about to be copied stay.
        let area = cx.debug_bounds("grid-cells").unwrap().origin;
        cx.simulate_click(area + point(px(60.0), px(37.0)), Modifiers::none());
        cx.simulate_keystrokes("shift-right");
        let selected = after(0, cx);
        assert_eq!(after(30, cx), selected);
        assert!(view.read_with(cx, |a, cx| a.status(cx)).ends_with("Waits while several cells are selected"));
    }

    #[gpui::test]
    fn a_server_that_refuses_is_not_asked_again_and_again(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1", false, cx);
        let mut nowhere = server();
        // Nobody listens there. With a wrong password this would lock accounts.
        (nowhere.server, nowhere.connect_timeout) = ("127.0.0.1,9".into(), 3);
        tab(&w, cx).update_in(cx, |t, window, cx| t.show_activity(Server::new(nowhere, None), window, cx));
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        let view = tab(&w, cx).read_with(cx, |t, _| t.activity().cloned().unwrap());
        wait(&w, cx, |w, cx| !w.tabs[0].read(cx).activity().unwrap().read(cx).is_reading());
        for _ in 0..10 {
            cx.executor().advance_clock(Duration::from_secs(5));
            cx.run_until_parked();
        }
        assert_eq!(view.read_with(cx, |a, cx| (a.reads, a.status(cx))), (1, "The sessions could not be read".into()));
        cx.simulate_keystrokes("f5");
        assert_eq!(view.read_with(cx, |a, _| a.reads), 2, "only when somebody asks");
    }

    fn design(w: &Entity<Workspace>, cx: &VisualTestContext) -> Entity<crate::designer::Designer> {
        tab(w, cx).read_with(cx, |t, _| t.design().cloned().expect("not a design"))
    }
    /// Waits until the designer has nothing to do.
    fn designed(w: &Entity<Workspace>, cx: &mut VisualTestContext) {
        wait(w, cx, |w, cx| w.tabs[w.active].read(cx).design().is_some_and(|d| d.read(cx).is_ready()));
    }
    fn click_apply(w: &Entity<Workspace>, cx: &mut VisualTestContext) {
        press("ctrl-s", cx);
        designed(w, cx);
        assert!(dialog(cx), "the SQL is shown first");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("design-apply").unwrap().center();
        cx.simulate_click(button, Modifiers::none());
        designed(w, cx);
    }

    #[gpui::test]
    fn a_table_is_designed(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        click(&w, &name, true, cx);
        click(&w, "Tables", true, cx);
        click(&w, "dbo.Orders", false, cx);
        cx.dispatch_action(DesignTable);
        designed(&w, cx);
        let d = design(&w, cx);
        let columns = |cx: &VisualTestContext| d.read_with(cx, |d, cx| d.columns(cx));
        assert_eq!(columns(cx), ["Id int", "Customer nvarchar(50)"]);
        assert!(!d.read_with(cx, |d, cx| d.has_changes(cx)), "only looking changes nothing");
        // Tab goes from field to field. In a query it would look for a snippet.
        press("tab", cx);
        type_text("x", cx);
        let typed = columns(cx);
        assert!(typed[0].starts_with("Id ") && typed[0].contains('x'), "{typed:?}");
        cx.dispatch_action(DiscardChanges);
        wait_for_dialog(cx);
        press("tab enter", cx);
        designed(&w, cx);
        assert_eq!(columns(cx), ["Id int", "Customer nvarchar(50)"]);

        d.update_in(cx, |d, window, cx| {
            d.write(Some("Customer"), "Buyer", "nvarchar(80)", window, cx);
            d.write(None, "Note", "varchar(10)", window, cx);
        });
        let there = |w: &Entity<Workspace>, cx: &mut VisualTestContext| {
            let now = w.read_with(cx, |w, _| w.active);
            w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
            run(
                w,
                "SELECT STUFF((SELECT ',' + name FROM sys.columns WHERE object_id = OBJECT_ID('dbo.Orders') ORDER BY column_id FOR XML PATH('')), 1, 1, '')",
                cx,
            );
            let answer = answer(w, cx);
            w.update_in(cx, |w, window, cx| w.activate(now, window, cx));
            answer
        };
        // Looking at the SQL and going away changes nothing.
        press("ctrl-s", cx);
        designed(&w, cx);
        wait_for_dialog(cx);
        press("escape", cx);
        assert_eq!(there(&w, cx), "Id,Customer");
        click_apply(&w, cx);
        assert_eq!(there(&w, cx), "Id,Buyer,Note");
        assert_eq!(columns(cx), ["Id int", "Buyer nvarchar(80)", "Note varchar(10)"]);
        assert!(!d.read_with(cx, |d, cx| d.has_changes(cx)));

        // An index, a foreign key and a check. A line without a word is not meant.
        use crate::designer::Section;
        d.update_in(cx, |d, window, cx| {
            d.write_part(Section::Indexes, &["IX_Buyer", "Buyer DESC", "Note", ""], window, cx);
            d.write_part(Section::ForeignKeys, &["FK_Self", "Id", "dbo.Orders", "Id", "", ""], window, cx);
            d.write_part(Section::Checks, &["CK_Id", "Id > 0"], window, cx);
            d.write_part(Section::Checks, &[], window, cx);
        });
        click_apply(&w, cx);
        let parts = |cx: &VisualTestContext| {
            let of = |s| d.read_with(cx, |d, cx| d.part_texts(s, cx));
            [of(Section::Indexes), of(Section::ForeignKeys), of(Section::Checks)].concat()
        };
        assert_eq!(parts(cx), ["IX_Buyer|Buyer DESC|Note|", "FK_Self|Id|dbo.Orders|Id||", "CK_Id|([Id]>(0))"]);
        assert!(!d.read_with(cx, |d, cx| d.has_changes(cx)));

        // Names of two letters do not fit any more. The server refuses, and all stays.
        d.update_in(cx, |d, window, cx| d.write(Some("Buyer"), "Buyer", "nvarchar(2)", window, cx));
        click_apply(&w, cx);
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        run(&w, "SELECT STUFF((SELECT ',' + Buyer FROM dbo.Orders ORDER BY Id FOR XML PATH('')), 1, 1, '')", cx);
        assert_eq!(answer(&w, cx), "One,Two");
        w.update_in(cx, |w, window, cx| w.activate(1, window, cx));
        // What was not applied is not thrown away without a question.
        press("ctrl-w", cx);
        wait_for_dialog(cx);
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 2);
        press("tab enter", cx);
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 1);

        // A new table shows in the tree, and the tab goes on with it.
        click(&w, "Tables", false, cx);
        cx.dispatch_action(NewTable);
        designed(&w, cx);
        let d = design(&w, cx);
        assert_eq!(d.read_with(cx, |d, cx| d.columns(cx)), ["Id int"]);
        d.update_in(cx, |d, window, cx| {
            d.set_name("Fresh", window, cx);
            d.write(None, "At", "date", window, cx);
        });
        click_apply(&w, cx);
        wait(&w, cx, |w, cx| w.explorer.read(cx).shown_rows().iter().any(|r| r.trim() == "dbo.Fresh"));
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.title.to_string()), "dbo.Fresh (design)");
        assert!(!d.read_with(cx, |d, cx| d.has_changes(cx)));
        press("ctrl-w", cx);
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 1, "nothing to ask");
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn a_script_for_sqlcmd_runs(cx: &mut TestAppContext) {
        let folder = Folder::new();
        let table = format!("dbo.sqlcmd_{}", std::process::id());
        folder.file("clean.sql", &format!("DELETE {table}\n"));
        folder.file("part.sql", "PRINT '$(what)'\nSELECT 1/0 AS x\n");
        let (w, cx) = open_in(&folder, "", false, cx);
        let script = ":setvar what \"from the file\"\nPRINT 'one'\nGO\n:r part.sql\nGO\nSELECT '$(what)' AS t";
        // Without the mode, somebody has to be told about it.
        run(&w, script, cx);
        assert!(messages(&w, cx).last().unwrap().contains("turn on SQLCMD mode"), "{:?}", messages(&w, cx));
        cx.dispatch_action(SqlcmdMode);
        assert!(tab(&w, cx).read_with(cx, |t, _| t.sqlcmd));
        // Nobody knows yet where the script is, so nothing of it runs.
        run(&w, script, cx);
        let said = messages(&w, cx);
        assert_eq!((said[0].as_str(), said.last().unwrap().as_str()), ("Line 4", "Nothing was run."), "{said:?}");
        assert!(said[1].contains("part.sql") && said[1].contains("not saved yet"), "{said:?}");
        // Results as text have to live with that, too.
        cx.dispatch_action(ResultsToText);
        cx.dispatch_action(ResultsToGrid);
        tab(&w, cx).update(cx, |t, _| t.file = Some(local::Script::new(folder.0.join("main.sql"))));
        run(&w, script, cx);
        let said = messages(&w, cx);
        assert_eq!(said[..2], ["one", "from the file"]);
        assert!(said[2].starts_with("Msg 8134, Level 16, State 1, Line 2 of ") && said[2].ends_with("part.sql"), "{said:?}");
        let second = tab(&w, cx).read_with(cx, |t, cx| t.grids_text(cx));
        assert_eq!(second, ["", "from the file"]);
        // The last line alone, which needs the first one.
        cx.simulate_keystrokes("ctrl-end shift-home f5");
        wait(&w, cx, |w, cx| idle(w, cx) && w.tabs[0].read(cx).grids_text(cx) == ["from the file"]);
        // The statement at the caret does not take the next file along.
        set_text(&w, "SELECT 5 AS five\n:r part.sql", cx);
        cx.simulate_keystrokes("ctrl-home ctrl-enter");
        wait(&w, cx, |w, cx| idle(w, cx) && w.tabs[0].read(cx).grids_text(cx) == ["5"]);
        assert_eq!(messages(&w, cx), ["(1 row affected)"]);
        // What a file would do is asked about as well.
        run(&w, &format!("SELECT 1 AS a INTO {table}"), cx);
        for (key, left) in [("escape", "1"), ("tab enter", "0")] {
            set_text(&w, ":r clean.sql", cx);
            cx.simulate_keystrokes("f5");
            wait_for_dialog(cx);
            press(key, cx);
            wait(&w, cx, |w, cx| left == "1" || idle(w, cx) && w.tabs[0].read(cx).message_text() == ["(1 row affected)"]);
            run(&w, &format!("SELECT COUNT(*) FROM {table}"), cx);
            assert_eq!(answer(&w, cx), left);
        }
        run(&w, &format!("DROP TABLE {table}"), cx);
        // Another server, and one that is marked.
        let ours = server().server;
        run(&w, &format!(":connect {ours}\nPRINT DB_NAME()\nGO\n:connect {ours}\nPRINT 'again'"), cx);
        let connecting = format!("Connecting to {ours}...");
        assert_eq!(messages(&w, cx), [connecting.as_str(), "master", connecting.as_str(), "again"]);
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.database.clone()), "tempdb", "the tab stays where it is");
        tab(&w, cx).update(cx, |t, _| t.login.as_mut().unwrap().profile.production = true);
        set_text(&w, &format!(":connect {ours}\nTRUNCATE TABLE dbo.nothing"), cx);
        cx.simulate_keystrokes("f5");
        wait_for_dialog(cx);
        press("escape", cx);
    }

    #[gpui::test]
    fn a_script_signs_in_with_a_password_that_nobody_keeps(cx: &mut TestAppContext) {
        let folder = Folder::new();
        let (w, cx) = open_in(&folder, "", false, cx);
        let (name, password) = (format!("app_guest_{}", std::process::id()), "aA1! ;x'y");
        run(&w, &format!("CREATE LOGIN {name} WITH PASSWORD = N'{}'", password.replace('\'', "''")), cx);
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Completed), "{:?}", messages(&w, cx));
        cx.dispatch_action(SqlcmdMode);
        let ours = server().server;
        run(&w, &format!(":connect {ours} -U {name} -P \"{password}\"\nPRINT SUSER_SNAME()"), cx);
        let as_guest = messages(&w, cx);
        run(&w, &format!(":connect {ours} -U {name} -P wrong\nPRINT 'must not run'"), cx);
        let wrong = messages(&w, cx).join("\n");
        run(&w, &format!(":connect {ours} -U {name}\nPRINT 'must not run'"), cx);
        let none = messages(&w, cx).join("\n");
        // The tab itself is still who it was. The server needs a moment to see that
        // the other connection is gone.
        cx.dispatch_action(SqlcmdMode);
        for _ in 0..100 {
            run(&w, &format!("DROP LOGIN {name}"), cx);
            if tab(&w, cx).read_with(cx, |t, _| t.outcome()) == Some(Outcome::Completed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Completed), "{:?}", messages(&w, cx));
        assert_eq!(as_guest[1], name, "{as_guest:?}");
        assert!(wrong.contains("Login failed for user") && !wrong.contains("must not run"), "{wrong}");
        assert!(none.contains("There is no password for") && none.contains("Nothing was run"), "{none}");
        // It is written in the background.
        let begun = Instant::now();
        let history = loop {
            cx.run_until_parked();
            let all = std::fs::read_to_string(folder.0.join("history.jsonl")).unwrap_or_default();
            if all.contains("DROP LOGIN") || begun.elapsed() > Duration::from_secs(20) {
                break all;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(history.contains(":connect") && history.contains("CREATE LOGIN"), "{history}");
        assert!(!history.contains("aA1!") && !history.contains("-P wrong"), "{history}");
    }

    #[gpui::test]
    fn a_script_runs_on_several_servers(cx: &mut TestAppContext) {
        use crate::servers::testing::form;
        let folder = Folder::new();
        let mut saved = profiles::Profiles::load(&folder.0).unwrap();
        for (name, database, production) in [("Second", "msdb", false), ("First", "master", false)] {
            let p = Profile { database: database.into(), name: name.into(), production, ..Profile::from_options(&server()) };
            saved.remember(p, None).unwrap();
        }
        let (w, cx) = open_in(&folder, "SELECT DB_NAME() AS d\nSELECT 1/0 AS x", false, cx);
        let go = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let button = cx.debug_bounds("servers-run").unwrap().center();
            cx.simulate_click(button, Modifiers::none());
            cx.run_until_parked();
        };
        cx.dispatch_action(RunOnServers);
        assert!(dialog(cx));
        // The connection of the tab was saved as well, under the name of the server.
        let shown = |cx: &mut VisualTestContext| form().read_with(cx, |f, _| f.shown());
        let all = shown(cx);
        assert_eq!((all.len(), all.iter().filter(|l| ["First", "Second"].contains(&l.as_str())).count()), (3, 2), "{all:?}");
        go(cx);
        assert!(dialog(cx), "nothing is chosen");
        form().update(cx, |f, cx| f.choose_all(cx));
        go(cx);
        assert!(!dialog(cx));
        wait(&w, cx, idle);
        tab(&w, cx).read_with(cx, |t, cx| {
            let set = t.first_result(cx).unwrap();
            let rows: Vec<String> = (0..set.rows()).map(|r| [0, 1].map(|c| set.full_text(r, c).unwrap().unwrap()).join(" ")).collect();
            assert_eq!((rows.len(), t.outcome(), t.status), (3, Some(Outcome::Errors), Status::Ready), "{rows:?}");
            assert!(rows.contains(&"First master".into()) && rows.contains(&"Second msdb".into()), "{rows:?}");
        });
        let said = messages(&w, cx);
        assert_eq!(said.iter().filter(|l| l.starts_with("Msg 8134")).count(), 3, "{said:?}");
        // The same ones are proposed again, and it can be stopped.
        set_text(&w, "WAITFOR DELAY '00:00:30'", cx);
        cx.dispatch_action(RunOnServers);
        assert!(dialog(cx) && shown(cx).iter().all(|l| l.ends_with('*')));
        go(cx);
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.status), Status::Running);
        std::thread::sleep(Duration::from_millis(300));
        cx.simulate_keystrokes("shift-escape");
        wait(&w, cx, idle);
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Cancelled));
        // The tab goes on with its own connection.
        run(&w, "SELECT DB_NAME()", cx);
        assert_eq!(answer(&w, cx), "tempdb");
        // One in production is enough for a question.
        saved = profiles::Profiles::load(&folder.0).unwrap();
        let first = saved.list().iter().find(|p| p.name == "First").unwrap().clone();
        saved.remember(Profile { production: true, ..first }, None).unwrap();
        set_text(&w, "TRUNCATE TABLE dbo.nothing", cx);
        cx.dispatch_action(RunOnServers);
        assert!(dialog(cx));
        go(cx);
        wait_for_dialog(cx);
        press("escape", cx);
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.status), Status::Ready);
    }

    #[gpui::test]
    fn runs_are_measured_beside_each_other(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1 AS a UNION ALL SELECT 2", true, cx);
        wait(&w, cx, idle);
        assert!(tab(&w, cx).read_with(cx, |t, _| t.cost_grid().is_none()), "nobody asked");
        cx.simulate_keystrokes("alt-shift-s");
        run(&w, "SELECT 1 AS a UNION ALL SELECT 2", cx);
        run(&w, "SELECT 1 AS a\nGO\nSELECT 2 AS b", cx);
        let measure = |name: &str, cx: &mut VisualTestContext| {
            tab(&w, cx).read_with(cx, |t, cx| {
                let set = t.cost_grid().unwrap().read(cx).set().clone();
                let row = (0..set.rows()).find(|r| set.full_text(*r, 0).unwrap().unwrap() == name).unwrap();
                (1..set.columns().len()).map(|c| set.full_text(row, c).unwrap().unwrap()).collect::<Vec<_>>()
            })
        };
        assert_eq!(measure("Requests to the server", cx), ["2", "1", "1.5"]);
        assert_eq!(measure("Rows received", cx), ["2", "2", "2"]);
        assert_eq!(measure("Results", cx), ["2", "1", "1.5"]);
        assert_ne!(measure("Bytes received", cx)[0], "0");
        cx.simulate_keystrokes("alt-shift-s");
        assert!(tab(&w, cx).read_with(cx, |t, _| t.cost_grid().is_none() && !t.with_statistics()));
    }

    #[gpui::test]
    fn jobs_are_listed_and_asked_about(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        let name = format!("app_test_{}", std::process::id());
        let make = format!(
            "DECLARE @id uniqueidentifier; EXEC msdb.dbo.sp_add_job @job_name = N'{name}', @description = N'Loads', @job_id = @id OUTPUT; \
             EXEC msdb.dbo.sp_add_jobstep @job_id = @id, @step_name = N'load', @command = N'SELECT 1'; EXEC msdb.dbo.sp_add_jobserver @job_id = @id; \
             INSERT msdb.dbo.sysjobhistory (job_id, step_id, step_name, sql_message_id, sql_severity, message, run_status, run_date, run_time, run_duration, \
             operator_id_emailed, operator_id_netsent, operator_id_paged, retries_attempted, server) \
             VALUES (@id, 0, N'(Job outcome)', 0, 0, N'Fine.', 1, 20261227, 23000, 5, 0, 0, 0, 0, @@SERVERNAME)"
        );
        run(&w, &make, cx);
        assert_eq!(messages(&w, cx).iter().filter(|l| l.starts_with("Msg ")).count(), 0, "{:?}", messages(&w, cx));
        cx.dispatch_action(ShowJobs);
        let view = tab(&w, cx).read_with(cx, |t, _| t.jobs().cloned().expect("no jobs"));
        let ready = |w: &Workspace, cx: &App| w.tabs[1].read(cx).jobs().is_some_and(|j| !j.read(cx).is_reading());
        wait(&w, cx, ready);
        let row = view.read_with(cx, |v, _| v.jobs().iter().position(|j| j.name == name).unwrap());
        // The job goes away whatever happens next.
        let seen = {
            let grid = view.read_with(cx, |v, _| v.grid().cloned().unwrap());
            grid.update(cx, |g, cx| g.choose_row(row as u64, cx));
            cx.run_until_parked();
            wait(&w, cx, |w, cx| {
                ready(w, cx) && w.tabs[1].read(cx).jobs().unwrap().read(cx).details().is_some_and(|d| !d.steps.is_empty())
            });
            let history = view.read_with(cx, |v, cx| v.part_rows(cx));
            view.update_in(cx, |v, window, cx| v.show_steps(window, cx));
            let steps = view.read_with(cx, |v, cx| v.part_rows(cx));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let button = cx.debug_bounds("job-start").map(|b| b.center());
            (history, steps, button)
        };
        if let Some(button) = seen.2 {
            cx.simulate_click(button, Modifiers::none());
        }
        let asked = dialog(cx);
        press("escape", cx);
        // The same tab is used again.
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        cx.dispatch_action(ShowJobs);
        let tabs = w.read_with(cx, |w, _| (w.tabs.len(), w.active));
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        run(&w, &format!("EXEC msdb.dbo.sp_delete_job @job_name = N'{name}'"), cx);
        assert_eq!((seen.0, seen.1, asked, tabs), (Some(1), Some(1), true, (2, 1)));
        // It is gone from the list as well.
        w.update_in(cx, |w, window, cx| w.activate(1, window, cx));
        cx.simulate_keystrokes("f5");
        wait(&w, cx, |w, cx| ready(w, cx) && w.tabs[1].read(cx).jobs().unwrap().read(cx).jobs().iter().all(|j| j.name != name));
    }

    #[gpui::test]
    fn queries_of_the_server_are_watched(cx: &mut TestAppContext) {
        let (w, cx) = open("", false, cx);
        cx.dispatch_action(ShowTrace);
        let view = tab(&w, cx).read_with(cx, |t, _| t.trace().cloned().expect("no trace"));
        // What makes no sense is said, and nothing starts.
        view.update_in(cx, |v, window, cx| v.set_filter("", "soon", window, cx));
        cx.simulate_keystrokes("f5");
        assert!(view.read_with(cx, |v, _| v.is_off() && v.error().unwrap().contains("not a number")));
        view.update_in(cx, |v, window, cx| v.set_filter(crate::APP_NAME, "", window, cx));
        cx.simulate_keystrokes("f5");
        wait(&w, cx, |_, cx| view.read(cx).is_on());
        assert_eq!(crate::trace_view::count(), 1);
        // Queries of the other tab turn up while it goes on.
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        let mark = format!("SELECT {} AS watched", std::process::id());
        run(&w, &mark, cx);
        w.update_in(cx, |w, window, cx| w.activate(1, window, cx));
        let place = |v: &crate::trace_view::TraceView, cx: &App| {
            let set = v.grid()?.read(cx).set().clone();
            (0..set.rows()).find(|r| set.full_text(*r, meta::TRACE_SQL).unwrap().as_deref() == Some(&mark))
        };
        wait(&w, cx, |_, cx| place(view.read(cx), cx).is_some());
        let row = view.read_with(cx, |v, cx| place(v, cx).unwrap());
        let grid = view.read_with(cx, |v, _| v.grid().cloned().unwrap());
        grid.update(cx, |g, cx| g.choose_row(row, cx));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, cx| v.shown_sql(cx)), mark);
        cx.simulate_keystrokes("shift-escape");
        wait(&w, cx, |_, cx| view.read(cx).is_off());
        assert_eq!(view.read_with(cx, |v, _| v.error().map(str::to_string)), None);
        // The view hears of it a moment before it is counted as gone.
        wait(&w, cx, |_, _| crate::trace_view::count() == 0);
        assert!(grid.read_with(cx, |g, _| g.set().is_finished()));
        // Closing the window waits until the server has none any more.
        cx.simulate_keystrokes("f5");
        wait(&w, cx, |_, cx| view.read(cx).is_on());
        crate::trace_view::end_all();
        // It does not wait for long, and with all tests at once the server is slow.
        wait(&w, cx, |_, _| crate::trace_view::count() == 0);
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        run(&w, "SELECT COUNT(*) FROM sys.server_event_sessions WHERE name LIKE 'MsSqlDevClient trace %'", cx);
        assert_eq!(answer(&w, cx), "0");
    }

    /// Whoever has a query open there should not have to look for the database in the tree.
    #[gpui::test]
    fn commands_about_a_database_mean_that_of_the_open_tab(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        let notices = |cx: &mut VisualTestContext| cx.update(|window, cx| window.notifications(cx).len());
        let tabs = |cx: &mut VisualTestContext| w.read_with(cx, |w, _| w.tabs.len());
        let begun = tabs(cx);
        cx.dispatch_action(ShowDiagram);
        cx.run_until_parked();
        assert_eq!((tabs(cx), notices(cx)), (begun + 1, 0));
        tab(&w, cx).read_with(cx, |t, _| assert!(t.diagram().is_some() && t.database == name, "{}", t.database));
        // One that needs a table says so.
        cx.dispatch_action(EditRows);
        cx.run_until_parked();
        assert_eq!((tabs(cx), notices(cx)), (begun + 1, 1));
        // What is selected comes first.
        click(&w, "System databases", true, cx);
        click(&w, "tempdb", false, cx);
        cx.dispatch_action(ShowDiagram);
        cx.run_until_parked();
        tab(&w, cx).read_with(cx, |t, _| assert_eq!(t.database, "tempdb"));
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn tables_are_shown_as_a_picture(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        let script = "CREATE TABLE dbo.Countries (Id int PRIMARY KEY); \
             CREATE TABLE dbo.People (Id int PRIMARY KEY, CountryId int NOT NULL REFERENCES dbo.Countries, BossId int NULL REFERENCES dbo.People); \
             CREATE TABLE dbo.Pets (Id int PRIMARY KEY, OwnerId int NOT NULL REFERENCES dbo.People);";
        run(&w, script, cx);
        quiet(&w, cx);
        click(&w, &name, false, cx);
        cx.dispatch_action(ShowDiagram);
        let view = tab(&w, cx).read_with(cx, |t, _| t.diagram().cloned().expect("no diagram"));
        let settle = |cx: &mut VisualTestContext| {
            wait(&w, cx, |_, cx| {
                let v = view.read(cx);
                v.is_ready()
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        let titles = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.titles());
        settle(cx);
        // Orders has no foreign keys.
        assert_eq!(titles(cx), ["dbo.Countries", "dbo.People", "dbo.Pets"]);
        let middle = view.read_with(cx, |v, _| v.middle(1));
        cx.simulate_click(middle, Modifiers::none());
        assert_eq!(titles(cx)[1], "dbo.People*");
        let words = view.read_with(cx, |v, _| v.chosen_words());
        assert_eq!(words, "Refers to dbo.Countries (CountryId = Id), dbo.People (BossId = Id). Is referred to by dbo.Pets (OwnerId = Id).");
        // The arrows go to the neighbours, and Enter shows only those of one.
        cx.simulate_keystrokes("left");
        assert_eq!(titles(cx)[0], "dbo.Countries*");
        cx.simulate_keystrokes("enter");
        wait(&w, cx, |_, cx| view.read(cx).titles().len() == 2);
        settle(cx);
        assert_eq!(titles(cx), ["dbo.Countries*", "dbo.People"]);
        // Once more goes a step further.
        cx.simulate_keystrokes("enter");
        wait(&w, cx, |_, cx| view.read(cx).titles().len() == 3);
        cx.simulate_keystrokes("escape");
        assert_eq!(titles(cx)[0], "dbo.Countries");
        // F5 finds a table that somebody has added.
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        run(&w, "CREATE TABLE dbo.Cities (Id int PRIMARY KEY, CountryId int NOT NULL REFERENCES dbo.Countries)", cx);
        w.update_in(cx, |w, window, cx| w.activate(1, window, cx));
        cx.simulate_keystrokes("f5");
        wait(&w, cx, |_, cx| view.read(cx).titles().contains(&"dbo.Cities".into()));
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn a_row_leads_to_others(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        let script = "CREATE TABLE dbo.People (Id int PRIMARY KEY, Name nvarchar(20)); INSERT dbo.People VALUES (7, N'Ann'); \
             CREATE TABLE dbo.Pets (Id int PRIMARY KEY, OwnerId int REFERENCES dbo.People); INSERT dbo.Pets VALUES (1, 7), (2, NULL), (3, 7);";
        run(&w, script, cx);
        let choose = |row: u64, cx: &mut VisualTestContext| {
            tab(&w, cx).update(cx, |t, cx| t.first_grid().unwrap().update(cx, |g, cx| g.choose_row(row, cx)));
        };
        let answers = |w: &Workspace, cx: &App| w.tabs.len() == 2 && idle(w, cx);
        // From a pet to its owner, whatever the columns are called.
        run(&w, "SELECT p.Id AS Pet, p.OwnerId AS Who FROM dbo.Pets p ORDER BY 1", cx);
        choose(0, cx);
        cx.dispatch_action(FollowKey);
        wait(&w, cx, answers);
        assert_eq!(text(&w, cx).trim(), "SELECT TOP (1000) * FROM [dbo].[People] WHERE [Id] = 7;");
        assert_eq!((answer(&w, cx).as_str(), tab(&w, cx).read_with(cx, |t, _| t.database.clone())), ("7", name.clone()));
        // And back, from the owner to both pets.
        choose(0, cx);
        cx.dispatch_action(FollowKey);
        wait(&w, cx, |w, cx| w.tabs.len() == 3 && idle(w, cx));
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| t.row_count(cx)), Some(2));
        // NULL refers to nothing, and there is nobody to ask about a temporary table.
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        choose(1, cx);
        cx.dispatch_action(FollowKey);
        run(&w, "SELECT 1 AS x INTO #t; SELECT x FROM #t", cx);
        choose(0, cx);
        cx.dispatch_action(FollowKey);
        std::thread::sleep(Duration::from_millis(300));
        cx.run_until_parked();
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 3, "nothing was opened");
        // The other tabs would keep the database in use.
        for _ in 0..2 {
            w.update_in(cx, |w, window, cx| w.close(1, window, cx));
            wait(&w, cx, |w, _| w.tabs.len() < 3);
            cx.run_until_parked();
        }
        wait(&w, cx, |w, _| w.tabs.len() == 1);
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn results_are_compared(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1 AS Id", true, cx);
        wait(&w, cx, idle);
        cx.dispatch_action(CompareResults);
        cx.run_until_parked();
        assert_eq!(w.read_with(cx, |w, _| w.tabs.len()), 1, "there is nothing to compare it with");
        let two = "SELECT * FROM (VALUES (1, 'a', 5), (2, 'b', 6), (3, 'c', 7)) t (Id, Name, Size)\n\
                   SELECT * FROM (VALUES (3, 'c', 7), (2, 'B', 6), (4, 'd', 8)) t (Id, Name, Size)";
        run(&w, two, cx);
        cx.dispatch_action(CompareResults);
        let view = tab(&w, cx).read_with(cx, |t, _| t.comparison().cloned().expect("no comparison"));
        wait(&w, cx, |_, cx| view.read(cx).is_ready());
        let (summary, lines) = view.read_with(cx, |v, _| (v.summary(), v.lines()));
        assert!(summary.starts_with("1 changed, 1 only in ") && summary.ends_with("1 the same."), "{summary}");
        // In the order of the first one, and what it lacks at the end.
        assert!(lines[0].starts_with("Only in ") && lines[0].contains("result 1") && lines[0].ends_with("||1|a|5"), "{lines:?}");
        assert_eq!(lines[1], "Changed|Name|2|b → B|6");
        assert!(lines[2].contains("result 2") && lines[2].ends_with("||4|d|8"), "{lines:?}");
        // By another column, other rows belong together.
        view.update_in(cx, |v, window, cx| {
            v.press_key(0, window, cx);
            v.press_key(2, window, cx);
        });
        wait(&w, cx, |_, cx| view.read(cx).is_ready());
        assert_eq!(view.read_with(cx, |v, _| v.lines().len()), 3);
        // With a third one somewhere, there is a choice.
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        cx.simulate_keystrokes("ctrl-n");
        wait(&w, cx, |w, cx| w.tabs.len() == 3 && w.tabs[2].read(cx).status == Status::Ready);
        run(&w, "SELECT 1 AS Id, 'a' AS Name", cx);
        cx.dispatch_action(CompareResults);
        assert!(dialog(cx));
        press("down enter", cx);
        wait(&w, cx, |w, cx| w.tabs.len() == 4 && w.tabs[3].read(cx).comparison().is_some_and(|c| c.read(cx).is_ready()));
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| t.comparison().unwrap().read(cx).lines().len()), 4, "one row against three others");
    }

    #[gpui::test]
    fn databases_are_compared(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        let other = format!("{name}_copy");
        run(
            &w,
            &format!(
                "{}\nGO\nUSE {other};\nGO\nCREATE TABLE dbo.Orders (Id int IDENTITY PRIMARY KEY, Customer nvarchar(99) NULL);\nGO\nUSE {name};",
                new_database(&other)
            ),
            cx,
        );
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Completed), "{:?}", messages(&w, cx));
        // The tree has to know the new one before it can be chosen.
        w.update_in(cx, |w, _, cx| w.explorer.update(cx, |e, cx| e.refresh(cx)));
        wait(&w, cx, |w, cx| w.explorer.read(cx).shown_rows().iter().any(|r| r.contains(&other)));
        click(&w, &name, false, cx);
        cx.dispatch_action(CompareSchemas);
        assert!(dialog(cx));
        // All of it, because other tests have databases here as well.
        type_text(&other, cx);
        cx.run_until_parked();
        press("enter", cx);
        let view = tab(&w, cx).read_with(cx, |t, _| t.schemas().cloned().expect("no comparison"));
        wait(&w, cx, |_, cx| view.read(cx).is_ready());
        let (found, error) = view.read_with(cx, |v, _| (v.found(), v.error().map(str::to_string)));
        assert_eq!(error, None);
        assert_eq!(found, ["Changed table dbo.Orders", "OnlyFirst view dbo.Names", "OnlyFirst procedure dbo.GetOrders"]);
        // The two scripts of the table differ in one line.
        view.read_with(cx, |v, _| v.grid().cloned().unwrap()).update(cx, |g, cx| g.choose_row(0, cx));
        wait(&w, cx, |_, cx| view.read(cx).differing_lines() > 0);
        assert_eq!(view.read_with(cx, |v, _| v.differing_lines()), 1);
        view.update_in(cx, |v, window, cx| v.write_script(window, cx));
        wait(&w, cx, |w, _| w.tabs.len() == 3);
        let script = text(&w, cx);
        assert!(
            script.contains(&format!("USE [{other}]"))
                && script.contains("CREATE PROC")
                && script.contains("ALTER TABLE [dbo].[Orders] ALTER COLUMN [Customer]"),
            "{script}"
        );
        // Tabs that are connected would keep the databases in use.
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&other, &w, cx);
        run(&w, &format!("USE {name}"), cx);
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn users_and_roles_are_changed_after_a_question(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        run(&w, "CREATE USER visitor WITHOUT LOGIN; GRANT SELECT ON dbo.Orders TO visitor;", cx);
        click(&w, &name, false, cx);
        cx.dispatch_action(ShowUsers);
        let view = tab(&w, cx).read_with(cx, |t, _| t.access().cloned().expect("no users"));
        let ready = |_: &Workspace, cx: &App| view.read(cx).is_ready();
        wait(&w, cx, ready);
        let roles = |of: &str, cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.find(of).map(|p| p.1.roles));
        let row = view.read_with(cx, |v, _| v.find("visitor").unwrap().0) as u64;
        view.read_with(cx, |v, _| v.grid().cloned().unwrap()).update(cx, |g, cx| g.choose_row(row, cx));
        assert_eq!(view.read_with(cx, |v, _| v.chosen_name().map(str::to_string)).as_deref(), Some("visitor"));
        // Without a yes nothing happens.
        for (key, want) in [("escape", vec![]), ("tab enter", vec!["db_datareader".to_string()])] {
            view.update_in(cx, |v, window, cx| v.press_role("db_datareader", window, cx));
            assert!(dialog(cx));
            press(key, cx);
            wait(&w, cx, ready);
            assert_eq!(roles("visitor", cx), Some(want), "{key}");
        }
        // A new role needs a name, and is chosen once it is there.
        view.update_in(cx, |v, window, cx| v.press_new_role(window, cx));
        assert!(dialog(cx));
        press("enter", cx);
        assert!(dialog(cx), "without a name it asks again");
        type_text("clerks", cx);
        press("enter", cx);
        assert!(dialog(cx), "now it shows the statement");
        press("tab enter", cx);
        wait(&w, cx, |w, cx| ready(w, cx) && view.read(cx).chosen_name() == Some("clerks"));
        view.update_in(cx, |v, window, cx| v.press_remove(window, cx));
        assert!(dialog(cx));
        press("tab enter", cx);
        wait(&w, cx, |w, cx| ready(w, cx) && view.read(cx).find("clerks").is_none());
        // The logins of the server are another tab.
        cx.dispatch_action(ShowLogins);
        let logins = tab(&w, cx).read_with(cx, |t, _| t.access().cloned().unwrap());
        assert!(logins.read_with(cx, |v, _| v.is_server()));
        wait(&w, cx, |_, cx| logins.read(cx).is_ready());
        assert!(logins.read_with(cx, |v, _| v.find("sa").is_some() && v.find("sysadmin").unwrap().1.fixed));
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn a_database_file_becomes_a_script_that_runs(cx: &mut TestAppContext) {
        use crate::dac_view::testing::form;
        let ours = std::path::absolute(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tools/sqlpackage")).unwrap();
        let Some(tool) = meta::dac::find_tool(&ours) else {
            println!("SKIPPED: there is no SqlPackage here");
            return;
        };
        let (name, w, cx) = shop(cx);
        let folder = Folder::new();
        let file = folder.0.join("shop.dacpac");
        let done = |_: &Workspace, cx: &App| form().read(cx).is_done();
        // Its structure goes into a file, and something is taken away.
        click(&w, &name, false, cx);
        cx.dispatch_action(DatabaseFiles);
        assert!(dialog(cx));
        form().update_in(cx, |f, window, cx| f.go(0, file.clone(), tool.clone(), window, cx));
        assert!(cx.update(|_, _| crate::backup::is_running()));
        wait_for(120, &w, cx, done);
        assert!(!dialog(cx) && file.is_file(), "{:?}", form().read_with(cx, |f, _| f.error().map(str::to_string)));
        quiet(&w, cx);
        run(&w, "DROP VIEW dbo.Names; ALTER TABLE dbo.Orders ALTER COLUMN Customer nvarchar(20) NULL;", cx);
        quiet(&w, cx);
        // A name that is taken is no new database.
        click(&w, &name, false, cx);
        cx.dispatch_action(DatabaseFiles);
        form().update_in(cx, |f, window, cx| {
            f.set_name(&name, window, cx);
            f.go(3, file.clone(), tool.clone(), window, cx);
        });
        wait(&w, cx, done);
        assert!(dialog(cx) && form().read_with(cx, |f, _| f.error().unwrap().contains("already")));
        // The script opens in a tab that knows how to run it.
        form().update_in(cx, |f, window, cx| f.go(2, file, tool, window, cx));
        wait_for(120, &w, cx, |w, cx| done(w, cx) && w.tabs.len() == 2 && w.tabs[1].read(cx).status == Status::Ready);
        assert!(tab(&w, cx).read_with(cx, |t, cx| t.sqlcmd && t.text(cx).contains(":setvar")));
        cx.simulate_keystrokes("f5");
        wait(&w, cx, idle);
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Completed), "{:?}", messages(&w, cx));
        // Nobody has to be asked about a script that is not needed any more.
        tab(&w, cx).update(cx, |t, _| t.edited = false);
        w.update_in(cx, |w, window, cx| w.close(1, window, cx));
        wait(&w, cx, |w, _| w.tabs.len() == 1);
        run(&w, "SELECT CONCAT((SELECT COUNT(*) FROM sys.views), ' ', COL_LENGTH('dbo.Orders', 'Customer'))", cx);
        assert_eq!(answer(&w, cx), "1 100", "as it was before");
        drop_shop(&name, &w, cx);
    }

    /// docs/CHECKLIST.md promises what people will see, so that is tried here.
    #[gpui::test]
    fn the_files_of_the_checklist_do_what_it_says(cx: &mut TestAppContext) {
        use crate::import::testing::form;
        let (name, w, cx) = shop(cx);
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/checklist");
        let done = |w: &Workspace, cx: &App| idle(w, cx) && w.tabs[w.active].read(cx).outcome() == Some(Outcome::Completed);
        // Its database under a name of our own, because tests run at the same time.
        let check = format!("{name}_check");
        let start = std::fs::read_to_string(from.join("start.sql")).unwrap().replace("SqlStudioCheck", &check);
        let make = format!("CREATE DATABASE {check};");
        assert!(start.contains(&make), "{start}");
        let start = start.replace(&make, &new_database(&check));
        run(&w, &start, cx);
        let said = messages(&w, cx);
        assert_eq!(said.last(), Some(&format!("Ready: the database {check} has 2 customers and 4 orders.")), "{said:?}");
        quiet(&w, cx);

        w.update_in(cx, |w, window, cx| w.open_file(&from.join("try.sql"), window, cx));
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.title.to_string()), "try.sql");
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).status == Status::Ready);
        assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.database.clone()), check);
        let query = text(&w, cx);
        cx.simulate_keystrokes("f5");
        wait(&w, cx, done);
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| t.row_count(cx)), Some(4));
        let view = results::View::new(tab(&w, cx).read_with(cx, |t, cx| t.first_result(cx).unwrap()));
        let all = results::Area::all(&view).unwrap();
        let notes = results::write_excel(&view, &all, std::io::sink(), &results::Job::default()).unwrap();
        assert_eq!(notes, results::Notes { sheets: 1, numbers_as_text: 1, ..Default::default() });
        known(&w, cx);
        // The name in the second line, where the list sends the caret and the mouse.
        press("ctrl-home down", cx);
        "from dbo.Or".chars().for_each(|_| press("right", cx));
        press("ctrl-k ctrl-i", cx);
        assert!(tab(&w, cx).read_with(cx, |t, cx| t.editor.read(cx).hover_popover().is_some()));
        press("alt-f1", cx);
        wait(&w, cx, done);
        assert_eq!(answer(&w, cx), "Orders");
        press("ctrl-a ctrl-k ctrl-c", cx);
        assert!(text(&w, cx).lines().all(|l| l.starts_with("--")), "{}", text(&w, cx));
        press("ctrl-k ctrl-u", cx);
        assert_eq!(text(&w, cx), query);
        press("ctrl-k ctrl-d", cx);
        assert!(text(&w, cx).contains("\nJOIN dbo.Customers") && text(&w, cx).contains("\nORDER BY"), "{}", text(&w, cx));
        press("ctrl-l", cx);
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).shows_plan());

        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        cx.run_until_parked();
        w.read_with(cx, |w, _| w.explorer.clone()).update(cx, |e, cx| e.click(&check, false, cx));
        w.update_in(cx, |w, window, cx| w.explorer.update(cx, |e, cx| e.import_file(&from.join("cities.csv"), window, cx)));
        wait(&w, cx, |_, cx| form().read(cx).is_ready());
        assert_eq!(form().read_with(cx, |f, cx| (f.table(cx), f.problem(cx))), ("dbo.cities".into(), None));
        assert_eq!(
            form().read_with(cx, |f, cx| f.shown(cx)),
            ["Code nvarchar(50)", "City nvarchar(50)", "Opened date", "Area decimal(18, 2)"]
        );
        press("escape", cx);
        assert!(!dialog(cx));

        // Its last lines take it away again.
        let editor = tab(&w, cx).read_with(cx, |t, _| t.editor.clone());
        editor.update_in(cx, |e, window, cx| e.focus(window, cx));
        press("ctrl-end shift-up shift-up ctrl-k ctrl-u", cx);
        press("f5", cx);
        wait(&w, cx, done);
        run(&w, &format!("SELECT DB_ID(N'{check}')"), cx);
        assert_eq!(answer(&w, cx), "NULL");
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn a_file_is_imported(cx: &mut TestAppContext) {
        use crate::backup::is_running;
        use crate::import::testing::form;
        let (name, w, cx) = shop(cx);
        let folder = Folder::new();
        let ready = |_: &Workspace, cx: &App| form().read(cx).is_ready();
        let go = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let button = cx.debug_bounds("import-go").unwrap().center();
            cx.simulate_click(button, Modifiers::none());
        };
        // A new table, named after the file.
        let file = folder.file("new prices.csv", "Id;Price;From\n1;1,5;03/04/2024\n2;2,25;05/06/2024\n");
        click(&w, &name, false, cx);
        w.update_in(cx, |w, window, cx| w.explorer.update(cx, |e, cx| e.import_file(&file, window, cx)));
        assert!(dialog(cx));
        wait(&w, cx, ready);
        assert_eq!(form().read_with(cx, |f, cx| f.shown(cx)), ["Id int", "Price decimal(18, 2)", "From nvarchar(50)"]);
        form().update_in(cx, |f, window, cx| f.read_dates(flat::DateOrder::Day, window, cx));
        assert_eq!(form().read_with(cx, |f, cx| f.shown(cx))[2], "From date");
        press("enter", cx);
        assert!(dialog(cx), "Enter does not close it");
        wait(&w, cx, ready);
        assert_eq!(form().read_with(cx, |f, cx| f.table(cx)), "dbo.new_prices");
        type_text("Prices", cx);
        assert_eq!(form().read_with(cx, |f, cx| f.table(cx)), "dbo.Prices", "typing replaces the name");
        wait(&w, cx, ready);
        assert_eq!(form().read_with(cx, |f, cx| f.problem(cx)), None);
        go(cx);
        assert!(cx.update(|_, _| is_running()));
        wait(&w, cx, |_, _| !is_running());
        cx.run_until_parked();
        assert!(!dialog(cx), "it is done, so the dialog is gone");
        wait(&w, cx, |w, cx| !w.explorer.read(cx).is_reading());
        run(&w, "SELECT CONCAT(COUNT(*), ' ', SUM(Price), ' ', MONTH(MAX([From]))) FROM dbo.Prices", cx);
        assert_eq!(answer(&w, cx), "2 3.75 6");

        // More rows for it. Its columns are found by name, whatever else is there.
        let file = folder.file("more.csv", "from,ID,Other\n2024-07-01,3,x\nsoon,4,y\n");
        w.update_in(cx, |w, window, cx| w.explorer.update(cx, |e, cx| e.import_file(&file, window, cx)));
        wait(&w, cx, ready);
        assert_eq!(form().read_with(cx, |f, cx| f.shown(cx)).len(), 3, "it would make a table of that name");
        form().update_in(cx, |f, window, cx| f.set_table("[dbo].prices", window, cx));
        wait(&w, cx, ready);
        assert_eq!(form().read_with(cx, |f, cx| f.shown(cx)), ["From date", "Id int"]);
        form().update_in(cx, |f, window, cx| f.set_line(2, "Nowhere", None, window, cx));
        assert!(form().read_with(cx, |f, cx| f.problem(cx)).unwrap().contains("no column Nowhere"));
        form().update_in(cx, |f, window, cx| f.set_line(2, "", None, window, cx));
        assert_eq!(form().read_with(cx, |f, cx| f.problem(cx)), None);
        // What does not fit is said in the dialog, and nothing is added.
        go(cx);
        wait(&w, cx, |_, _| !is_running());
        cx.run_until_parked();
        assert!(dialog(cx));
        let problem = form().read_with(cx, |f, cx| f.problem(cx)).unwrap();
        assert!(problem.contains("Nothing was imported") && problem.contains("Line 3, From: 'soon', this is no date."), "{problem}");
        // What the file lacks is known before anything is sent.
        while dialog(cx) {
            press("escape", cx);
        }
        run(&w, "CREATE TABLE dbo.Strict (Id int NOT NULL, Name nvarchar(9) NOT NULL)", cx);
        let strict = folder.file("strict.csv", "Id,Name\n1,a\n2,\n");
        w.update_in(cx, |w, window, cx| w.explorer.update(cx, |e, cx| e.import_file(&strict, window, cx)));
        wait(&w, cx, ready);
        assert_eq!(form().read_with(cx, |f, cx| f.problem(cx)).unwrap(), "Name needs a value in every row, and 1 row has none.");
        form().update_in(cx, |f, window, cx| f.set_line(1, "", None, window, cx));
        assert_eq!(form().read_with(cx, |f, cx| f.problem(cx)).unwrap(), "Name needs a value, and nothing in the file goes there.");
        // The wrong separator is noticed.
        form().update_in(cx, |f, window, cx| f.separate_by(b'a', window, cx));
        wait(&w, cx, ready);
        assert!(form().read_with(cx, |f, cx| f.problem(cx)).unwrap().contains("another number of values"));
        while dialog(cx) {
            press("escape", cx);
        }
        run(&w, "SELECT COUNT(*) FROM dbo.Prices", cx);
        assert_eq!(answer(&w, cx), "2");
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn a_database_is_backed_up_and_restored(cx: &mut TestAppContext) {
        use crate::backup::{is_running, testing};
        let (name, w, cx) = shop(cx);
        let folder = Folder::new();
        let file = folder.0.join("shop.bak").display().to_string();
        click(&w, &name, false, cx);
        cx.dispatch_action(BackUp);
        wait(&w, cx, |_, cx| !testing::proposed(cx).is_empty());
        let proposed = cx.update(|_, cx| testing::proposed(cx));
        assert!(proposed.contains(&format!("{name}_20")) && proposed.ends_with(".bak"), "{proposed}");
        cx.update(|window, cx| testing::set_backup_file(&file, window, cx));
        cx.run_until_parked();
        let button = cx.debug_bounds("backup-go").unwrap().center();
        cx.simulate_click(button, Modifiers::none());
        assert!(cx.update(|_, _| is_running()));
        // The window does not close over it without a question.
        assert!(!w.update_in(cx, |w, window, cx| w.may_close(window, cx)));
        press("enter", cx);
        wait(&w, cx, |_, _| !is_running());
        assert!(Path::new(&file).is_file());
        assert!(!dialog(cx), "it is done, so the dialog is gone");

        // Back again: under a name that is free, unless somebody wants another.
        click(&w, &name, false, cx);
        cx.dispatch_action(RestoreBackup);
        assert!(dialog(cx));
        type_text(&file, cx);
        press("enter", cx);
        wait(&w, cx, |_, cx| testing::restore_state(cx).2);
        assert!(dialog(cx), "Enter reads the file and does not close the dialog");
        assert_eq!(cx.update(|_, cx| testing::restore_state(cx)), (1, format!("{name}_restored"), true));
        // The name of one that is there is not enough by itself.
        cx.update(|window, cx| testing::set_name(&name, false, window, cx));
        cx.run_until_parked();
        assert!(!cx.update(|_, cx| testing::restore_state(cx)).2);
        cx.update(|window, cx| testing::set_name(&format!("{name}_copy"), false, window, cx));
        wait(&w, cx, |_, cx| testing::restore_state(cx).2);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("restore-go").unwrap().center();
        cx.simulate_click(button, Modifiers::none());
        wait(&w, cx, |_, _| !is_running());
        // It shows in the tree, and has the rows.
        wait(&w, cx, |w, cx| w.explorer.read(cx).shown_rows().contains(&format!("  {name}_copy")));
        run(&w, &format!("SELECT COUNT(*) FROM {name}_copy.dbo.Orders"), cx);
        assert_eq!(answer(&w, cx), "2");

        // Replacing asks once more, and only a yes does it.
        run(&w, &format!("DELETE {name}_copy.dbo.Orders WHERE Id > 0"), cx);
        for (keys, rows) in [("enter", "0"), ("tab enter", "2")] {
            click(&w, &name, false, cx);
            cx.dispatch_action(RestoreBackup);
            assert!(dialog(cx));
            type_text(&file, cx);
            press("enter", cx);
            wait(&w, cx, |_, cx| testing::restore_state(cx).2);
            cx.update(|window, cx| testing::set_name(&format!("{name}_copy"), true, window, cx));
            wait(&w, cx, |_, cx| testing::restore_state(cx).2);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let button = cx.debug_bounds("restore-go").unwrap().center();
            cx.simulate_click(button, Modifiers::none());
            cx.run_until_parked();
            assert!(!cx.update(|_, _| is_running()), "not before the answer");
            press(keys, cx);
            wait(&w, cx, |_, _| !is_running());
            while dialog(cx) {
                press("escape", cx);
            }
            run(&w, &format!("SELECT COUNT(*) FROM {name}_copy.dbo.Orders"), cx);
            assert_eq!(answer(&w, cx), rows, "after {keys}");
        }
        run(&w, &format!("USE master; DROP DATABASE {name}_copy"), cx);
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn the_plan_of_a_running_query_is_watched(cx: &mut TestAppContext) {
        use crate::plan_view::Moment;
        let (w, cx) = open("", false, cx);
        let moment = |w: &Workspace, cx: &App| w.tabs[0].read(cx).plan_view().map(|v| v.read(cx).moment());
        cx.dispatch_action(LivePlan);
        // A quick query is over before anybody looks.
        run(&w, "SELECT 1 AS a", cx);
        assert_eq!(w.read_with(cx, moment), None);
        let slow = "SELECT COUNT_BIG(*) FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c";
        let t = tab(&w, cx);
        if t.read_with(cx, |t, _| t.info.as_ref().unwrap().version.unwrap().0) < 15 {
            // It only counts together with the actual plan, and says so.
            let said = Rc::new(std::cell::RefCell::new(vec![]));
            let s = said.clone();
            let _heard = cx.update(|_, cx| {
                cx.subscribe(&t, move |_, e: &TabEvent, _| {
                    if let TabEvent::Notice { text, .. } = e {
                        s.borrow_mut().push(text.clone());
                    }
                })
            });
            run(&w, "SELECT 1 AS a", cx);
            assert!(said.borrow().len() == 1 && said.borrow()[0].contains("Ctrl+M"), "{:?}", said.borrow());
            cx.dispatch_action(ActualPlan);
        }
        start_running(&w, slow, cx);
        wait(&w, cx, |w, cx| moment(w, cx) == Some(Moment::Running));
        assert!(t.read_with(cx, |t, _| t.shows_plan()), "it is brought to the front");
        let view = t.read_with(cx, |t, _| t.plan_view().cloned().unwrap());
        let rows = |cx: &VisualTestContext| view.read_with(cx, |v, _| v.rows_so_far());
        let first = rows(cx);
        // What is chosen stays chosen while the counts go on.
        view.update(cx, |v, cx| v.choose(1, cx));
        wait(&w, cx, |w, cx| w.tabs[0].read(cx).plan_view().unwrap().read(cx).rows_so_far() > first);
        assert_eq!(t.read_with(cx, |t, _| t.plan_view().cloned().unwrap()), view, "it is the same picture");
        assert_eq!(view.read_with(cx, |v, _| v.selected()), Some(1));

        // Somebody else can see it as well.
        cx.simulate_keystrokes("ctrl-alt-a");
        wait(&w, cx, |w, cx| !w.tabs[1].read(cx).activity().unwrap().read(cx).is_reading());
        let activity = tab(&w, cx).read_with(cx, |t, _| t.activity().cloned().unwrap());
        let number = t.read_with(cx, |t, _| t.info.as_ref().unwrap().number);
        click_on_id(&activity, number, cx);
        wait(&w, cx, |w, cx| !w.tabs[1].read(cx).activity().unwrap().read(cx).shown_sql(cx).0.is_empty());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("open-plan").unwrap().center();
        cx.simulate_click(button, Modifiers::none());
        wait(&w, cx, |w, cx| w.tabs.len() == 3 && w.tabs[2].read(cx).plan_view().is_some());
        assert_eq!(tab(&w, cx).read_with(cx, |t, cx| t.plan_view().unwrap().read(cx).moment()), Moment::LastLook);

        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        cx.simulate_keystrokes("shift-escape");
        wait(&w, cx, idle);
        assert_eq!(w.read_with(cx, moment), Some(Moment::LastLook), "it says that this is not the end");
    }

    #[gpui::test]
    fn the_slowest_queries_and_their_plans_are_shown(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        let on = "ALTER DATABASE CURRENT SET QUERY_STORE = ON (OPERATION_MODE = READ_WRITE, QUERY_CAPTURE_MODE = ALL)";
        let find = "SELECT Customer AS found FROM dbo.Orders WHERE Customer = N'One'";
        let index = "CREATE INDEX IX_Customer ON dbo.Orders (Customer)";
        for sql in [on, find, find, index, find, "EXEC sys.sp_query_store_flush_db"] {
            run(&w, sql, cx);
            assert_eq!(tab(&w, cx).read_with(cx, |t, _| t.outcome()), Some(Outcome::Completed), "{:?}", messages(&w, cx));
        }
        click(&w, &name, false, cx);
        cx.dispatch_action(TopQueries);
        let store = tab(&w, cx).read_with(cx, |t, _| t.store().cloned().expect("no list of queries"));
        let ready = |w: &Workspace, cx: &App| w.tabs[1].read(cx).store().is_some_and(|s| !s.read(cx).is_reading());
        wait(&w, cx, ready);
        let at = store.read_with(cx, |s, _| s.queries().iter().position(|q| q.text.contains("found")).expect("the query is there"));
        assert_eq!(store.read_with(cx, |s, _| s.queries()[at].plans), 2);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let area = cx.debug_bounds("grid-cells").unwrap().origin;
        cx.simulate_click(area + point(px(60.0), px(26.0 + 22.0 * at as f32 + 11.0)), Modifiers::none());
        wait(&w, cx, |w, cx| w.tabs[1].read(cx).store().unwrap().read(cx).shown_sql(cx).contains("found"));
        // F5 reads again and keeps the choice.
        cx.simulate_keystrokes("f5");
        wait(&w, cx, ready);
        assert!(store.read_with(cx, |s, cx| s.grid().unwrap().read(cx).chosen()).is_some());

        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("store-plans").unwrap().center();
        cx.simulate_click(button, Modifiers::none());
        wait(&w, cx, |w, cx| w.tabs.len() == 3 && w.tabs[2].read(cx).plan_view().is_some());
        let view = tab(&w, cx).read_with(cx, |t, _| t.plan_view().cloned().unwrap());
        let (other, d) = view.read_with(cx, |v, _| v.compared()).unwrap();
        assert!(other.starts_with("Plan ") && other.contains(" ms on average, "), "{other}");
        let both = [d.only_first, d.only_second].concat().join(" | ");
        assert!(both.contains("Index Seek on dbo.Orders.IX_Customer") && both.contains("Clustered Index Scan on dbo.Orders."), "{both}");

        // A plan from a file beside them.
        let folder = Folder::new();
        let plan = include_str!("../../plan/tests/plans/key_lookup_plan.sqlplan");
        let file = folder.file("other.sqlplan", plan);
        tab(&w, cx).update(cx, |t, cx| t.compare_with(&file, cx));
        wait(&w, cx, |w, cx| w.tabs[2].read(cx).plan_view().unwrap().read(cx).len() == 3);
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    /// Clicks on a session wherever sorting has put it.
    fn click_on_id(view: &Entity<crate::activity::ActivityView>, id: i32, cx: &mut VisualTestContext) {
        let row = view.read_with(cx, |a, cx| {
            let v = a.grid().unwrap().read(cx).view().clone();
            (0..v.rows()).find(|r| a.shown()[v.row(*r) as usize].id == id).unwrap()
        });
        let area = cx.debug_bounds("grid-cells").unwrap();
        // Other tests run at the same time, and their sessions can fill the list.
        cx.simulate_event(ScrollEvent {
            position: area.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-22.0 * row as f32))),
            ..Default::default()
        });
        let y = 22.0 * row as f32 - view.read_with(cx, |a, cx| a.grid().unwrap().read(cx).scrolled());
        cx.simulate_click(area.origin + point(px(60.0), px(26.0 + y + 11.0)), Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn typing_draws_only_what_changes(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1 AS a", true, cx);
        wait(&w, cx, idle);
        quiet(&w, cx);
        let drawn = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            w.read_with(cx, |w, cx| (w.explorer.read(cx).drawn, w.tabs[w.active].read(cx).grid_drawn(cx)))
        };
        let start = drawn(cx);
        assert!(start.0 > 0 && start.1 > 0, "{start:?}");
        press("ctrl-end", cx);
        let start = drawn(cx);
        type_text(" b, c", cx);
        assert_eq!(text(&w, cx), "SELECT 1 AS a b, c");
        assert_eq!(drawn(cx), start, "neither the tree nor the rows");
        // The search box is a part of the tree: its text and its caret show.
        press("ctrl-shift-o", cx);
        let before = drawn(cx);
        type_text("ab", cx);
        let typed = drawn(cx);
        assert!(typed.0 >= before.0 + 2 && typed.1 == before.1, "{before:?} {typed:?}");
        press("left", cx);
        assert!(drawn(cx).0 > typed.0, "the caret moved");
        // The same for the search above the rows.
        press("f6", cx);
        let area = cx.debug_bounds("grid-cells").unwrap().center();
        cx.simulate_click(area, Modifiers::none());
        press("ctrl-f", cx);
        let before = drawn(cx);
        type_text("1", cx);
        let typed = drawn(cx);
        assert!(typed.1 > before.1 && typed.0 == before.0, "{before:?} {typed:?}");
        press("left", cx);
        assert!(drawn(cx).1 > typed.1, "the caret moved");
    }

    #[gpui::test]
    fn a_name_can_be_dragged_into_the_editor(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        set_text(&w, "SELECT * FROM ", cx);
        let rows = tree(&w, cx);
        let at = rows.iter().position(|r| *r == format!("  {name}")).unwrap_or_else(|| panic!("no {name} in {rows:#?}"));
        let list = cx.debug_bounds("explorer-list").unwrap();
        let from = point(list.origin.x + px(80.0), list.origin.y + px((at as f32 + 0.5) * crate::explorer::ROW));
        let to = cx.debug_bounds("editor").unwrap().center();
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(from + point(px(30.0), px(0.0)), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(text(&w, cx), format!("SELECT * FROM [{name}]"));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn many_objects_are_scripted_from_the_dialog(cx: &mut TestAppContext) {
        let (name, w, cx) = shop(cx);
        click(&w, &name, true, cx);
        cx.dispatch_action(GenerateScripts);
        assert!(dialog(cx));
        // Switches the first box off and on again, and does not close the dialog.
        press("enter enter", cx);
        assert!(dialog(cx));
        let button = cx.debug_bounds("to-tab").unwrap().center();
        cx.simulate_click(button, Modifiers::none());
        wait(&w, cx, |w, _| w.tabs.len() == 2);
        let got = text(&w, cx);
        let at = |t: &str| got.find(t).unwrap_or_else(|| panic!("{t} is not in {got}"));
        assert!(at("CREATE TABLE [dbo].[Orders]") < at("CREATE VIEW dbo.Names") && at("CREATE VIEW") < at("CREATE PROC dbo.GetOrders"));
        assert!(!dialog(cx));
        w.update_in(cx, |w, window, cx| w.activate(0, window, cx));
        drop_shop(&name, &w, cx);
    }

    #[gpui::test]
    fn the_panel_can_be_hidden(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT 1", false, cx);
        cx.simulate_keystrokes("f8");
        assert!(!cx.update(|_, cx| Shared::settings(cx).object_explorer));
        cx.simulate_keystrokes("f5");
        wait(&w, cx, idle);
        cx.simulate_keystrokes("ctrl-shift-o");
        assert!(cx.update(|_, cx| Shared::settings(cx).object_explorer), "searching shows it again");
    }

    /// Needs the database of `cargo xtask seed`, so it does
    /// nothing elsewhere. The times are those of a debug build.
    #[gpui::test]
    fn fifty_thousand_objects_do_not_stop_the_window(cx: &mut TestAppContext) {
        let (w, cx) = open("SELECT DB_ID('SqlStudioMany')", true, cx);
        wait(&w, cx, idle);
        if answer(&w, cx) == "NULL" {
            return;
        }
        run(&w, "USE SqlStudioMany", cx);
        // Reading all of it is slow without optimization, and other tests want
        // the server at the same time. How long it really takes is measured in
        // `meta`; here only the window counts.
        let start = Instant::now();
        wait_for(90, &w, cx, |w, cx| !w.explorer.read(cx).is_reading());
        println!("read in {:?}", start.elapsed());
        click(&w, "SqlStudioMany", true, cx);
        let explorer = w.read_with(cx, |w, _| w.explorer.clone());
        let start = Instant::now();
        explorer.update(cx, |e, cx| e.click("Tables", true, cx));
        let opened = start.elapsed();
        assert!(tree(&w, cx).len() > 30_000);
        let start = Instant::now();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let drawn = start.elapsed();
        println!("30,000 tables: opened in {opened:?}, drawn in {drawn:?}");
        assert!(opened + drawn < Duration::from_millis(500), "{opened:?} {drawn:?}");
    }
}
