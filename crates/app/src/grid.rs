//! The results grid. One element paints every visible cell itself, because
//! GPUI slows down with thousands of live elements. See docs/M0_RESULTS.md.

use crate::commands::*;
use editing::{Line, Look};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use results::{Area, Cell, Filter, Format, Job, Needle, ResultSet, Sort, Summary, Test, View, arrange, summarize, to_string};
use std::cell::{Cell as Shared, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

#[path = "grid_edit.rs"]
mod editing;

const ROW: f32 = 22.0;
const HEAD: f32 = 26.0;
const FONT: f32 = 13.0;
const PAD: f32 = 6.0;
const BAR: f32 = 12.0;
const MIN_COLUMN: f32 = 36.0;
const MAX_AUTO: f32 = 420.0;
/// Bytes of a value worth formatting for one cell.
const CELL_TEXT: usize = 400;

type Place = (u64, usize);
/// A scrollbar thumb: where it starts and how long it is.
type Thumb = (f32, f32);

/// Glyphs and widths of printable ASCII, so ordinary cells skip text shaping.
struct Glyphs {
    ids: [Option<(FontId, GlyphId)>; 95],
    widths: [f32; 95],
    ascent: f32,
    descent: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Cells,
    Column { index: usize, from: f32, width: f32 },
    Vertical { grab: f32 },
    Sideways { grab: f32 },
}

pub enum GridEvent {
    /// Totals, sorting or filters changed, so the status bar has news.
    Changed,
    /// The user wants to see a whole value.
    Open {
        title: String,
        text: String,
    },
    Failed(String),
    /// Something to know that is no failure.
    Note(String),
    /// Changes were made, undone or discarded.
    Edited,
    /// Another cell is chosen.
    Moved,
}

impl EventEmitter<GridEvent> for Grid {}

/// Which rows to show, in which order, and what to look for in them.
struct Wanted {
    filters: Vec<Filter>,
    sort: Option<Sort>,
    find: Option<Filter>,
}

impl Wanted {
    fn is_nothing(&self) -> bool {
        self.filters.is_empty() && self.sort.is_none() && self.find.is_none()
    }

    /// The rows in their order, unless that is the one of the server, and the
    /// places of those that match the search.
    fn work_out(mut self, set: &ResultSet, stop: &AtomicBool) -> std::io::Result<(Option<Vec<u32>>, Vec<u32>)> {
        let plain = self.filters.is_empty() && self.sort.is_none();
        let order = if plain { None } else { Some(arrange(set, &self.filters, self.sort, stop)?) };
        let Some(find) = self.find else { return Ok((order, vec![])) };
        self.filters.push(find);
        // The same order with fewer rows, so each match lies further down.
        let mut matches = arrange(set, &self.filters, self.sort, stop)?;
        if let Some(order) = &order {
            let mut at = 0;
            for m in &mut matches {
                at += order[at..].iter().position(|r| r == m).unwrap_or(0);
                *m = at as u32;
            }
        }
        Ok((order, matches))
    }
}

/// Tells background work that nobody waits for it any more.
type Stop = Arc<AtomicBool>;

/// The search bar above the grid.
struct Finder {
    input: Entity<InputState>,
    needle: Needle,
    text: String,
    /// Hide rows without a match.
    only: bool,
    /// Matching rows as shown, while the others are not hidden.
    matches: Vec<u32>,
    _events: [Subscription; 2],
}

pub struct Grid {
    set: Arc<ResultSet>,
    view: View,
    sort: Option<Sort>,
    filters: Vec<Filter>,
    finder: Option<Finder>,
    arranging: Option<Stop>,
    summary: Option<Summary>,
    summing: Option<Stop>,
    /// Left edge of each column, and the right edge of the last.
    edges: Rc<Vec<f64>>,
    measured: bool,
    /// Scroll position: a row and an offset, never one large pixel number.
    row: u64,
    offset: f32,
    x: f64,
    anchor: Option<Place>,
    head: Place,
    drag: Option<Drag>,
    bounds: Rc<Shared<Bounds<Pixels>>>,
    focus: FocusHandle,
    /// Only when the rows can be edited.
    edits: Option<editing::Edits>,
    /// The rows are sessions of a server, which can be ended.
    pub of_sessions: bool,
    /// The rows are queries that the server remembers.
    pub of_queries: bool,
    /// How often it was drawn.
    #[cfg(test)]
    pub drawn: usize,
}

impl Grid {
    pub fn new(set: Arc<ResultSet>, cx: &mut Context<Self>) -> Self {
        let edges = Rc::new((0..=set.columns().len()).map(|c| c as f64 * 120.0).collect());
        Self {
            view: View::new(set.clone()),
            sort: None,
            filters: vec![],
            finder: None,
            arranging: None,
            summary: None,
            summing: None,
            set,
            edges,
            measured: false,
            row: 0,
            offset: 0.0,
            x: 0.0,
            anchor: None,
            head: (0, 0),
            drag: None,
            bounds: Rc::default(),
            focus: cx.focus_handle(),
            edits: None,
            of_sessions: false,
            of_queries: false,
            #[cfg(test)]
            drawn: 0,
        }
    }

    pub fn set(&self) -> &Arc<ResultSet> {
        &self.set
    }

    /// The rows as sorted and filtered now.
    pub fn view(&self) -> &View {
        &self.view
    }

    /// Chooses a row of the set and brings it into sight.
    pub fn go_to(&mut self, row: u64, cx: &mut Context<Self>) {
        if let Some(at) = (0..self.view.rows()).find(|i| self.view.row(*i) == row) {
            (self.anchor, self.head) = (Some((at, 0)), (at, 0));
            self.reveal((at, 0));
            cx.emit(GridEvent::Moved);
            cx.notify();
        }
    }

    /// Goes to a row of the set, as a click would.
    #[cfg(test)]
    pub fn choose_row(&mut self, row: u64, cx: &mut Context<Self>) {
        let at = (0..self.view.rows()).find(|i| self.view.row(*i) == row).unwrap();
        (self.anchor, self.head) = (Some((at, 0)), (at, 0));
        cx.emit(GridEvent::Moved);
        cx.notify();
    }

    /// The chosen row, as counted in the result set.
    pub fn chosen(&self) -> Option<u64> {
        self.anchor.map(|_| self.head.0).filter(|r| *r < self.view.rows()).map(|r| self.view.row(r))
    }

    /// The column of the chosen cell.
    pub fn chosen_column(&self) -> usize {
        self.head.1
    }

    /// More than one cell is selected, or is about to be.
    pub fn is_selecting(&self) -> bool {
        self.drag.is_some() || self.selection().is_some_and(|a| a.rows.start() != a.rows.end() || a.columns.start() != a.columns.end())
    }

    /// Shows newer rows with the same columns. Sorting, filters, widths and the
    /// place stay. The chosen cell stays with its row, which `same` finds among
    /// the new ones. Only for few rows, because nothing here waits.
    pub fn replace(&mut self, set: Arc<ResultSet>, same: impl Fn(u64) -> Option<u64>, cx: &mut Context<Self>) {
        let chosen = self.chosen().and_then(same);
        for work in [self.arranging.take(), self.summing.take()].into_iter().flatten() {
            work.store(true, Relaxed);
        }
        self.summary = None;
        // Without rows there was nothing to fit the columns to.
        self.measured &= self.set.rows() > 0;
        self.set = set;
        self.view = View::new(self.set.clone());
        match self.wanted().work_out(&self.set, &Stop::default()) {
            Ok((order, matches)) => {
                if let Some(o) = order {
                    self.view = View::arranged(self.set.clone(), Arc::new(o));
                }
                if let Some(f) = &mut self.finder {
                    f.matches = matches;
                }
            }
            Err(e) => cx.emit(GridEvent::Failed(format!("The rows could not be sorted or filtered: {e}"))),
        }
        let column = self.head.1;
        let at = chosen.and_then(|r| (0..self.view.rows()).find(|i| self.view.row(*i) == r));
        (self.anchor, self.head) = (at.map(|r| (r, column)), (at.unwrap_or(0), column));
        self.clamp();
        cx.emit(GridEvent::Changed);
        cx.notify();
    }

    /// Rows were added; `before` is how many there were. Whoever looks at the last
    /// ones goes on doing so.
    pub fn grew(&mut self, before: u64, cx: &mut Context<Self>) {
        let last = self.row as f64 + f64::from((self.offset + self.room().1) / ROW);
        if last >= before as f64 {
            (self.row, self.offset) = (self.shown_rows(), 0.0);
            self.clamp();
        }
        cx.notify();
    }

    /// All rows are here now, so a search typed earlier can start.
    pub fn finished(&mut self, cx: &mut Context<Self>) {
        if self.finder.as_ref().is_some_and(|f| !f.text.is_empty()) && self.can_arrange() {
            self.rearrange(cx);
        }
    }

    /// Totals of the selection, and how many rows are shown.
    pub fn status(&self) -> Option<String> {
        let mut parts = vec![];
        if self.arranging.is_some() {
            parts.push("Sorting and filtering...".into());
        } else if self.view.rows() != self.set.rows() {
            parts.push(format!("{} of {} rows shown", grouped(self.view.rows()), grouped(self.set.rows())));
        }
        if let Some(s) = &self.summary {
            let count = if s.nulls > 0 { format!("{} ({} NULL)", grouped(s.cells), grouped(s.nulls)) } else { grouped(s.cells) };
            parts.push(format!("Count: {count}"));
            if let Some(n) = &s.numbers {
                let unknown = || "too large".to_string();
                parts.push(format!("Sum: {}", n.sum.clone().unwrap_or_else(unknown)));
                parts.push(format!("Average: {}", n.average.clone().unwrap_or_else(unknown)));
                parts.push(format!("Min: {}  Max: {}", n.min, n.max));
            }
        }
        (!parts.is_empty()).then(|| parts.join("   "))
    }

    pub fn shown_place(&self) -> (u64, f64) {
        (self.row, self.x)
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    fn selection(&self) -> Option<Area> {
        let (a, h) = (self.anchor?, self.head);
        Some(Area { rows: a.0.min(h.0)..=a.0.max(h.0), columns: a.1.min(h.1)..=a.1.max(h.1) })
    }

    // ---- Geometry ------------------------------------------------------------

    /// Width of the row number column.
    fn gutter(&self) -> f32 {
        let digits = self.shown_rows().max(1).ilog10() + 1;
        digits.max(3) as f32 * 8.0 + 2.0 * PAD
    }
    fn width(&self) -> f64 {
        self.edges.last().copied().unwrap_or(0.0)
    }
    /// Size of the cell area, without header, row numbers and scrollbars.
    fn room(&self) -> (f32, f32) {
        let b = self.bounds.get().size;
        let w = f32::from(b.width) - self.gutter() - BAR;
        let bottom = if self.width() > f64::from(w) { BAR } else { 0.0 };
        (w.max(1.0), (f32::from(b.height) - HEAD - bottom).max(1.0))
    }
    fn clamp(&mut self) {
        let (w, h) = self.room();
        self.x = self.x.clamp(0.0, (self.width() - f64::from(w)).max(0.0));
        let rows = self.shown_rows();
        let fit = f64::from(h / ROW);
        let last = (rows as f64 - fit).max(0.0);
        if self.row as f64 + f64::from(self.offset / ROW) > last {
            self.row = last as u64;
            self.offset = (last.fract() * f64::from(ROW)) as f32;
        }
    }
    /// How far down it is, in pixels.
    #[cfg(test)]
    pub fn scrolled(&self) -> f32 {
        self.row as f32 * ROW + self.offset
    }

    fn scroll_by(&mut self, dx: f32, dy: f32) {
        let p = self.offset + dy;
        let rows = (p / ROW).floor();
        self.offset = p - rows * ROW;
        match self.row.checked_add_signed(rows as i64) {
            Some(r) => self.row = r,
            None => (self.row, self.offset) = (0, 0.0),
        }
        self.x += f64::from(dx);
        self.clamp();
    }
    /// The cell under a point. Points outside give the nearest cell.
    fn cell_at(&self, p: Point<Pixels>) -> Place {
        let b = self.bounds.get();
        let y = f32::from(p.y - b.origin.y) - HEAD + self.offset;
        let x = f64::from(f32::from(p.x - b.origin.x) - self.gutter()) + self.x;
        let row = self.row.saturating_add_signed((y / ROW).floor() as i64).min(self.shown_rows().saturating_sub(1));
        let column = self.edges.partition_point(|e| *e <= x).saturating_sub(1).min(self.set.columns().len().saturating_sub(1));
        (row, column)
    }
    fn reveal(&mut self, (row, column): Place) {
        let (w, h) = self.room();
        let whole = (h / ROW).floor() as u64;
        if row <= self.row {
            (self.row, self.offset) = (row, 0.0);
        } else if row >= self.row + whole {
            self.row = row + 1 - whole.min(row + 1);
            self.offset = 0.0;
        }
        self.x = self.x.min(self.edges[column]).max(self.edges[column + 1] - f64::from(w));
        self.clamp();
    }
    /// Vertical scrollbar thumb: top and height.
    fn thumb_v(&self) -> Option<Thumb> {
        let (_, h) = self.room();
        let rows = self.shown_rows() as f64;
        let fit = f64::from(h / ROW);
        (rows > fit).then(|| {
            let size = ((fit / rows) as f32 * h).max(24.0);
            let at = (self.row as f64 + f64::from(self.offset / ROW)) / (rows - fit);
            (at as f32 * (h - size), size)
        })
    }
    fn thumb_h(&self) -> Option<Thumb> {
        let (w, _) = self.room();
        let all = self.width();
        (all > f64::from(w)).then(|| {
            let size = ((f64::from(w) / all) as f32 * w).max(24.0);
            ((self.x / (all - f64::from(w))) as f32 * (w - size), size)
        })
    }

    /// Sizes columns to their names and first rows. Done once, when rows exist.
    fn measure(&mut self, g: &Glyphs) {
        if self.measured || (self.set.rows() == 0 && !self.set.is_finished()) {
            return;
        }
        self.measured = true;
        let mut edges = vec![0.0];
        for c in 0..self.set.columns().len() {
            let w = self.fitting(c, 0, 120, g).clamp(MIN_COLUMN + 24.0, MAX_AUTO);
            edges.push(edges[c] + f64::from(w));
        }
        self.edges = Rc::new(edges);
    }

    /// The width that fits a column's name and 60 rows from `from` on.
    fn fitting(&self, c: usize, from: u64, limit: usize, g: &Glyphs) -> f32 {
        let text_width = |s: &str| -> f32 {
            // Exact for ASCII. Others are estimated: Asian text and emoji are wide.
            let width = |c: char| match c {
                ' '..='~' => g.widths[c as usize - 32],
                '\u{1100}'.. => FONT * 1.4,
                _ => FONT * 0.8,
            };
            s.chars().map(width).sum()
        };
        let (mut w, mut text) = (text_width(shown_name(&self.set.columns()[c].name)), String::new());
        for r in from..self.view.rows().min(from + 60) {
            self.view.text(r, c, limit, &mut text);
            w = w.max(text_width(&text));
        }
        w + 2.0 * PAD + 4.0
    }

    fn set_width(&mut self, column: usize, width: f32) {
        let mut edges = (*self.edges).clone();
        let change = f64::from(width.max(MIN_COLUMN)) - (edges[column + 1] - edges[column]);
        edges[column + 1..].iter_mut().for_each(|e| *e += change);
        self.edges = Rc::new(edges);
    }

    // ---- Sorting, filters and search ------------------------------------------

    fn can_arrange(&self) -> bool {
        self.set.is_finished() && self.set.rows() > 0
    }

    /// Works out the shown rows again in the background. A newer request makes
    /// an older one stop.
    fn rearrange(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.arranging.take() {
            old.store(true, Relaxed);
        }
        let wanted = self.wanted();
        if wanted.is_nothing() {
            self.arranged(None, vec![], cx);
            return;
        }
        let stop = Stop::default();
        self.arranging = Some(stop.clone());
        let (set, mine) = (self.set.clone(), stop.clone());
        let work = cx.background_executor().spawn(async move { wanted.work_out(&set, &stop) });
        cx.spawn(async move |this, cx| {
            let done = work.await;
            let _ = this.update(cx, |g, cx| {
                if !g.arranging.as_ref().is_some_and(|a| Arc::ptr_eq(a, &mine)) {
                    return; // no longer wanted
                }
                g.arranging = None;
                match done {
                    Ok((order, matches)) => g.arranged(order, matches, cx),
                    Err(e) => {
                        cx.emit(GridEvent::Failed(format!("The rows could not be sorted or filtered: {e}")));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.emit(GridEvent::Changed);
        cx.notify();
    }

    fn wanted(&self) -> Wanted {
        let mut filters = self.filters.clone();
        let search = self.finder.as_ref().filter(|f| !f.text.is_empty());
        let find = search.map(|f| Filter { column: None, test: Test::Contains(f.text.clone()) });
        let only = search.is_some_and(|f| f.only);
        if let (true, Some(f)) = (only, find.clone()) {
            filters.push(f);
        }
        Wanted { filters, sort: self.sort, find: find.filter(|_| !only) }
    }

    fn arranged(&mut self, order: Option<Vec<u32>>, matches: Vec<u32>, cx: &mut Context<Self>) {
        let was = self.view.is_arranged() || order.is_some();
        self.view = match order {
            Some(o) => View::arranged(self.set.clone(), Arc::new(o)),
            None => View::new(self.set.clone()),
        };
        if let Some(f) = &mut self.finder {
            f.matches = matches;
        }
        if was {
            // The old selection would now mean other rows.
            let column = self.head.1;
            (self.anchor, self.head, self.row, self.offset) = (None, (0, column), 0, 0.0);
            self.selected(cx);
        }
        self.clamp();
        cx.emit(GridEvent::Changed);
        cx.notify();
    }

    fn sort_by(&mut self, column: usize, descending: Option<bool>, cx: &mut Context<Self>) {
        if self.can_arrange() {
            self.head.1 = column;
            self.sort = descending.map(|descending| Sort { column, descending });
            self.rearrange(cx);
        }
    }

    /// Shows only the rows with the current cell's value, or only the others.
    fn filter_by_value(&mut self, keep: bool, cx: &mut Context<Self>) {
        if !self.can_arrange() || self.anchor.is_none() || self.head.0 >= self.view.rows() {
            return;
        }
        match self.view.full_text(self.head.0, self.head.1) {
            Ok(value) => {
                let test = if keep { Test::Is(value) } else { Test::IsNot(value) };
                self.filters.push(Filter { column: Some(self.head.1), test });
                self.rearrange(cx);
            }
            Err(e) => cx.emit(GridEvent::Failed(format!("The value could not be read: {e}"))),
        }
    }

    fn show_all(&mut self, cx: &mut Context<Self>) {
        (self.sort, self.filters) = (None, vec![]);
        if let Some(f) = &mut self.finder {
            f.only = false;
        }
        self.rearrange(cx);
    }

    /// The chosen cell for a screen reader: value, column, row.
    fn spoken(&self) -> Option<impl IntoElement + use<>> {
        let (row, column) = self.head;
        if self.anchor.is_none() || row >= self.shown_rows() || column >= self.set.columns().len() {
            return None;
        }
        let value = self.now((row, column)).unwrap_or_else(|_| Some("not readable".into()));
        let value = value.map_or_else(
            || if self.of_sessions || self.of_queries { "empty" } else { "NULL" }.into(),
            |v| if v.is_empty() { "empty".into() } else { v.chars().take(500).collect::<String>() },
        );
        let name = shown_name(&self.set.columns()[column].name);
        let y = HEAD + (row as f64 - self.row as f64) as f32 * ROW - self.offset;
        let (x, w) = (self.gutter() + (self.edges[column] - self.x) as f32, (self.edges[column + 1] - self.edges[column]) as f32);
        Some(crate::shared::spoken(
            "current-cell",
            Role::GridCell,
            format!("{value}, {name}, row {}", grouped(row + 1)),
            rect(x, y, w, ROW),
        ))
    }

    fn open_finder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.finder.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in all columns"));
            let events = cx.subscribe_in(&input, window, |g: &mut Self, input, e: &InputEvent, _, cx| match e {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    if let Some(f) = &mut g.finder {
                        f.needle = Needle::new(&text);
                        f.text = text;
                    }
                    if g.can_arrange() {
                        g.rearrange(cx);
                    }
                }
                InputEvent::PressEnter { shift, .. } => g.next_match(!shift, cx),
                _ => {}
            });
            let caret = crate::shared::with_field(&input, cx);
            self.finder = Some(Finder {
                input,
                needle: Needle::new(""),
                text: String::new(),
                only: false,
                matches: vec![],
                _events: [events, caret],
            });
        }
        if let Some(f) = &self.finder {
            f.input.update(cx, |i, cx| i.focus(window, cx));
        }
        cx.notify();
    }

    fn close_finder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finder = None;
        self.focus(window, cx);
        self.rearrange(cx);
    }

    /// Selects the next matching cell, going around at the end.
    fn next_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(f) = self.finder.as_ref().filter(|f| !f.text.is_empty()) else { return };
        let columns = self.set.columns().len();
        let mut text = String::new();
        let mut hits = |row: u64| -> Vec<usize> {
            let hit = |c: &usize| match self.view.text(row, *c, usize::MAX, &mut text) {
                Cell::Value => f.needle.is_in(&text),
                Cell::Cut(_) => self.view.full_text(row, *c).ok().flatten().is_some_and(|t| f.needle.is_in(&t)),
                _ => false,
            };
            (0..columns).filter(hit).collect()
        };
        let (row, column) = self.head;
        let from = self.anchor.map_or(0, |_| if forward { column + 1 } else { column });
        // First the rest of this row, then the next row with a match.
        let here = if row < self.view.rows() { hits(row) } else { vec![] };
        let beside = if forward { here.into_iter().find(|c| *c >= from) } else { here.into_iter().rfind(|c| *c < from) };
        let to = if let Some(c) = beside {
            Some((row, c))
        } else {
            let count = if f.only { self.view.rows() } else { f.matches.len() as u64 };
            let at = |i: u64| if f.only { i } else { u64::from(f.matches[i as usize]) };
            let first_after = if f.only { row + 1 } else { f.matches.partition_point(|m| u64::from(*m) <= row) as u64 };
            let first_here = if f.only { row } else { f.matches.partition_point(|m| u64::from(*m) < row) as u64 };
            (count > 0).then(|| {
                let next = if forward { first_after % count } else { (first_here + count - 1) % count };
                let row = at(next);
                let found = hits(row);
                (row, if forward { found.first() } else { found.last() }.copied().unwrap_or(0))
            })
        };
        if let Some(to) = to {
            (self.anchor, self.head) = (Some(to), to);
            self.reveal(to);
            self.selected(cx);
            cx.notify();
        }
    }

    /// Adds up the selection, once it has stayed the same for a moment.
    fn selected(&mut self, cx: &mut Context<Self>) {
        const PAUSE: Duration = Duration::from_millis(120);
        if let Some(old) = self.summing.take() {
            old.store(true, Relaxed);
        }
        if self.summary.take().is_some() {
            cx.emit(GridEvent::Changed);
        }
        cx.emit(GridEvent::Moved);
        let Some(area) = self.selection().filter(|a| a.rows.end() > a.rows.start() || a.columns.end() > a.columns.start()) else { return };
        // Totals of values that are about to change would only confuse.
        if self.edits.is_some() {
            return;
        }
        let stop = Stop::default();
        self.summing = Some(stop.clone());
        let view = self.view.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            if stop.load(Relaxed) {
                return;
            }
            let s = stop.clone();
            let sum = cx.background_executor().spawn(async move { summarize(&view, &area, &s) }).await;
            let _ = this.update(cx, |g, cx| {
                if !stop.load(Relaxed) {
                    g.summary = sum.ok();
                    cx.emit(GridEvent::Changed);
                }
            });
        })
        .detach();
    }

    /// Reads the whole value and hands it to the tab.
    fn view_value(&mut self, cx: &mut Context<Self>) {
        let (row, column) = self.head;
        if self.anchor.is_none() || row >= self.view.rows() {
            return;
        }
        let (view, name) = (self.view.clone(), shown_name(&self.set.columns()[column].name).to_string());
        let read = cx.background_executor().spawn(async move { view.full_text(row, column) });
        cx.spawn(async move |this, cx| {
            let text = read.await;
            let _ = this.update(cx, |_, cx| {
                cx.emit(match text {
                    Ok(t) => {
                        GridEvent::Open { title: format!("{name}, row {}", grouped(row + 1)), text: t.unwrap_or_else(|| "NULL".into()) }
                    }
                    Err(e) => GridEvent::Failed(format!("The value could not be read: {e}")),
                });
            });
        })
        .detach();
    }

    // ---- Input ---------------------------------------------------------------

    /// Selects what a right click is about, so that the menu can act on it.
    fn right_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        let b = self.bounds.get();
        let (x, y) = (f32::from(e.position.x - b.origin.x), f32::from(e.position.y - b.origin.y));
        if self.shown_rows() == 0 || x < self.gutter() {
            return;
        }
        let at = self.cell_at(e.position);
        let inside = self.selection().is_some_and(|s| s.rows.contains(&at.0) && s.columns.contains(&at.1));
        if y < HEAD {
            (self.anchor, self.head) = (Some((self.shown_rows() - 1, at.1)), (0, at.1));
        } else if !inside {
            (self.anchor, self.head) = (Some(at), at);
        }
        self.selected(cx);
        cx.notify();
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // What was typed is taken over first, or the cell stays open.
        if !self.commit(cx) {
            return;
        }
        self.press(e, window, cx);
        self.selected(cx);
    }

    fn press(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        let b = self.bounds.get();
        let (x, y) = (f32::from(e.position.x - b.origin.x), f32::from(e.position.y - b.origin.y));
        let ((w, h), gutter) = (self.room(), self.gutter());
        let rows = self.shown_rows();
        cx.notify();
        if x >= gutter + w && y >= HEAD {
            if let Some((top, size)) = self.thumb_v() {
                let at = y - HEAD - top;
                // A click outside the thumb jumps there.
                self.drag = Some(Drag::Vertical { grab: if (0.0..size).contains(&at) { at } else { size / 2.0 } });
                self.drag_to(e.position);
            }
            return;
        }
        if y >= HEAD + h && x >= gutter {
            if let Some((left, size)) = self.thumb_h() {
                let at = x - gutter - left;
                self.drag = Some(Drag::Sideways { grab: if (0.0..size).contains(&at) { at } else { size / 2.0 } });
                self.drag_to(e.position);
            }
            return;
        }
        let columns = self.set.columns().len();
        if y < HEAD {
            if x < gutter {
                self.select_all();
                return;
            }
            let at = f64::from(x - gutter) + self.x;
            if let Some(i) = (0..columns).find(|i| (self.edges[i + 1] - at).abs() < 4.0) {
                if e.click_count == 2 {
                    let width = self.fitting(i, self.row, 2000, &glyphs(window)).min(self.room().0);
                    self.set_width(i, width);
                    return;
                }
                self.drag = Some(Drag::Column { index: i, from: x, width: (self.edges[i + 1] - self.edges[i]) as f32 });
            } else if rows > 0 && at < self.width() {
                let c = self.cell_at(e.position).1;
                if e.click_count == 2 {
                    // Ascending, descending, then as it came.
                    let next = match self.sort.filter(|s| s.column == c) {
                        None => Some(false),
                        Some(s) => (!s.descending).then_some(true),
                    };
                    self.sort_by(c, next, cx);
                    return;
                }
                let from = if e.modifiers.shift { self.anchor.map_or(c, |a| a.1) } else { c };
                (self.anchor, self.head) = (Some((0, from)), (rows - 1, c));
            }
            return;
        }
        if rows == 0 {
            return;
        }
        let at = self.cell_at(e.position);
        if x < gutter {
            let from = if e.modifiers.shift { self.anchor.map_or(at.0, |a| a.0) } else { at.0 };
            (self.anchor, self.head) = (Some((from, 0)), (at.0, columns - 1));
        } else {
            if !e.modifiers.shift || self.anchor.is_none() {
                self.anchor = Some(at);
            }
            self.head = at;
            if e.click_count == 2 {
                if self.edits.is_some() {
                    self.open_cell(None, window, cx)
                } else {
                    self.view_value(cx)
                }
                return;
            }
            self.drag = Some(Drag::Cells);
        }
    }

    fn drag_to(&mut self, p: Point<Pixels>) {
        let b = self.bounds.get();
        let (x, y) = (f32::from(p.x - b.origin.x), f32::from(p.y - b.origin.y));
        let (w, h) = self.room();
        match self.drag {
            Some(Drag::Cells) => {
                self.head = self.cell_at(p);
                // Past an edge, the view follows the pointer.
                self.reveal(self.head);
            }
            Some(Drag::Column { index, from, width }) => {
                self.set_width(index, width + x - from);
            }
            Some(Drag::Vertical { grab }) => {
                if let Some((_, size)) = self.thumb_v() {
                    let part = f64::from(((y - HEAD - grab) / (h - size)).clamp(0.0, 1.0));
                    let top = part * (self.shown_rows() as f64 - f64::from(h / ROW));
                    (self.row, self.offset) = (top as u64, (top.fract() * f64::from(ROW)) as f32);
                }
            }
            Some(Drag::Sideways { grab }) => {
                if let Some((_, size)) = self.thumb_h() {
                    let part = f64::from(((x - self.gutter() - grab) / (w - size)).clamp(0.0, 1.0));
                    self.x = part * (self.width() - f64::from(w));
                }
            }
            None => {}
        }
        self.clamp();
    }

    fn select_all(&mut self) {
        if self.shown_rows() > 0 {
            (self.anchor, self.head) = (Some((0, 0)), (self.shown_rows() - 1, self.set.columns().len() - 1));
        }
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (rows, columns) = (self.shown_rows(), self.set.columns().len());
        let m = e.keystroke.modifiers;
        if rows == 0 || m.alt {
            return;
        }
        let page = ((self.room().1 / ROW) as u64).max(2) - 1;
        let (r, c) = self.head;
        let to = match (e.keystroke.key.as_str(), m.control) {
            ("up", false) => (r.saturating_sub(1), c),
            ("down", false) => (r + 1, c),
            ("left", false) => (r, c.saturating_sub(1)),
            ("right", false) => (r, c + 1),
            ("up", true) => (0, c),
            ("down", true) => (rows, c),
            ("left", true) => (r, 0),
            ("right", true) => (r, columns),
            ("pageup", _) => (r.saturating_sub(page), c),
            ("pagedown", _) => (r + page, c),
            ("home", false) => (r, 0),
            ("end", false) => (r, columns),
            ("home", true) => (0, 0),
            ("end", true) => (rows, columns),
            // Typing starts to edit, as everywhere.
            (key, false) if self.edits.is_some() && key != "escape" => {
                if let Some(text) = e.keystroke.key_char.as_ref().filter(|t| !t.chars().any(char::is_control)) {
                    self.open_cell(Some(text.clone()), window, cx);
                    cx.stop_propagation();
                }
                return;
            }
            _ => return,
        };
        let to = (to.0.min(rows - 1), to.1.min(columns - 1));
        if !m.shift || self.anchor.is_none() {
            self.anchor = Some(to);
        }
        self.head = to;
        self.reveal(to);
        self.selected(cx);
        cx.stop_propagation();
        cx.notify();
    }

    /// Copies off the UI thread, since the selection may be millions of rows.
    fn copy(&mut self, format: Format, headers: bool, cx: &mut Context<Self>) {
        if self.edits.is_some() {
            // Other formats would take the values from before the changes.
            return self.copy_edited(headers, cx);
        }
        let Some(area) = self.selection() else { return };
        let view = self.view.clone();
        let text = cx.background_executor().spawn(async move { to_string(&view, &area, format, headers, &Job::default()) });
        cx.spawn(async move |this, cx| match text.await {
            Ok(text) => cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text))),
            Err(e) => {
                let _ = this.update(cx, |_, cx| cx.emit(GridEvent::Failed(format!("The cells could not be copied: {e}"))));
            }
        })
        .detach();
    }

    fn find_bar(&self, f: &Finder, cx: &mut Context<Self>) -> impl IntoElement {
        let found = if f.only { self.view.rows() } else { f.matches.len() as u64 };
        let note = if !self.can_arrange() {
            "Available when the query has finished".into()
        } else if f.text.is_empty() {
            String::new()
        } else if self.arranging.is_some() {
            "Searching...".into()
        } else {
            counted(found, "row", "rows")
        };
        let step = |id: &'static str, label: &'static str, tip: &'static str| Button::new(id).label(label).tooltip(tip).small().ghost();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .key_context("GridFinder")
            .on_action(cx.listener(|g, _: &gpui_kit::base::input::Escape, window, cx| g.close_finder(window, cx)))
            .child(div().w(px(260.0)).child(Input::new(&f.input).small()))
            .child(
                step("find-previous", "Previous", "Previous match (Shift+Enter)")
                    .disabled(found == 0)
                    .on_click(cx.listener(|g, _, _, cx| g.next_match(false, cx))),
            )
            .child(
                step("find-next", "Next", "Next match (Enter)")
                    .disabled(found == 0)
                    .on_click(cx.listener(|g, _, _, cx| g.next_match(true, cx))),
            )
            .child({
                let b = Button::new("find-only").label("Only matching rows").small().aria_selected(f.only);
                let b = if f.only { b.primary() } else { b.ghost() };
                b.on_click(cx.listener(|g, _, _, cx| {
                    if let Some(f) = &mut g.finder {
                        f.only = !f.only;
                    }
                    if g.can_arrange() {
                        g.rearrange(cx);
                    }
                }))
            })
            .child(div().px_2().text_xs().text_color(cx.theme().muted_foreground).child(note))
            .child(div().flex_1())
            .child(step("find-close", "Close", "Close (Esc)").on_click(cx.listener(|g, _, window, cx| g.close_finder(window, cx))))
    }

    fn menu(&self, menu: PopupMenu) -> PopupMenu {
        let (arrange, changed) = (self.can_arrange(), self.sort.is_some() || !self.filters.is_empty() || self.view.is_arranged());
        let menu = menu.action_context(self.focus.clone());
        let menu = if self.of_sessions { menu.menu("End the session...", Box::new(EndSession)).separator() } else { menu };
        let menu = menu
            .menu("Copy", Box::new(Copy))
            .menu("Copy with headers", Box::new(CopyWithHeaders))
            .menu("Copy as CSV", Box::new(CopyCsv))
            .menu("Copy as JSON", Box::new(CopyJson))
            .menu("Copy as Markdown", Box::new(CopyMarkdown))
            .menu("Copy as INSERT", Box::new(CopyInsert))
            .menu("Copy as IN list", Box::new(CopyInList))
            .separator()
            .menu("View value", Box::new(ViewValue))
            .menu("Find...", Box::new(FindInResults))
            .separator()
            .menu_with_enable("Sort ascending", Box::new(SortAscending), arrange)
            .menu_with_enable("Sort descending", Box::new(SortDescending), arrange)
            .menu_with_enable("Show only this value", Box::new(KeepValue), arrange)
            .menu_with_enable("Hide this value", Box::new(DropValue), arrange)
            .menu_with_enable("Clear sorting and filters", Box::new(ShowAllRows), changed);
        if self.of_sessions || self.of_queries {
            return menu;
        }
        menu.separator()
            .menu("Rows that belong to this one...", Box::new(FollowKey))
            .menu("Compare with another result...", Box::new(CompareResults))
            .separator()
            .menu("Export to CSV...", Box::new(ExportCsv))
            .menu("Export to Excel...", Box::new(ExportExcel))
            .menu("Export to JSON...", Box::new(ExportJson))
    }
}

