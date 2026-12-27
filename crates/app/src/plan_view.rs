//! Shows execution plans: the operators as a picture that can be moved and
//! zoomed, and beside it what is worth knowing.

use crate::grid::{clip, rect};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use plan::{Difference, Finding, Layout, Node, Plan, Property, Severity, Statement, count};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

/// The size of a place in the picture and of the card in it, without zoom.
const PLACE: (f32, f32) = (236.0, 104.0);
const CARD: (f32, f32) = (196.0, 84.0);
const MARGIN: f32 = 20.0;
const ZOOM: (f32, f32) = (0.05, 2.0);
/// Text smaller than this cannot be read, so it is not drawn.
const READABLE: f32 = 0.6;
/// From here on only the name is drawn, and below it nothing but the shares.
const NAMED: f32 = 0.3;
const SIDE: f32 = 340.0;
const LIST: f32 = 240.0;
/// Statements in the list. A loop can make very many.
const LISTED: usize = 500;

pub enum PlanEvent {
    /// A script for a new tab.
    Open(String),
}

/// One statement that has a plan.
#[derive(Clone, Copy)]
struct Place {
    plan: usize,
    statement: usize,
}

#[derive(Clone, Copy)]
struct Drag {
    mouse: Point<Pixels>,
    from: (f32, f32),
    moved: bool,
}

/// What a plan is of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Moment {
    /// An estimate, or a query that has ended.
    Whole,
    /// The query runs, and its rows are counted.
    Running,
    /// It has ended, and this is how far it was when it was looked at last.
    LastLook,
}

pub struct PlanView {
    moment: Moment,
    plans: Vec<Arc<Plan>>,
    /// What to call each plan when they are to be compared. Otherwise empty.
    names: Vec<String>,
    places: Vec<Place>,
    shown: usize,
    layout: Rc<Layout>,
    /// The selected operator, with all its details.
    selected: Option<usize>,
    details: Vec<Property>,
    zoom: f32,
    /// Where the picture starts inside of its area.
    at: (f32, f32),
    drag: Option<Drag>,
    area: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
}

impl EventEmitter<PlanEvent> for PlanView {}

impl PlanView {
    pub fn new(plans: Vec<Arc<Plan>>, cx: &mut Context<Self>) -> Self {
        let statements = |(i, p): (usize, &Arc<Plan>)| {
            let with_plan = p.statements.iter().enumerate().filter(|s| !s.1.nodes.is_empty());
            with_plan.map(|s| Place { plan: i, statement: s.0 }).collect::<Vec<_>>()
        };
        let places: Vec<Place> = plans.iter().enumerate().flat_map(statements).collect();
        let mut v = Self {
            moment: Moment::Whole,
            plans,
            names: vec![],
            places,
            shown: 0,
            layout: Rc::default(),
            selected: None,
            details: vec![],
            zoom: 1.0,
            at: (0.0, 0.0),
            drag: None,
            area: Rc::default(),
            focus: cx.focus_handle(),
        };
        // The one that took longest is the one people look for.
        let weights = v.weights();
        let first = (0..weights.len()).max_by(|a, b| weights[*a].total_cmp(&weights[*b]).then(b.cmp(a))).unwrap_or(0);
        v.show(first, cx);
        v
    }

    /// The plan of a query that runs now.
    pub fn running(plan: Arc<Plan>, cx: &mut Context<Self>) -> Self {
        let mut v = Self::new(vec![plan], cx);
        v.moment = Moment::Running;
        v
    }

    /// Several plans to compare, with what to call each.
    pub fn compare(named: Vec<(String, Arc<Plan>)>, cx: &mut Context<Self>) -> Self {
        let (names, plans) = named.into_iter().unzip();
        let mut v = Self::new(plans, cx);
        v.names = names;
        v
    }

    /// Adds another plan to compare with those that are here.
    pub fn compare_with(&mut self, name: String, plan: Arc<Plan>, cx: &mut Context<Self>) {
        let mut all: Vec<(String, Arc<Plan>)> = self.plans.iter().enumerate().map(|(i, p)| (self.name(i), p.clone())).collect();
        all.push((name, plan));
        *self = Self { focus: self.focus.clone(), area: self.area.clone(), ..Self::compare(all, cx) };
        // The new one is what somebody wants to see.
        self.show(self.places.len().saturating_sub(1), cx);
    }

    fn name(&self, plan: usize) -> String {
        self.names
            .get(plan)
            .cloned()
            .unwrap_or_else(|| if self.plans.len() > 1 { format!("Plan {}", plan + 1) } else { "The plan here".into() })
    }

