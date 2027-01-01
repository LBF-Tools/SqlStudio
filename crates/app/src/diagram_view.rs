//! The tables of a database and their foreign keys as a picture. Only for looking:
//! nothing is changed here.

use crate::grid::{clip, counted, rect};
use crate::picture::{Camera, Picture, READABLE};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::*;
use meta::diagram::{Card, Diagram, HEAD, Line, ROW, Shown, Tables, WIDTH};
use meta::{Catalog, Kind, Object, Server};
use session::Engine;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// From here on the names of tables are drawn, in letters that do not shrink.
const NAMED: f32 = 0.25;
/// More tables than this without any line between them say nothing.
const FEW: usize = 300;

pub enum DiagramEvent {
    /// The status bar has news.
    Changed,
    /// Show how a table is made.
    Script(Object),
    Notice {
        text: String,
        error: bool,
    },
}

pub struct DiagramView {
    engine: Rc<Engine>,
    server: Arc<Server>,
    database: String,
    reading: bool,
    error: Option<String>,
    catalog: Option<Arc<Catalog>>,
    tables: Tables,
    shown: Shown,
    diagram: Arc<Diagram>,
    /// Counts layouts, so that an old one cannot replace a newer one.
    asked: u64,
    selected: Option<usize>,
    /// The picture is new, so all of it should be seen once its place is known.
    fit_soon: bool,
    camera: Camera,
    find: Entity<InputState>,
    focus: FocusHandle,
    _find: Subscription,
}

impl EventEmitter<DiagramEvent> for DiagramView {}

impl DiagramView {
    /// `table` is the one it is about, or `None` for all of the database.
    pub fn new(
        engine: Rc<Engine>,
        server: Arc<Server>,
        database: String,
        table: Option<i32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find a table"));
        let events = cx.subscribe_in(&find, window, |v: &mut Self, _, e: &InputEvent, _, cx| match e {
            InputEvent::Change => v.find(false, cx),
            InputEvent::PressEnter { .. } => v.find(true, cx),
            _ => {}
        });
        let mut v = Self {
            engine,
            server,
            database,
            reading: false,
            error: None,
            catalog: None,
            tables: table.map_or(Tables::Related, |t| Tables::Around(t, 1)),
            shown: Shown::Keys,
            diagram: Arc::default(),
            asked: 0,
            selected: None,
            fit_soon: true,
            camera: Camera::default(),
            find,
            focus: cx.focus_handle(),
            _find: events,
        };
        v.read(cx);
        v
    }