/// Digits in groups of three.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "1 row" or "2,000 rows".
pub fn counted(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", grouped(n), if n == 1 { one } else { many })
}

impl Render for Grid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.drawn += 1;
        }
        let glyphs = glyphs(window);
        self.measure(&glyphs);
        self.clamp();
        let paint = Painter {
            data: self.view.clone(),
            rows: self.shown_rows(),
            edits: self.overlay(),
            sort: self.sort,
            filtered: self.filters.iter().filter_map(|f| f.column).collect(),
            needle: self.finder.as_ref().filter(|f| !f.text.is_empty()).map(|f| f.needle.clone()),
            edges: self.edges.clone(),
            row: self.row,
            offset: self.offset,
            x: self.x,
            selection: self.selection(),
            cursor: self.anchor.map(|_| self.head),
            gutter: self.gutter(),
            vertical: self.thumb_v(),
            sideways: self.thumb_h(),
            view: self.room(),
            focused: self.focus.is_focused(window),
            quiet: self.of_sessions || self.of_queries,
            glyphs,
        };
        let bounds = self.bounds.clone();
        let typing = self.can_edit().then(|| (self.focus.clone(), cx.entity()));
        let resizing = matches!(self.drag, Some(Drag::Column { .. }));
        let me = cx.entity().downgrade();
        let (all_rows, all_columns) = (self.shown_rows(), self.set.columns().len());
        let spoken = if window.is_a11y_active() { self.spoken() } else { None };
        let cells =
            div()
                .id("cells")
                .relative()
                .role(Role::Grid)
                .aria_label(format!("Results, {} rows, {all_columns} columns", grouped(all_rows)))
                .aria_row_count(all_rows as usize)
                .aria_column_count(all_columns)
                .debug_selector(|| "grid-cells".into())
                .size_full()
                .key_context("Grid")
                .track_focus(&self.focus)
                .when(resizing, |d| d.cursor_col_resize())
                .on_action(cx.listener(|g, _: &Copy, _, cx| g.copy(Format::Tabs, false, cx)))
                .on_action(cx.listener(|g, _: &CopyWithHeaders, _, cx| g.copy(Format::Tabs, true, cx)))
                .on_action(cx.listener(|g, _: &CopyCsv, _, cx| g.copy(Format::Csv, true, cx)))
                .on_action(cx.listener(|g, _: &CopyJson, _, cx| g.copy(Format::Json, true, cx)))
                .on_action(cx.listener(|g, _: &CopyMarkdown, _, cx| g.copy(Format::Markdown, true, cx)))
                .on_action(cx.listener(|g, _: &CopyInsert, _, cx| g.copy(Format::Insert, true, cx)))
                .on_action(cx.listener(|g, _: &CopyInList, _, cx| g.copy(Format::InList, false, cx)))
                .on_action(cx.listener(|g, _: &SelectAll, _, cx| {
                    g.select_all();
                    g.selected(cx);
                    cx.notify();
                }))
                .on_action(cx.listener(
                    |g, _: &ViewValue, window, cx| if g.edits.is_some() { g.open_cell(None, window, cx) } else { g.view_value(cx) },
                ))
                .on_action(cx.listener(|g, _: &EditCell, window, cx| g.open_cell(None, window, cx)))
                .on_action(cx.listener(|g, _: &EditCellWindow, window, cx| g.open_window(window, cx)))
                .on_action(cx.listener(|g, _: &SetNull, window, cx| {
                    g.set_null(cx);
                    g.focus(window, cx);
                }))
                .on_action(cx.listener(|g, _: &DeleteRows, _, cx| g.delete_rows(cx)))
                .on_action(cx.listener(|g, _: &PasteCells, _, cx| g.paste(cx)))
                .on_action(cx.listener(|g, _: &UndoChange, _, cx| g.undo(true, cx)))
                .on_action(cx.listener(|g, _: &RedoChange, _, cx| g.undo(false, cx)))
                .on_action(cx.listener(|g, _: &SortAscending, _, cx| g.sort_by(g.head.1, Some(false), cx)))
                .on_action(cx.listener(|g, _: &SortDescending, _, cx| g.sort_by(g.head.1, Some(true), cx)))
                .on_action(cx.listener(|g, _: &KeepValue, _, cx| g.filter_by_value(true, cx)))
                .on_action(cx.listener(|g, _: &DropValue, _, cx| g.filter_by_value(false, cx)))
                .on_action(cx.listener(|g, _: &ShowAllRows, _, cx| g.show_all(cx)))
                .on_mouse_down(MouseButton::Right, cx.listener(Self::right_mouse_down))
                .on_key_down(cx.listener(|g, e: &KeyDownEvent, window, cx| g.key(e, window, cx)))
                .on_scroll(cx.listener(|g, e: &ScrollEvent, _, cx| {
                    let d = e.delta.pixel_delta(px(ROW * 3.0));
                    let (dx, dy) = (-f32::from(d.x), -f32::from(d.y));
                    let before = (g.row, g.offset, g.x);
                    if e.modifiers.shift && dx == 0.0 {
                        g.scroll_by(dy, 0.0)
                    } else {
                        g.scroll_by(dx, dy)
                    }
                    // At the end of this grid, let the list of grids scroll.
                    if before != (g.row, g.offset, g.x) {
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                .on_mouse_move(cx.listener(|g, e: &MouseMoveEvent, _, cx| {
                    if g.drag.is_some() {
                        if e.pressed_button == Some(MouseButton::Left) {
                            let before = g.head;
                            g.drag_to(e.position);
                            if g.head != before {
                                g.selected(cx);
                            }
                        } else {
                            g.drag = None
                        }
                        cx.notify();
                    }
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|g, _: &MouseUpEvent, _, _| g.drag = None))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|g, _: &MouseUpEvent, _, _| g.drag = None))
                .child(
                    canvas(
                        move |b, window, _| {
                            // The first frame does not know its size yet. A refresh now
                            // would be lost, because this frame is still being drawn.
                            if bounds.replace(b).size != b.size {
                                window.on_next_frame(|window, _| window.refresh());
                            }
                        },
                        move |b, (), window, cx| {
                            if let Some((focus, grid)) = typing {
                                window.handle_input(&focus, ElementInputHandler::new(b, grid), cx);
                            }
                            paint.paint(b, window, cx);
                        },
                    )
                    .size_full(),
                )
                .children(spoken)
                .context_menu(move |menu, _, cx| match me.upgrade() {
                    Some(g) if g.read(cx).edits.is_some() => g.read(cx).edit_menu(menu),
                    Some(g) => g.read(cx).menu(menu),
                    None => menu,
                });
        div()
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|g, _: &FindInResults, window, cx| g.open_finder(window, cx)))
            .children(self.finder.as_ref().map(|f| self.find_bar(f, cx).into_any_element()))
            .child(div().relative().flex_1().min_h_0().child(cells).children(self.cell_input(cx)))
    }
}