    /// What the shown plan does that another one does not, and the other way
    /// around. The other one is the first that is not shown, and of it the
    /// statement at the same position.
    fn differences(&self) -> Option<(String, Difference)> {
        let here = self.places.get(self.shown).filter(|_| self.names.len() > 1)?;
        let position = self.places[..self.shown].iter().filter(|p| p.plan == here.plan).count();
        let other = self.places.iter().find(|p| p.plan != here.plan)?.plan;
        let there = self.places.iter().filter(|p| p.plan == other).nth(position)?;
        let of = |p: &Place| &self.plans[p.plan].statements[p.statement];
        Some((self.name(there.plan), Difference::of(of(here), of(there))))
    }

    /// Shows newer counts of the same query. The picture stays where it is, unless
    /// the script has come to another statement.
    pub fn count_on(&mut self, plan: Arc<Plan>, cx: &mut Context<Self>) {
        let shape = |s: &Statement| s.nodes.iter().map(|n| (n.id, n.parent)).collect::<Vec<_>>();
        let same = self.statement().zip(plan.statements.iter().find(|s| !s.nodes.is_empty())).is_some_and(|(a, b)| shape(a) == shape(b));
        if !same {
            *self = Self { focus: self.focus.clone(), area: self.area.clone(), ..Self::running(plan, cx) };
            cx.notify();
            return;
        }
        self.plans = vec![plan];
        self.select(self.selected, cx);
    }

    /// The query has ended.
    pub fn ended(&mut self, cx: &mut Context<Self>) {
        if self.moment == Moment::Running {
            self.moment = Moment::LastLook;
            cx.notify();
        }
    }

