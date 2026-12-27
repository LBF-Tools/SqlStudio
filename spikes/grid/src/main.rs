//! Spike B: 1M x 200 grid painted as ONE GPUI element.
//! GRID_BENCH=<file> runs the scripted benchmark and exits. Without it, scroll and drag-select by hand.
#![windows_subsystem = "windows"]
use gpui_kit::*;
use std::{cell::RefCell, fmt::Write as _, rc::Rc, time::Instant};

const ROWS: u64 = 1_000_000;
const COLS: usize = 200;
const ROW_H: f32 = 22.0;
const HEAD_H: f32 = 26.0;
const NUM_W: f32 = 76.0;
const FONT: f32 = 13.0;
const FRAMES: usize = 200;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Text { Shape, GlyphCache }
#[derive(Clone, Copy, PartialEq, Debug)]
enum Motion { Smooth, Jump, Sideways, SelectAll }

/// Glyph ids and advances for printable ASCII, so common cells skip text shaping.
struct Ascii { id: [Option<(FontId, GlyphId)>; 95], adv: [f32; 95], ascent: f32, descent: f32 }

struct Grid {
    row: u64, row_off: f32, x: f64,            // row index + offset: never a total pixel height
    edges: Rc<Vec<f64>>,                       // prefix sums of column widths
    sel: Option<((u64, usize), (u64, usize))>, // anchor, head
    dragging: bool,
    ascii: Rc<RefCell<Option<Ascii>>>,
    text: Text,
    bounds: Rc<RefCell<Bounds<Pixels>>>,
    bench: Option<Bench>,
}
struct Bench { out: String, step: usize, frame: usize, last: Instant, cpu: Rc<RefCell<Vec<f64>>>, gap: Vec<f64>, cells: Rc<RefCell<usize>>, lines: String }

const STEPS: [(Text, Motion); 8] = [
    (Text::Shape, Motion::Smooth), (Text::Shape, Motion::Jump), (Text::Shape, Motion::Sideways), (Text::Shape, Motion::SelectAll),
    (Text::GlyphCache, Motion::Smooth), (Text::GlyphCache, Motion::Jump), (Text::GlyphCache, Motion::Sideways), (Text::GlyphCache, Motion::SelectAll),
];

fn mix(r: u64, c: usize) -> u64 { let mut h = r.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (c as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F); h ^= h >> 29; h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9); h ^ (h >> 32) }
/// Generates a value like a real result set would hold. Returns true when right-aligned.
fn cell(r: u64, c: usize, s: &mut String) -> bool {
    s.clear();
    let h = mix(r, c);
    match c % 6 {
        0 => { let _ = write!(s, "{}", h % 10_000_000); true }
        1 => { let _ = write!(s, "{}.{:04}", h % 1_000_000, h % 10_000); true }
        2 => { let _ = write!(s, "20{:02}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}", h % 27, h % 12 + 1, h % 28 + 1, h % 24, h % 60, h % 59, h % 1000); false }
        3 => { let _ = write!(s, "Customer name {}", h % 100_000); false }
        4 if h % 5 == 0 => { s.push_str("NULL"); false }
        4 => { let _ = write!(s, "{h:016x}-{:08x}", h as u32); false }
        _ => { s.push_str(if h % 2 == 0 { "Shipped to warehouse" } else { "Waiting for payment" }); false }
    }
}

