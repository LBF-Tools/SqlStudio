//! The results grid. One element paints every visible cell itself, because
//! GPUI slows down with thousands of live elements. See docs/M0_RESULTS.md.

use crate::{Copy, CopyWithHeaders, SelectAll};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use results::{Area, Cell, ResultSet, tab_separated};
use std::cell::{Cell as Shared, RefCell};
use std::rc::Rc;
use std::sync::Arc;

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

pub struct Grid {
    set: Arc<ResultSet>,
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
}

impl Grid {
    pub fn new(set: Arc<ResultSet>, cx: &mut Context<Self>) -> Self {
        let edges = Rc::new((0..=set.columns().len()).map(|c| c as f64 * 120.0).collect());
        Self {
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
        }
    }

    pub fn set(&self) -> &Arc<ResultSet> {
        &self.set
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
        let digits = self.set.rows().max(1).ilog10() + 1;
        digits.max(3) as f32 * 8.0 + 2.0 * PAD
    }
    fn width(&self) -> f64 {
        self.edges.last().copied().unwrap_or(0.0)
    }
    /// Size of the cell area, without header, row numbers and scrollbars.
    fn view(&self) -> (f32, f32) {
        let b = self.bounds.get().size;
        let w = f32::from(b.width) - self.gutter() - BAR;
        let bottom = if self.width() > f64::from(w) { BAR } else { 0.0 };
        (w.max(1.0), (f32::from(b.height) - HEAD - bottom).max(1.0))
    }
    fn clamp(&mut self) {
        let (w, h) = self.view();
        self.x = self.x.clamp(0.0, (self.width() - f64::from(w)).max(0.0));
        let rows = self.set.rows();
        let fit = f64::from(h / ROW);
        let last = (rows as f64 - fit).max(0.0);
        if self.row as f64 + f64::from(self.offset / ROW) > last {
            self.row = last as u64;
            self.offset = (last.fract() * f64::from(ROW)) as f32;
        }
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
        let row = self.row.saturating_add_signed((y / ROW).floor() as i64).min(self.set.rows().saturating_sub(1));
        let column = self.edges.partition_point(|e| *e <= x).saturating_sub(1).min(self.set.columns().len().saturating_sub(1));
        (row, column)
    }
    fn reveal(&mut self, (row, column): Place) {
        let (w, h) = self.view();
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
        let (_, h) = self.view();
        let rows = self.set.rows() as f64;
        let fit = f64::from(h / ROW);
        (rows > fit).then(|| {
            let size = ((fit / rows) as f32 * h).max(24.0);
            let at = (self.row as f64 + f64::from(self.offset / ROW)) / (rows - fit);
            (at as f32 * (h - size), size)
        })
    }
    fn thumb_h(&self) -> Option<Thumb> {
        let (w, _) = self.view();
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
        let text_width = |s: &str| -> f32 {
            // Exact for ASCII. Others are estimated: Asian text and emoji are wide.
            let width = |c: char| match c {
                ' '..='~' => g.widths[c as usize - 32],
                '\u{1100}'.. => FONT * 1.4,
                _ => FONT * 0.8,
            };
            s.chars().map(width).sum()
        };
        let (mut edges, mut text) = (vec![0.0], String::new());
        for (c, column) in self.set.columns().iter().enumerate() {
            let mut w = text_width(shown_name(&column.name));
            for r in 0..self.set.rows().min(60) {
                self.set.text(r, c, 120, &mut text);
                w = w.max(text_width(&text));
            }
            edges.push(edges[c] + f64::from((w + 2.0 * PAD + 4.0).clamp(MIN_COLUMN + 24.0, MAX_AUTO)));
        }
        self.edges = Rc::new(edges);
    }

