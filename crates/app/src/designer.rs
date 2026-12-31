//! Designs a table: columns, key, indexes, foreign keys and checks. Nothing is sent before the SQL was
//! shown, and the table is always changed in place. See `meta::Design`.

use crate::ask::ask;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use meta::{CheckPart, Design, Details, Field, ForeignPart, IndexPart, Server, Steps, quote};
use session::Engine;
use std::rc::Rc;
use std::sync::Arc;

const ROW: f32 = 32.0;

pub enum DesignEvent {
    /// The status bar has news.
    Changed,
    /// The table was changed or made.
    Applied {
        title: String,
    },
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
    /// Looks at the rows for what the changes would do.
    Checking,
    Applying,
}

/// The fields of one column.
struct Line {
    from: Option<String>,
    name: Entity<InputState>,
    type_name: Entity<InputState>,
    /// The default, or the formula of a computed column.
    text: Entity<InputState>,
    nullable: bool,
    key: bool,
    identity: bool,
    computed: bool,
    _events: [Subscription; 3],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Columns,
    Indexes,
    ForeignKeys,
    Checks,
}

/// What stands above a field, its width (0 for the rest of the line), and a hint.
type Head = (&'static str, f32, &'static str);

/// Widths of the first columns, for the headings and for what is below them.
const NAME: f32 = 200.0;
const TYPE: f32 = 150.0;

impl Section {
    const ALL: [Self; 4] = [Self::Columns, Self::Indexes, Self::ForeignKeys, Self::Checks];

    fn title(self) -> &'static str {
        match self {
            Self::Columns => "Columns",
            Self::Indexes => "Indexes",
            Self::ForeignKeys => "Foreign keys",
            Self::Checks => "Checks",
        }
    }
    fn add(self) -> &'static str {
        match self {
            Self::Columns => "Add a column",
            Self::Indexes => "Add an index",
            Self::ForeignKeys => "Add a foreign key",
            Self::Checks => "Add a check",
        }
    }
    /// The fields of one line. Columns have lines of their own kind.
    fn heads(self) -> &'static [Head] {
        match self {
            Self::Columns => &[],
            Self::Indexes => &[
                ("Name", 220.0, "Name"),
                ("Columns", 260.0, "Name, City DESC"),
                ("Included columns", 200.0, ""),
                ("Only where", 0.0, "Total > 0"),
            ],
            Self::ForeignKeys => &[
                ("Name", 180.0, "chosen by the server"),
                ("Columns", 130.0, "CustomerId"),
                ("Points to the table", 160.0, "dbo.Customers"),
                ("and its columns", 100.0, "Id"),
                ("When that is deleted", 125.0, "no action"),
                ("When it changes", 0.0, "no action"),
            ],
            Self::Checks => &[("Name", 220.0, "chosen by the server"), ("Has to be true", 0.0, "Total >= 0")],
        }
    }
    fn about(self) -> &'static str {
        match self {
            Self::Columns => "Deleting a column deletes what is in it.",
            Self::Indexes => "Columnstore, XML and other special indexes are not shown. They stay as they are.",
            Self::ForeignKeys => "CASCADE, SET NULL or SET DEFAULT say what happens here. Without one, the other row cannot be deleted.",
            Self::Checks => "The rows that are there have to fulfil a new one.",
        }
    }
}

/// An index, a foreign key or a check.
struct Part {
    from: Option<String>,
    /// As many as the section has heads.
    fields: Vec<Entity<InputState>>,
    unique: bool,
    /// A unique constraint, which has no included columns and no filter.
    constraint: bool,
    _events: Vec<Subscription>,
}

pub struct Designer {
    engine: Rc<Engine>,
    server: Arc<Server>,
    database: String,
    production: bool,
    /// The table as it was read. `None` while a new one is designed.
    old: Option<(i32, Arc<Details>)>,
    id: Option<i32>,
    schema: Entity<InputState>,
    name: Entity<InputState>,
    lines: Vec<Line>,
    /// Indexes, foreign keys and checks.
    parts: [Vec<Part>; 3],
    section: Section,
    state: State,
    error: Option<String>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _events: [Subscription; 2],
}

impl EventEmitter<DesignEvent> for Designer {}