impl Grid {
    fn new(cx: &mut Context<Self>) -> Self {
        let mut e = vec![0.0];
        for c in 0..COLS { e.push(e[c] + [90.0, 120.0, 180.0, 160.0, 200.0, 170.0][c % 6]); }
        let bench = std::env::var("GRID_BENCH").ok().map(|out| Bench { out, step: 0, frame: 0, last: Instant::now(), cpu: Default::default(), gap: vec![], cells: Default::default(), lines: String::new() });
        let _ = cx;
        Self { row: 0, row_off: 0.0, x: 0.0, edges: Rc::new(e), sel: None, dragging: false, ascii: Default::default(), text: Text::GlyphCache, bounds: Default::default(), bench }
    }
    fn scroll(&mut self, dx: f32, dy: f32) {
        let p = self.row_off + dy;
        let whole = (p / ROW_H).floor();
        self.row_off = p - whole * ROW_H;
        let r = self.row as i64 + whole as i64;
        if r < 0 { self.row = 0; self.row_off = 0.0 } else { self.row = (r as u64).min(ROWS - 10) }
        self.x = (self.x + dx as f64).clamp(0.0, self.edges[COLS] - 400.0);
    }
    fn hit(&self, p: Point<Pixels>) -> (u64, usize) {
        let b = *self.bounds.borrow();
        let y = f32::from(p.y - b.origin.y) - HEAD_H + self.row_off;
        let x = (f32::from(p.x - b.origin.x) - NUM_W) as f64 + self.x;
        let r = (self.row as i64 + (y / ROW_H).floor() as i64).clamp(0, ROWS as i64 - 1) as u64;
        (r, self.edges.partition_point(|e| *e <= x).saturating_sub(1).min(COLS - 1))
    }
    fn tick(&mut self, window: &mut Window) {
        let Some(b) = self.bench.as_mut() else { return };
        let now = Instant::now();
        let gap = now.duration_since(b.last).as_secs_f64() * 1000.0;
        b.last = now;
        if b.frame > 10 { b.gap.push(gap) } else { b.cpu.borrow_mut().clear() }
        b.frame += 1;
        let (text, motion) = STEPS[b.step];
        if b.frame > FRAMES {
            let pct = |v: &mut Vec<f64>, p: f64| { v.sort_by(f64::total_cmp); v[((v.len() - 1) as f64 * p) as usize] };
            let (mut cpu, mut g) = (b.cpu.take(), std::mem::take(&mut b.gap));
            let _ = writeln!(b.lines, "{text:?},{motion:?},{},{:.2},{:.2},{:.2},{:.2},{:.2}", b.cells.borrow(), pct(&mut cpu, 0.5), pct(&mut cpu, 0.99), pct(&mut g, 0.5), pct(&mut g, 0.99), pct(&mut g, 1.0));
            b.step += 1; b.frame = 0;
            if b.step == STEPS.len() {
                let v = window.viewport_size();
                let head = format!("viewport {}x{} scale {}\ntext,motion,cells,cpu_p50_ms,cpu_p99_ms,gap_p50_ms,gap_p99_ms,gap_max_ms\n", f32::from(v.width), f32::from(v.height), window.scale_factor());
                std::fs::write(&b.out, head + &b.lines).unwrap();
                std::process::exit(0);
            }
            self.row = 1000; self.x = 0.0; self.sel = None;
            return;
        }
        let f = b.frame as u64;
        self.text = text;
        match motion {
            Motion::Smooth => self.scroll(0.0, 37.3),
            Motion::Jump => { self.row = mix(f, 7) % (ROWS - 100); self.row_off = 0.0 }
            Motion::Sideways => self.scroll(61.7, 0.0),
            Motion::SelectAll => { self.sel = Some(((0, 0), (ROWS - 1, COLS - 1))); self.scroll(0.0, 37.3) }
        }
    }
}