    pub fn moment(&self) -> Moment {
        self.moment
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    pub fn len(&self) -> usize {
        self.places.len()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    /// The plan on the screen, for saving it.
    pub fn plan(&self) -> Option<Arc<Plan>> {
        self.places.get(self.shown).map(|p| self.plans[p.plan].clone())
    }

    fn statement(&self) -> Option<&Statement> {
        self.places.get(self.shown).map(|p| &self.plans[p.plan].statements[p.statement])
    }

    /// The part each statement has in all of them, by time or else by cost.
    fn weights(&self) -> Vec<f64> {
        let all: Vec<&Statement> = self.places.iter().map(|p| &self.plans[p.plan].statements[p.statement]).collect();
        let timed = all.iter().any(|s| s.time.is_some_and(|t| t.elapsed > 0.0));
        let one = |s: &&Statement| if timed { s.time.map_or(0.0, |t| t.elapsed) } else { s.cost };
        let whole: f64 = all.iter().map(one).sum();
        all.iter().map(|s| if whole > 0.0 { one(s) / whole } else { 0.0 }).collect()
    }

    fn show(&mut self, i: usize, cx: &mut Context<Self>) {
        self.shown = i;
        self.layout = Rc::new(self.statement().map(Statement::layout).unwrap_or_default());
        self.at = (0.0, 0.0);
        self.zoom = 1.0;
        self.select(None, cx);
    }

    fn select(&mut self, node: Option<usize>, cx: &mut Context<Self>) {
        self.selected = node;
        let place = self.places.get(self.shown).copied();
        self.details = match (node, place) {
            (Some(n), Some(p)) => self.plans[p.plan].properties(p.statement, n),
            (None, Some(p)) => self.plans[p.plan].statement_properties(p.statement),
            _ => vec![],
        };
        cx.notify();
    }

    // ---- The picture -------------------------------------------------------------

    fn size(&self) -> (f32, f32) {
        let area = self.area.get().size;
        (f32::from(area.width), f32::from(area.height))
    }

    /// Where a node's card is, inside of the area.
    fn card(&self, i: usize) -> (f32, f32) {
        let (c, r) = self.layout.cells[i];
        (self.at.0 + (MARGIN + c as f32 * PLACE.0) * self.zoom, self.at.1 + (MARGIN + r as f32 * PLACE.1) * self.zoom)
    }

    fn node_under(&self, p: Point<Pixels>) -> Option<usize> {
        let o = self.area.get().origin;
        let (x, y) = (f32::from(p.x - o.x), f32::from(p.y - o.y));
        (0..self.layout.cells.len()).find(|i| {
            let (cx, cy) = self.card(*i);
            x >= cx && y >= cy && x < cx + CARD.0 * self.zoom && y < cy + CARD.1 * self.zoom
        })
    }

    fn move_to(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        // Some of it always stays in sight.
        let (w, h) = self.size();
        let (all_w, all_h) = self.whole();
        let keep = 80.0;
        let limit = |at: f32, all: f32, area: f32| at.clamp((keep - all).min(0.0), (area - keep).max(0.0));
        self.at = (limit(x, all_w, w), limit(y, all_h, h));
        cx.notify();
    }

    /// How large the picture is now.
    fn whole(&self) -> (f32, f32) {
        let l = &self.layout;
        ((MARGIN * 2.0 + l.columns as f32 * PLACE.0) * self.zoom, (MARGIN * 2.0 + l.rows as f32 * PLACE.1) * self.zoom)
    }

    /// Zooms while the point `x, y` of the area stays where it is.
    fn zoom_to(&mut self, zoom: f32, x: f32, y: f32, cx: &mut Context<Self>) {
        let new = zoom.clamp(ZOOM.0, ZOOM.1);
        let by = new / self.zoom;
        self.zoom = new;
        self.move_to(x - (x - self.at.0) * by, y - (y - self.at.1) * by, cx);
    }

    fn zoom_by(&mut self, by: f32, cx: &mut Context<Self>) {
        let (w, h) = self.size();
        self.zoom_to(self.zoom * by, w / 2.0, h / 2.0, cx);
    }

    /// Shows all of it at once.
    fn fit(&mut self, cx: &mut Context<Self>) {
        let ((w, h), (all_w, all_h)) = (self.size(), self.whole());
        if all_w > 0.0 && all_h > 0.0 {
            self.zoom = (self.zoom * (w / all_w).min(h / all_h)).clamp(ZOOM.0, 1.0);
            self.at = (0.0, 0.0);
            cx.notify();
        }
    }

    /// Selects a node and moves the picture until it can be seen.
    fn reveal(&mut self, i: usize, cx: &mut Context<Self>) {
        self.select(Some(i), cx);
        if self.zoom < READABLE {
            let (w, h) = self.size();
            self.zoom_to(1.0, w / 2.0, h / 2.0, cx);
        }
        let ((x, y), (w, h)) = (self.card(i), self.size());
        let (cw, ch, gap) = (CARD.0 * self.zoom, CARD.1 * self.zoom, MARGIN * self.zoom);
        let into = |at: f32, size: f32, area: f32| {
            if at < gap {
                gap - at
            } else if at + size + gap > area {
                area - size - gap - at
            } else {
                0.0
            }
        };
        self.move_to(self.at.0 + into(x, cw, w), self.at.1 + into(y, ch, h), cx);
    }

    fn key(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        if k.modifiers.alt || k.modifiers.platform {
            return;
        }
        let Some(s) = self.statement() else { return };
        let now = self.selected;
        let parent = now.and_then(|i| s.nodes[i].parent);
        // The nearest one above or below in the same column.
        let column = |down: bool| {
            let (c, r) = self.layout.cells[now?];
            let others = self.layout.cells.iter().enumerate().filter(|(_, x)| x.0 == c && if down { x.1 > r } else { x.1 < r });
            others.min_by_key(|(_, x)| x.1.abs_diff(r)).map(|x| x.0)
        };
        let to = match k.key.as_str() {
            "left" => parent,
            "right" => now.and_then(|i| s.nodes[i].children.first().copied()),
            "up" => column(false),
            "down" => column(true),
            "home" => Some(0),
            "escape" => {
                self.select(None, cx);
                cx.stop_propagation();
                return;
            }
            "+" | "=" => return self.zoom_by(1.25, cx),
            "-" => return self.zoom_by(0.8, cx),
            "0" => return self.zoom_to(1.0, 0.0, 0.0, cx),
            _ => return,
        };
        cx.stop_propagation();
        // Without a selection, any arrow starts at the root.
        if let Some(i) = to.or(if now.is_none() { Some(0) } else { None }) {
            self.reveal(i, cx);
        }
    }

    // ---- Beside the picture ---------------------------------------------------------

    fn finding(&self, id: usize, node: Option<usize>, f: &Finding, cx: &mut Context<Self>) -> AnyElement {
        let color = severity(f.severity, cx);
        let of = node.and_then(|i| Some(self.statement()?.nodes[i].physical.clone()));
        let title = of.map_or(f.title.clone(), |o| format!("{} ({o})", f.title));
        div()
            .id(("finding", id))
            .flex()
            .gap_2()
            .py_1()
            .child(div().flex_none().w(px(4.0)).rounded(px(2.0)).bg(color))
            .child(
                div()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(div().text_color(cx.theme().muted_foreground).child(f.text.clone())),
            )
            .when_some(node, |d, i| d.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| v.reveal(i, cx))))
            .into_any_element()
    }