impl Designer {
    /// Without an `id` it designs a new table.
    pub fn new(
        engine: Rc<Engine>,
        server: Arc<Server>,
        database: String,
        id: Option<i32>,
        production: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let schema = cx.new(|cx| InputState::new(window, cx).default_value("dbo"));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name of the table"));
        let events = [Self::watch(&schema, window, cx), Self::watch(&name, window, cx)];
        let mut d = Self {
            engine,
            server,
            database,
            production,
            old: None,
            id,
            schema,
            name,
            lines: vec![],
            parts: Default::default(),
            section: Section::Columns,
            state: State::Ready,
            error: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _events: events,
        };
        if id.is_some() {
            d.read(window, cx);
        } else {
            // What nearly every table begins with.
            let id = Field { name: "Id".into(), type_name: "int".into(), key: true, identity: true, ..Default::default() };
            d.add(id, window, cx);
        }
        d
    }

    fn watch(i: &Entity<InputState>, window: &Window, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe_in(i, window, |_, _, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::Change) {
                cx.emit(DesignEvent::Changed);
                cx.notify();
            }
        })
    }

    fn add(&mut self, f: Field, window: &mut Window, cx: &mut Context<Self>) {
        let computed = !f.computed.is_empty();
        let mut input = |text: String, hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(text));
        let name = input(f.name, "Name");
        let type_name = input(f.type_name, if computed { "computed" } else { "int, nvarchar(50)..." });
        let text = input(if computed { f.computed } else { f.default }, "");
        let events = [Self::watch(&name, window, cx), Self::watch(&type_name, window, cx), Self::watch(&text, window, cx)];
        self.lines.push(Line {
            from: f.from,
            name,
            type_name,
            text,
            nullable: f.nullable,
            key: f.key,
            identity: f.identity,
            computed,
            _events: events,
        });
    }

    fn parts_of(&self, s: Section) -> &[Part] {
        match s {
            Section::Columns => &[],
            Section::Indexes => &self.parts[0],
            Section::ForeignKeys => &self.parts[1],
            Section::Checks => &self.parts[2],
        }
    }
    fn parts_mut(&mut self, s: Section) -> &mut Vec<Part> {
        &mut self.parts[match s {
            Section::Columns | Section::Indexes => 0,
            Section::ForeignKeys => 1,
            Section::Checks => 2,
        }]
    }

    fn add_part(
        &mut self,
        s: Section,
        from: Option<String>,
        texts: Vec<String>,
        ticks: (bool, bool),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (unique, constraint) = ticks;
        let mut texts = texts.into_iter();
        let fields: Vec<_> = s
            .heads()
            .iter()
            .map(|h| {
                let text = texts.next().unwrap_or_default();
                // In a line that is there already an example would look like a value.
                let hint = if from.is_none() || h.2 == "no action" { h.2 } else { "" };
                cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(text))
            })
            .collect();
        let events = fields.iter().map(|f| Self::watch(f, window, cx)).collect();
        self.parts_mut(s).push(Part { from, fields, unique, constraint, _events: events });
    }

    fn choose(&mut self, s: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.section = s;
        // The field that had the keyboard is not there any more.
        window.focus(&self.focus, cx);
        self.touched(cx);
    }

    fn add_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let section = self.section;
        if section != Section::Columns {
            self.add_part(section, None, vec![], (false, false), window, cx);
            if let Some(f) = self.parts_of(section).last().and_then(|p| p.fields.first()).cloned() {
                f.update(cx, |i, cx| i.focus(window, cx));
            }
            self.scroll.scroll_to_item(self.parts_of(section).len() - 1, ScrollStrategy::Top);
            self.touched(cx);
            return;
        }
        self.add(Field { nullable: true, ..Default::default() }, window, cx);
        if let Some(l) = self.lines.last() {
            l.name.update(cx, |i, cx| i.focus(window, cx));
        }
        self.scroll.scroll_to_item(self.lines.len() - 1, ScrollStrategy::Top);
        self.touched(cx);
    }

    fn touched(&self, cx: &mut Context<Self>) {
        cx.emit(DesignEvent::Changed);
        cx.notify();
    }

    fn design(&self, cx: &App) -> Design {
        let text = |i: &Entity<InputState>| i.read(cx).value().trim().to_string();
        let one = |l: &Line| Field {
            from: l.from.clone(),
            name: text(&l.name),
            type_name: if l.computed { String::new() } else { text(&l.type_name) },
            nullable: l.nullable,
            key: l.key,
            identity: l.identity,
            default: if l.computed { String::new() } else { text(&l.text) },
            computed: if l.computed { text(&l.text) } else { String::new() },
        };
        // An empty line at the end is not meant yet.
        let blank =
            |f: &Field| f.from.is_none() && f.name.is_empty() && f.type_name.is_empty() && f.default.is_empty() && f.computed.is_empty();
        let mut fields: Vec<Field> = self.lines.iter().map(one).collect();
        while fields.last().is_some_and(blank) {
            fields.pop();
        }
        // The same for the others: a line without a word is not meant.
        let lines = |s: Section| {
            let read = |p: &Part| (p.from.clone(), p.fields.iter().map(text).collect::<Vec<_>>(), p.unique, p.constraint);
            self.parts_of(s).iter().map(read).filter(|p| p.0.is_some() || p.1.iter().any(|t| !t.is_empty())).collect::<Vec<_>>()
        };
        let mut design = Design { schema: text(&self.schema), name: text(&self.name), fields, ..Default::default() };
        for (from, t, unique, constraint) in lines(Section::Indexes) {
            let [name, columns, included, filter] = <[String; 4]>::try_from(t).unwrap_or_default();
            design.indexes.push(IndexPart { from, name, unique, constraint, columns, included, filter });
        }
        for (from, t, ..) in lines(Section::ForeignKeys) {
            let [name, columns, target, target_columns, on_delete, on_update] = <[String; 6]>::try_from(t).unwrap_or_default();
            design.foreign_keys.push(ForeignPart { from, name, columns, target, target_columns, on_delete, on_update });
        }
        for (from, t, ..) in lines(Section::Checks) {
            let [name, text] = <[String; 2]>::try_from(t).unwrap_or_default();
            design.checks.push(CheckPart { from, name, text });
        }
        design
    }

    pub fn has_changes(&self, cx: &App) -> bool {
        match &self.old {
            Some((_, old)) => self.design(cx) != Design::of(old),
            None => self.id.is_none() && (!self.name.read(cx).value().trim().is_empty() || self.lines.len() > 1),
        }
    }

    pub fn is_applying(&self) -> bool {
        self.state == State::Applying
    }

    pub fn status(&self, cx: &App) -> String {
        match self.state {
            State::Reading => "Reading the table...".into(),
            State::Checking => "Looking at the rows...".into(),
            State::Applying => "Changing the table...".into(),
            State::Ready if self.error.is_some() => "The table could not be read".into(),
            State::Ready if self.has_changes(cx) => "Not applied yet. Ctrl+S shows the SQL".into(),
            State::Ready => "No changes".into(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        // Only something that can be seen gets the keys.
        let field = match self.section {
            Section::Columns if self.id.is_none() => Some(&self.name),
            Section::Columns => self.lines.first().map(|l| &l.name),
            s => self.parts_of(s).first().and_then(|p| p.fields.first()),
        };
        match field {
            Some(f) => f.update(cx, |i, cx| i.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    // ---- Reading -------------------------------------------------------------------

    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.id else { return };
        self.state = State::Reading;
        let (server, database) = (self.server.clone(), self.database.clone());
        let work = self.engine.spawn(async move { server.details(&database, id).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |d, window, cx| {
                d.state = State::Ready;
                match done {
                    Ok(details) => d.show(details, window, cx),
                    Err(e) => d.error = Some(e.to_string()),
                }
                d.touched(cx);
            });
        })
        .detach();
    }

    fn show(&mut self, details: Details, window: &mut Window, cx: &mut Context<Self>) {
        // The field with the keyboard goes away with the others.
        let focused = self.focus.contains_focused(window, cx);
        self.error = None;
        let design = Design::of(&details);
        self.schema.update(cx, |i, cx| i.set_value(design.schema.clone(), window, cx));
        self.name.update(cx, |i, cx| i.set_value(design.name.clone(), window, cx));
        self.lines.clear();
        for f in design.fields {
            self.add(f, window, cx);
        }
        self.parts = Default::default();
        for i in design.indexes {
            self.add_part(Section::Indexes, i.from, vec![i.name, i.columns, i.included, i.filter], (i.unique, i.constraint), window, cx);
        }
        for f in design.foreign_keys {
            let texts = vec![f.name, f.columns, f.target, f.target_columns, f.on_delete, f.on_update];
            self.add_part(Section::ForeignKeys, f.from, texts, (false, false), window, cx);
        }
        for c in design.checks {
            self.add_part(Section::Checks, c.from, vec![c.name, c.text], (false, false), window, cx);
        }
        self.old = self.id.map(|id| (id, Arc::new(details)));
        if focused {
            self.focus(window, cx);
        }
    }

    pub fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, old)) = self.old.clone().filter(|_| self.has_changes(cx) && self.state == State::Ready) else { return };
        let me = cx.entity().downgrade();
        ask("Discard the changes?", vec!["The table stays as it is.".into()], "Discard", window, cx, move |window, cx| {
            let _ = me.update(cx, |d, cx| {
                d.show(Details::clone(&old), window, cx);
                d.touched(cx);
            });
        });
    }

    // ---- Applying --------------------------------------------------------------------

    fn say(&self, text: String, error: bool, cx: &mut Context<Self>) {
        cx.emit(DesignEvent::Notice { text, error });
    }

    /// Works out the steps, looks at the rows, and shows both. Only from there
    /// they can be carried out.
    pub fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != State::Ready || self.id.is_some() && self.old.is_none() {
            return;
        }
        let design = self.design(cx);
        let steps = match &self.old {
            Some((_, old)) => design.changes(old),
            None => design.create(),
        };
        let mut steps = match steps {
            Ok(s) => s,
            Err(wrong) => return self.say(wrong.join("\n"), true, cx),
        };
        if steps.script.is_empty() {
            return self.say("There are no changes.".into(), false, cx);
        }
        let Some((id, old)) = self.old.clone() else {
            self.show_steps(steps, window, cx);
            return;
        };
        self.state = State::Checking;
        let (server, database) = (self.server.clone(), self.database.clone());
        let work = self.engine.spawn(async move {
            let done = server.check_design(&database, id, &old, &mut steps).await;
            done.map(|()| steps)
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |d, window, cx| {
                d.state = State::Ready;
                match done {
                    // Somebody may have gone on typing.
                    Ok(_) if d.design(cx) != design => d.say("The design has changed meanwhile. Try again.".into(), false, cx),
                    Ok(steps) => d.show_steps(steps, window, cx),
                    Err(e) => d.say(e, true, cx),
                }
                d.touched(cx);
            });
        })
        .detach();
        self.touched(cx);
    }

    fn show_steps(&mut self, steps: Steps, window: &mut Window, cx: &mut Context<Self>) {
        let shown = steps.script.clone();
        let editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx).language("sql").default_value(shown);
            e.set_highlighter_factory(crate::highlight::factory(), cx);
            e
        });
        let place = format!("{}, {}", self.server.options().server, self.database);
        let (me, production, steps) = (cx.entity().downgrade(), self.production, Arc::new(steps));
        let new = self.old.is_none();
        window.open_dialog(cx, move |d, window, cx| {
            let height = window.viewport_size().height * 0.4;
            let (danger, muted, border) = (cx.theme().danger, cx.theme().muted_foreground, cx.theme().border);
            let loses = steps.notes.iter().any(|n| n.loses);
            let (apply_me, open_me, all, script) = (me.clone(), me.clone(), steps.clone(), steps.script.clone());
            let apply = Button::new("design-apply")
                .debug_selector(|| "design-apply".into())
                .label(if new {
                    "Create the table"
                } else if loses {
                    "Change it and lose that"
                } else {
                    "Change the table"
                })
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = apply_me.update(cx, |d, cx| d.apply(all.clone(), window, cx));
                });
            let open = Button::new("design-open").icon(Icon::new(IconName::FileCode)).label("Open as a query").ghost().on_click(
                move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = open_me.update(cx, |_, cx| cx.emit(DesignEvent::Open(script.clone())));
                },
            );
            let cancel = Button::new("design-cancel").label("Cancel").outline().on_click(|_, window, cx| window.close_dialog(cx));
            let place = div().when(production, |p| p.text_color(danger).font_weight(FontWeight::BOLD)).child(if production {
                format!("PRODUCTION: {place}")
            } else {
                place.clone()
            });
            let notes = steps.notes.iter().map(|n| div().text_sm().text_color(if n.loses { danger } else { muted }).child(n.text.clone()));
            d.title(if new { "Create this table?" } else { "Change the table?" })
                .w(px(860.0))
                .on_ok(|_, _, _| false)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(place)
                        .children(notes)
                        .child(
                            div().h(height).border_1().border_color(border).child(
                                Editor::new(&editor)
                                    .readonly(true)
                                    .h(relative(1.0))
                                    .bordered(false)
                                    .font_family("Consolas")
                                    .text_size(px(13.0)),
                            ),
                        )
                        .child(div().text_sm().text_color(muted).child("All of it happens, or nothing.")),
                )
                .footer(div().flex().justify_end().gap_2().child(open).child(cancel).child(if production || loses {
                    apply.danger()
                } else {
                    apply.primary()
                }))
        });
    }

    fn apply(&mut self, steps: Arc<Steps>, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return;
        }
        self.state = State::Applying;
        // Otherwise the button of the closed dialog would still have the keyboard.
        window.focus(&self.focus, cx);
        let design = self.design(cx);
        let title = format!("{}.{}", design.schema, design.name);
        let whole = format!("{}.{}", quote(&design.schema), quote(&design.name));
        let (server, database, old) = (self.server.clone(), self.database.clone(), self.old.clone());
        let work = self.engine.spawn(async move {
            server.apply_design(&database, old.as_ref().map(|(id, d)| (*id, &**d)), &steps).await?;
            match old {
                Some((id, _)) => Ok(Some(id)),
                None => server.object_id(&database, &whole).await,
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |d, window, cx| {
                d.state = State::Ready;
                match done {
                    Ok(id) => {
                        d.say(format!("{title} was {}.", if d.id.is_some() { "changed" } else { "created" }), false, cx);
                        cx.emit(DesignEvent::Applied { title });
                        // What is there now comes from the server.
                        d.id = id;
                        d.read(window, cx);
                    }
                    Err(e) => d.say(format!("Nothing was changed: {e}"), true, cx),
                }
                d.touched(cx);
            });
        })
        .detach();
        self.touched(cx);
    }

    // ---- Drawing -----------------------------------------------------------------------

    fn line(&self, i: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let l = self.lines.get(i)?;
        let busy = self.state != State::Ready;
        let new = l.from.is_none();
        let tick = |id: &'static str, on: bool, enabled: bool, set: fn(&mut Line, bool), cx: &mut Context<Self>| {
            let b = Checkbox::new((id, i)).checked(on).disabled(!enabled || busy).on_click(cx.listener(move |d, on: &bool, _, cx| {
                if let Some(l) = d.lines.get_mut(i) {
                    set(l, *on);
                }
                d.touched(cx);
            }));
            div().flex_none().w(px(70.0)).flex().justify_center().child(b)
        };
        let field = |s: &Entity<InputState>, enabled: bool| Input::new(s).small().disabled(!enabled || busy);
        Some(
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .w_full()
                .h(px(ROW))
                .child(tick(
                    "key",
                    l.key,
                    !l.computed,
                    |l, on| {
                        l.key = on;
                        // The server refuses a key that can be NULL.
                        l.nullable &= !on;
                    },
                    cx,
                ))
                .child(div().flex_none().w(px(NAME)).child(field(&l.name, true)))
                .child(div().flex_none().w(px(TYPE)).child(field(&l.type_name, !l.computed)))
                .child(tick("null", l.nullable, !l.key && !l.identity && !l.computed, |l, on| l.nullable = on, cx))
                .child(tick(
                    "numbered",
                    l.identity,
                    new && !l.computed,
                    |l, on| {
                        l.identity = on;
                        l.nullable &= !on;
                    },
                    cx,
                ))
                .child(tick(
                    "computed",
                    l.computed,
                    new,
                    |l, on| {
                        l.computed = on;
                        if on {
                            (l.identity, l.key, l.nullable) = (false, false, true);
                        }
                    },
                    cx,
                ))
                .child(div().flex_1().min_w(px(60.0)).child(field(&l.text, !l.identity).font_family("Consolas")))
                .child(
                    Button::new(("delete-column", i))
                        .icon(Icon::new(IconName::Close))
                        .accessibility_label("Delete this column")
                        .tooltip("Delete this column")
                        .xsmall()
                        .ghost()
                        .disabled(busy)
                        .on_click(cx.listener(move |d, _, _, cx| {
                            if i < d.lines.len() {
                                d.lines.remove(i);
                                d.touched(cx);
                            }
                        })),
                )
                .into_any_element(),
        )
    }

    /// A line of an index, a foreign key or a check.
    fn part(&self, i: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let section = self.section;
        let p = self.parts_of(section).get(i)?;
        let busy = self.state != State::Ready;
        let fields = section.heads().iter().zip(&p.fields).enumerate().map(|(n, ((_, width, _), f))| {
            let enabled = !busy && !(p.constraint && n > 1);
            let input = Input::new(f).small().disabled(!enabled);
            let place = div().when(*width > 0.0, |d| d.flex_none().w(px(*width))).when(*width == 0.0, |d| d.flex_1().min_w(px(110.0)));
            place.child(if n > 0 { input.font_family("Consolas") } else { input })
        });
        let unique = (section == Section::Indexes).then(|| {
            let b = Checkbox::new(("unique", i)).checked(p.unique).disabled(busy || p.constraint);
            div().flex_none().w(px(70.0)).flex().justify_center().child(b.on_click(cx.listener(move |d, on: &bool, _, cx| {
                if let Some(p) = d.parts_mut(section).get_mut(i) {
                    p.unique = *on;
                }
                d.touched(cx);
            })))
        });
        let delete = Button::new(("delete-part", i))
            .icon(Icon::new(IconName::Close))
            .accessibility_label("Delete this one")
            .tooltip("Delete this one")
            .xsmall()
            .ghost()
            .disabled(busy)
            .on_click(cx.listener(move |d, _, _, cx| {
                if i < d.parts_of(section).len() {
                    d.parts_mut(section).remove(i);
                    d.touched(cx);
                }
            }));
        let line = div().flex().items_center().gap_1().px_2().w_full().h(px(ROW)).children(unique).children(fields.collect::<Vec<_>>());
        Some(line.child(delete).into_any_element())
    }

    /// Adds an index, a foreign key or a check with these texts.
    #[cfg(test)]
    pub fn write_part(&mut self, s: Section, texts: &[&str], window: &mut Window, cx: &mut Context<Self>) {
        self.choose(s, window, cx);
        self.add_new(window, cx);
        let fields = self.parts_of(s).last().unwrap().fields.clone();
        for (f, t) in fields.iter().zip(texts) {
            f.update(cx, |i, cx| i.set_value((*t).to_string(), window, cx));
        }
    }
    /// The texts in the lines of a section.
    #[cfg(test)]
    pub fn part_texts(&self, s: Section, cx: &App) -> Vec<String> {
        let one = |p: &Part| p.fields.iter().map(|f| f.read(cx).value().to_string()).collect::<Vec<_>>().join("|");
        self.parts_of(s).iter().map(one).collect()
    }

    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        self.state == State::Ready && (self.id.is_none() || self.old.is_some())
    }
    /// Fills in a line as somebody would, or a new one.
    #[cfg(test)]
    pub fn write(&mut self, column: Option<&str>, name: &str, type_name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let at = match column {
            Some(c) => self.lines.iter().position(|l| l.name.read(cx).value() == c).unwrap(),
            None => {
                self.choose(Section::Columns, window, cx);
                self.add_new(window, cx);
                self.lines.len() - 1
            }
        };
        self.lines[at].name.update(cx, |i, cx| i.set_value(name.to_string(), window, cx));
        self.lines[at].type_name.update(cx, |i, cx| i.set_value(type_name.to_string(), window, cx));
        self.touched(cx);
    }
    #[cfg(test)]
    pub fn set_name(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |i, cx| i.set_value(name.to_string(), window, cx));
    }
    #[cfg(test)]
    pub fn columns(&self, cx: &App) -> Vec<String> {
        self.design(cx).fields.iter().map(|f| format!("{} {}", f.name, f.type_name)).collect()
    }
}