struct Pen<'a> { ascii: &'a Ascii, mode: Text, font: Font }
impl Pen<'_> {
    /// Draws one line of text inside [x, x + w), cutting whole glyphs at the edge.
    fn text(&self, s: &str, x: f32, y: f32, w: f32, h: f32, right: bool, color: Hsla, window: &mut Window, cx: &mut App) {
        let a = self.ascii;
        if self.mode == Text::GlyphCache && s.bytes().all(|b| (32..127).contains(&b)) {
            let total: f32 = if right { s.bytes().map(|b| a.adv[(b - 32) as usize]).sum() } else { 0.0 };
            let mut at = if right { (x + w - total).max(x) } else { x };
            let base = y + (h - a.ascent - a.descent) / 2.0 + a.ascent;
            for b in s.bytes() {
                let i = (b - 32) as usize;
                if at + a.adv[i] > x + w { break }
                if b != 32 && let Some((f, g)) = a.id[i] { let _ = window.paint_glyph(point(px(at), px(base)), f, g, px(FONT), color); }
                at += a.adv[i];
            }
        } else {
            let run = TextRun { len: s.len(), font: self.font.clone(), color, background_color: None, underline: None, strikethrough: None };
            let line = window.text_system().shape_line(s.to_string().into(), px(FONT), &[run], None);
            let at = if right { (x + w - f32::from(line.width)).max(x) } else { x };
            let clip = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
            window.with_content_mask(Some(ContentMask { bounds: clip, ..Default::default() }), |window| { let _ = line.paint(point(px(at), px(y)), px(h), TextAlign::Left, None, window, cx); });
        }
    }
}

fn load_ascii(window: &mut Window, f: &Font) -> Ascii {
    let mut a = Ascii { id: [None; 95], adv: [0.0; 95], ascent: 0.0, descent: 0.0 };
    for i in 0..95u8 {
        // Shaped one at a time so ligatures and kerning cannot change the ids.
        let s = ((i + 32) as char).to_string();
        let run = TextRun { len: 1, font: f.clone(), color: black(), background_color: None, underline: None, strikethrough: None };
        let l = window.text_system().shape_line(s.into(), px(FONT), &[run], None);
        a.adv[i as usize] = l.width.into(); a.ascent = l.ascent.into(); a.descent = l.descent.into();
        if let Some(r) = l.runs.first() { a.id[i as usize] = r.glyphs.iter().next().map(|g| (r.font_id, g.id)) }
    }
    a
}

