//! The connection screen: saved connections on the left, a form on the right.

use crate::picker::{self, Item};
use crate::shared::Shared;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use profiles::{Color, Encrypt, Profile, Profiles};
use std::path::{Path, PathBuf};
use tds::{Auth, Options};

/// Everything needed to connect. The password stays in memory.
#[derive(Clone)]
pub struct Login {
    pub profile: Profile,
    pub password: String,
}

impl Login {
    /// `database` replaces the profile's when a tab has moved to another one.
    pub fn options(&self, database: &str) -> Options {
        let mut o = self.profile.options(self.password.clone());
        if !database.is_empty() {
            o.database = database.into();
        }
        o.application = crate::APP_NAME.into();
        o
    }

    /// The password was not saved, so someone has to type it.
    pub fn lacks_password(&self) -> bool {
        self.profile.user.is_some() && self.password.is_empty()
    }
}

pub enum FormEvent {
    Connect(Login),
    /// Back to the tabs.
    Cancel,
}

pub struct ConnectForm {
    /// `None` when the saved list could not be read; it is then left alone.
    profiles: Option<Profiles>,
    server: Entity<InputState>,
    database: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    name: Entity<InputState>,
    group: Entity<InputState>,
    color: Option<Color>,
    /// The saved connection in the form, as it was.
    chosen: Option<Profile>,
    windows_auth: bool,
    encryption: Encrypt,
    trust: bool,
    save_password: bool,
    production: bool,
    keep_history: bool,
    /// The user changed the two marks above. Until then they follow what is
    /// known about the server, so that typing a server's name by hand cannot
    /// remove its production mark.
    marked: bool,
    /// What is hardly ever needed is shown.
    more: bool,
    /// There are tabs to go back to.
    pub can_cancel: bool,
    /// The tab that gets the connection, or `None` for a new one.
    pub target: Option<SharedString>,
    busy: bool,
    error: Option<SharedString>,
    /// What an import did.
    note: Option<SharedString>,
    /// The last failure was an untrusted certificate, so offer to trust it.
    certificate: bool,
    _keys: Vec<Subscription>,
}

impl EventEmitter<FormEvent> for ConnectForm {}