    pub fn status(&self) -> String {
        if self.error.is_some() {
            return "The tables could not be read".into();
        }
        let d = &self.diagram;
        match self.reading {
            true if d.cards.is_empty() => "Reading the tables...".into(),
            _ => {
                let (tables, keys) = (d.cards.len() as u64, d.lines.len() as u64);
                format!("{}, {}. F5 reads again", counted(tables, "table", "tables"), counted(keys, "foreign key", "foreign keys"))
            }
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    pub fn read(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.reading, true) {
            return;
        }
        let (server, database, old) = (self.server.clone(), self.database.clone(), self.catalog.clone());
        let work = self.engine.spawn(async move {
            // What was read before saves most of the work.
            let old = old.or_else(|| server.remembered(&database).map(Arc::new));
            server.catalog(&database, old.as_deref()).await
        });
        cx.spawn(async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update(cx, |v, cx| {
                v.reading = false;
                match done {
                    Ok(c) => {
                        (v.error, v.catalog) = (None, Some(Arc::new(c)));
                        v.arrange(false, cx);
                    }
                    Err(e) => v.error = Some(e.to_string()),
                }
                cx.emit(DiagramEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.emit(DiagramEvent::Changed);
        cx.notify();
    }

    /// Works out where everything stands. `fit` shows all of it afterwards.
    fn arrange(&mut self, fit: bool, cx: &mut Context<Self>) {
        let Some(c) = self.catalog.clone() else { return };
        self.asked += 1;
        self.fit_soon |= fit;
        let (number, tables, shown) = (self.asked, self.tables, self.shown);
        let work = cx.background_executor().spawn(async move {
            let d = Diagram::of(&c, tables, shown);
            // Without a single key, a few tables alone are better than nothing.
            let few = c.of_kind(Kind::Table).len() <= FEW;
            if d.cards.is_empty() && tables == Tables::Related && few { Diagram::of(&c, Tables::All, shown) } else { d }
        });
        cx.spawn(async move |this, cx| {
            let d = work.await;
            let _ = this.update(cx, |v, cx| {
                if v.asked != number {
                    return;
                }
                let chosen = v.selected.map(|i| v.diagram.cards[i].id);
                v.diagram = Arc::new(d);
                v.selected = chosen.and_then(|id| v.diagram.cards.iter().position(|c| c.id == id));
                cx.emit(DiagramEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_tables(&mut self, t: Tables, cx: &mut Context<Self>) {
        self.tables = t;
        self.arrange(true, cx);
    }

    fn set_shown(&mut self, s: Shown, cx: &mut Context<Self>) {
        self.shown = s;
        self.arrange(true, cx);
    }

    fn select(&mut self, i: Option<usize>, cx: &mut Context<Self>) {
        self.selected = i;
        cx.notify();
    }

    fn reveal(&mut self, i: usize, cx: &mut Context<Self>) {
        self.select(Some(i), cx);
        let c = &self.diagram.cards[i];
        self.bring((c.x, c.y, WIDTH, c.h), 24.0, cx);
    }

    /// Goes to the table whose name fits best, or with `next` to the one after it.
    fn find(&mut self, next: bool, cx: &mut Context<Self>) {
        let text = self.find.read(cx).value().trim().to_lowercase();
        if text.is_empty() {
            return;
        }
        let name = |c: &Card| c.title.to_lowercase();
        let mut hits: Vec<usize> = (0..self.diagram.cards.len()).filter(|i| name(&self.diagram.cards[*i]).contains(&text)).collect();
        let short = |i: &usize| {
            let n = name(&self.diagram.cards[*i]);
            let own = n.split_once('.').map_or(n.as_str(), |n| n.1).to_string();
            (own != text, !own.starts_with(&text), own.len(), n)
        };
        hits.sort_by_cached_key(short);
        let now = self.selected.filter(|_| next).and_then(|s| hits.iter().position(|h| *h == s));
        if let Some(i) = hits.get(now.map_or(0, |n| (n + 1) % hits.len())) {
            self.reveal(*i, cx);
        }
    }

    fn key(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if k.modifiers.alt || k.modifiers.platform || k.modifiers.control {
            return;
        }
        let key = k.key.as_str();
        let side = match key {
            "left" => (-1.0, 0.0),
            "right" => (1.0, 0.0),
            "up" => (0.0, -1.0),
            "down" => (0.0, 1.0),
            "escape" if self.selected.is_some() => {
                self.select(None, cx);
                return cx.stop_propagation();
            }
            "enter" => {
                if let Some(i) = self.selected {
                    self.around(i, cx);
                    cx.stop_propagation();
                }
                return;
            }
            _ => {
                self.zoom_key(key, cx);
                return;
            }
        };
        cx.stop_propagation();
        let middle = |c: &Card| (c.x + WIDTH / 2.0, c.y + c.h / 2.0);
        let Some(now) = self.selected.map(|i| middle(&self.diagram.cards[i])) else {
            if !self.diagram.cards.is_empty() {
                self.reveal(0, cx);
            }
            return;
        };
        // The nearest one on that side; what lies askew counts as further away.
        let far = |c: &Card| {
            let (dx, dy) = (middle(c).0 - now.0, middle(c).1 - now.1);
            let (along, across) = (dx * side.0 + dy * side.1, (dx * side.1).abs() + (dy * side.0).abs());
            (along > 1.0).then_some(along + across * 2.0)
        };
        let all = self.diagram.cards.iter().enumerate().filter_map(|(i, c)| Some((i, far(c)?)));
        if let Some((i, _)) = all.min_by(|a, b| a.1.total_cmp(&b.1)) {
            self.reveal(i, cx);
        }
    }

    /// Only a table and those right beside it. Again for the same one takes a step
    /// further.
    fn around(&mut self, i: usize, cx: &mut Context<Self>) {
        let id = self.diagram.cards[i].id;
        self.selected = Some(i);
        self.set_tables(
            match self.tables {
                Tables::Around(t, far) if t == id => Tables::Around(id, far + 1),
                _ => Tables::Around(id, 1),
            },
            cx,
        );
    }

    fn save(&self, cx: &mut Context<Self>) {
        let d = self.diagram.clone();
        let folder = std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Documents")).filter(|p| p.is_dir()).unwrap_or_default();
        let asked = cx.prompt_for_new_path(&folder, Some(&format!("{}.svg", self.database)));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut path))) = asked.await else { return };
            if path.extension().is_none() {
                path.set_extension("svg");
            }
            let to = path.clone();
            let saved = cx.background_executor().spawn(async move { std::fs::write(&to, d.to_svg()) }).await;
            let _ = this.update(cx, |_, cx| {
                cx.emit(match saved {
                    Ok(()) => DiagramEvent::Notice { text: format!("Saved the picture to {}.", path.display()), error: false },
                    Err(e) => {
                        DiagramEvent::Notice { text: format!("The picture could not be saved to {}: {e}", path.display()), error: true }
                    }
                });
            });
        })
        .detach();
    }

    // ---- Drawing -------------------------------------------------------------------

    /// What the chosen table has to do with others, in words.
    fn words(&self, i: usize) -> String {
        let d = &self.diagram;
        let part = |l: &Line, other: usize| {
            let columns: Vec<String> = l.columns.iter().map(|(a, b)| format!("{a} = {b}")).collect();
            format!("{} ({})", d.cards[other].title, columns.join(", "))
        };
        let to: Vec<String> = d.lines.iter().filter(|l| l.from == i).map(|l| part(l, l.to)).collect();
        let by: Vec<String> = d.lines.iter().filter(|l| l.to == i && l.from != i).map(|l| part(l, l.from)).collect();
        let mut out = vec![];
        if !to.is_empty() {
            out.push(format!("Refers to {}.", to.join(", ")));
        }
        if !by.is_empty() {
            out.push(format!("Is referred to by {}.", by.join(", ")));
        }
        if out.is_empty() {
            out.push("Has no foreign keys to the tables shown here.".into());
        }
        out.join(" ")
    }

    fn bar(&self, cx: &mut Context<Self>) -> Div {
        let choice = |id: &'static str, on: bool| {
            let b = Button::new(id).label(id).small().aria_selected(on);
            if on { b.secondary() } else { b.ghost() }
        };
        let around = match self.tables {
            Tables::Around(id, far) => {
                let name = self.catalog.as_ref().and_then(|c| c.object(id)).map(Object::title).unwrap_or_default();
                Some((name, far))
            }
            _ => None,
        };
        let columns = [("Names", Shown::None), ("Keys", Shown::Keys), ("All columns", Shown::All)];
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                choice("Related tables", self.tables == Tables::Related)
                    .on_click(cx.listener(|v, _, _, cx| v.set_tables(Tables::Related, cx))),
            )
            .child(choice("All tables", self.tables == Tables::All).on_click(cx.listener(|v, _, _, cx| v.set_tables(Tables::All, cx))))
            .children(around.map(|(name, far)| {
                let label = format!("Around {name}{}", if far > 1 { format!(", {far} steps") } else { String::new() });
                Button::new("around").label(label).small().secondary().tooltip("One step further").on_click(cx.listener(|v, _, _, cx| {
                    if let Tables::Around(id, far) = v.tables {
                        v.set_tables(Tables::Around(id, far + 1), cx);
                    }
                }))
            }))
            .child(div().w(px(1.0)).h(px(16.0)).mx_1().bg(cx.theme().border))
            .children(columns.map(|(name, s)| choice(name, self.shown == s).on_click(cx.listener(move |v, _, _, cx| v.set_shown(s, cx)))))
            .child(div().flex_1())
            .child(div().w(px(170.0)).child(Input::new(&self.find).small()))
            .child(
                Button::new("diagram-save")
                    .icon(Icon::new(IconName::Download))
                    .label("Save as SVG...")
                    .small()
                    .ghost()
                    .on_click(cx.listener(|v, _, _, cx| v.save(cx))),
            )
    }

    fn about(&self, i: usize, cx: &mut Context<Self>) -> Div {
        let object = self.catalog.as_ref().and_then(|c| c.object(self.diagram.cards[i].id)).cloned();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(self.diagram.cards[i].title.clone()))
            .child(div().flex_1().min_w_0().max_h(px(60.0)).overflow_hidden().text_color(cx.theme().muted_foreground).child(self.words(i)))
            .child(
                Button::new("diagram-around")
                    .icon(Icon::new(IconName::Search))
                    .label("Only around it")
                    .small()
                    .ghost()
                    .tooltip("Double-click or Enter")
                    .on_click(cx.listener(move |v, _, _, cx| v.around(i, cx))),
            )
            .children(object.map(|o| {
                Button::new("diagram-script")
                    .icon(Icon::new(IconName::FileCode))
                    .label("Script")
                    .small()
                    .ghost()
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(DiagramEvent::Script(o.clone()))))
            }))
    }

    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        !self.reading && !self.diagram.cards.is_empty() && !self.fit_soon
    }
    /// The titles, with a star for the chosen one.
    #[cfg(test)]
    pub fn titles(&self) -> Vec<String> {
        let one = |(i, c): (usize, &Card)| format!("{}{}", c.title, if self.selected == Some(i) { "*" } else { "" });
        self.diagram.cards.iter().enumerate().map(one).collect()
    }
    #[cfg(test)]
    pub fn middle(&self, i: usize) -> Point<Pixels> {
        let c = &self.diagram.cards[i];
        self.camera.in_window((c.x + WIDTH / 2.0, c.y + c.h / 2.0))
    }
    #[cfg(test)]
    pub fn chosen_words(&self) -> String {
        self.selected.map(|i| self.words(i)).unwrap_or_default()
    }
}