impl Render for Grid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.bench.is_some() { self.tick(window); let me = cx.entity(); window.on_next_frame(move |_, cx| me.update(cx, |_, cx| cx.notify())); }
        let (row, row_off, sx, edges, sel, mode) = (self.row, self.row_off, self.x, self.edges.clone(), self.sel, self.text);
        let (ascii, saved) = (self.ascii.clone(), self.bounds.clone());
        let stats = self.bench.as_ref().map(|b| (b.cpu.clone(), b.cells.clone()));
        let paint = move |b: Bounds<Pixels>, _: (), window: &mut Window, cx: &mut App| {
            let t0 = Instant::now();
            *saved.borrow_mut() = b;
            let f = font("Segoe UI");
            if ascii.borrow().is_none() { *ascii.borrow_mut() = Some(load_ascii(window, &f)); }
            let a = ascii.borrow(); let pen = Pen { ascii: a.as_ref().unwrap(), mode, font: f };
            let (ox, oy, w, h) = (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height));
            let rect = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
            let (fg, dim, line, null) = (rgb(0xd4d4d4).into(), rgb(0x8a8a8a).into(), rgb(0x2d2d30), rgb(0x6a6a6a).into());
            window.paint_quad(fill(b, rgb(0x1e1e1e)));
            let rows = ((h - HEAD_H + row_off) / ROW_H).ceil() as u64;
            let c0 = edges.partition_point(|e| *e <= sx).saturating_sub(1);
            let c1 = edges.partition_point(|e| *e < sx + (w - NUM_W) as f64).min(COLS);
            let cx_of = |c: usize| ox + NUM_W + (edges[c] - sx) as f32;
            let body = rect(ox + NUM_W, oy + HEAD_H, w - NUM_W, h - HEAD_H);
            let mut n = 0;
            let mut s = String::with_capacity(64);
            window.with_content_mask(Some(ContentMask { bounds: body, ..Default::default() }), |window| {
                if let Some((p, q)) = sel { // one rectangle however large the selection is
                    let (r0, r1, k0, k1) = (p.0.min(q.0).max(row), p.0.max(q.0).min(row + rows), p.1.min(q.1).max(c0), p.1.max(q.1).min(c1.max(1) - 1));
                    if r0 <= r1 && k0 <= k1 {
                        let y = oy + HEAD_H - row_off + (r0 - row) as f32 * ROW_H;
                        window.paint_quad(fill(rect(cx_of(k0), y, (edges[k1 + 1] - edges[k0]) as f32, (r1 - r0 + 1) as f32 * ROW_H), rgb(0x264f78)));
                    }
                }
                for i in 0..=rows { window.paint_quad(fill(rect(ox + NUM_W, oy + HEAD_H - row_off + i as f32 * ROW_H, w, 1.0), line)); }
                for c in c0..=c1 { window.paint_quad(fill(rect(cx_of(c), oy + HEAD_H, 1.0, h), line)); }
                for i in 0..rows { let y = oy + HEAD_H - row_off + i as f32 * ROW_H;
                    for c in c0..c1 {
                        let right = cell(row + i, c, &mut s); n += 1;
                        pen.text(&s, cx_of(c) + 6.0, y, (edges[c + 1] - edges[c]) as f32 - 12.0, ROW_H, right, if s == "NULL" { null } else { fg }, window, cx);
                    } }
            });
            window.with_content_mask(Some(ContentMask { bounds: rect(ox, oy + HEAD_H, NUM_W, h - HEAD_H), ..Default::default() }), |window| {
                for i in 0..rows { s.clear(); let _ = write!(s, "{}", row + i + 1); pen.text(&s, ox + 4.0, oy + HEAD_H - row_off + i as f32 * ROW_H, NUM_W - 12.0, ROW_H, true, dim, window, cx); }
            });
            window.with_content_mask(Some(ContentMask { bounds: rect(ox + NUM_W, oy, w - NUM_W, HEAD_H), ..Default::default() }), |window| {
                window.paint_quad(fill(rect(ox + NUM_W, oy, w, HEAD_H), rgb(0x252526)));
                for c in c0..c1 { s.clear(); let _ = write!(s, "Column{c}"); pen.text(&s, cx_of(c) + 6.0, oy, (edges[c + 1] - edges[c]) as f32 - 12.0, HEAD_H, false, fg, window, cx); }
            });
            if let Some((cpu, cells)) = &stats { cpu.borrow_mut().push(t0.elapsed().as_secs_f64() * 1000.0); *cells.borrow_mut() = n; }
        };
        div().size_full()
            .on_scroll_wheel(cx.listener(|g, e: &ScrollWheelEvent, _, cx| { let d = e.delta.pixel_delta(px(ROW_H * 3.0)); g.scroll(-f32::from(d.x), -f32::from(d.y)); cx.notify(); }))
            .on_mouse_down(MouseButton::Left, cx.listener(|g, e: &MouseDownEvent, _, cx| { let c = g.hit(e.position); g.sel = Some((c, c)); g.dragging = true; cx.notify(); }))
            .on_mouse_move(cx.listener(|g, e: &MouseMoveEvent, _, cx| if g.dragging { let c = g.hit(e.position); if let Some(s) = &mut g.sel { s.1 = c } cx.notify(); }))
            .on_mouse_up(MouseButton::Left, cx.listener(|g, _: &MouseUpEvent, _, _| g.dragging = false))
            .child(canvas(|_, _, _| (), paint).size_full())
    }
}

fn main() {
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        let b = Bounds::centered(None, size(px(1400.), px(900.)), cx);
        gpui_kit::open_window(WindowOptions { window_bounds: Some(WindowBounds::Maximized(b)), ..Default::default() }, cx, |_, cx| cx.new(Grid::new)).detach_and_log_err(cx);
    });
}
