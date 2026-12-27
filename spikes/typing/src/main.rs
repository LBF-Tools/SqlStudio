//! Spike B2: what does a key press cost in gpui-kit's editor?
//! TYPING_BENCH=<file> writes CSV and exits.
#![windows_subsystem = "windows"]
use gpui_kit::component::{input::{Editor, EditorState, Position}, *};
use gpui_kit::*;
use std::{fmt::Write as _, time::Instant};

const CASES: [(&str, usize); 4] = [("text", 500), ("text", 50_000), ("sql", 500), ("sql", 50_000)];
const KEYS: usize = 150;
struct Typing { ed: Entity<EditorState>, case: usize, n: usize, last: Instant, press: Vec<f64>, gap: Vec<f64>, out: String, load: f64 }

fn script(lines: usize) -> String {
    (0..lines).map(|i| match i % 5 { 0 => format!("SELECT o.Id, o.Total, c.Name -- line {i}\n"), 1 => "FROM dbo.Orders AS o\n".into(), 2 => "JOIN dbo.Customers AS c ON c.Id = o.CustomerId\n".into(), 3 => format!("WHERE o.Total > {i} AND c.Name LIKE N'A%';\n"), _ => "\n".into() }).collect()
}
fn editor(case: usize, window: &mut Window, cx: &mut Context<Typing>) -> (Entity<EditorState>, f64) {
    let (lang, lines) = CASES[case];
    let text = script(lines);
    let t = Instant::now();
    let ed = cx.new(|cx| EditorState::new(window, cx).language(lang).line_number(true).default_value(text));
    ed.update(cx, |e, cx| { e.set_cursor_position(Position { line: lines as u32 / 2, character: 0 }, window, cx); e.focus(window, cx); });
    (ed, t.elapsed().as_secs_f64() * 1e3)
}
impl Typing {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (ed, load) = editor(0, window, cx);
        Self::next(window, cx);
        Self { ed, case: 0, n: 0, last: Instant::now(), press: vec![], gap: vec![], out: "language,lines,load_ms,key_p50_ms,key_p99_ms,gap_p50_ms,gap_p99_ms,gap_max_ms,typed\n".into(), load }
    }
    fn next(window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity();
        window.on_next_frame(move |window, cx| {
            // Outside the entity update, so the editor can handle the key itself.
            let typing = me.read(cx).n > 20;
            let t = Instant::now();
            if typing { window.dispatch_keystroke(Keystroke::parse("a").unwrap(), cx); }
            let took = t.elapsed().as_secs_f64() * 1e3;
            me.update(cx, |s, cx| s.step(typing.then_some(took), window, cx));
        });
    }
    fn step(&mut self, took: Option<f64>, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        if let Some(t) = took { self.press.push(t); if self.press.len() > 1 { self.gap.push(now.duration_since(self.last).as_secs_f64() * 1e3); } }
        self.last = now;
        self.n += 1;
        if self.press.len() == KEYS {
            let pct = |v: &mut Vec<f64>, p: f64| { v.sort_by(f64::total_cmp); v[((v.len() - 1) as f64 * p) as usize] };
            let typed = self.ed.read(cx).value().matches(&"a".repeat(KEYS)).count();
            let (l, n) = CASES[self.case];
            let _ = writeln!(self.out, "{l},{n},{:.0},{:.2},{:.2},{:.2},{:.2},{:.2},{typed}", self.load, pct(&mut self.press, 0.5), pct(&mut self.press, 0.99), pct(&mut self.gap, 0.5), pct(&mut self.gap, 0.99), pct(&mut self.gap, 1.0));
            self.case += 1;
            if self.case == CASES.len() { if let Ok(f) = std::env::var("TYPING_BENCH") { std::fs::write(f, &self.out).unwrap(); } std::process::exit(0); }
            (self.ed, self.load) = editor(self.case, window, cx);
            (self.n, self.press, self.gap) = (0, vec![], vec![]);
        }
        cx.notify();
        Self::next(window, cx);
    }
}
impl Render for Typing {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement { div().size_full().child(Editor::new(&self.ed).h(relative(1.))) }
}
fn main() {
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        let b = Bounds::centered(None, size(px(1400.), px(900.)), cx);
        gpui_kit::open_window(WindowOptions { window_bounds: Some(WindowBounds::Windowed(b)), ..Default::default() }, cx, |w, cx| cx.new(|cx| Typing::new(w, cx))).detach_and_log_err(cx);
    });
}
