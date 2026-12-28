//! The dialog that runs a script on several servers.

use crate::connect::Login;
use crate::shared::Shared;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::*;
use profiles::{Profile, Profiles};
use std::rc::Rc;

/// A server, and what to call it in the results.
pub type Target = (String, Login);

type Then = Rc<dyn Fn(Vec<Target>, &mut Window, &mut App)>;

struct Line {
    profile: Profile,
    name: String,
    password: String,
    chosen: bool,
}

impl Line {
    /// Nobody can type a password for ten servers.
    fn lacks_password(&self) -> bool {
        self.profile.user.is_some() && self.password.is_empty()
    }
}

pub struct ServersForm {
    lines: Vec<Line>,
    then: Then,
}

/// `chosen` are the saved connections that were taken the last time.
pub fn open(
    chosen: &[String],
    then: impl Fn(Vec<Target>, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Result<(), String> {
    let saved = Profiles::load(&cx.global::<Shared>().folder).map_err(|e| format!("The saved connections could not be read: {e}"))?;
    if saved.list().is_empty() {
        return Err("There are no saved connections yet. Every server that you connect to is saved.".into());
    }
    let mut lines: Vec<Line> = saved
        .list()
        .iter()
        .map(|p| Line {
            name: name(p, saved.list()),
            password: p.user.as_ref().and_then(|_| saved.password(&p.id)).unwrap_or_default(),
            chosen: chosen.contains(&p.id),
            profile: p.clone(),
        })
        .collect();
    for l in &mut lines {
        l.chosen &= !l.lacks_password();
    }
    // Those without a group come first.
    lines.sort_by_cached_key(|l| (l.profile.group.to_lowercase(), l.name.to_lowercase()));
    let form = cx.new(|_| ServersForm { lines, then: Rc::new(then) });
    #[cfg(test)]
    testing::FORM.set(Some(form.clone()));
    window.open_dialog(cx, move |d, _, _| d.title("Run on several servers").w(px(560.0)).on_ok(|_, _, _| false).child(form.clone()));
    Ok(())
}

/// Two connections may have the same name, and then the database tells them apart.
fn name(p: &Profile, all: &[Profile]) -> String {
    let twice = all.iter().filter(|o| o.title().eq_ignore_ascii_case(p.title())).count() > 1;
    if twice { format!("{} ({})", p.title(), if p.database.is_empty() { "default" } else { &p.database }) } else { p.title().into() }
}

impl ServersForm {
    fn count(&self) -> usize {
        self.lines.iter().filter(|l| l.chosen).count()
    }

    fn choose(&mut self, which: impl Fn(&Line) -> bool, on: bool, cx: &mut Context<Self>) {
        for l in self.lines.iter_mut().filter(|l| which(l)) {
            l.chosen = on && !l.lacks_password();
        }
        cx.notify();
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let targets: Vec<Target> = self
            .lines
            .iter()
            .filter(|l| l.chosen)
            .map(|l| (l.name.clone(), Login { profile: l.profile.clone(), password: l.password.clone() }))
            .collect();
        if targets.is_empty() {
            return;
        }
        window.close_dialog(cx);
        let then = self.then.clone();
        // It may ask something, and this dialog has to be gone by then.
        window.defer(cx, move |window, cx| then(targets, window, cx));
    }
}

impl Render for ServersForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let mut rows: Vec<AnyElement> = vec![];
        let mut group = "";
        for (i, l) in self.lines.iter().enumerate() {
            let p = &l.profile;
            if p.group != group {
                group = &p.group;
                let g = group.to_string();
                let all = self.lines.iter().filter(|l| l.profile.group == *group && !l.lacks_password()).all(|l| l.chosen);
                let head = Checkbox::new(("group", i)).label(g.clone()).checked(all).font_weight(FontWeight::BOLD);
                rows.push(
                    div()
                        .pt_2()
                        .child(head.on_click(cx.listener(move |f, on: &bool, _, cx| f.choose(|l| l.profile.group == g, *on, cx))))
                        .into_any_element(),
                );
            }
            let database = if p.database.is_empty() { "default database" } else { &p.database };
            let detail = if l.lacks_password() { "the password is not saved".into() } else { format!("{}, {database}", p.server) };
            let check = Checkbox::new(("server", i)).label(l.name.clone()).checked(l.chosen).disabled(l.lacks_password());
            let row = div()
                .flex()
                .items_center()
                .gap_3()
                .pl(px(if group.is_empty() { 0.0 } else { 20.0 }))
                .child(check.on_click(cx.listener(move |f, on: &bool, _, cx| {
                    f.lines[i].chosen = *on;
                    cx.notify();
                })))
                .child(div().flex_1().min_w_0().truncate().text_color(muted).child(detail))
                .children(p.production.then(|| div().flex_none().text_color(danger).child("PRODUCTION")));
            rows.push(row.into_any_element());
        }
        let n = self.count();
        let run = match n {
            0 => "Run".to_string(),
            1 => "Run on 1 server".into(),
            n => format!("Run on {n} servers"),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_color(muted).child(
                "The script runs on all of them at the same time, each over a connection of its own that ends with it. The results are put together.",
            ))
            .child(div().id("servers").flex().flex_col().gap_2().max_h(px(360.0)).overflow_y_scroll().children(rows))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Button::new("all").label("All").small().ghost().on_click(cx.listener(|f, _, _, cx| f.choose(|_| true, true, cx))))
                    .child(Button::new("none").label("None").small().ghost().on_click(cx.listener(|f, _, _, cx| f.choose(|_| true, false, cx))))
                    .child(div().flex_1())
                    .child(div().debug_selector(|| "servers-run".into()).child(
                        Button::new("run").label(run).primary().disabled(n == 0).on_click(cx.listener(|f, _, window, cx| f.run(window, cx))),
                    )),
            )
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    // GPUI exports a macro of the same name through the glob above.
    use std::cell::RefCell;
    use std::prelude::v1::test;

    thread_local! {
        pub(super) static FORM: RefCell<Option<Entity<ServersForm>>> = const { RefCell::new(None) };
    }

    pub fn form() -> Entity<ServersForm> {
        FORM.with_borrow(|f| f.clone().unwrap())
    }

    impl ServersForm {
        /// Every line, with a star if it is chosen.
        pub fn shown(&self) -> Vec<String> {
            self.lines.iter().map(|l| format!("{}{}", l.name, if l.chosen { "*" } else { "" })).collect()
        }
        pub fn choose_all(&mut self, cx: &mut Context<Self>) {
            self.choose(|_| true, true, cx);
        }
    }

    #[test]
    fn the_database_tells_equal_names_apart() {
        let p = |name: &str, server: &str, database: &str| Profile {
            name: name.into(),
            server: server.into(),
            database: database.into(),
            ..Default::default()
        };
        let all = [p("", "web", ""), p("", "WEB", "Shop"), p("Mail", "web", "Mail")];
        assert_eq!(all.each_ref().map(|p| name(p, &all)), ["web (default)", "WEB (Shop)", "Mail"]);
    }
}