impl Picture for DiagramView {
    fn camera(&self) -> &Camera {
        &self.camera
    }
    fn camera_mut(&mut self) -> &mut Camera {
        &mut self.camera
    }
    fn whole(&self) -> (f32, f32) {
        (self.diagram.width, self.diagram.height)
    }
    fn handle(&self) -> &FocusHandle {
        &self.focus
    }
    fn clicked(&mut self, at: (f32, f32), twice: bool, _: &mut Window, cx: &mut Context<Self>) {
        match self.diagram.card_at(at.0, at.1) {
            Some(i) if twice => self.around(i, cx),
            hit => self.select(hit, cx),
        }
    }
}

impl Render for DiagramView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.fit_soon && !self.diagram.cards.is_empty() {
            let whole = self.whole();
            self.fit_soon = !self.camera.fit(whole);
            if self.fit_soon {
                // Its size is known only after it was drawn once.
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(10)).await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
        }
        let line = |t: String, color| div().flex_none().px_3().py_1().text_sm().text_color(color).child(t);
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let say = match () {
            () if self.error.is_some() || !self.diagram.cards.is_empty() => None,
            () if self.reading || self.catalog.is_none() => Some("Reading the tables..."),
            () if self.catalog.as_ref().is_some_and(|c| !c.of_kind(Kind::Table).is_empty()) => {
                Some("No table here refers to another one with a foreign key. All tables shows them without lines.")
            }
            () => Some("There are no tables in this database."),
        };
        let painter = Painter {
            diagram: self.diagram.clone(),
            at: self.camera.at,
            zoom: self.camera.zoom,
            selected: self.selected,
            dragging: self.camera.is_dragged(),
        };
        let spoken = self.selected.map(|i| {
            let (c, z) = (&self.diagram.cards[i], self.camera.zoom);
            let (x, y) = self.camera.seen((c.x, c.y));
            crate::shared::spoken(
                "current-table",
                Role::TreeItem,
                format!("{}. {}", c.title, self.words(i)),
                rect(x, y, WIDTH * z, c.h * z),
            )
        });
        let picture = self.surface("diagram-picture", move |b, window, cx| painter.paint(b, window, cx), cx).children(spoken);
        let about = self.selected.map(|i| self.about(i, cx));
        div()
            .id("diagram")
            .role(Role::Tree)
            .aria_label("Diagram of tables. The arrow keys move between them.")
            .key_context("Diagram")
            .size_full()
            .flex()
            .flex_col()
            .child(self.bar(cx))
            .children(self.error.clone().map(|e| line(format!("{e} Press F5 to try again."), danger)))
            .children(say.map(|t| line(t.into(), muted)))
            .children(about)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    // Only here, so that the arrows still work in the field above.
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(|v, e: &KeyDownEvent, _, cx| v.key(e, cx)))
                    .child(picture)
                    .child(self.zoom_bar(cx)),
            )
    }
}