/// Everything one frame needs.
struct Painter {
    data: View,
    /// More than the data has, when rows are edited.
    rows: u64,
    edits: Option<editing::Overlay>,
    sort: Option<Sort>,
    filtered: Vec<usize>,
    needle: Option<Needle>,
    edges: Rc<Vec<f64>>,
    row: u64,
    offset: f32,
    x: f64,
    selection: Option<Area>,
    cursor: Option<Place>,
    gutter: f32,
    vertical: Option<Thumb>,
    sideways: Option<Thumb>,
    view: (f32, f32),
    focused: bool,
    /// These are no values of a table, so nothing is just nothing.
    quiet: bool,
    glyphs: Rc<Glyphs>,
}

fn shown_name(name: &str) -> &str {
    if name.is_empty() { "(No column name)" } else { name }
}

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

pub fn clip<R>(b: Bounds<Pixels>, window: &mut Window, f: impl FnOnce(&mut Window) -> R) -> R {
    window.with_content_mask(Some(ContentMask { bounds: b }), f)
}

impl Painter {
    fn paint(&self, b: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        // A grid scrolled out of the results list costs nothing.
        if !window.content_mask().bounds.intersects(&b) {
            return;
        }
        if self.rows > 0 {
            self.data.set().mark_shown();
        }
        let t = cx.theme();
        let (back, fore, dim, line, head, pick) = (t.background, t.foreground, t.muted_foreground, t.border, t.table_head, t.selection);
        let (thumb, ring, mark) = (t.scrollbar_thumb, t.ring, t.warning);
        let (ox, oy, w, h) = (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height));
        let (cells_x, cells_y) = (ox + self.gutter, oy + HEAD);
        let (view_w, view_h) = self.view;
        window.paint_quad(fill(b, back));

