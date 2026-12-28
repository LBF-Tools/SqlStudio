//! Two results beside each other: what is different between them.

use crate::grid::{Grid, GridEvent, grouped};
use crate::shared::kept;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::*;
use results::{Comparison, ResultSet, compare, guess_key, pair_columns};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

pub enum CompareEvent {
    /// The status bar has news.
    Changed,
    /// A whole value of the list.
    Value {
        title: String,
        text: String,
    },
    Notice {
        text: String,
        error: bool,
    },
}

/// A result and what to call it.
pub type Side = (String, Arc<ResultSet>);

/// Columns that can be made a key with a click. More would fill the window.
const MOST: usize = 24;

pub struct CompareView {
    sides: [Side; 2],
    pairs: Vec<(usize, usize)>,
    /// Places in `pairs`. `None` until they were guessed.
    key: Option<Vec<usize>>,
    stop: Arc<AtomicBool>,
    done: Option<Comparison>,
    running: bool,
    error: Option<String>,
    grid: Option<Entity<Grid>>,
    events: Option<Subscription>,
    focus: FocusHandle,
}

impl EventEmitter<CompareEvent> for CompareView {}

impl Drop for CompareView {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl CompareView {
    pub fn new(sides: [Side; 2], window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pairs = pair_columns(sides[0].1.columns(), sides[1].1.columns());
        let mut v = Self {
            pairs,
            sides,
            key: None,
            stop: Arc::default(),
            done: None,
            running: false,
            error: None,
            grid: None,
            events: None,
            focus: cx.focus_handle(),
        };
        if v.pairs.is_empty() {
            v.error = Some("These results have no column with the same name, so there is nothing to compare.".into());
        } else {
            v.run(window, cx);
        }
        v
    }