struct Painter {
    diagram: Arc<Diagram>,
    at: (f32, f32),
    zoom: f32,
    selected: Option<usize>,
    dragging: bool,
}

impl Painter {
    fn paint(&self, area: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        window.set_window_cursor_style(if self.dragging { CursorStyle::ClosedHand } else { CursorStyle::Arrow });
        clip(area, window, |window| {
            let z = self.zoom;
            let (left, top) = (f32::from(area.origin.x), f32::from(area.origin.y));
            let (right, bottom) = (left + f32::from(area.size.width), top + f32::from(area.size.height));
            let seen = |x: f32, y: f32| (left + self.at.0 + x * z, top + self.at.1 + y * z);
            let d = &self.diagram;
            let of_chosen = |l: &Line| self.selected.is_some_and(|s| l.from == s || l.to == s);
            let (quiet, strong) = (cx.theme().muted_foreground, cx.theme().blue);
            let near: HashSet<usize> = d.lines.iter().filter(|l| of_chosen(l)).flat_map(|l| [l.from, l.to]).collect();
            // Lines first, so that the cards lie on them, and the chosen ones last.
            for chosen in [false, true] {
                for l in d.lines.iter().filter(|l| of_chosen(l) == chosen) {
                    let color = match (chosen, self.selected) {
                        (true, _) => strong,
                        (false, Some(_)) => quiet.opacity(0.25),
                        (false, None) => quiet.opacity(0.7),
                    };
                    let t = (if chosen { 2.0 } else { 1.2 } * z).max(1.0);
                    for p in l.points.windows(2) {
                        let ((x1, y1), (x2, y2)) = (seen(p[0].0, p[0].1), seen(p[1].0, p[1].1));
                        let (x, y, x2, y2) = (x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2));
                        if x <= right && x2 >= left && y <= bottom && y2 >= top {
                            window.paint_quad(fill(rect(x - t / 2.0, y - t / 2.0, x2 - x + t, y2 - y + t), color));
                        }
                    }
                    // A dot where the table is that it refers to.
                    if let Some((x, y)) = l.points.last().map(|p| seen(p.0, p.1)) {
                        let r = (3.5 * z).max(1.5);
                        window.paint_quad(fill(rect(x - r, y - r, r * 2.0, r * 2.0), color).corner_radii(px(r)));
                    }
                }
            }
            for (i, c) in d.cards.iter().enumerate() {
                let (x, y) = seen(c.x, c.y);
                if x <= right && x + WIDTH * z >= left && y <= bottom && y + c.h * z >= top {
                    let faded = self.selected.is_some_and(|s| s != i) && !near.contains(&i);
                    self.card(c, (x, y), self.selected == Some(i), faded, window, cx);
                }
            }
        });
    }

    fn card(&self, c: &Card, (x, y): (f32, f32), chosen: bool, faded: bool, window: &mut Window, cx: &mut App) {
        let (z, t) = (self.zoom, cx.theme());
        let light = if faded { 0.45 } else { 1.0 };
        let (back, head, border) = (t.popover, t.secondary, t.border);
        let (text, quiet, ring, key) =
            (t.popover_foreground.opacity(light), t.muted_foreground.opacity(light), t.blue, t.warning.opacity(light));
        let (w, h) = (WIDTH * z, c.h * z);
        let (b, round) = (rect(x, y, w, h), px(5.0 * z));
        if z < NAMED && !chosen {
            // From far away one shape is enough, also for thousands of them.
            window.paint_quad(fill(b, if faded { head.opacity(0.5) } else { head }));
            return;
        }
        window.paint_quad(fill(b, back).corner_radii(round));
        window.paint_quad(fill(rect(x, y, w, HEAD.min(c.h) * z), head).corner_radii(round));
        window.paint_quad(
            outline(b, if chosen { ring } else { border }, BorderStyle::Solid).corner_radii(round).border_widths(px(if chosen {
                2.0
            } else {
                1.0
            })),
        );
        if z < NAMED {
            return;
        }
        let mut put = |t: &str, left: f32, room: f32, top: f32, size: f32, bold: bool, end: bool, color: Hsla| {
            let mut f = font("Segoe UI");
            if bold {
                f.weight = FontWeight::SEMIBOLD;
            }
            // Roughly what fits. The rest is cut off with dots.
            let most = (room / (size * 0.52)) as usize;
            let t: SharedString = if t.chars().count() > most {
                format!("{}...", t.chars().take(most.saturating_sub(2)).collect::<String>())
            } else {
                t.into()
            }
            .into();
            let run = TextRun { len: t.len(), font: f, color, background_color: None, underline: None, strikethrough: None };
            let line = window.text_system().shape_line(t, px(size), &[run], None);
            let left = if end { left + room - f32::from(line.width) } else { left };
            let _ = line.paint(point(px(left), px(top)), px(size * 1.3), TextAlign::Left, None, window, cx);
        };
        if z < READABLE {
            return put(&c.title, x + 4.0, w - 8.0, y + 2.0, 10.0, true, false, text);
        }
        put(&c.title, x + 9.0 * z, w - 18.0 * z, y + 6.0 * z, 12.5 * z, true, false, text);
        for (i, r) in c.rows.iter().enumerate() {
            let top = y + (HEAD + i as f32 * ROW + 2.0) * z;
            // The key of the table is bold, one to another table has its own colour.
            put(&r.name, x + 9.0 * z, w * 0.62 - 9.0 * z, top, 11.0 * z, r.primary, false, if r.foreign { key } else { text });
            let ty = if r.nullable { format!("{} null", r.type_name) } else { r.type_name.clone() };
            put(&ty, x + w * 0.62, w * 0.38 - 9.0 * z, top, 10.0 * z, false, true, quiet);
        }
    }
}