    // ---- Input ---------------------------------------------------------------

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        let b = self.bounds.get();
        let (x, y) = (f32::from(e.position.x - b.origin.x), f32::from(e.position.y - b.origin.y));
        let ((w, h), gutter) = (self.view(), self.gutter());
        let rows = self.set.rows();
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
                self.drag = Some(Drag::Column { index: i, from: x, width: (self.edges[i + 1] - self.edges[i]) as f32 });
            } else if rows > 0 && at < self.width() {
                let c = self.cell_at(e.position).1;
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
            self.drag = Some(Drag::Cells);
        }
    }

    fn drag_to(&mut self, p: Point<Pixels>) {
        let b = self.bounds.get();
        let (x, y) = (f32::from(p.x - b.origin.x), f32::from(p.y - b.origin.y));
        let (w, h) = self.view();
        match self.drag {
            Some(Drag::Cells) => {
                self.head = self.cell_at(p);
                // Past an edge, the view follows the pointer.
                self.reveal(self.head);
            }
            Some(Drag::Column { index, from, width }) => {
                let mut edges = (*self.edges).clone();
                let change = f64::from((width + x - from).max(MIN_COLUMN)) - (edges[index + 1] - edges[index]);
                edges[index + 1..].iter_mut().for_each(|e| *e += change);
                self.edges = Rc::new(edges);
            }
            Some(Drag::Vertical { grab }) => {
                if let Some((_, size)) = self.thumb_v() {
                    let part = f64::from(((y - HEAD - grab) / (h - size)).clamp(0.0, 1.0));
                    let top = part * (self.set.rows() as f64 - f64::from(h / ROW));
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
        if self.set.rows() > 0 {
            (self.anchor, self.head) = (Some((0, 0)), (self.set.rows() - 1, self.set.columns().len() - 1));
        }
    }

    fn key(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) {
        let (rows, columns) = (self.set.rows(), self.set.columns().len());
        let m = e.keystroke.modifiers;
        if rows == 0 || m.alt {
            return;
        }
        let page = ((self.view().1 / ROW) as u64).max(2) - 1;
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
            _ => return,
        };
        let to = (to.0.min(rows - 1), to.1.min(columns - 1));
        if !m.shift || self.anchor.is_none() {
            self.anchor = Some(to);
        }
        self.head = to;
        self.reveal(to);
        cx.stop_propagation();
        cx.notify();
    }

    /// Copies off the UI thread, since the selection may be millions of rows.
    fn copy(&mut self, headers: bool, cx: &mut Context<Self>) {
        let Some(area) = self.selection() else { return };
        let set = self.set.clone();
        let text = cx.background_executor().spawn(async move { tab_separated(&set, &area, headers) });
        cx.spawn(async move |_, cx| {
            if let Ok(text) = text.await {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
            }
        })
        .detach();
    }
}

impl Render for Grid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let glyphs = glyphs(window);
        self.measure(&glyphs);
        self.clamp();
        let paint = Painter {
            set: self.set.clone(),
            edges: self.edges.clone(),
            row: self.row,
            offset: self.offset,
            x: self.x,
            selection: self.selection(),
            cursor: self.anchor.map(|_| self.head),
            gutter: self.gutter(),
            vertical: self.thumb_v(),
            sideways: self.thumb_h(),
            view: self.view(),
            focused: self.focus.is_focused(window),
            glyphs,
        };
        let bounds = self.bounds.clone();
        let resizing = matches!(self.drag, Some(Drag::Column { .. }));
        div()
            .size_full()
            .key_context("Grid")
            .track_focus(&self.focus)
            .when(resizing, |d| d.cursor_col_resize())
            .on_action(cx.listener(|g, _: &Copy, _, cx| g.copy(false, cx)))
            .on_action(cx.listener(|g, _: &CopyWithHeaders, _, cx| g.copy(true, cx)))
            .on_action(cx.listener(|g, _: &SelectAll, _, cx| {
                g.select_all();
                cx.notify();
            }))
            .on_key_down(cx.listener(|g, e: &KeyDownEvent, _, cx| g.key(e, cx)))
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
                        g.drag_to(e.position)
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
                        // The first frame does not know its size yet.
                        if bounds.replace(b).size != b.size {
                            window.refresh();
                        }
                    },
                    move |b, (), window, cx| paint.paint(b, window, cx),
                )
                .size_full(),
            )
    }
}

