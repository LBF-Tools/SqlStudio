//! Who may do what, on a server or in a database. Each change shows its statement
//! and runs after a yes.

use crate::ask::ask;
use crate::grid::{Grid, GridEvent, grouped};
use crate::picker::{self, Item};
use crate::prompt::{self, Field};
use crate::shared::kept;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, resizable::resizable_panel, resizable::v_resizable};
use gpui_kit::*;
use meta::access::{AccessChange, Give, Permission, Principal, Securable, permission_rows, principal_rows};
use meta::{Kind, Server};
use session::Engine;
use std::rc::Rc;
use std::sync::Arc;

pub enum AccessEvent {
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

pub struct AccessView {
    engine: Rc<Engine>,
    server: Arc<Server>,
    /// `None` for the logins of the server.
    database: Option<String>,
    production: bool,
    reading: bool,
    error: Option<String>,
    all: Vec<Principal>,
    grid: Option<Entity<Grid>>,
    chosen: Option<Principal>,
    /// Counts questions about one of them, so that an old answer is not used.
    asked: u64,
    given: Vec<Permission>,
    given_grid: Option<Entity<Grid>>,
    /// Who is to be chosen once the list was read again.
    next: Option<String>,
    changing: bool,
    focus: FocusHandle,
    events: Vec<Subscription>,
}

impl EventEmitter<AccessEvent> for AccessView {}

impl AccessView {
    pub fn new(
        engine: Rc<Engine>,
        server: Arc<Server>,
        database: Option<String>,
        production: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut v = Self {
            engine,
            server,
            database,
            production,
            reading: false,
            error: None,
            all: vec![],
            grid: None,
            chosen: None,
            asked: 0,
            given: vec![],
            given_grid: None,
            next: None,
            changing: false,
            focus: cx.focus_handle(),
            events: vec![],
        };
        v.read(window, cx);
        v
    }

    pub fn is_server(&self) -> bool {
        self.database.is_none()
    }