        let rows = (((view_h + self.offset) / ROW).ceil() as u64).min(self.rows.saturating_sub(self.row));
        let first = self.edges.partition_point(|e| *e <= self.x).saturating_sub(1);
        let last = self.edges.partition_point(|e| *e < self.x + f64::from(view_w)).min(self.data.columns().len());
        let left = |c: usize| cells_x + (self.edges[c] - self.x) as f32;
        let top = |i: u64| cells_y - self.offset + i as f32 * ROW;
        let wide = |c: usize| (self.edges[c + 1] - self.edges[c]) as f32;
        let mut text = String::with_capacity(CELL_TEXT);
        let (gone, new) = (t.danger, t.success);
        let lines: Vec<Line> =
            self.edits.as_ref().map(|e| (0..rows).map(|i| e.line(&self.data, self.row + i)).collect()).unwrap_or_default();

        clip(rect(cells_x, cells_y, view_w, view_h), window, |window| {
            if let Some(a) = &self.selection {
                let (r0, r1) = ((*a.rows.start()).max(self.row), (*a.rows.end()).min(self.row + rows.max(1) - 1));
                let (c0, c1) = ((*a.columns.start()).max(first), (*a.columns.end()).min(last.max(1) - 1));
                if r0 <= r1 && c0 <= c1 {
                    let x = left(c0);
                    window.paint_quad(fill(rect(x, top(r0 - self.row), left(c1) + wide(c1) - x, (r1 - r0 + 1) as f32 * ROW), pick));
                }
            }
            let right = (left(last.max(1) - 1) + wide(last.max(1) - 1)).min(cells_x + view_w);
            // New and deleted rows, and changed cells, have a color behind them.
            for (i, l) in lines.iter().enumerate() {
                let (Some(e), y) = (&self.edits, top(i as u64)) else { break };
                if e.is_deleted(*l) {
                    window.paint_quad(fill(rect(cells_x, y, right - cells_x, ROW - 1.0), gone.opacity(0.22)));
                } else if matches!(l, Line::Added(_)) {
                    window.paint_quad(fill(rect(cells_x, y, right - cells_x, ROW - 1.0), new.opacity(0.18)));
                } else {
                    for c in (first..last).filter(|c| e.is_changed(*l, *c)) {
                        window.paint_quad(fill(rect(left(c), y, wide(c) - 1.0, ROW - 1.0), mark.opacity(0.28)));
                    }
                }
            }
            for i in 1..=rows {
                window.paint_quad(fill(rect(cells_x, top(i) - 1.0, right - cells_x, 1.0), line.opacity(0.5)));
            }
            for c in first..last {
                window.paint_quad(fill(rect(left(c) + wide(c) - 1.0, cells_y, 1.0, top(rows) - cells_y), line.opacity(0.5)));
                let number = self.data.columns()[c].ty.is_number();
                for i in 0..rows {
                    let look = self.edits.as_ref().map_or(Look::Stored, |e| e.cell(lines[i as usize], c, &mut text));
                    let state = match look {
                        Look::Stored => self.data.text(self.row + i, c, CELL_TEXT, &mut text),
                        Look::Value => Cell::Value,
                        Look::Null => Cell::Null,
                        Look::Hint(hint) => {
                            self.text(hint, left(c) + PAD, top(i), wide(c) - 2.0 * PAD, ROW, false, dim, window, cx);
                            continue;
                        }
                    };
                    let found = self.needle.as_ref().is_some_and(|n| matches!(state, Cell::Value | Cell::Cut(_)) && n.is_in(&text));
                    if found {
                        let b = rect(left(c) + 2.0, top(i) + 2.0, wide(c) - 5.0, ROW - 5.0);
                        window.paint_quad(fill(b, mark.opacity(0.35)).corner_radii(px(2.0)));
                    }
                    let (s, color) = match state {
                        Cell::Null => (if self.quiet { "" } else { "NULL" }, dim),
                        Cell::Unreadable => ("(could not be read)", dim),
                        _ => (one_line(&mut text), fore),
                    };
                    self.text(s, left(c) + PAD, top(i), wide(c) - 2.0 * PAD, ROW, number && state == Cell::Value, color, window, cx);
                }
            }
            if let Some(e) = &self.edits {
                for (i, _) in lines.iter().enumerate().filter(|(_, l)| e.is_deleted(**l)) {
                    window.paint_quad(fill(rect(cells_x + PAD, top(i as u64) + ROW / 2.0, right - cells_x - 2.0 * PAD, 1.0), gone));
                }
            }
            if let Some((r, c)) = self.cursor.filter(|(r, _)| self.focused && (self.row..self.row + rows).contains(r)) {
                window.paint_quad(outline(rect(left(c), top(r - self.row) - 1.0, wide(c), ROW + 1.0), ring, BorderStyle::Solid));
            }
        });
        clip(rect(ox, oy, w, HEAD), window, |window| window.paint_quad(fill(rect(ox, oy, w, HEAD), head)));
        clip(rect(cells_x, oy, view_w, HEAD), window, |window| {
            for c in first..last {
                let name = &self.data.columns()[c].name;
                let locked = self.edits.as_ref().is_some_and(|e| e.is_automatic(c));
                let (name, color) = (shown_name(name), if name.is_empty() || locked { dim } else { fore });
                let sign = match self.sort.filter(|s| s.column == c) {
                    Some(s) if s.descending => " \u{25BC}",
                    Some(_) => " \u{25B2}",
                    None => "",
                };
                let sign = format!("{sign}{}", if self.filtered.contains(&c) { " \u{2022}" } else { "" });
                let room = if sign.is_empty() { 0.0 } else { 14.0 * (sign.chars().count() / 2) as f32 };
                self.text(name, left(c) + PAD, oy, wide(c) - 2.0 * PAD - room, HEAD, false, color, window, cx);
                if !sign.is_empty() {
                    self.text(&sign, left(c) + wide(c) - PAD - room, oy, room, HEAD, false, dim, window, cx);
                }
                window.paint_quad(fill(rect(left(c) + wide(c) - 1.0, oy + 5.0, 1.0, HEAD - 10.0), line));
            }
        });
        clip(rect(ox, cells_y, self.gutter, view_h), window, |window| {
            window.paint_quad(fill(rect(ox, cells_y, self.gutter, view_h), head.opacity(0.5)));
            for i in 0..rows {
                text.clear();
                match lines.get(i as usize) {
                    Some(Line::Blank) => text.push('*'),
                    Some(Line::Added(_)) => text.push_str("new"),
                    _ => {
                        let _ = std::fmt::Write::write_fmt(&mut text, format_args!("{}", self.row + i + 1));
                    }
                }
                self.text(&text, ox, top(i), self.gutter - PAD, ROW, true, dim, window, cx);
            }
        });
        window.paint_quad(fill(rect(ox, cells_y - 1.0, w, 1.0), line));
        let bar = |b: Bounds<Pixels>| fill(b, thumb).corner_radii(px(3.0));
        if let Some((at, size)) = self.vertical {
            window.paint_quad(bar(rect(cells_x + view_w + 3.0, cells_y + at, BAR - 5.0, size)));
        }
        if let Some((at, size)) = self.sideways {
            window.paint_quad(bar(rect(cells_x + at, oy + h - BAR + 3.0, size, BAR - 5.0)));
        }
    }

    /// One line of text inside a box, ending in dots if it does not fit.
    #[expect(clippy::too_many_arguments, reason = "a drawing primitive")]
    fn text(&self, s: &str, x: f32, y: f32, w: f32, h: f32, right: bool, color: Hsla, window: &mut Window, cx: &mut App) {
        let g = &self.glyphs;
        if !s.bytes().all(|b| (32..127).contains(&b)) {
            // Other scripts need real shaping: joining, direction, fallback fonts.
            let end = s.char_indices().nth(200).map_or(s.len(), |c| c.0);
            let run = TextRun { len: end, font: font("Segoe UI"), color, background_color: None, underline: None, strikethrough: None };
            let line = window.text_system().shape_line(SharedString::from(s[..end].to_string()), px(FONT), &[run], None);
            clip(rect(x, y, w, h), window, |window| {
                let _ = line.paint(point(px(x), px(y)), px(h), TextAlign::Left, None, window, cx);
            });
            return;
        }
        let width = |b: u8| g.widths[usize::from(b - 32)];
        let mut total = 0.0;
        let fits = s.bytes().all(|b| {
            total += width(b);
            total <= w
        });
        let dots = width(b'.') * 3.0;
        let end = if fits { x + w } else { x + w - dots };
        let mut at = if right && fits { x + w - total } else { x };
        let base = y + (h - g.ascent - g.descent) / 2.0 + g.ascent;
        let draw = |b: u8, at: f32, window: &mut Window| {
            if let Some((font, id)) = g.ids[usize::from(b - 32)].filter(|_| b != b' ') {
                let _ = window.paint_glyph(point(px(at), px(base)), font, id, px(FONT), color);
            }
        };
        for b in s.bytes() {
            if at + width(b) > end + 0.01 {
                break;
            }
            draw(b, at, window);
            at += width(b);
        }
        if !fits && w > dots {
            for _ in 0..3 {
                draw(b'.', at, window);
                at += width(b'.');
            }
        }
    }
}

