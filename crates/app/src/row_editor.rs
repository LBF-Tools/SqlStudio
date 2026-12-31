//! Edits the rows of a table: reads them with a filter, collects changes in the
//! grid, shows the SQL for them, and sends it when asked to.

use crate::ask::ask;
use crate::grid::{Grid, GridEvent, grouped};
use edit::{Change, Changes, Failure, Rows, Script, Table};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use meta::Server;
use session::Engine;
use std::rc::Rc;
use std::sync::Arc;
use tds::{Cancel, Options};

/// Rows read when nobody says otherwise.
const ROWS: u32 = 1000;
/// More than anyone edits by hand, and still quick.
const MOST_ROWS: u32 = 1_000_000;

pub enum RowsEvent {
    /// The status bar has news.
    Changed,
    /// Rows were written.
    Applied,
    /// A script for a new tab.
    Open(String),
    Notice {
        text: String,
        error: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Reading,
    Ready,
    Applying,
}

pub struct RowEditor {
    engine: Rc<Engine>,
    server: Arc<Server>,
    database: String,
    id: i32,
    production: bool,
    table: Option<Arc<Table>>,
    rows: Option<Rows>,
    grid: Option<Entity<Grid>>,
    filter: Entity<InputState>,
    most: Entity<InputState>,
    state: State,
    /// Stops the rows that are being read.
    cancel: Cancel,
    /// Counts readings, so that an old one cannot replace a newer one.
    reading: u64,
    error: Option<String>,
    note: Option<String>,
    events: Vec<Subscription>,
    grid_events: Option<Subscription>,
}

impl EventEmitter<RowsEvent> for RowEditor {}

impl RowEditor {
    pub fn new(
        engine: Rc<Engine>,
        server: Arc<Server>,
        database: String,
        id: i32,
        production: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Condition, such as Total > 100 AND City = 'Oslo'"));
        let most = cx.new(|cx| InputState::new(window, cx).default_value(ROWS.to_string()));
        let on_enter = |r: &mut Self, _: &Entity<InputState>, e: &InputEvent, window: &mut Window, cx: &mut Context<Self>| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                r.read(window, cx);
            }
        };
        let events = vec![cx.subscribe_in(&filter, window, on_enter), cx.subscribe_in(&most, window, on_enter)];
        let mut r = Self {
            engine,
            server,
            database,
            id,
            production,
            table: None,
            rows: None,
            grid: None,
            filter,
            most,
            state: State::Reading,
            cancel: Cancel::default(),
            reading: 0,
            error: None,
            note: None,
            events,
            grid_events: None,
        };
        r.read(window, cx);
        r
    }

    fn options(&self) -> Options {
        self.server.options().clone()
    }

    fn changes(&self, cx: &App) -> Changes {
        self.grid.as_ref().and_then(|g| g.read(cx).changes().cloned()).unwrap_or_default()
    }

    /// Rows with changes that were not sent.
    pub fn pending(&self, cx: &App) -> usize {
        let of = |g: &Entity<Grid>| g.read(cx).changes().map_or(0, |c| c.updated.len() + c.added.len() + c.deleted.len());
        self.grid.as_ref().map_or(0, of)
    }

    pub fn is_applying(&self) -> bool {
        self.state == State::Applying
    }

    pub fn status(&self, cx: &App) -> String {
        match self.state {
            State::Reading => "Reading rows...".into(),
            State::Applying => "Applying the changes...".into(),
            State::Ready if self.error.is_some() => "The rows could not be read".into(),
            State::Ready => match self.changes(cx).counts() {
                (0, 0, 0) => "No changes".into(),
                (u, a, d) => {
                    let part = |n: usize, what: &str| (n > 0).then(|| format!("{n} {what}"));
                    [part(u, "changed"), part(a, "new"), part(d, "to delete")].into_iter().flatten().collect::<Vec<_>>().join(", ")
                }
            },
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.grid {
            Some(g) => g.update(cx, |g, cx| g.focus(window, cx)),
            None => self.filter.update(cx, |f, cx| f.focus(window, cx)),
        }
    }

    // ---- Reading -------------------------------------------------------------------

    /// Reads the rows again. Changes are kept and find their rows by the key.
    pub fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_applying() || self.grid.as_ref().is_some_and(|g| !g.update(cx, |g, cx| g.commit(cx))) {
            return;
        }
        let most = match self.most.read(cx).value().trim().replace([',', ' '], "").parse::<u32>() {
            Ok(n) if (1..=MOST_ROWS).contains(&n) => n,
            _ => {
                cx.emit(RowsEvent::Notice {
                    text: format!("The number of rows is between 1 and {}.", grouped(MOST_ROWS.into())),
                    error: false,
                });
                return;
            }
        };
        let filter = self.filter.read(cx).value().to_string();
        if let Some(t) = &self.table
            && let Err(why) = t.select(&filter, most)
        {
            cx.emit(RowsEvent::Notice { text: why, error: true });
            return;
        }
        self.cancel.cancel();
        self.cancel = Cancel::default();
        self.reading += 1;
        self.state = State::Reading;
        self.error = None;
        let (server, table, database, id, cancel, number) =
            (self.server.clone(), self.table.clone(), self.database.clone(), self.id, self.cancel.clone(), self.reading);
        let work = self.engine.spawn(async move {
            // The table may have changed too, so it is looked at each time.
            let (fresh, rows) = Table::load(server.options(), &database, id, &filter, most, &cancel).await?;
            let table = match table {
                Some(t) if *t == fresh => t,
                _ => Arc::new(fresh),
            };
            Ok::<_, tds::Error>((table, rows))
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |r, window, cx| {
                if r.reading != number {
                    return;
                }
                r.state = State::Ready;
                match done {
                    Ok((table, rows)) => r.show(table, rows, window, cx),
                    Err(e) => r.error = Some(e.to_string()),
                }
                cx.emit(RowsEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.emit(RowsEvent::Changed);
        cx.notify();
    }

    fn show(&mut self, table: Arc<Table>, rows: Rows, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.changes(cx);
        let same = self.table.as_ref().is_some_and(|t| t.fields == table.fields && t.key == table.key);
        let (changes, lost) = match &self.rows {
            Some(before) if same && !old.is_empty() => old.moved(&before.set, &rows.set, &table.key),
            // With other columns nothing would be in its place any more.
            Some(_) if !old.is_empty() => (Changes::default(), self.pending(cx)),
            _ => (Changes::default(), 0),
        };
        if lost > 0 {
            let text = format!(
                "{lost} {} given up, because {} not among the rows any more.",
                if lost == 1 { "change was" } else { "changes were" },
                if lost == 1 { "its row is" } else { "their rows are" }
            );
            cx.emit(RowsEvent::Notice { text, error: true });
        }
        let focused = self.grid.as_ref().is_none_or(|g| g.read(cx).focus_handle().contains_focused(window, cx));
        let grid = cx.new(|cx| {
            let mut g = Grid::new(rows.set.clone(), cx);
            g.edit(table.clone(), changes, cx);
            g
        });
        self.grid_events = Some(cx.subscribe(&grid, |_, _, e: &GridEvent, cx| match e {
            GridEvent::Failed(text) => cx.emit(RowsEvent::Notice { text: text.clone(), error: true }),
            GridEvent::Note(text) => cx.emit(RowsEvent::Notice { text: text.clone(), error: false }),
            GridEvent::Moved => {}
            _ => {
                cx.emit(RowsEvent::Changed);
                cx.notify();
            }
        }));
        if focused {
            grid.update(cx, |g, cx| g.focus(window, cx));
        }
        let hidden = (!table.unreadable.is_empty())
            .then(|| format!("Left out, because this login may not read them: {}.", table.unreadable.join(", ")));
        let more = table.read_only().map(String::from).or_else(|| {
            rows.full.then(|| {
                format!("These are the first {} rows. There may be more: use the filter, or raise the number.", grouped(rows.set.rows()))
            })
        });
        let notes: Vec<String> = more.into_iter().chain(hidden).collect();
        self.note = (!notes.is_empty()).then(|| notes.join(" "));
        (self.table, self.rows, self.grid) = (Some(table), Some(rows), Some(grid));
    }

    // ---- Writing --------------------------------------------------------------------

    pub fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.pending(cx);
        let Some(g) = self.grid.clone().filter(|_| n > 0 && !self.is_applying()) else { return };
        let what = format!("{n} {} not been sent.", if n == 1 { "row has a change that has" } else { "rows have changes that have" });
        ask("Discard the changes?", vec![what], "Discard", window, cx, move |_, cx| g.update(cx, |g, cx| g.discard(cx)));
    }

    /// Shows the SQL for the changes. Only from there it can be sent.
    pub fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return;
        }
        let (Some(g), Some(table), Some(rows)) = (self.grid.clone(), self.table.clone(), self.rows.clone()) else { return };
        if !g.update(cx, |g, cx| g.commit(cx)) {
            return;
        }
        let changes = self.changes(cx);
        if changes.is_empty() {
            cx.emit(RowsEvent::Notice { text: "There are no changes.".into(), error: false });
            return;
        }
        let script = match Script::new(table.clone(), rows.set, &changes) {
            Ok(s) => Arc::new(s),
            Err((change, why)) => {
                let text = change.map_or(why.clone(), |c| format!("{}: {why}", self.place(c, cx)));
                cx.emit(RowsEvent::Notice { text, error: true });
                return;
            }
        };
        let mut notes = vec![];
        if !table.triggers.is_empty() {
            notes.push(format!("Triggers of this table run too: {}.", table.triggers.join(", ")));
        }
        if !changes.deleted.is_empty() && !table.cascades.is_empty() {
            notes.push(format!("Deleting rows here also deletes or changes rows in {}.", table.cascades.join(", ")));
        }
        notes.push("Each row is read again and locked first. If somebody else has changed one, nothing is written.".into());
        let text = script.text();
        const SHOWN: usize = 2 << 20;
        let cut = text.floor_char_boundary(SHOWN);
        if cut < text.len() {
            notes.push("Only the first part of the SQL is shown here. \"Open as a query\" shows all of it.".into());
        }
        let shown = text[..cut].to_string();
        let editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx).language("sql").default_value(shown);
            e.set_highlighter_factory(crate::highlight::factory(), cx);
            e
        });
        let place = format!("{}, {}", self.server.options().server, self.database);
        let (me, production, n) = (cx.entity().downgrade(), self.production, script.len());
        window.open_dialog(cx, move |d, window, cx| {
            let height = window.viewport_size().height * 0.5;
            let (danger, muted) = (cx.theme().danger, cx.theme().muted_foreground);
            let (apply_me, open_me, script, text) = (me.clone(), me.clone(), script.clone(), text.clone());
            let apply = Button::new("apply")
                .debug_selector(|| "apply".into())
                .label(if n == 1 { "Apply 1 change".into() } else { format!("Apply {n} changes") })
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = apply_me.update(cx, |r, cx| r.apply(script.clone(), window, cx));
                });
            let open = Button::new("open-script").icon(Icon::new(IconName::FileCode)).label("Open as a query").ghost().on_click(
                move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = open_me.update(cx, |_, cx| cx.emit(RowsEvent::Open(text.clone())));
                },
            );
            let cancel = Button::new("apply-cancel").label("Cancel").outline().on_click(|_, window, cx| window.close_dialog(cx));
            let place = div().when(production, |p| p.text_color(danger).font_weight(FontWeight::BOLD)).child(if production {
                format!("PRODUCTION: {place}")
            } else {
                place.clone()
            });
            d.title("Apply these changes?")
                .w(px(860.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(place)
                        .child(
                            div().h(height).border_1().border_color(cx.theme().border).child(
                                Editor::new(&editor)
                                    .readonly(true)
                                    .h(relative(1.0))
                                    .bordered(false)
                                    .font_family("Consolas")
                                    .text_size(px(13.0)),
                            ),
                        )
                        .children(notes.iter().map(|t| div().text_sm().text_color(muted).child(t.clone()))),
                )
                .footer(div().flex().justify_end().gap_2().child(open).child(cancel).child(if production {
                    apply.danger()
                } else {
                    apply.primary()
                }))
        });
    }

    fn apply(&mut self, script: Arc<Script>, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return;
        }
        self.state = State::Applying;
        let (options, database, n) = (self.options(), self.database.clone(), script.len());
        let work = self.engine.spawn(async move { script.apply(&options, &database).await });
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await.unwrap_or_else(|_| Err(Failure::Unknown("The app was closing.".into())));
            let _ = this.update_in(cx, |r, window, cx| {
                r.state = State::Ready;
                match done {
                    Ok(()) => {
                        // What is there now comes from the server.
                        if let Some(g) = &r.grid {
                            g.update(cx, |g, cx| g.discard(cx));
                        }
                        cx.emit(RowsEvent::Notice {
                            text: format!("Applied {n} {}.", if n == 1 { "change" } else { "changes" }),
                            error: false,
                        });
                        cx.emit(RowsEvent::Applied);
                        r.read(window, cx);
                    }
                    Err(f) => r.failed(f, window, cx),
                }
                cx.emit(RowsEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.emit(RowsEvent::Changed);
        cx.notify();
    }

    fn failed(&mut self, f: Failure, window: &mut Window, cx: &mut Context<Self>) {
        let nothing = "Nothing was written, and your changes are still here.";
        let (title, mut lines, again) = match f {
            Failure::Conflicts(all) => {
                let value = |v: &Option<String>| v.as_ref().map_or("NULL".into(), |t| short(t));
                let mut lines = vec![];
                for c in all.iter().take(8) {
                    let row = self.place(Change::Update(c.row), cx);
                    match &c.columns {
                        None => lines.push(format!("{row}: it is not there any more.")),
                        Some(d) => lines.push(format!(
                            "{row}: {}",
                            d.iter()
                                .take(4)
                                .map(|d| format!("{} was {}, is now {}", d.name, value(&d.was), value(&d.is)))
                                .collect::<Vec<_>>()
                                .join("; ")
                        )),
                    }
                }
                if all.len() > 8 {
                    lines.push(format!("And {} more rows.", all.len() - 8));
                }
                lines.push(format!("{nothing} Read the rows again to see what is there now; your changes stay on top of it."));
                ("Somebody else has changed these rows", lines, true)
            }
            Failure::Refused { change, text, .. } => {
                ("The server refused a change", vec![format!("{}: {text}", self.place(change, cx)), nothing.into()], false)
            }
            Failure::Failed(text) => ("The changes could not be applied", vec![text, nothing.into()], false),
            Failure::Unknown(text) => (
                "It is not known whether the changes were written",
                vec![
                    format!("The connection broke while the server was finishing: {text}"),
                    "Either all of them were written or none. Read the rows again to see.".into(),
                ],
                true,
            ),
            Failure::Partly(text) => (
                "Only a part of the changes was written",
                vec![
                    format!("A trigger of this table finished the transaction by itself: {text}"),
                    "What came before stays in the table. Read the rows again to see it.".into(),
                ],
                true,
            ),
        };
        let me = cx.entity().downgrade();
        lines.iter_mut().for_each(|l| *l = l.chars().take(600).collect());
        window.open_dialog(cx, move |d, _, _| {
            let me = me.clone();
            let close = Button::new("failed-close").label("Close").outline().on_click(|_, window, cx| window.close_dialog(cx));
            let read = Button::new("failed-read")
                .debug_selector(|| "failed-read".into())
                .icon(Icon::new(IconName::RefreshCw))
                .label("Read the rows again")
                .primary()
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = me.update(cx, |r, cx| r.read(window, cx));
                });
            d.title(title)
                .w(px(600.0))
                .child(div().flex().flex_col().gap_2().children(lines.clone()))
                .footer(div().flex().justify_end().gap_2().child(close).when(again, |f| f.child(read)))
        });
    }

    /// Names a row by its key: `Row with Id = 5`.
    fn place(&self, change: Change, _: &App) -> String {
        let row = match change {
            Change::Insert(i) => return format!("New row {}", i + 1),
            Change::Update(r) | Change::Delete(r) => r,
        };
        let (Some(t), Some(rows)) = (&self.table, &self.rows) else { return "Row".into() };
        let one = |c: &usize| {
            format!("{} = {}", t.fields[*c].name, rows.set.full_text(row, *c).ok().flatten().map_or("NULL".into(), |v| short(&v)))
        };
        format!("Row with {}", t.key.iter().map(one).collect::<Vec<_>>().join(", "))
    }

    #[cfg(test)]
    pub fn grid(&self) -> Option<&Entity<Grid>> {
        self.grid.as_ref()
    }
    #[cfg(test)]
    pub fn note(&self) -> &str {
        self.note.as_deref().unwrap_or("")
    }
    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        self.state == State::Ready
    }
    #[cfg(test)]
    pub fn set_filter(&self, text: &str, window: &mut Window, cx: &mut App) {
        self.filter.update(cx, |f, cx| f.set_value(text.to_string(), window, cx));
    }
}