/// Everything one frame needs.
struct Painter {
    set: Arc<ResultSet>,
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
    glyphs: Rc<Glyphs>,
}

fn shown_name(name: &str) -> &str {
    if name.is_empty() { "(No column name)" } else { name }
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

fn clip<R>(b: Bounds<Pixels>, window: &mut Window, f: impl FnOnce(&mut Window) -> R) -> R {
    window.with_content_mask(Some(ContentMask { bounds: b }), f)
}

impl Painter {
    fn paint(&self, b: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        // A grid scrolled out of the results list costs nothing.
        if !window.content_mask().bounds.intersects(&b) {
            return;
        }
        let t = cx.theme();
        let (back, fore, dim, line, head, pick) = (t.background, t.foreground, t.muted_foreground, t.border, t.table_head, t.selection);
        let (thumb, ring) = (t.scrollbar_thumb, t.ring);
        let (ox, oy, w, h) = (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height));
        let (cells_x, cells_y) = (ox + self.gutter, oy + HEAD);
        let (view_w, view_h) = self.view;
        window.paint_quad(fill(b, back));

        let rows = (((view_h + self.offset) / ROW).ceil() as u64).min(self.set.rows().saturating_sub(self.row));
        let first = self.edges.partition_point(|e| *e <= self.x).saturating_sub(1);
        let last = self.edges.partition_point(|e| *e < self.x + f64::from(view_w)).min(self.set.columns().len());
        let left = |c: usize| cells_x + (self.edges[c] - self.x) as f32;
        let top = |i: u64| cells_y - self.offset + i as f32 * ROW;
        let wide = |c: usize| (self.edges[c + 1] - self.edges[c]) as f32;
        let mut text = String::with_capacity(CELL_TEXT);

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
            for i in 1..=rows {
                window.paint_quad(fill(rect(cells_x, top(i) - 1.0, right - cells_x, 1.0), line.opacity(0.5)));
            }
            for c in first..last {
                window.paint_quad(fill(rect(left(c) + wide(c) - 1.0, cells_y, 1.0, top(rows) - cells_y), line.opacity(0.5)));
                let number = self.set.columns()[c].ty.is_number();
                for i in 0..rows {
                    let state = self.set.text(self.row + i, c, CELL_TEXT, &mut text);
                    let (s, color) = match state {
                        Cell::Null => ("NULL", dim),
                        Cell::Unreadable => ("(could not be read)", dim),
                        _ => (one_line(&mut text), fore),
                    };
                    self.text(s, left(c) + PAD, top(i), wide(c) - 2.0 * PAD, ROW, number && state == Cell::Value, color, window, cx);
                }
            }
            if let Some((r, c)) = self.cursor.filter(|(r, _)| self.focused && (self.row..self.row + rows).contains(r)) {
                window.paint_quad(outline(rect(left(c), top(r - self.row) - 1.0, wide(c), ROW + 1.0), ring, BorderStyle::Solid));
            }
        });
        clip(rect(ox, oy, w, HEAD), window, |window| window.paint_quad(fill(rect(ox, oy, w, HEAD), head)));
        clip(rect(cells_x, oy, view_w, HEAD), window, |window| {
            for c in first..last {
                let name = &self.set.columns()[c].name;
                let (name, color) = (shown_name(name), if name.is_empty() { dim } else { fore });
                self.text(name, left(c) + PAD, oy, wide(c) - 2.0 * PAD, HEAD, false, color, window, cx);
                window.paint_quad(fill(rect(left(c) + wide(c) - 1.0, oy + 5.0, 1.0, HEAD - 10.0), line));
            }
        });
        clip(rect(ox, cells_y, self.gutter, view_h), window, |window| {
            window.paint_quad(fill(rect(ox, cells_y, self.gutter, view_h), head.opacity(0.5)));
            for i in 0..rows {
                text.clear();
                let _ = std::fmt::Write::write_fmt(&mut text, format_args!("{}", self.row + i + 1));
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
            crate::keys(cx);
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
            let shown = g.row + (g.view().1 / ROW).ceil() as u64;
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
}