    /// What to know about the statement as a whole.
    fn overview(&self, s: &Statement, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![];
        let mut facts: Vec<(&str, String)> = vec![];
        match s.time {
            Some(t) => {
                facts.push(("Time", milliseconds(t.elapsed)));
                facts.push(("CPU", milliseconds(t.cpu)));
            }
            None => facts.push(("Estimated cost", format!("{:.4}", s.cost))),
        }
        facts.push(("Threads", s.dop.max(1).to_string()));
        if let Some(m) = s.memory {
            let used = m.used.map(|u| format!(", {} used", kilobytes(u))).unwrap_or_default();
            facts.push(("Memory", format!("{} granted{used}", kilobytes(m.granted))));
        }
        // Short waits are always there and mean nothing.
        let long = |w: &&plan::Wait| w.ms >= s.time.map_or(0.0, |t| t.elapsed * 0.05).max(10.0);
        for w in s.waits.iter().filter(long).take(3) {
            facts.push(("Waited", format!("{} for {}", milliseconds(w.ms), w.name)));
        }
        for p in &s.parameters {
            let value = p.runtime.as_ref().or(p.compiled.as_ref()).cloned().unwrap_or("not known".into());
            facts.push(("Parameter", format!("{} = {value}", p.name)));
        }
        out.push(table(facts, cx));

        if let Some((other, d)) = self.differences() {
            out.push(heading(&format!("Compared with: {other}"), cx));
            let muted = cx.theme().muted_foreground;
            if d == Difference::default() {
                out.push(div().text_color(muted).child("Both do the same. Times and row counts may differ.").into_any_element());
            }
            for (title, all) in [("Only here", &d.only_first), ("Only there", &d.only_second)] {
                if !all.is_empty() {
                    out.push(div().text_xs().text_color(muted).child(title).into_any_element());
                    out.extend(all.iter().take(20).map(|o| div().pl_2().child(o.clone()).into_any_element()));
                }
            }
        }

        // Of a query that runs, nothing is known to be slow yet.
        let slowest = if self.moment == Moment::Whole { s.slowest(5) } else { vec![] };
        if s.nodes.len() > 1 && !slowest.is_empty() {
            out.push(heading(if s.by_time() { "Slowest operators" } else { "Most expensive operators (estimated)" }, cx));
            for i in slowest {
                let n = &s.nodes[i];
                let what = n.object.as_ref().map(|o| format!("{} on {}", n.physical, o.title())).unwrap_or_else(|| n.physical.clone());
                let bar = div().h(px(3.0)).w(relative(n.share as f32)).bg(heat(n.share, cx)).rounded(px(1.5));
                out.push(
                    div()
                        .id(("slow", i))
                        .py_1()
                        .cursor_pointer()
                        .on_click(cx.listener(move |v, _, _, cx| v.reveal(i, cx)))
                        .child(div().flex().gap_2().child(div().flex_1().min_w_0().truncate().child(what)).child(amount(s, n)))
                        .child(bar)
                        .into_any_element(),
                );
            }
        }
        let found = s.all_findings();
        if !found.is_empty() {
            out.push(heading("Worth looking at", cx));
            out.extend(found.iter().enumerate().map(|(k, (i, f))| self.finding(k, *i, f, cx)));
        }
        for (i, m) in s.missing.iter().enumerate() {
            out.push(heading(&format!("Missing index: {:.0}% cheaper", m.impact), cx));
            let script = m.script();
            let open = script.clone();
            out.push(
                div()
                    .child(div().text_xs().font_family("Consolas").child(script))
                    .child(
                        Button::new(("index", i))
                            .label("Open as a query")
                            .small()
                            .ghost()
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(PlanEvent::Open(open.clone())))),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    /// What to know about one operator.
    fn operator(&self, s: &Statement, i: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let n = &s.nodes[i];
        let mut out = vec![];
        let name =
            if n.logical == n.physical || n.logical.is_empty() { n.physical.clone() } else { format!("{} ({})", n.physical, n.logical) };
        out.push(div().text_base().font_weight(FontWeight::BOLD).child(name).into_any_element());
        let mut facts: Vec<(&str, String)> = vec![];
        if let Some(o) = &n.object {
            facts.push(("Object", o.title()));
            if !o.index.is_empty() {
                facts.push(("Index", o.index.clone()));
            }
        }
        if let Some(a) = &n.actual {
            if a.has_time {
                facts.push(("Time by itself", format!("{} ({:.0}%)", milliseconds(a.self_elapsed), n.share * 100.0)));
                facts.push(("CPU by itself", milliseconds(a.self_cpu)));
            }
            facts.push(("Rows", format!("{} of {} expected", count(a.rows), count(n.estimated_total().round()))));
            if a.rows_read > a.rows {
                facts.push(("Rows read", count(a.rows_read)));
            }
            facts.push(("Runs", count(a.executions)));
            if a.logical_reads > 0.0 {
                facts.push(("Pages read", format!("{}, {} from disk", count(a.logical_reads), count(a.physical_reads))));
            }
        } else {
            facts.push(("Expected rows", count(n.estimated_total())));
            if n.estimated_executions > 1.0 {
                facts.push(("Expected runs", count(n.estimated_executions.round())));
            }
        }
        facts.push((
            "Estimated cost",
            format!("{:.4} ({:.0}%)", n.cost, if s.cost > 0.0 { (n.cost / s.cost * 100.0).min(100.0) } else { 0.0 }),
        ));
        facts.push(("Mode", format!("{}{}", if n.batch_mode { "Batch" } else { "Row" }, if n.parallel { ", parallel" } else { "" })));
        if !n.seek.is_empty() {
            facts.push(("Searches for", n.seek.clone()));
        }
        if !n.predicate.is_empty() {
            facts.push(("Checks each row", n.predicate.clone()));
        }
        out.push(table(facts, cx));
        if !n.findings.is_empty() {
            out.push(heading("Worth looking at", cx));
            out.extend(n.findings.iter().enumerate().map(|(k, f)| self.finding(k, None, f, cx)));
        }
        out
    }

    fn side(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(s) = self.statement() else { return div().into_any_element() };
        let mut parts = match self.selected {
            Some(i) => {
                let back = Button::new("back")
                    .label("Back to the statement")
                    .small()
                    .ghost()
                    .on_click(cx.listener(|v, _, _, cx| v.select(None, cx)));
                let mut p = vec![div().flex().child(back).into_any_element()];
                p.extend(self.operator(s, i, cx));
                p
            }
            None => self.overview(s, cx),
        };
        if !self.details.is_empty() {
            parts.push(heading("All details", cx));
            let (mut lines, muted) = (vec![], cx.theme().muted_foreground);
            flatten(&self.details, 0, &mut lines);
            parts.extend(lines.into_iter().map(|(depth, name, value)| {
                let line = div().flex().flex_wrap().gap_x_2().pl(px(depth as f32 * 10.0)).text_xs();
                line.child(div().text_color(muted).child(name)).child(div().min_w_0().child(value)).into_any_element()
            }));
        }
        div()
            .id(("side", self.selected.map_or(0, |i| i + 1)))
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_1()
            .text_sm()
            .children(parts)
            .into_any_element()
    }

    /// The statements of a script, when there are several.
    fn list(&self, cx: &mut Context<Self>) -> AnyElement {
        let weights = self.weights();
        let row = |i: usize, p: &Place| {
            let s = &self.plans[p.plan].statements[p.statement];
            let text: String = s.text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect();
            let cost = match s.time {
                Some(t) => format!("{} ({:.0}%)", milliseconds(t.elapsed), weights[i] * 100.0),
                None => format!("{:.0}% of the cost", weights[i] * 100.0),
            };
            let worst = s.all_findings().first().map(|f| f.1.severity).filter(|w| *w > Severity::Info);
            div()
                .id(("statement", i))
                .px_3()
                .py_1()
                .cursor_pointer()
                .when(i == self.shown, |d| d.bg(cx.theme().accent))
                .on_click(cx.listener(move |v, _, _, cx| v.show(i, cx)))
                .children(self.names.get(p.plan).map(|n| div().child(n.clone())))
                .child(div().truncate().child(if text.is_empty() { s.kind.clone() } else { text }))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(cost)
                        .children(worst.map(|w| div().text_color(severity(w, cx)).child("!"))),
                )
                .into_any_element()
        };
        let mut rows: Vec<AnyElement> = self.places.iter().take(LISTED).enumerate().map(|(i, p)| row(i, p)).collect();
        if self.places.len() > LISTED {
            rows.push(
                div().px_3().py_1().text_xs().child(format!("{} more are not listed", self.places.len() - LISTED)).into_any_element(),
            );
        }
        div()
            .id("statements")
            .flex_none()
            .w(px(LIST))
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(cx.theme().border)
            .text_sm()
            .children(rows)
            .into_any_element()
    }

    /// The chosen operator for a screen reader.
    fn spoken(&self) -> Option<impl IntoElement + use<>> {
        let (s, i) = (self.statement()?, self.selected?);
        let n = &s.nodes[i];
        let mut text = format!("{}, {}", n.physical, amount(s, n));
        if let Some(o) = &n.object {
            text += &format!(", on {}", o.title());
        }
        text += &format!(", {} rows", count(n.actual.as_ref().map_or(n.estimated_total().round(), |a| a.rows)));
        for f in &n.findings {
            text += &format!(". {}", f.title);
        }
        let (c, r) = self.layout.cells[i];
        let (x, y) = (self.at.0 + (MARGIN + c as f32 * PLACE.0) * self.zoom, self.at.1 + (MARGIN + r as f32 * PLACE.1) * self.zoom);
        Some(crate::shared::spoken("current-operator", Role::TreeItem, text, rect(x, y, CARD.0 * self.zoom, CARD.1 * self.zoom)))
    }

    fn picture(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(p) = self.places.get(self.shown) else { return div().into_any_element() };
        let painter = Painter {
            plan: self.plans[p.plan].clone(),
            statement: p.statement,
            layout: self.layout.clone(),
            at: self.at,
            zoom: self.zoom,
            selected: self.selected,
            counting: self.moment != Moment::Whole,
            dragging: self.drag.is_some_and(|d| d.moved),
        };
        let area = self.area.clone();
        div()
            .id("plan-picture")
            .relative()
            .debug_selector(|| "plan-picture".into())
            .size_full()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, e: &MouseDownEvent, window, cx| {
                    window.focus(&v.focus, cx);
                    v.drag = Some(Drag { mouse: e.position, from: v.at, moved: false });
                }),
            )
            .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, _, cx| {
                if e.pressed_button != Some(MouseButton::Left) {
                    v.drag = None;
                }
                let Some(d) = &mut v.drag else { return };
                let (dx, dy) = (f32::from(e.position.x - d.mouse.x), f32::from(e.position.y - d.mouse.y));
                d.moved |= dx.abs() + dy.abs() > 4.0;
                if d.moved {
                    let from = d.from;
                    v.move_to(from.0 + dx, from.1 + dy, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, e: &MouseUpEvent, _, cx| {
                    if v.drag.take().is_some_and(|d| !d.moved) {
                        v.select(v.node_under(e.position), cx);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, _: &MouseUpEvent, _, cx| {
                    v.drag = None;
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|v, e: &ScrollEvent, _, cx| {
                let d = e.delta.pixel_delta(px(60.0));
                let (dx, dy) = (f32::from(d.x), f32::from(d.y));
                if e.modifiers.control {
                    let o = v.area.get().origin;
                    v.zoom_to(
                        v.zoom * if dy > 0.0 { 1.15 } else { 1.0 / 1.15 },
                        f32::from(e.position.x - o.x),
                        f32::from(e.position.y - o.y),
                        cx,
                    );
                } else if e.modifiers.shift && dx == 0.0 {
                    v.move_to(v.at.0 + dy, v.at.1, cx);
                } else {
                    v.move_to(v.at.0 + dx, v.at.1 + dy, cx);
                }
                cx.stop_propagation();
            }))
            .child(canvas(move |b, _, _| area.set(b), move |b, (), window, cx| painter.paint(b, window, cx)).size_full())
            .children(self.spoken())
            .into_any_element()
    }

    /// The names of the operators, and what is selected. For tests.
    #[cfg(test)]
    pub fn operators(&self) -> Vec<String> {
        self.statement().map(|s| s.nodes.iter().map(|n| n.physical.clone()).collect()).unwrap_or_default()
    }
    #[cfg(test)]
    pub fn compared(&self) -> Option<(String, Difference)> {
        self.differences()
    }
    /// The most rows that an operator has so far.
    #[cfg(test)]
    pub fn rows_so_far(&self) -> u64 {
        let rows = self.statement().into_iter().flat_map(|s| &s.nodes).filter_map(|n| n.actual.as_ref()).map(|a| a.rows);
        rows.fold(0.0, f64::max) as u64
    }
    #[cfg(test)]
    pub fn choose(&mut self, node: usize, cx: &mut Context<Self>) {
        self.select(Some(node), cx);
    }
    #[cfg(test)]
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }
    #[cfg(test)]
    pub fn view(&self) -> ((f32, f32), f32) {
        (self.at, self.zoom)
    }
    /// The middle of a card in the window.
    #[cfg(test)]
    pub fn middle(&self, i: usize) -> Point<Pixels> {
        let ((x, y), o) = (self.card(i), self.area.get().origin);
        point(o.x + px(x + CARD.0 * self.zoom / 2.0), o.y + px(y + CARD.1 * self.zoom / 2.0))
    }
}

impl Render for PlanView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        if self.is_empty() {
            return div().p_3().text_color(cx.theme().muted_foreground).child("These statements have no plan.").into_any_element();
        }
        let broken = self.plan().is_some_and(|p| p.broken);
        let button = |id: &'static str, label: &'static str| Button::new(id).label(label).small().ghost();
        let zoom = div()
            .occlude()
            .absolute()
            .bottom_2()
            .left_2()
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(border)
            .bg(cx.theme().background)
            .text_xs()
            .child(button("zoom-out", "-").on_click(cx.listener(|v, _, _, cx| v.zoom_by(0.8, cx))))
            .child(format!("{:.0}%", self.zoom * 100.0))
            .child(button("zoom-in", "+").on_click(cx.listener(|v, _, _, cx| v.zoom_by(1.25, cx))))
            .child(button("fit", "Fit").on_click(cx.listener(|v, _, _, cx| v.fit(cx))));
        let say = match self.moment {
            _ if broken => "This plan is not complete. What could be read is shown.",
            Moment::Whole => "",
            Moment::Running => "It is running. The rows are counted every second.",
            Moment::LastLook => "It has ended. This is how far it was a moment before. Ctrl+M shows the whole plan the next time.",
        };
        // Above the picture and not on it, where it would cover the first operator.
        let note = div()
            .flex_none()
            .px_2()
            .pt_1()
            .text_xs()
            .text_color(if broken { cx.theme().warning } else { cx.theme().muted_foreground })
            .child(say);
        let picture = div().relative().flex_1().min_h_0().child(self.picture(cx)).child(zoom);
        let picture = div().flex_1().min_w_0().h_full().flex().flex_col().when(!say.is_empty(), |d| d.child(note)).child(picture);
        div()
            .id("plan")
            .role(Role::Tree)
            .aria_label("Execution plan. The arrow keys move between operators.")
            .key_context("Plan")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, _, cx| v.key(e, cx)))
            .size_full()
            .flex()
            .when(self.places.len() > 1, |d| d.child(self.list(cx)))
            .child(picture)
            .child(div().flex_none().w(px(SIDE)).h_full().border_l_1().border_color(border).child(self.side(cx)))
            .into_any_element()
    }
}