impl ConnectForm {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = |hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let (server, database, user, password) =
            (field(r"localhost, .\SQLEXPRESS or (localdb)\MSSQLLocalDB"), field("Default"), field("sa"), field("Password"));
        let (name, group) = (field("Shown instead of the server"), field("Heading in the list, such as Work / Tests"));
        password.update(cx, |p, cx| p.set_masked(true, window, cx));
        let keys = [&server, &database, &user, &password, &name, &group]
            .map(|f| {
                cx.subscribe_in(f, window, |f: &mut Self, _, e: &InputEvent, window, cx| match e {
                    InputEvent::PressEnter { .. } => f.submit(cx),
                    InputEvent::Change => {
                        f.paste_connection_string(window, cx);
                        f.recall_marks(cx);
                    }
                    _ => {}
                })
            })
            .into();
        let (profiles, error) = match Profiles::load(&cx.global::<Shared>().folder) {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(format!("Saved connections could not be read, so nothing will be saved: {e}").into())),
        };
        let mut form = Self {
            profiles,
            server,
            database,
            user,
            password,
            name,
            group,
            color: None,
            chosen: None,
            windows_auth: true,
            encryption: Encrypt::default(),
            trust: false,
            save_password: true,
            production: false,
            keep_history: true,
            marked: false,
            more: false,
            can_cancel: false,
            target: None,
            busy: false,
            error,
            note: None,
            certificate: false,
            _keys: keys,
        };
        if let Some(p) = form.profiles.as_ref().and_then(|p| p.list().first().cloned()) {
            form.fill(&p, window, cx);
        }
        form
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.server.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Fills in what is known about a connection made elsewhere.
    pub fn complete(&self, mut profile: Profile) -> Login {
        let password = self.profiles.as_ref().and_then(|p| p.complete(&mut profile)).unwrap_or_default();
        Login { profile, password }
    }

    pub fn show(&mut self, login: &Login, window: &mut Window, cx: &mut Context<Self>) {
        self.fill(&login.profile, window, cx);
        self.password.update(cx, |f, cx| f.set_value(login.password.clone(), window, cx));
        if login.lacks_password() {
            self.error = Some("The password for this connection is not saved. Enter it to continue.".into());
            self.password.update(cx, |f, cx| f.focus(window, cx));
        }
    }

    pub fn fill(&mut self, p: &Profile, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.profiles.as_ref().and_then(|l| l.password(&p.id)).unwrap_or_default();
        for (field, value) in [
            (&self.server, &p.server),
            (&self.database, &p.database),
            (&self.user, p.user.as_ref().unwrap_or(&String::new())),
            (&self.password, &password),
            (&self.name, &p.name),
            (&self.group, &p.group),
        ] {
            field.update(cx, |f, cx| f.set_value(value.clone(), window, cx));
        }
        self.color = p.color;
        self.chosen = Some(p.clone());
        self.windows_auth = p.user.is_none();
        self.encryption = p.encryption;
        self.trust = p.trust_certificate;
        (self.production, self.keep_history, self.marked) = (p.production, !p.no_history, false);
        self.recall_marks(cx);
        self.certificate = false;
        cx.notify();
    }

    fn recall_marks(&mut self, cx: &mut Context<Self>) {
        if self.marked {
            return;
        }
        let known = self.profiles.as_ref().and_then(|p| p.marks(&self.server.read(cx).value()));
        let (production, no_history) = known.unwrap_or_default();
        (self.production, self.keep_history) = (production, !no_history);
        cx.notify();
    }

    /// A connection string pasted into the server box fills the whole form.
    fn paste_connection_string(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.server.read(cx).value();
        if !(text.contains('=') && text.contains(';')) {
            return;
        }
        match Options::parse(&text) {
            Ok((o, ignored)) => {
                let password = if let Auth::Sql { password, .. } = &o.auth { password.clone() } else { String::new() };
                self.fill(&Profile::from_options(&o), window, cx);
                self.password.update(cx, |f, cx| f.set_value(password, window, cx));
                self.error = (!ignored.is_empty()).then(|| format!("Not used from the connection string: {}", ignored.join(", ")).into());
            }
            Err(e) => self.error = Some(e.to_string().into()),
        }
        cx.notify();
    }

    fn login(&self, cx: &App) -> Login {
        let text = |f: &Entity<InputState>| f.read(cx).value().to_string();
        let profile = Profile {
            server: text(&self.server).trim().into(),
            database: text(&self.database).trim().into(),
            user: (!self.windows_auth).then(|| text(&self.user).trim().to_string()),
            encryption: self.encryption,
            trust_certificate: self.trust,
            production: self.production,
            no_history: !self.keep_history,
            name: text(&self.name).trim().into(),
            group: text(&self.group).trim().into(),
            color: self.color,
            ..Default::default()
        };
        Login { profile, password: if self.windows_auth { String::new() } else { text(&self.password) } }
    }

    /// A name belongs to one place. Somewhere else it would be misleading, and
    /// when a saved place is typed by hand, its name stays.
    fn name_it(&self, p: &mut Profile) {
        match self.chosen.as_ref().filter(|c| c.same_place(p)) {
            // What the form says, even if that is nothing.
            Some(_) => {}
            None => {
                if self.chosen.as_ref().is_some_and(|c| c.name == p.name) {
                    p.name.clear();
                }
                let known = self.profiles.as_ref().and_then(|l| l.list().iter().find(|k| k.same_place(p)));
                if let Some(k) = known.filter(|_| p.name.is_empty()) {
                    (p.name, p.group, p.color) = (k.name.clone(), k.group.clone(), k.color);
                }
            }
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let mut login = self.login(cx);
        self.name_it(&mut login.profile);
        if self.busy {
            return;
        }
        if login.profile.server.is_empty() {
            self.error = Some("Enter a server name.".into());
        } else {
            self.busy = true;
            self.error = None;
            cx.emit(FormEvent::Connect(login));
        }
        cx.notify();
    }

    pub fn succeeded(&mut self, login: &Login, cx: &mut Context<Self>) {
        self.busy = false;
        self.certificate = false;
        let password = (login.profile.user.is_some() && self.save_password).then_some(login.password.as_str());
        let saved = self.profiles.as_mut().map(|p| p.remember(login.profile.clone(), password));
        self.error = saved.and_then(Result::err).map(|e| format!("Connected, but the connection could not be saved: {e}").into());
        cx.notify();
    }

    pub fn failed(&mut self, text: String, certificate: bool, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = Some(text.into());
        self.certificate = certificate && !self.trust;
        cx.notify();
    }

    // ---- From other tools ---------------------------------------------------------

    /// Offers the files that other tools have here, or any other file.
    fn choose_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let of = |p: &Path| {
            let text = p.to_string_lossy().to_lowercase();
            if text.contains("azuredatastudio") {
                "Azure Data Studio"
            } else if text.contains("regsrvr") {
                "SQL Server Management Studio"
            } else {
                "Visual Studio Code"
            }
        };
        let mut items: Vec<Item<Option<PathBuf>>> = profiles::known_files()
            .into_iter()
            .map(|p| Item { label: of(&p).into(), detail: p.display().to_string().into(), value: Some(p) })
            .collect();
        items.push(Item { label: "Choose a file...".into(), detail: ".regsrvr or settings.json".into(), value: None });
        let choose = move |file: Option<PathBuf>, _: &mut Window, cx: &mut App| {
            let _ = me.update(cx, |f, cx| match file {
                Some(p) => f.import(&p, cx),
                None => {
                    let asked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
                    cx.spawn(async move |this, cx| {
                        let Ok(Ok(Some(paths))) = asked.await else { return };
                        let _ = this.update(cx, |f, cx| paths.iter().for_each(|p| f.import(p, cx)));
                    })
                    .detach();
                }
            });
        };
        picker::open("Import connections from", items, None, choose, window, cx);
    }

    pub fn import(&mut self, file: &Path, cx: &mut Context<Self>) {
        let read = local::Script::open(file).map_err(|e| e.to_string()).and_then(|(_, text)| profiles::import(&text));
        let result = match (read, &mut self.profiles) {
            (Err(e), _) => Err(format!("{} could not be imported: {e}", file.display())),
            (_, None) => Err("The saved connections could not be read, so nothing can be added to them.".into()),
            (Ok(i), Some(list)) => {
                let found = i.profiles.len();
                list.add(i.profiles).map(|new| (found, new, i.skipped)).map_err(|e| format!("The connections could not be saved: {e}"))
            }
        };
        (self.note, self.error) = match result {
            Err(e) => (None, Some(e.into())),
            Ok((found, new, skipped)) => {
                let mut text = match (new, found) {
                    (0, 0) => "There are no connections in it that can be used.".to_string(),
                    (0, _) => "All of them were in the list before.".to_string(),
                    (1, 1) => "The connection is in the list now.".to_string(),
                    _ => format!("New in the list: {new} of {found} connections."),
                };
                if new > 0 {
                    text += " Passwords were not taken over; type them once.";
                }
                if !skipped.is_empty() {
                    text += &format!(" Left out: {}.", skipped.join("; "));
                }
                (Some(text.into()), None)
            }
        };
        cx.notify();
    }

    fn saved(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let (hover, muted, danger, border, card, accent) = (t.list_hover, t.muted_foreground, t.danger, t.border, t.popover, t.primary);
        // Last used first, and the groups below in the order of the alphabet.
        let mut list: Vec<Profile> = self.profiles.as_ref().map(|p| p.list().to_vec()).unwrap_or_default();
        list.sort_by_cached_key(|p| p.group.to_lowercase());
        let mut last = String::new();
        let rows = list.into_iter().enumerate().map(|(i, p)| {
            let detail = format!(
                "{}{}{}",
                // Under a name, the server is what people want to be sure of.
                if p.name.is_empty() { String::new() } else { format!("{}  \u{b7}  ", p.server) },
                p.user.as_deref().unwrap_or("Windows sign-in"),
                if p.database.is_empty() { String::new() } else { format!("  \u{b7}  {}", p.database) }
            );
            let (title, id, one, production) = (p.title().to_string(), p.id.clone(), p.clone(), p.production);
            let heading = (p.group != last)
                .then(|| div().px_3().pt_3().pb_1().text_xs().font_weight(FontWeight::BOLD).text_color(muted).child(p.group.clone()));
            last.clone_from(&p.group);
            let tint = p.color.map_or(accent, |c| shade(c, cx));
            let (change, id2) = (one.clone(), id.clone());
            let row = div()
                .id(("saved", i))
                .role(Role::Button)
                .aria_label(format!("Connect to {title}"))
                .group("saved")
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .h(px(52.0))
                .rounded_lg()
                .border_1()
                .border_color(border)
                .bg(card)
                .cursor_pointer()
                .hover(|s| s.bg(hover))
                .child(div().flex_none().text_color(if production { danger } else { tint }).child(Icon::new(IconName::Server)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().when(production, |d| d.text_color(danger)).child(title))
                        .child(div().text_xs().text_color(muted).truncate().child(detail)),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .child(
                            Button::new(("change", i))
                                .icon(Icon::new(IconName::Settings))
                                .accessibility_label("Change this connection")
                                .tooltip("Look at it or change it before connecting")
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(move |f, _, window, cx| {
                                    cx.stop_propagation();
                                    f.fill(&change, window, cx);
                                    (f.error, f.more) = (None, true);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("remove", i))
                                .icon(Icon::new(IconName::Close))
                                .accessibility_label("Remove this connection from the list")
                                .tooltip("Remove from the list")
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(move |f, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(Err(e)) = f.profiles.as_mut().map(|p| p.remove(&id2)) {
                                        f.error = Some(format!("Could not remove the connection: {e}").into());
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .on_click(cx.listener(move |f, _, window, cx| {
                    f.fill(&one, window, cx);
                    f.error = None;
                    // Without its password there is nothing to try yet.
                    if f.login(cx).lacks_password() {
                        f.note = Some("Its password is not saved. Type it to connect.".into());
                        f.password.update(cx, |p, cx| p.focus(window, cx));
                        cx.notify();
                    } else {
                        f.submit(cx);
                    }
                }));
            div().children(heading).child(row)
        });
        div()
            .id("saved-list")
            .w(px(380.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child("Your connections"))
            .child(div().pb_1().text_color(muted).child("Click one to connect."))
            .children(rows)
            .child(div().flex().child(self.import_button(cx)))
    }

    fn import_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("import")
            .icon(Icon::new(IconName::Download))
            .label("Import from SSMS, Azure Data Studio or VS Code...")
            .small()
            .ghost()
            .on_click(cx.listener(|f, _, window, cx| f.choose_import(window, cx)))
    }
}

/// The color for a mark, as the theme has it.
pub fn shade(c: Color, cx: &App) -> Hsla {
    let t = cx.theme();
    match c {
        Color::Blue => t.blue,
        Color::Green => t.green,
        Color::Yellow => t.yellow,
        Color::Purple => t.magenta,
        Color::Gray => t.muted_foreground,
    }
}

/// One of several exclusive options.
fn choice(label: &'static str, on: bool) -> Button {
    let b = Button::new(label).label(label).small().aria_selected(on);
    if on { b.primary() } else { b.outline() }
}

impl Render for ConnectForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let row = |label: &'static str, field: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().flex_none().w(px(92.0)).text_color(muted).child(label))
                .child(div().flex_1().min_w_0().child(field))
        };
        let auth = [("Windows", true), ("SQL Server", false)].map(|(label, on)| {
            choice(label, self.windows_auth == on).on_click(cx.listener(move |f, _, _, cx| {
                f.windows_auth = on;
                cx.notify();
            }))
        });
        let encrypt =
            [("Mandatory", Encrypt::Mandatory), ("Optional", Encrypt::Optional), ("Strict (2022+)", Encrypt::Strict)].map(|(label, e)| {
                choice(label, self.encryption == e).on_click(cx.listener(move |f, _, _, cx| {
                    f.encryption = e;
                    cx.notify();
                }))
            });
        let colors = [None].into_iter().chain(Color::ALL.map(Some)).map(|c| {
            let label = c.map_or("None", Color::name);
            let b = choice(label, self.color == c);
            let b = if let Some(c) = c { b.child(div().size(px(8.0)).rounded_full().bg(shade(c, cx))) } else { b };
            b.on_click(cx.listener(move |f, _, _, cx| {
                f.color = c;
                cx.notify();
            }))
        });
        let colors = div().flex().gap_1().children(colors.collect::<Vec<_>>());
        let check = |id: &'static str, label: &'static str, on: bool, set: fn(&mut Self, bool)| {
            row(
                "",
                Checkbox::new(id)
                    .label(label)
                    .checked(on)
                    .on_click(cx.listener(move |f, on: &bool, _, cx| {
                        set(f, *on);
                        cx.notify();
                    }))
                    .into_any_element(),
            )
        };
        let save = check("save", "Remember password (Windows Credential Manager)", self.save_password, |f, on| f.save_password = on);
        let trust = check("trust", "Trust the server's certificate without checking it", self.trust, |f, on| f.trust = on);
        let production = check("production", "Production: shown in red, risky statements ask first", self.production, |f, on| {
            (f.production, f.marked) = (on, true)
        });
        let history = check("history", "Keep the queries run here in the history", self.keep_history, |f, on| {
            (f.keep_history, f.marked) = (on, true)
        });
        let more = Button::new("more-options")
            .icon(Icon::new(if self.more { IconName::ChevronDown } else { IconName::ChevronRight }))
            .label("More options")
            .small()
            .ghost()
            .aria_expanded(self.more)
            .on_click(cx.listener(|f, _, _, cx| {
                f.more = !f.more;
                cx.notify();
            }));
        let nothing_saved = self.profiles.as_ref().is_none_or(|p| p.list().is_empty());
        let form = div()
            .w(px(460.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(match &self.target {
                Some(tab) => format!("Connect {tab} to a server"),
                None if nothing_saved => "Connect to a server".into(),
                None => "Another server".into(),
            }))
            .child(div().pb_1().text_color(muted).child("The name of the server is all it needs."))
            .child(row("Server", Input::new(&self.server).into_any_element()))
            .child(row("Sign in with", div().flex().gap_1().children(auth).into_any_element()))
            .when(!self.windows_auth, |d| {
                d.child(row("User", Input::new(&self.user).into_any_element()))
                    .child(row("Password", Input::new(&self.password).mask_toggle().into_any_element()))
                    .child(save)
            })
            .child(div().flex().child(more))
            .when(self.more, |d| {
                d.child(row("Database", Input::new(&self.database).into_any_element()))
                    .child(row("Name", Input::new(&self.name).into_any_element()))
                    .child(row("Group", Input::new(&self.group).into_any_element()))
                    .child(row("Color", colors.into_any_element()))
                    .child(row("Encryption", div().flex().gap_1().children(encrypt).into_any_element()))
                    .child(trust)
                    .child(production)
                    .child(history)
            })
            .child(row(
                "",
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("connect")
                            .icon(Icon::new(IconName::Plug))
                            .label(if self.busy { "Connecting..." } else { "Connect" })
                            .primary()
                            .disabled(self.busy)
                            .on_click(cx.listener(|f, _, _, cx| f.submit(cx))),
                    )
                    .when(self.can_cancel, |d| {
                        d.child(
                            Button::new("cancel")
                                .label("Back to the tabs")
                                .ghost()
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Cancel))),
                        )
                    })
                    .into_any_element(),
            ))
            .when_some(self.note.clone(), |d, n| d.child(row("", div().text_color(muted).child(n).into_any_element())))
            .when_some(self.error.clone(), |d, e| d.child(row("", div().text_color(cx.theme().danger).child(e).into_any_element())))
            .when(self.certificate, |d| {
                let help = "Test and local servers often use a certificate Windows does not know. Trust it only if you know this server.";
                d.child(row(
                    "",
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_sm().text_color(muted).child(help))
                        .child(Button::new("trust-now").label("Trust this server and connect").small().outline().on_click(cx.listener(
                            |f, _, _, cx| {
                                f.trust = true;
                                f.certificate = false;
                                f.submit(cx);
                            },
                        )))
                        .into_any_element(),
                ))
            });
        let form = form.when(nothing_saved, |d| d.child(row("", div().flex().child(self.import_button(cx)).into_any_element())));
        let list = (!nothing_saved).then(|| self.saved(cx));
        div().id("form").size_full().overflow_y_scroll().child(
            // In the middle, a little above it, as long as there is room.
            div()
                .min_h_full()
                .w_full()
                .flex()
                .flex_wrap()
                .justify_center()
                .items_start()
                .gap(px(56.0))
                .px_8()
                .pt(px(88.0))
                .pb_8()
                .children(list)
                .child(form),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit as gpui;
    use std::prelude::v1::test;

    #[gpui::test]
    fn a_name_stays_with_its_place(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("name-test-{}", std::process::id()));
        cx.update(|cx| {
            gpui_kit::init(cx);
            Shared::load(folder.clone(), cx);
        });
        let (f, cx) = cx.add_window_view(ConnectForm::new);
        let one =
            Profile { server: "one".into(), name: "First".into(), group: "Work".into(), color: Some(Color::Green), ..Default::default() };
        let named = |p: Profile, cx: &mut VisualTestContext| {
            f.read_with(cx, |f, _| {
                let mut p = p;
                f.name_it(&mut p);
                (p.name, p.group, p.color)
            })
        };
        f.update(cx, |f, _| f.profiles.as_mut().unwrap().remember(one.clone(), None).unwrap());
        // Typed by hand.
        let typed = Profile { server: "ONE".into(), ..Default::default() };
        assert_eq!(named(typed.clone(), cx), ("First".into(), "Work".into(), Some(Color::Green)));
        // Chosen: names can be taken away, and do not go to another server.
        f.update_in(cx, |f, window, cx| f.fill(&one, window, cx));
        assert_eq!(named(typed, cx), (String::new(), String::new(), None));
        assert_eq!(named(Profile { server: "two".into(), ..one.clone() }, cx).0, "");
        assert_eq!(named(Profile { server: "two".into(), name: "Second".into(), ..one.clone() }, cx).0, "Second");
        let _ = std::fs::remove_dir_all(folder);
    }

    #[gpui::test]
    fn connections_are_imported_without_passwords(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("import-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("settings.json");
        let text = r##"{ "mssql.connectionGroups": [{ "id": "g", "name": "Work", "color": "#00AA00" }],
            "mssql.connections": [{ "server": "one", "authenticationType": "Integrated", "groupId": "g" }, { "server": "two", "user": "u", "password": "geheim" }, { "server": "x", "authenticationType": "AzureMFA" }] }"##;
        std::fs::write(&file, text).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            Shared::load(folder.clone(), cx);
        });
        let (f, cx) = cx.add_window_view(ConnectForm::new);
        let notes: Vec<String> = (0..2)
            .map(|_| {
                f.update(cx, |f, cx| f.import(&file, cx));
                f.read_with(cx, |f, _| f.note.clone().unwrap().to_string())
            })
            .collect();
        assert!(notes[0].starts_with("New in the list: 2 of 2 connections. Passwords") && notes[0].contains("AzureMFA"), "{notes:?}");
        assert!(notes[1].starts_with("All of them were in the list before."), "a second time adds nothing");
        let saved = std::fs::read_to_string(folder.join("connections.json")).unwrap();
        assert!(!saved.contains("geheim") && saved.contains("\"group\": \"Work\"") && saved.contains("\"green\""), "{saved}");
        f.update(cx, |f, cx| f.import(&folder.join("missing"), cx));
        assert!(f.read_with(cx, |f, _| f.error.is_some()));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[gpui::test]
    fn a_production_mark_is_only_removed_on_purpose(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("connect-test-{}", std::process::id()));
        let mut saved = Profiles::load(&folder).unwrap();
        saved.remember(Profile { server: "PROD01".into(), production: true, no_history: true, ..Default::default() }, None).unwrap();
        saved.remember(Profile { server: "dev".into(), ..Default::default() }, None).unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            Shared::load(folder.clone(), cx);
        });
        let (f, cx) = cx.add_window_view(ConnectForm::new);
        f.update_in(cx, |f, window, cx| f.server.update(cx, |s, cx| s.set_value("", window, cx)));
        f.update_in(cx, |f, window, cx| f.focus(window, cx));
        cx.simulate_input("prod01");
        cx.run_until_parked();
        let marks = |cx: &mut VisualTestContext| {
            f.read_with(cx, |f, cx| {
                let p = f.login(cx).profile;
                (p.server, p.production, p.no_history)
            })
        };
        assert_eq!(marks(cx), ("prod01".into(), true, true));
        cx.simulate_input("x");
        cx.run_until_parked();
        assert_eq!(marks(cx), ("prod01x".into(), false, false), "an unknown server");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