    pub fn status(&self) -> String {
        match &self.done {
            _ if self.running => "Comparing...".into(),
            Some(c) => {
                let n = c.rows.rows();
                format!("{} {}", grouped(n), if n == 1 { "row differs" } else { "rows differ" })
            }
            None => "Not compared".into(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.grid {
            Some(g) => g.update(cx, |g, cx| g.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop.store(true, Relaxed);
        self.stop = Arc::default();
        (self.running, self.error) = (true, None);
        let (sides, pairs, key, stop) = (self.sides.clone(), self.pairs.clone(), self.key.clone(), self.stop.clone());
        let mine = stop.clone();
        let work = cx.background_executor().spawn(async move {
            let [a, b] = &sides;
            let key = match key {
                Some(k) => k,
                None => guess_key(&a.1, &b.1, &pairs, &stop)?,
            };
            std::io::Result::Ok((compare((&a.1, &a.0), (&b.1, &b.0), &pairs, &key, &stop)?, key))
        });
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await;
            let _ = this.update_in(cx, |v, window, cx| {
                // Another key was chosen since.
                if !Arc::ptr_eq(&v.stop, &mine) {
                    return;
                }
                v.running = false;
                match done {
                    Ok((c, key)) => {
                        v.key = Some(key);
                        v.show(c, window, cx);
                    }
                    Err(e) => v.error = Some(format!("The results could not be compared: {e}")),
                }
                cx.emit(CompareEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.emit(CompareEvent::Changed);
        cx.notify();
    }

    fn show(&mut self, c: Comparison, window: &mut Window, cx: &mut Context<Self>) {
        let set = c.rows.clone();
        let grid = cx.new(|cx| Grid::new(set, cx));
        self.events = Some(cx.subscribe(&grid, |_, _, e: &GridEvent, cx| match e {
            GridEvent::Failed(text) => cx.emit(CompareEvent::Notice { text: text.clone(), error: true }),
            GridEvent::Note(text) => cx.emit(CompareEvent::Notice { text: text.clone(), error: false }),
            GridEvent::Open { title, text } => cx.emit(CompareEvent::Value { title: title.clone(), text: text.clone() }),
            GridEvent::Edited | GridEvent::Moved => {}
            GridEvent::Changed => {
                cx.emit(CompareEvent::Changed);
                cx.notify();
            }
        }));
        let focused = self.focus.is_focused(window) || self.grid.as_ref().is_some_and(|g| g.read(cx).focus_handle().is_focused(window));
        if focused {
            grid.update(cx, |g, cx| g.focus(window, cx));
        }
        (self.grid, self.done) = (Some(grid), Some(c));
    }

    fn toggle_key(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.key.get_or_insert_default();
        match key.iter().position(|k| *k == i) {
            Some(n) => drop(key.remove(n)),
            None => key.push(i),
        }
        key.sort_unstable();
        self.run(window, cx);
    }

    /// What was found, in words.
    pub fn summary(&self) -> String {
        let Some(c) = &self.done else { return String::new() };
        if c.rows.rows() == 0 {
            return format!("All {} rows are the same.", grouped(c.same));
        }
        let part = |n: u64, what: String| (n > 0).then(|| format!("{} {what}", grouped(n)));
        let parts = [
            part(c.changed, "changed".into()),
            part(c.only_first, format!("only in {}", self.sides[0].0)),
            part(c.only_second, format!("only in {}", self.sides[1].0)),
            Some(format!("{} the same", grouped(c.same))),
        ];
        format!("{}.", parts.into_iter().flatten().collect::<Vec<_>>().join(", "))
    }

    /// Columns that only one side has.
    fn left_out(&self) -> Option<String> {
        let names = |side: usize, used: fn(&(usize, usize)) -> usize| {
            let all = self.sides[side].1.columns().iter().enumerate();
            all.filter(|(i, _)| !self.pairs.iter().any(|p| used(p) == *i)).map(|(_, c)| c.name.clone()).collect::<Vec<_>>()
        };
        let all = [names(0, |p| p.0), names(1, |p| p.1)].concat();
        (!all.is_empty()).then(|| format!("Not compared, because only one side has it: {}.", all.join(", ")))
    }

    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        !self.running
    }
    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        let Some(c) = &self.done else { return vec![] };
        let cell = |r, n| c.rows.full_text(r, n).unwrap().unwrap_or("NULL".into());
        (0..c.rows.rows()).map(|r| (0..c.rows.columns().len()).map(|n| cell(r, n)).collect::<Vec<_>>().join("|")).collect()
    }
    #[cfg(test)]
    pub fn press_key(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_key(i, window, cx);
    }
}

impl Render for CompareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border, danger) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger);
        let line = |t: String, color| div().flex_none().px_3().py_1().text_sm().text_color(color).child(t);
        let names = self.pairs.iter().take(MOST).enumerate().map(|(i, p)| {
            let on = self.key.as_ref().is_some_and(|k| k.contains(&i));
            let name = &self.sides[0].1.columns()[p.0].name;
            let b = Button::new(("key", i)).label(if name.is_empty() { format!("Column {}", p.0 + 1) } else { name.clone() });
            let b = b.small().aria_selected(on);
            if on { b.secondary() } else { b.ghost() }.on_click(cx.listener(move |v, _, window, cx| v.toggle_key(i, window, cx)))
        });
        let keys = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .child(div().px_1().text_sm().text_color(muted).child("Rows belong together by"))
            .children(names);
        let whole = self.key.as_ref().is_some_and(Vec::is_empty) && self.error.is_none();
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .children((!self.pairs.is_empty()).then_some(keys))
            .children(self.error.clone().map(|e| line(e, danger)))
            .child(line(if self.running { "Comparing...".into() } else { self.summary() }, cx.theme().foreground))
            .children(whole.then(|| {
                line(
                    "No column tells the rows apart, so only whole rows are compared. Choose one above to see what changed in them.".into(),
                    muted,
                )
            }))
            .children(self.left_out().map(|t| line(t, muted)))
            .children(self.grid.as_ref().map(|g| div().flex_1().min_h_0().child(kept(g, window))))
    }
}