fn short(t: &str) -> String {
    let mut s: String = t.chars().take(40).collect();
    if s.len() < t.len() {
        s.push_str("...");
    }
    s.replace(['\r', '\n'], " ")
}

impl Drop for RowEditor {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.events.clear();
    }
}

impl Render for RowEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border, danger) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger);
        let pending = self.pending(cx);
        let ready = self.state == State::Ready;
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
            .child(div().text_color(muted).child("WHERE"))
            .child(div().flex_1().min_w_0().child(Input::new(&self.filter).small().font_family("Consolas")))
            .child(div().text_color(muted).child("Rows"))
            .child(div().w(px(90.0)).child(Input::new(&self.most).small()))
            .child(
                Button::new("read")
                    .icon(Icon::new(IconName::RefreshCw))
                    .label("Read again")
                    .small()
                    .ghost()
                    .disabled(self.is_applying())
                    .on_click(cx.listener(|r, _, window, cx| r.read(window, cx))),
            )
            .child(
                Button::new("discard")
                    .icon(Icon::new(IconName::Undo2))
                    .label("Discard")
                    .small()
                    .ghost()
                    .disabled(pending == 0 || !ready)
                    .on_click(cx.listener(|r, _, window, cx| r.discard(window, cx))),
            )
            .child(
                Button::new("preview")
                    .icon(Icon::new(IconName::Check))
                    .label("Preview and apply...")
                    .small()
                    .primary()
                    .disabled(pending == 0 || !ready)
                    .on_click(cx.listener(|r, _, window, cx| r.preview(window, cx))),
            );
        let body = match (&self.error, &self.grid) {
            (Some(e), _) => div().p_3().text_color(danger).child(e.clone()).into_any_element(),
            (_, Some(g)) => g.clone().into_any_element(),
            _ => div().p_3().text_color(muted).child("Reading rows...").into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .children(self.note.clone().map(|t| div().flex_none().px_3().py_1().text_xs().text_color(muted).child(t)))
            .child(div().flex_1().min_h_0().child(body))
    }
}