// ---- Drawing -------------------------------------------------------------------

struct Painter {
    plan: Arc<Plan>,
    statement: usize,
    layout: Rc<Layout>,
    at: (f32, f32),
    zoom: f32,
    selected: Option<usize>,
    /// How far each operator is counts more than how long it took.
    counting: bool,
    dragging: bool,
}

impl Painter {
    fn paint(&self, area: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        window.set_window_cursor_style(if self.dragging { CursorStyle::ClosedHand } else { CursorStyle::Arrow });
        clip(area, window, |window| {
            let s = &self.plan.statements[self.statement];
            let z = self.zoom;
            let (ox, oy) = (f32::from(area.origin.x), f32::from(area.origin.y));
            let (right, bottom) = (ox + f32::from(area.size.width), oy + f32::from(area.size.height));
            let card = |i: usize| {
                let (c, r) = self.layout.cells[i];
                (ox + self.at.0 + (MARGIN + c as f32 * PLACE.0) * z, oy + self.at.1 + (MARGIN + r as f32 * PLACE.1) * z)
            };
            let (w, h) = (CARD.0 * z, CARD.1 * z);
            let line = cx.theme().muted_foreground.opacity(0.6);
            // Lines first, so that the cards lie on them.
            for (i, n) in s.nodes.iter().enumerate() {
                let Some(p) = n.parent else { continue };
                let ((x1, y1), (x2, y2)) = (card(p), card(i));
                if x1 > right || x2 + w < ox || y1 > bottom || y2 + h < oy {
                    continue;
                }
                // The more rows, the thicker: 1 pixel for one, 10 for a billion.
                let rows = n.actual.as_ref().map_or(n.estimated_total(), |a| a.rows).max(1.0);
                let t = ((1.0 + rows.log10() as f32) * z).max(1.0);
                let (from, to) = (x1 + w, x2);
                let middle = from + (to - from) / 2.0;
                let (a, b) = (y1 + h / 2.0 - t / 2.0, y2 + h / 2.0 - t / 2.0);
                if p == i || (a - b).abs() < 0.5 {
                    window.paint_quad(fill(rect(from, a, to - from, t), line));
                } else {
                    window.paint_quad(fill(rect(from, a, middle - from + t / 2.0, t), line));
                    window.paint_quad(fill(rect(middle - t / 2.0, a + t, t, b - a - t), line));
                    window.paint_quad(fill(rect(middle - t / 2.0, b, to - middle + t / 2.0, t), line));
                }
            }
            for (i, n) in s.nodes.iter().enumerate() {
                let (x, y) = card(i);
                if x <= right && x + w >= ox && y <= bottom && y + h >= oy {
                    self.card(s, i, n, (x, y, w, h), window, cx);
                }
            }
        });
    }