impl Render for Designer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border, danger) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger);
        let (busy, changed) = (self.state != State::Ready, self.has_changes(cx));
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
            .child(div().w(px(120.0)).child(Input::new(&self.schema).small().disabled(self.id.is_some() || busy)))
            .child(div().w(px(260.0)).child(Input::new(&self.name).small().disabled(busy)))
            .child(div().flex_1())
            .child(
                Button::new("design-discard")
                    .icon(Icon::new(IconName::Undo2))
                    .label("Discard")
                    .small()
                    .ghost()
                    .disabled(busy || !changed || self.old.is_none())
                    .on_click(cx.listener(|d, _, window, cx| d.discard(window, cx))),
            )
            .child(
                Button::new("design-preview")
                    .icon(Icon::new(IconName::Check))
                    .label("Preview and apply...")
                    .small()
                    .primary()
                    .disabled(busy || !changed)
                    .on_click(cx.listener(|d, _, window, cx| d.preview(window, cx))),
            );
        let section = self.section;
        let sections = div().flex().flex_none().gap_1().px_2().py_1().children(Section::ALL.map(|s| {
            let count = if s == Section::Columns { self.lines.len() } else { self.parts_of(s).len() };
            let b = Button::new(s.title()).label(format!("{} ({count})", s.title())).small().aria_selected(s == section);
            let b = if s == section { b.secondary() } else { b.ghost() };
            b.on_click(cx.listener(move |d, _, window, cx| d.choose(s, window, cx)))
        }));
        let title = |t: &'static str, w: f32| div().flex_none().w(px(w)).child(t);
        let tick = |t: &'static str| title(t, 70.0).flex().justify_center();
        let head = div().flex().flex_none().gap_1().px_2().py_1().text_xs().text_color(muted);
        let head = if section != Section::Columns {
            head.when(section == Section::Indexes, |h| h.child(tick("Unique")))
                .children(section.heads().iter().map(|(t, w, _)| if *w > 0.0 { title(t, *w) } else { div().flex_1().child(*t) }))
        } else {
            head.child(tick("Key"))
                .child(title("Name", NAME))
                .child(title("Type", TYPE))
                .child(tick("NULL"))
                .child(tick("Numbered"))
                .child(tick("Computed"))
                .child(div().flex_1().min_w(px(60.0)).truncate().child("Default, or the formula"))
                .child(title("", 24.0))
        };
        let count = if section == Section::Columns { self.lines.len() } else { self.parts_of(section).len() };
        let list = uniform_list(
            section.title(),
            count,
            cx.processor(move |d: &mut Self, range: std::ops::Range<usize>, _, cx| {
                let one = |i| if section == Section::Columns { d.line(i, cx) } else { d.part(i, cx) };
                range.filter_map(one).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let body = match (&self.error, self.id.is_some() && self.old.is_none()) {
            (Some(e), _) => div().p_3().text_color(danger).child(e.clone()).into_any_element(),
            (_, true) => div().p_3().text_color(muted).child("Reading the table...").into_any_element(),
            _ => div()
                .size_full()
                .flex()
                .flex_col()
                .child(sections)
                .child(head)
                .child(div().flex_1().min_h_0().child(list))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_3()
                        .p_2()
                        .border_t_1()
                        .border_color(border)
                        .child(
                            Button::new("add-column")
                                .icon(Icon::new(IconName::Plus))
                                .label(section.add())
                                .small()
                                .outline()
                                .disabled(busy)
                                .on_click(cx.listener(|d, _, window, cx| d.add_new(window, cx))),
                        )
                        .child(div().text_xs().text_color(muted).child(section.about())),
                )
                .into_any_element(),
        };
        div().size_full().flex().flex_col().track_focus(&self.focus).child(bar).child(div().flex_1().min_h_0().child(body))
    }
}