    pub fn status(&self) -> String {
        if self.error.is_some() {
            return "Who may do what could not be read".into();
        }
        if self.changing {
            return "Changing...".into();
        }
        let roles = self.all.iter().filter(|p| p.is_role).count();
        let people = self.all.len() - roles;
        format!(
            "{} {}, {} roles. F5 reads again",
            grouped(people as u64),
            if self.is_server() { "logins" } else { "users" },
            grouped(roles as u64)
        )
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
        let (server, database) = (self.server.clone(), self.database.clone());
        let work = self.engine.spawn(async move { server.principals(database.as_deref()).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                v.reading = false;
                match done {
                    Ok(all) => {
                        v.error = None;
                        v.fill(all, window, cx);
                    }
                    Err(e) => v.error = Some(e.to_string()),
                }
                cx.emit(AccessEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.emit(AccessEvent::Changed);
        cx.notify();
    }

    fn fill(&mut self, all: Vec<Principal>, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.all, all);
        let set = principal_rows(&self.all, self.is_server());
        let next = self.next.take().and_then(|n| self.all.iter().position(|p| p.name == n));
        if let Some(g) = &self.grid {
            let new = &self.all;
            let same = |r: u64| {
                let id = old.get(usize::try_from(r).ok()?)?.id;
                new.iter().position(|p| p.id == id).map(|i| i as u64)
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
        if let (Some(i), Some(g)) = (next, self.grid.clone()) {
            g.update(cx, |g, cx| g.go_to(i as u64, cx));
        }
        self.choose(true, window, cx);
    }

    fn pass_on(&self, e: &GridEvent, cx: &mut Context<Self>) {
        match e {
            GridEvent::Failed(text) => cx.emit(AccessEvent::Notice { text: text.clone(), error: true }),
            GridEvent::Note(text) => cx.emit(AccessEvent::Notice { text: text.clone(), error: false }),
            GridEvent::Open { title, text } => cx.emit(AccessEvent::Value { title: title.clone(), text: text.clone() }),
            GridEvent::Edited => {}
            GridEvent::Moved | GridEvent::Changed => {
                cx.emit(AccessEvent::Changed);
                cx.notify();
            }
        }
    }

    fn choose(&mut self, again: bool, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.grid.as_ref().and_then(|g| g.read(cx).chosen()).and_then(|r| usize::try_from(r).ok());
        let now = row.and_then(|r| self.all.get(r)).cloned();
        let same = now.as_ref().map(|p| p.id) == self.chosen.as_ref().map(|p| p.id);
        self.chosen = now;
        cx.notify();
        if same && !again {
            return;
        }
        if !same {
            (self.given, self.given_grid) = (vec![], None);
        }
        self.asked += 1;
        let Some(id) = self.chosen.as_ref().map(|p| p.id) else { return };
        let (server, database, number) = (self.server.clone(), self.database.clone(), self.asked);
        let work = self.engine.spawn(async move { server.permissions(database.as_deref(), id).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                if v.asked != number {
                    return;
                }
                match done {
                    Ok(given) => {
                        let set = permission_rows(&given);
                        v.given = given;
                        let grid = cx.new(|cx| Grid::new(set, cx));
                        v.events.truncate(1);
                        v.events.push(cx.subscribe_in(&grid, window, |v, _, e: &GridEvent, _, cx| v.pass_on(e, cx)));
                        v.given_grid = Some(grid);
                    }
                    Err(e) => cx.emit(AccessEvent::Notice { text: format!("The permissions could not be read: {e}"), error: true }),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Changing ------------------------------------------------------------------

    /// Shows a statement, and runs it after a yes.
    fn propose(&mut self, title: String, change: AccessChange, why: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut place = self.server.options().server.clone();
        if let Some(d) = &self.database {
            place = format!("{d} on {place}");
        }
        let mut lines = vec![if self.production { format!("PRODUCTION: {place}") } else { place }];
        if !why.is_empty() {
            lines.push(why.into());
        }
        lines.push(change.shown());
        let me = cx.entity().downgrade();
        ask(title, lines, "Run it", window, cx, move |window, cx| {
            let _ = me.update(cx, |v, cx| v.run(change.clone(), window, cx));
        });
    }

    fn run(&mut self, change: AccessChange, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.changing, true) {
            return;
        }
        self.next = match &change {
            AccessChange::NewUser { name, .. } | AccessChange::NewRole { name, .. } | AccessChange::NewLogin { name, .. } => {
                Some(name.clone())
            }
            _ => None,
        };
        let (server, database, sent) = (self.server.clone(), self.database.clone(), change.clone());
        let work = self.engine.spawn(async move { server.change_access(database.as_deref(), &sent).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                v.changing = false;
                match done {
                    Ok(()) => v.read(window, cx),
                    Err(e) => cx.emit(AccessEvent::Notice { text: format!("Nothing was changed: {e}"), error: true }),
                }
                cx.emit(AccessEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.emit(AccessEvent::Changed);
        cx.notify();
    }

    /// The logins that have no user here yet, or a user without one.
    fn new_user(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let taken: Vec<String> = self.all.iter().map(|p| p.login.to_lowercase()).collect();
        self.with_logins(window, cx, move |v, logins, window, cx| {
            let mut items: Vec<Item<Option<String>>> = logins
                .into_iter()
                .filter(|l| !taken.contains(&l.name.to_lowercase()))
                .map(|l| Item { label: l.name.clone().into(), detail: l.kind.into(), value: Some(l.name) })
                .collect();
            items.push(Item { label: "Without a login...".into(), detail: "for programs that change to it".into(), value: None });
            let me = cx.entity().downgrade();
            let _ = v;
            let choose = move |login: Option<String>, window: &mut Window, cx: &mut App| {
                let _ = me.update(cx, |v, cx| match login {
                    Some(l) => {
                        // Nobody wants the computer in front of every name.
                        v.propose(
                            format!("New user {l}?"),
                            AccessChange::NewUser { name: l.clone(), login: Some(l) },
                            "It may connect to this database, and nothing more until it gets a role or a permission.",
                            window,
                            cx,
                        );
                    }
                    None => v.ask_name("New user", "Name of the user", window, cx, |name| AccessChange::NewUser { name, login: None }),
                });
            };
            picker::open("A user for which login?", items, None, choose, window, cx);
        });
    }

    fn with_logins(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Vec<Principal>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let server = self.server.clone();
        let work = self.engine.spawn(async move { server.principals(None).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| match done {
                Ok(all) => then(v, all.into_iter().filter(|p| !p.is_role).collect(), window, cx),
                Err(e) => cx.emit(AccessEvent::Notice { text: format!("The logins could not be read: {e}"), error: true }),
            });
        })
        .detach();
    }

    fn ask_name(
        &self,
        title: &'static str,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl Fn(String) -> AccessChange + 'static,
    ) {
        let me = cx.entity().downgrade();
        let field = Field { label, hint: "", masked: false };
        prompt::open(title, vec![field], "", "Next", window, cx, move |answers, window, cx| {
            let name = answers[0].trim().to_string();
            if name.is_empty() {
                return Err("It needs a name.".into());
            }
            let change = change(name.clone());
            let _ = me.update(cx, |v, cx| v.propose(format!("{title} {name}?"), change, "", window, cx));
            Ok(())
        });
    }

    fn new_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let fields = vec![
            Field { label: "Name", hint: r"app, or DOMAIN\name for one of Windows", masked: false },
            Field { label: "Password", hint: "Empty for one of Windows", masked: true },
            Field { label: "Password again", hint: "", masked: true },
        ];
        let note = "The server decides whether a password is good enough. It is sent once and kept nowhere.";
        prompt::open("New login", fields, note, "Next", window, cx, move |a, window, cx| {
            let name = a[0].trim().to_string();
            if name.is_empty() {
                return Err("It needs a name.".into());
            }
            if a[1] != a[2] {
                return Err("The passwords are not the same.".into());
            }
            if a[1].is_empty() && !name.contains('\\') {
                return Err("A login without a password is one of Windows, and its name begins with a computer or a domain.".into());
            }
            let password = (!a[1].is_empty()).then(|| a[1].clone());
            let change = AccessChange::NewLogin { name: name.clone(), password };
            let _ = me.update(cx, |v, cx| v.propose(format!("New login {name}?"), change, "", window, cx));
            Ok(())
        });
    }

    fn new_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(login) = self.chosen.as_ref().map(|p| p.name.clone()) else { return };
        let me = cx.entity().downgrade();
        let field = |label| Field { label, hint: "", masked: true };
        let note = "Programs that sign in with the old one cannot connect any more.";
        prompt::open(
            format!("New password for {login}"),
            vec![field("Password"), field("Password again")],
            note,
            "Next",
            window,
            cx,
            move |a, window, cx| {
                if a[0].is_empty() || a[0] != a[1] {
                    return Err(if a[0].is_empty() { "It needs a password." } else { "The passwords are not the same." }.into());
                }
                let change = AccessChange::Password { login: login.clone(), password: a[0].clone() };
                let _ = me.update(cx, |v, cx| v.propose(format!("Change the password of {login}?"), change, note, window, cx));
                Ok(())
            },
        );
    }

    fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(user) = self.chosen.as_ref().map(|p| p.name.clone()) else { return };
        self.with_logins(window, cx, move |_, mut logins, window, cx| {
            // The one with the same name is nearly always right.
            logins.sort_by_key(|l| !l.name.eq_ignore_ascii_case(&user));
            let items = logins.into_iter().map(|l| Item { label: l.name.clone().into(), detail: l.kind.into(), value: l.name }).collect();
            let me = cx.entity().downgrade();
            let choose = move |login: String, window: &mut Window, cx: &mut App| {
                let change = AccessChange::Reconnect { user: user.clone(), login };
                let _ = me.update(cx, |v, cx| v.propose(format!("Connect {user} to a login?"), change, "", window, cx));
            };
            picker::open("Which login is it for?", items, None, choose, window, cx);
        });
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.chosen.clone() else { return };
        let why = if p.is_role {
            "Its members lose what they may do because of it. The server refuses while it has any."
        } else if self.is_server() {
            "Nobody can connect with it any more. Its users stay in their databases, without a login."
        } else {
            "It loses everything it may do here. The login stays."
        };
        let title = format!("Remove {}?", p.name);
        let change = AccessChange::Remove { principal: p, server: self.is_server() };
        self.propose(title, change, why, window, cx);
    }

    fn toggle_role(&mut self, role: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.chosen.clone() else { return };
        let add = !p.roles.contains(&role);
        let title = if add { format!("Add {} to {role}?", p.name) } else { format!("Take {} out of {role}?", p.name) };
        let why = match role.as_str() {
            "sysadmin" if add => "Members of this role may do everything on the server.",
            "db_owner" if add => "Members of this role may do everything in this database, and remove it.",
            _ => "",
        };
        self.propose(title, AccessChange::Member { role, name: p.name, add, server: self.is_server() }, why, window, cx);
    }

    /// First on what, then which permission.
    fn give(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (server, database) = (self.server.clone(), self.database.clone());
        let work = self.engine.spawn(async move {
            let mut all = vec![];
            match &database {
                Some(d) => {
                    all.push(("Everything in this database".to_string(), "database", Securable::All));
                    all.extend(server.schema_names(d).await?.into_iter().map(|s| (s.clone(), "schema", Securable::Schema(s))));
                    let c = server.names(d, None).await?;
                    let fits = |k: Kind| {
                        matches!(
                            k,
                            Kind::Table
                                | Kind::View
                                | Kind::Procedure
                                | Kind::ScalarFunction
                                | Kind::TableFunction
                                | Kind::Sequence
                                | Kind::Synonym
                        )
                    };
                    let objects = c.objects().iter().filter(|o| fits(o.kind));
                    all.extend(
                        objects.map(|o| (o.title(), o.kind.name(), Securable::Object(o.schema.to_string(), o.name.to_string(), None))),
                    );
                }
                None => {
                    all.push(("The whole server".to_string(), "server", Securable::All));
                    let logins = server.principals(None).await?.into_iter().filter(|p| !p.is_role);
                    all.extend(logins.map(|l| (l.name.clone(), "login", Securable::Login(l.name))));
                }
            }
            Ok::<_, tds::Error>(all)
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |_, window, cx| {
                let all = match done {
                    Ok(a) => a,
                    Err(e) => return cx.emit(AccessEvent::Notice { text: format!("The objects could not be read: {e}"), error: true }),
                };
                let items = all.into_iter().map(|(label, kind, on)| Item { label: label.into(), detail: kind.into(), value: on }).collect();
                let me = cx.entity().downgrade();
                let choose = move |on: Securable, window: &mut Window, cx: &mut App| {
                    let _ = me.update(cx, |v, cx| v.give_on(on, window, cx));
                };
                picker::open("A permission on what?", items, None, choose, window, cx);
            });
        })
        .detach();
    }

    fn give_on(&mut self, on: Securable, window: &mut Window, cx: &mut Context<Self>) {
        let (server, database, what) = (self.server.clone(), self.database.clone(), on.clone());
        let work = self.engine.spawn(async move { server.permission_names(database.as_deref(), &what).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                let (Ok(names), Some(to)) = (done, v.chosen.as_ref().map(|p| p.name.clone())) else { return };
                // Those that are needed every day come first.
                const USUAL: [&str; 6] = ["SELECT", "INSERT", "UPDATE", "DELETE", "EXECUTE", "VIEW DEFINITION"];
                let mut names = names;
                names.sort_by_key(|n| USUAL.iter().position(|u| u == n).unwrap_or(USUAL.len()));
                let mut items: Vec<Item<(Give, String)>> = vec![];
                for (give, word) in [(Give::Grant, "Grant"), (Give::Deny, "Deny")] {
                    let about = if give == Give::Deny { "also what a role allows" } else { "" };
                    items.extend(names.iter().map(|n| Item {
                        label: format!("{word} {n}").into(),
                        detail: about.into(),
                        value: (give, n.clone()),
                    }));
                }
                let me = cx.entity().downgrade();
                let choose = move |(give, name): (Give, String), window: &mut Window, cx: &mut App| {
                    let word = if give == Give::Deny { "Deny" } else { "Grant" };
                    let title = format!("{word} {name} on {} to {to}?", on.title());
                    let change = AccessChange::Permission { give, name, on: on.clone(), to: to.clone(), with_grant: false };
                    let why = if give == Give::Deny { "A denial wins over everything that a role allows." } else { "" };
                    let _ = me.update(cx, |v, cx| v.propose(title, change, why, window, cx));
                };
                picker::open("Which permission?", items, None, choose, window, cx);
            });
        })
        .detach();
    }

    fn chosen_permission(&self, cx: &App) -> Option<Permission> {
        let row = self.given_grid.as_ref()?.read(cx).chosen()?;
        self.given.get(usize::try_from(row).ok()?).cloned()
    }

    fn take_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(p), Some(to)) = (self.chosen_permission(cx), self.chosen.as_ref().map(|p| p.name.clone())) else { return };
        let title = format!("Take back {} on {} from {to}?", p.name, p.on.title());
        let with_grant = p.state == "GRANT_WITH_GRANT_OPTION";
        self.propose(title, AccessChange::Permission { give: Give::Revoke, name: p.name, on: p.on, to, with_grant }, "", window, cx);
    }

    // ---- Drawing -------------------------------------------------------------------

    fn about(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let line = |t: String| div().flex_none().px_3().py_1().text_sm().text_color(muted).child(t);
        let Some(p) = &self.chosen else {
            return line("Choose somebody to see their roles and permissions.".into()).into_any_element();
        };
        let busy = self.changing || self.reading;
        let button = |id: &'static str, label: &'static str| {
            Button::new(id)
                .icon(Icon::new(match id {
                    "access-password" => IconName::KeyRound,
                    "access-reconnect" => IconName::Link,
                    "access-remove" | "access-back" => IconName::Close,
                    "access-give" => IconName::ShieldCheck,
                    "access-read" => IconName::RefreshCw,
                    "access-enable" => IconName::CircleCheck,
                    _ => IconName::Plus,
                }))
                .label(label)
                .small()
                .ghost()
                .disabled(busy)
        };
        let mut actions: Vec<Button> = vec![];
        if self.is_server() && !p.is_role && !p.fixed {
            if p.kind == "SQL login" {
                actions.push(button("access-password", "Password...").on_click(cx.listener(|v, _, window, cx| v.new_password(window, cx))));
            }
            let (name, on) = (p.name.clone(), p.disabled);
            actions.push(button("access-enable", if on { "Enable..." } else { "Disable..." }).on_click(cx.listener(
                move |v, _, window, cx| {
                    let title = format!("{} {name}?", if on { "Enable" } else { "Disable" });
                    let why = if on { "" } else { "Nobody can connect with it then. Who is connected stays connected." };
                    v.propose(title, AccessChange::Enable { login: name.clone(), on }, why, window, cx);
                },
            )));
        }
        if p.orphan {
            actions.push(
                button("access-reconnect", "Connect to a login...").on_click(cx.listener(|v, _, window, cx| v.reconnect(window, cx))),
            );
        }
        if !p.fixed {
            actions.push(button("access-remove", "Remove...").on_click(cx.listener(|v, _, window, cx| v.remove(window, cx))));
        }
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .child(div().flex_1().min_w_0().px_1().truncate().text_sm().font_weight(FontWeight::SEMIBOLD).child(p.name.clone()))
            .children(actions);
        // `public` has everybody, and nobody can be taken out of it.
        let roles = self.all.iter().filter(|r| r.is_role && r.name != "public" && r.name != p.name && r.kind != "application role");
        let everything = p.name == "dbo" || p.name == "sa";
        let roles = roles.enumerate().map(|(i, r)| {
            let on = p.roles.contains(&r.name);
            let (name, b) = (r.name.clone(), Button::new(("role", i)).label(r.name.clone()).small().aria_selected(on).disabled(busy));
            let b = if on { b.secondary() } else { b.ghost() };
            b.on_click(cx.listener(move |v, _, window, cx| v.toggle_role(name.clone(), window, cx)))
        });
        let roles: Vec<Button> = if everything || p.name == "public" { vec![] } else { roles.collect() };
        let give = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .child(div().flex_1().px_1().text_sm().text_color(muted).child(if everything {
                "It may do everything."
            } else if self.given.is_empty() {
                "Nothing was given to it by name. What its roles allow is not listed here."
            } else {
                "Given by name. What its roles allow is not listed here."
            }))
            .child(button("access-give", "Grant or deny...").on_click(cx.listener(|v, _, window, cx| v.give(window, cx))))
            .child({
                let fits = self.chosen_permission(cx).is_some_and(|p| !matches!(p.on, Securable::Other(_)));
                button("access-back", "Take back...")
                    .disabled(busy || !fits)
                    .on_click(cx.listener(|v, _, window, cx| v.take_back(window, cx)))
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .children((!roles.is_empty()).then(|| {
                div()
                    .id("roles")
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .max_h(px(96.0))
                    .overflow_y_scroll()
                    .border_b_1()
                    .border_color(border)
                    .child(div().px_1().text_sm().text_color(muted).child("Roles"))
                    .children(roles)
            }))
            .child(give)
            .children(self.given_grid.as_ref().filter(|_| !self.given.is_empty()).map(|g| div().flex_1().min_h_0().child(kept(g, window))))
            .into_any_element()
    }

    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        !self.reading && !self.changing && self.grid.is_some()
    }
    #[cfg(test)]
    pub fn find(&self, name: &str) -> Option<(usize, Principal)> {
        self.all.iter().enumerate().find(|p| p.1.name == name).map(|(i, p)| (i, p.clone()))
    }
    #[cfg(test)]
    pub fn grid(&self) -> Option<&Entity<Grid>> {
        self.grid.as_ref()
    }
    #[cfg(test)]
    pub fn chosen_name(&self) -> Option<&str> {
        self.chosen.as_ref().map(|p| p.name.as_str())
    }
    #[cfg(test)]
    pub fn press_role(&mut self, role: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_role(role.into(), window, cx);
    }
    #[cfg(test)]
    pub fn press_new_role(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.is_server();
        self.ask_name("New role", "Name of the role", window, cx, move |name| AccessChange::NewRole { name, server });
    }
    #[cfg(test)]
    pub fn press_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remove(window, cx);
    }
}

impl Render for AccessView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border, danger) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger);
        let line = |t: String, color| div().flex_none().px_3().py_1().text_sm().text_color(color).child(t);
        let (server, busy) = (self.is_server(), self.changing || self.reading);
        let title = if server {
            "Logins and server roles".to_string()
        } else {
            format!("Users and roles of {}", self.database.as_deref().unwrap_or(""))
        };
        let button = |id: &'static str, label: &'static str| {
            Button::new(id)
                .icon(Icon::new(match id {
                    "access-password" => IconName::KeyRound,
                    "access-reconnect" => IconName::Link,
                    "access-remove" | "access-back" => IconName::Close,
                    "access-give" => IconName::ShieldCheck,
                    "access-read" => IconName::RefreshCw,
                    "access-enable" => IconName::CircleCheck,
                    _ => IconName::Plus,
                }))
                .label(label)
                .small()
                .ghost()
                .disabled(busy)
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
            .child(div().flex_1().min_w_0().px_1().truncate().text_sm().child(title))
            .child(if server {
                button("access-new-login", "New login...").on_click(cx.listener(|v, _, window, cx| v.new_login(window, cx)))
            } else {
                button("access-new-user", "New user...").on_click(cx.listener(|v, _, window, cx| v.new_user(window, cx)))
            })
            .child(button("access-new-role", "New role...").on_click(cx.listener(move |v, _, window, cx| {
                v.ask_name("New role", "Name of the role", window, cx, move |name| AccessChange::NewRole { name, server })
            })))
            .child(button("access-read", "Read again").on_click(cx.listener(|v, _, window, cx| v.read(window, cx))));
        let body = match &self.grid {
            None => line(if self.error.is_some() { String::new() } else { "Reading...".into() }, muted).into_any_element(),
            Some(g) => v_resizable("access")
                .child(resizable_panel().child(div().size_full().child(kept(g, window))))
                .child(resizable_panel().child(self.about(window, cx)))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .child(bar)
            .children(self.error.clone().map(|e| line(format!("{e} Press F5 to try again."), danger)))
            .child(div().flex_1().min_h_0().child(body))
    }
}