    fn card(&self, s: &Statement, i: usize, n: &Node, (x, y, w, h): (f32, f32, f32, f32), window: &mut Window, cx: &mut App) {
        let (z, t) = (self.zoom, cx.theme());
        let (back, border, text, quiet) = (t.popover, t.border, t.popover_foreground, t.muted_foreground);
        let part = if self.counting { n.progress().unwrap_or(0.0) } else { n.share };
        let (ring, hot) = (t.blue, if self.counting { t.blue } else { heat(n.share, cx) });
        let b = rect(x, y, w, h);
        let round = px(6.0 * z);
        window.paint_quad(fill(b, back).corner_radii(round));
        // The share as a bar at the bottom, so that the slow ones stand out from
        // far away too.
        let bar = if z < READABLE { h * 0.5 } else { 4.0 * z };
        if part >= 0.005 {
            window
                .paint_quad(fill(rect(x + 1.0, y + h - bar - 1.0, (w - 2.0) * part as f32, bar), hot).corner_radii(px(bar.min(4.0) / 2.0)));
        }
        let selected = self.selected == Some(i);
        window.paint_quad(
            outline(b, if selected { ring } else { border }, BorderStyle::Solid).corner_radii(round).border_widths(px(if selected {
                2.0
            } else {
                1.0
            })),
        );
        let worst = n.findings.first().map(|f| f.severity).filter(|w| *w > Severity::Info);
        if let Some(found) = worst {
            let size = (14.0 * z).max(4.0);
            window
                .paint_quad(fill(rect(x + w - size - 6.0 * z, y + 6.0 * z, size, size), severity(found, cx)).corner_radii(px(size / 2.0)));
        }
        if z < READABLE {
            // The name still fits, in letters that do not shrink any further.
            if z >= NAMED {
                let run = TextRun {
                    len: n.physical.len(),
                    font: font("Segoe UI"),
                    color: text,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(n.physical.clone().into(), px(10.0), &[run], None);
                clip(rect(x + 4.0, y, w - 8.0, h * 0.5), window, |window| {
                    let _ = line.paint(point(px(x + 4.0), px(y + 2.0)), px(13.0), TextAlign::Left, None, window, cx);
                });
            }
            return;
        }
        let inside = rect(x + 8.0 * z, y, w - 16.0 * z, h);
        clip(inside, window, |window| {
            let mut put = |t: String, row: f32, size: f32, bold: bool, color: Hsla, narrow: f32| {
                if t.is_empty() {
                    return;
                }
                let mut f = font("Segoe UI");
                if bold {
                    f.weight = FontWeight::SEMIBOLD;
                }
                // Roughly what fits. The rest is cut off with dots.
                let most = ((CARD.0 - 16.0 - narrow) / (size * 0.5)) as usize;
                let t =
                    if t.chars().count() > most { format!("{}...", t.chars().take(most.saturating_sub(2)).collect::<String>()) } else { t };
                let run = TextRun { len: t.len(), font: f, color, background_color: None, underline: None, strikethrough: None };
                let line = window.text_system().shape_line(t.into(), px(size * z), &[run], None);
                let _ = line.paint(point(px(x + 8.0 * z), px(y + row * z)), px(16.0 * z), TextAlign::Left, None, window, cx);
            };
            put(n.physical.clone(), 6.0, 12.5, true, text, 16.0);
            let object = n.object.as_ref().map(|o| if o.index.is_empty() { o.title() } else { format!("{}.{}", o.title(), o.index) });
            let logical = if n.logical == n.physical { String::new() } else { n.logical.clone() };
            put(object.unwrap_or(logical), 23.0, 11.0, false, quiet, 0.0);
            if self.counting {
                let far = n.progress().map_or("no count yet".into(), |p| format!("{:.0}% of the expected rows", p * 100.0));
                put(far, 40.0, 11.5, false, text, 0.0);
            } else {
                put(amount(s, n), 40.0, 11.5, n.share >= 0.2, if n.share >= 0.2 { hot } else { text }, 0.0);
            }
            let rows = match &n.actual {
                Some(a) => format!("{} of {} rows", count(a.rows), count(n.estimated_total().round())),
                None => format!("{} rows", count(n.estimated_total().round())),
            };
            put(rows, 57.0, 11.0, false, quiet, 0.0);
        });
    }
}

// ---- Words and colors ------------------------------------------------------------

/// `12 ms (34%)`, or only the part of the cost.
fn amount(s: &Statement, n: &Node) -> String {
    match &n.actual {
        Some(a) if s.by_time() => format!("{} ({:.0}%)", milliseconds(a.self_elapsed), n.share * 100.0),
        _ => format!("{:.0}% of the cost", n.share * 100.0),
    }
}

fn milliseconds(ms: f64) -> String {
    if ms >= 60_000.0 {
        format!("{} min {:.0} s", (ms / 60_000.0).floor(), (ms % 60_000.0) / 1000.0)
    } else if ms >= 1_000.0 {
        format!("{:.2} s", ms / 1000.0)
    } else {
        format!("{ms:.0} ms")
    }
}

fn kilobytes(kb: f64) -> String {
    if kb >= 1_048_576.0 {
        format!("{:.1} GB", kb / 1_048_576.0)
    } else if kb >= 1_024.0 {
        format!("{:.1} MB", kb / 1024.0)
    } else {
        format!("{kb:.0} kB")
    }
}

fn severity(s: Severity, cx: &App) -> Hsla {
    match s {
        Severity::Info => cx.theme().blue,
        Severity::Warning => cx.theme().warning,
        Severity::Critical => cx.theme().danger,
    }
}

/// The color for a part of the whole.
fn heat(share: f64, cx: &App) -> Hsla {
    match share {
        s if s >= 0.5 => cx.theme().danger,
        s if s >= 0.2 => cx.theme().warning,
        _ => cx.theme().blue,
    }
}

fn heading(t: &str, cx: &App) -> AnyElement {
    div()
        .pt_3()
        .pb_1()
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(cx.theme().muted_foreground)
        .child(t.to_string())
        .into_any_element()
}

fn table(facts: Vec<(&str, String)>, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let line = |(name, value): (&str, String)| {
        div()
            .flex()
            .gap_2()
            .child(div().flex_none().w(px(110.0)).text_color(muted).child(name.to_string()))
            .child(div().flex_1().min_w_0().child(value))
    };
    div().children(facts.into_iter().map(line)).into_any_element()
}

/// Nested details as lines. Long ones are cut, since the file has them.
fn flatten(all: &[Property], depth: usize, out: &mut Vec<(usize, String, String)>) {
    for p in all {
        if out.len() >= 400 {
            return;
        }
        let mut value: String = p.value.chars().take(500).collect();
        if value.len() < p.value.len() {
            value.push_str("...");
        }
        out.push((depth, p.name.clone(), value));
        flatten(&p.children, depth + 1, out);
    }
}