/// Line breaks and tabs show as spaces, so every row is one line.
fn one_line(s: &mut String) -> &str {
    if s.bytes().any(|b| b < 32) {
        *s = s.replace("\r\n", " ").replace(|c: char| c < ' ', " ");
    }
    s
}

fn glyphs(window: &mut Window) -> Rc<Glyphs> {
    thread_local!(static CACHE: RefCell<Option<Rc<Glyphs>>> = const { RefCell::new(None) });
    if let Some(g) = CACHE.with_borrow(Clone::clone) {
        return g;
    }
    let mut g = Glyphs { ids: [None; 95], widths: [0.0; 95], ascent: 0.0, descent: 0.0 };
    for i in 0..95u8 {
        // One at a time, so kerning and ligatures cannot change the glyphs.
        let run = TextRun { len: 1, font: font("Segoe UI"), color: black(), background_color: None, underline: None, strikethrough: None };
        let line = window.text_system().shape_line(char::from(i + 32).to_string().into(), px(FONT), &[run], None);
        let n = usize::from(i);
        g.widths[n] = line.width.into();
        (g.ascent, g.descent) = (line.ascent.into(), line.descent.into());
        g.ids[n] = line.runs.first().and_then(|r| r.glyphs.iter().next().map(|x| (r.font_id, x.id)));
    }
    let g = Rc::new(g);
    CACHE.set(Some(g.clone()));
    g
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit as gpui;
    // GPUI exports a macro of the same name through the glob above.
    use results::{Column, Storage, Type};
    use std::prelude::v1::test;

    /// `rows` rows of a number, a name and a mostly empty note.
    fn grid(rows: u64, cx: &mut TestAppContext) -> (Entity<Grid>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind(&local::Settings::default(), cx);
        });
        let columns = [("Id", Type::Integer), ("Name", Type::Text), ("Note", Type::Text)];
        let columns = columns.map(|(n, ty)| Column { name: n.into(), type_name: String::new(), ty, nullable: true });
        let (set, mut w) = ResultSet::new(columns.into(), Arc::new(Storage::new(1 << 20)));
        for r in 0..rows {
            w.i64(0, r as i64 + 1);
            w.str(1, &format!("name {}", r + 1));
            if r % 2 == 0 {
                w.null(2)
            } else {
                w.str(2, "سلام")
            }
            w.end_row().unwrap();
        }
        drop(w);
        let (g, cx) = cx.add_window_view(|_, cx| Grid::new(set, cx));
        g.update_in(cx, |g, window, cx| g.focus(window, cx));
        cx.run_until_parked();
        (g, cx)
    }
    /// The middle of a cell on screen, counting from the first visible row.
    fn at(g: &Entity<Grid>, row: u64, column: usize, cx: &VisualTestContext) -> Point<Pixels> {
        g.read_with(cx, |g, _| {
            let b = g.bounds.get().origin;
            let x = (g.edges[column] + g.edges[column + 1]) / 2.0 - g.x;
            point(b.x + px(g.gutter() + x as f32), b.y + px(HEAD + (row as f32 + 0.5) * ROW))
        })
    }
    fn copied(cx: &mut VisualTestContext) -> String {
        cx.run_until_parked();
        cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default()
    }

    #[gpui::test]
    fn dragging_selects_and_copies_a_range(cx: &mut TestAppContext) {
        let (g, cx) = grid(100, cx);
        let (from, to) = (at(&g, 3, 1, cx), at(&g, 1, 0, cx));
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.simulate_keystrokes("ctrl-c");
        assert_eq!(copied(cx), "2\tname 2\r\n3\tname 3\r\n4\tname 4");
        cx.simulate_keystrokes("ctrl-shift-c");
        assert!(copied(cx).starts_with("Id\tName\r\n2\tname 2"));
        // Moving without the button must not change anything.
        let other = at(&g, 8, 2, cx);
        cx.simulate_mouse_move(other, None, Modifiers::none());
        assert_eq!(g.read_with(cx, |g, _| g.selection().unwrap().rows), 1..=3);
    }

    #[gpui::test]
    fn the_keyboard_moves_extends_and_follows(cx: &mut TestAppContext) {
        let (g, cx) = grid(100_000, cx);
        let first = at(&g, 0, 0, cx);
        cx.simulate_click(first, Modifiers::none());
        cx.simulate_keystrokes("down right shift-down shift-right ctrl-c");
        assert_eq!(copied(cx), "name 2\tسلام\r\nname 3\tNULL");
        cx.simulate_keystrokes("ctrl-end ctrl-c");
        assert_eq!(copied(cx), "سلام");
        g.read_with(cx, |g, _| {
            let shown = g.row + (g.room().1 / ROW).ceil() as u64;
            assert!(shown >= 99_999 && g.row < 100_000, "the last row is on screen: {}", g.row);
        });
        cx.simulate_keystrokes("ctrl-home up left ctrl-c");
        assert_eq!(copied(cx), "1");
        cx.simulate_keystrokes("ctrl-a");
        assert_eq!(g.read_with(cx, |g, _| g.selection()), Some(Area { rows: 0..=99_999, columns: 0..=2 }));
    }

    #[gpui::test]
    fn scrolling_stops_at_both_ends(cx: &mut TestAppContext) {
        let (g, cx) = grid(1000, cx);
        let p = at(&g, 5, 1, cx);
        let mut wheel = |lines: f32| {
            cx.simulate_event(ScrollEvent { position: p, delta: ScrollDelta::Lines(point(0.0, lines)), ..Default::default() });
            g.read_with(cx, |g, _| (g.row, g.offset))
        };
        assert_eq!(wheel(5.0), (0, 0.0));
        assert_eq!(wheel(-1.0), (3, 0.0));
        let end = wheel(-1e6);
        assert_eq!(wheel(-1.0), end);
        assert!(end.0 > 900 && end.0 < 1000);
    }

    #[gpui::test]
    fn headers_select_and_resize_columns(cx: &mut TestAppContext) {
        let (g, cx) = grid(50, cx);
        let p = point(at(&g, 0, 1, cx).x, px(HEAD / 2.0));
        cx.simulate_click(p, Modifiers::none());
        assert_eq!(g.read_with(cx, |g, _| g.selection()), Some(Area { rows: 0..=49, columns: 1..=1 }));
        let (edge, before) = g.read_with(cx, |g, _| (px(g.gutter() + g.edges[1] as f32), (g.edges[1], g.edges[2] - g.edges[1])));
        cx.simulate_mouse_down(point(edge, px(10.0)), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(point(edge + px(50.0), px(10.0)), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(point(edge + px(50.0), px(10.0)), MouseButton::Left, Modifiers::none());
        g.read_with(cx, |g, _| {
            assert!((g.edges[1] - before.0 - 50.0).abs() < 0.5);
            assert!((g.edges[2] - g.edges[1] - before.1).abs() < 0.5, "other columns keep their width");
        });
    }

    #[gpui::test]
    fn columns_fit_names_and_wide_text(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let columns = ["", "Mixed"].map(|n| Column { name: n.into(), type_name: String::new(), ty: Type::Text, nullable: true });
        let (set, mut w) = ResultSet::new(columns.into(), Arc::new(Storage::new(1 << 20)));
        w.str(0, "1");
        w.str(1, "日本語 😀");
        w.end_row().unwrap();
        drop(w);
        let (g, cx) = cx.add_window_view(|_, cx| Grid::new(set, cx));
        cx.run_until_parked();
        let shaped = |s: &'static str, cx: &mut VisualTestContext| {
            cx.update(|window, _| {
                let run = TextRun {
                    len: s.len(),
                    font: font("Segoe UI"),
                    color: black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                f64::from(f32::from(window.text_system().shape_line(s.into(), px(FONT), &[run], None).width))
            })
        };
        let edges = g.read_with(cx, |g, _| g.edges.clone());
        assert!(edges[1] - edges[0] >= shaped("(No column name)", cx) + 2.0 * f64::from(PAD));
        assert!(edges[2] - edges[1] >= shaped("日本語 😀", cx) + 2.0 * f64::from(PAD));
    }

    #[gpui::test]
    fn an_empty_result_is_harmless(cx: &mut TestAppContext) {
        let (g, cx) = grid(0, cx);
        for keys in ["down", "ctrl-end", "ctrl-a", "ctrl-c"] {
            cx.simulate_keystrokes(keys);
        }
        for p in [point(px(100.0), px(10.0)), point(px(100.0), px(60.0)), point(px(5.0), px(5.0))] {
            cx.simulate_click(p, Modifiers::none());
        }
        assert_eq!(g.read_with(cx, |g, _| g.selection()), None);
    }

    fn settle(g: &Entity<Grid>, cx: &mut VisualTestContext) {
        let start = std::time::Instant::now();
        while g.read_with(cx, |g, _| g.arranging.is_some()) {
            cx.run_until_parked();
            assert!(start.elapsed() < Duration::from_secs(10));
        }
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn sorts_and_filters_what_is_shown(cx: &mut TestAppContext) {
        let (g, cx) = grid(1000, cx);
        let first = at(&g, 0, 0, cx);
        cx.simulate_click(first, Modifiers::none());
        cx.dispatch_action(SortDescending);
        settle(&g, cx);
        cx.simulate_keystrokes("ctrl-home ctrl-c");
        assert_eq!(copied(cx), "1000");
        // Its note is the text that every other row has. Hide those.
        cx.simulate_keystrokes("right right ctrl-c");
        assert_eq!(copied(cx), "سلام");
        cx.dispatch_action(DropValue);
        settle(&g, cx);
        assert_eq!(g.read_with(cx, |g, _| (g.view.rows(), g.status().unwrap())), (500, "500 of 1,000 rows shown".into()));
        cx.simulate_keystrokes("ctrl-home ctrl-c");
        assert_eq!(copied(cx), "999");
        cx.dispatch_action(ShowAllRows);
        settle(&g, cx);
        cx.simulate_keystrokes("ctrl-home ctrl-c");
        assert_eq!((copied(cx).as_str(), g.read_with(cx, |g, _| g.view.rows())), ("1", 1000));
    }

    #[gpui::test]
    fn finds_cells_and_can_hide_the_rest(cx: &mut TestAppContext) {
        let (g, cx) = grid(1000, cx);
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("NAME 99");
        settle(&g, cx);
        assert_eq!(g.read_with(cx, |g, _| g.finder.as_ref().unwrap().matches.len()), 11);
        let mut go = |keys: &str| {
            cx.simulate_keystrokes(keys);
            g.read_with(cx, |g, _| g.head)
        };
        assert_eq!(go("enter"), (98, 1));
        assert_eq!(go("enter"), (989, 1));
        assert_eq!(go("shift-enter"), (98, 1));
        assert_eq!(go("shift-enter"), (998, 1), "around the end");
        assert_eq!(go("enter"), (98, 1));
        g.update(cx, |g, cx| {
            g.finder.as_mut().unwrap().only = true;
            g.rearrange(cx);
        });
        settle(&g, cx);
        assert_eq!(g.read_with(cx, |g, _| g.view.rows()), 11);
        cx.simulate_keystrokes("escape");
        settle(&g, cx);
        assert!(g.read_with(cx, |g, _| g.finder.is_none() && g.view.rows() == 1000));
    }

    #[gpui::test]
    fn the_selection_is_added_up(cx: &mut TestAppContext) {
        let (g, cx) = grid(10, cx);
        let (from, to) = (at(&g, 0, 0, cx), at(&g, 3, 0, cx));
        cx.simulate_click(from, Modifiers::none());
        settle(&g, cx);
        assert_eq!(g.read_with(cx, |g, _| g.status()), None, "one cell needs no totals");
        cx.simulate_click(to, Modifiers { shift: true, ..Default::default() });
        settle(&g, cx);
        assert_eq!(g.read_with(cx, |g, _| g.status()).unwrap(), "Count: 4   Sum: 10   Average: 2.5   Min: 1  Max: 4");
    }

    #[gpui::test]
    fn whole_values_are_handed_over(cx: &mut TestAppContext) {
        let (g, cx) = grid(10, cx);
        let seen = Rc::new(RefCell::new(vec![]));
        let s = seen.clone();
        let _listening = cx.update(|_, cx| {
            cx.subscribe(&g, move |_, e: &GridEvent, _| {
                if let GridEvent::Open { title, text } = e {
                    s.borrow_mut().push(format!("{title}: {text}"));
                }
            })
        });
        let p = at(&g, 1, 1, cx);
        cx.simulate_click(p, Modifiers::none());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), ["Name, row 2: name 2"]);
    }
}
