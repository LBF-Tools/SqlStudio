//! What is different between the objects of two databases.

use crate::ask::notice;
use crate::grid::{Grid, GridEvent, grouped};
use crate::shared::kept;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, resizable::resizable_panel, resizable::v_resizable};
use gpui_kit::*;
use meta::Progress;
use meta::schemas::{Beside, Differs, Place, Schemas, beside, compare_schemas};
use results::{Column, ResultSet, Storage, Type};
use session::Engine;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const ROW: f32 = 19.0;

pub enum SchemasEvent {
    /// The status bar has news.
    Changed,
    /// A script for a new tab.
    Open(String),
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

pub struct SchemasView {
    engine: Rc<Engine>,
    first: Place,
    second: Place,
    work: Option<Arc<Progress>>,
    /// Counts comparisons, so that an old one cannot replace a newer one.
    number: u64,
    error: Option<String>,
    done: Option<Arc<Schemas>>,
    grid: Option<Entity<Grid>>,
    events: Option<Subscription>,
    /// The chosen difference, and its two scripts beside each other.
    chosen: Option<usize>,
    lines: Rc<Vec<Beside>>,
    scroll: UniformListScrollHandle,
    writing: bool,
    focus: FocusHandle,
}

impl EventEmitter<SchemasEvent> for SchemasView {}

impl Drop for SchemasView {
    fn drop(&mut self) {
        if let Some(w) = &self.work {
            w.stop.store(true, Relaxed);
        }
    }
}

/// `Shop on web1`
fn name(p: &Place) -> String {
    format!("{} on {}", p.database, p.server.options().server)
}

impl SchemasView {
    pub fn new(engine: Rc<Engine>, first: Place, second: Place, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut v = Self {
            engine,
            first,
            second,
            work: None,
            number: 0,
            error: None,
            done: None,
            grid: None,
            events: None,
            chosen: None,
            lines: Rc::default(),
            scroll: UniformListScrollHandle::new(),
            writing: false,
            focus: cx.focus_handle(),
        };
        v.read(window, cx);
        v
    }

    pub fn status(&self) -> String {
        match (&self.work, &self.done) {
            (Some(w), _) => {
                let (n, all) = (w.done.load(Relaxed) as u64, w.total.load(Relaxed) as u64);
                if all == 0 { "Reading the names...".into() } else { format!("Comparing: {} of {} objects", grouped(n), grouped(all)) }
            }
            (None, Some(s)) => {
                format!("{} different, {} the same. F5 compares again", grouped(s.differences.len() as u64), grouped(s.same as u64))
            }
            _ => "Not compared".into(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.grid {
            Some(g) => g.update(cx, |g, cx| g.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    pub fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop(cx);
        self.number += 1;
        let (progress, number) = (Arc::new(Progress::default()), self.number);
        (self.work, self.error) = (Some(progress.clone()), None);
        let (first, second, p) = (self.first.clone(), self.second.clone(), progress);
        let work = self.engine.spawn(async move { compare_schemas(&first, &second, &p).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                if v.number != number {
                    return;
                }
                v.work = None;
                match done {
                    Ok(Some(s)) => v.fill(s, window, cx),
                    Ok(None) => {}
                    Err(e) => v.error = Some(e.to_string()),
                }
                cx.emit(SchemasEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        // Shows how far it is.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let goes_on = this.update(cx, |v, cx| {
                    cx.emit(SchemasEvent::Changed);
                    cx.notify();
                    v.number == number && v.work.is_some()
                });
                if !goes_on.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
        cx.emit(SchemasEvent::Changed);
        cx.notify();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(w) = self.work.take() {
            w.stop.store(true, Relaxed);
            cx.emit(SchemasEvent::Changed);
            cx.notify();
        }
    }

    fn fill(&mut self, s: Schemas, window: &mut Window, cx: &mut Context<Self>) {
        let text = |n: &str| Column { name: n.into(), type_name: String::new(), ty: Type::Text, nullable: false };
        let (set, mut w) = ResultSet::new(["Difference", "Kind", "Name"].map(text).into(), Arc::new(Storage::new(64 << 20)));
        for d in &s.differences {
            w.str(
                0,
                &match d.how {
                    Differs::OnlyFirst => format!("Only in {}", self.first.database),
                    Differs::OnlySecond => format!("Only in {}", self.second.database),
                    Differs::Changed => "Changed".into(),
                },
            );
            w.str(1, d.object.kind.name());
            w.str(2, &d.object.title());
            // Far too little for the disk.
            let _ = w.end_row();
        }
        drop(w);
        let grid = cx.new(|cx| Grid::new(set, cx));
        self.events = Some(cx.subscribe_in(&grid, window, |v, _, e: &GridEvent, _, cx| match e {
            GridEvent::Moved => v.choose(cx),
            GridEvent::Failed(text) => cx.emit(SchemasEvent::Notice { text: text.clone(), error: true }),
            GridEvent::Note(text) => cx.emit(SchemasEvent::Notice { text: text.clone(), error: false }),
            GridEvent::Open { title, text } => cx.emit(SchemasEvent::Value { title: title.clone(), text: text.clone() }),
            GridEvent::Edited => {}
            GridEvent::Changed => {
                cx.emit(SchemasEvent::Changed);
                cx.notify();
            }
        }));
        let focused = self.focus.is_focused(window) || self.grid.as_ref().is_some_and(|g| g.read(cx).focus_handle().is_focused(window));
        if focused {
            grid.update(cx, |g, cx| g.focus(window, cx));
        }
        (self.grid, self.done, self.chosen, self.lines) = (Some(grid), Some(Arc::new(s)), None, Rc::default());
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        let row = self.grid.as_ref().and_then(|g| g.read(cx).chosen()).and_then(|r| usize::try_from(r).ok());
        if row == self.chosen {
            return;
        }
        self.chosen = row;
        self.lines = Rc::default();
        cx.notify();
        let (Some(row), Some(s)) = (row, self.done.clone()) else { return };
        let work = cx.background_executor().spawn(async move { s.differences.get(row).map(|d| beside(&d.first, &d.second)) });
        cx.spawn(async move |this, cx| {
            let Some(lines) = work.await else { return };
            let _ = this.update(cx, |v, cx| {
                if v.chosen == Some(row) {
                    // To the first line that differs.
                    let at = lines.iter().position(|l| !l.same).unwrap_or(0);
                    v.lines = Rc::new(lines);
                    v.scroll.scroll_to_item(at.saturating_sub(2), ScrollStrategy::Top);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn swap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        std::mem::swap(&mut self.first, &mut self.second);
        self.read(window, cx);
    }

    fn script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.done.clone().filter(|_| !self.writing) else { return };
        self.writing = true;
        let (first, second) = (self.first.clone(), self.second.clone());
        let work = self.engine.spawn(async move { s.script(&first, &second).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                v.writing = false;

                cx.notify();
                match done {
                    Ok(text) => cx.emit(SchemasEvent::Open(text)),
                    Err(e) => notice(format!("The script could not be made: {e}"), true, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    // ---- Drawing -------------------------------------------------------------------

    fn texts(&self, cx: &mut Context<Self>) -> AnyElement {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        if self.chosen.is_none() {
            let text = match &self.done {
                Some(s) if s.differences.is_empty() => "",
                _ => "Choose an object to see both of its scripts.",
            };
            return div().p_3().text_sm().text_color(muted).child(text).into_any_element();
        }
        let (gone, new) = (cx.theme().danger.opacity(0.18), cx.theme().success.opacity(0.18));
        let empty = cx.theme().muted.opacity(0.4);
        let lines = self.lines.clone();
        let list = uniform_list("beside", lines.len(), move |range, _, _| {
            range
                .map(|i| {
                    let l = &lines[i];
                    let side = |t: &Option<String>, color: Hsla| {
                        let back = match (t, l.same) {
                            (_, true) => None,
                            (Some(_), false) => Some(color),
                            (None, false) => Some(empty),
                        };
                        let text: SharedString = t.as_ref().map(|t| t.replace('\t', "    ")).unwrap_or_default().into();
                        let half = div().w(relative(0.5)).h_full().px_2().overflow_hidden().whitespace_nowrap().child(text);
                        if let Some(b) = back { half.bg(b) } else { half }
                    };
                    div().flex().w_full().h(px(ROW)).child(side(&l.first, gone)).child(side(&l.second, new))
                })
                .collect::<Vec<_>>()
        });
        let head = |p: &Place| div().w(relative(0.5)).px_2().truncate().child(name(p));
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .py_1()
                    .border_b_1()
                    .border_color(border)
                    .text_sm()
                    .text_color(muted)
                    .child(head(&self.first))
                    .child(head(&self.second)),
            )
            .child(div().flex_1().min_h_0().font_family("Consolas").text_size(px(13.0)).child(list.size_full().track_scroll(&self.scroll)))
            .into_any_element()
    }

    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        self.work.is_none() && !self.writing
    }
    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    #[cfg(test)]
    pub fn found(&self) -> Vec<String> {
        let all = self.done.iter().flat_map(|s| &s.differences);
        all.map(|d| format!("{:?} {} {}", d.how, d.object.kind.name(), d.object.title())).collect()
    }
    #[cfg(test)]
    pub fn grid(&self) -> Option<&Entity<Grid>> {
        self.grid.as_ref()
    }
    #[cfg(test)]
    pub fn differing_lines(&self) -> usize {
        self.lines.iter().filter(|l| !l.same).count()
    }
    #[cfg(test)]
    pub fn write_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.script(window, cx);
    }
}

impl Render for SchemasView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border, danger, warning) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger, cx.theme().warning);
        let line = |t: String, color| div().flex_none().px_3().py_1().text_sm().text_color(color).child(t);
        let busy = self.work.is_some();
        let nothing = self.done.as_ref().is_none_or(|s| s.differences.is_empty());
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .child(div().flex_1().min_w_0().px_1().truncate().text_sm().child(format!("{}  →  {}", name(&self.first), name(&self.second))))
            .child(
                Button::new("schemas-swap")
                    .icon(Icon::new(IconName::ArrowLeftRight)).label("Swap")
                    .small()
                    .ghost()
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, window, cx| v.swap(window, cx))),
            )
            .child(
                Button::new("schemas-script")
                    .icon(Icon::new(IconName::FileCode)).label("Script for the second one...")
                    .tooltip("Makes what is missing there, changes tables in place, and replaces views, procedures and the like. It is only opened, not run.")
                    .small()
                    .ghost()
                    .disabled(busy || nothing || self.writing)
                    .on_click(cx.listener(|v, _, window, cx| v.script(window, cx))),
            )
            .child(if busy {
                Button::new("schemas-stop").icon(Icon::new(IconName::Square)).label("Stop").small().outline().on_click(cx.listener(|v, _, _, cx| v.stop(cx)))
            } else {
                Button::new("schemas-read")
                    .icon(Icon::new(IconName::RefreshCw)).label("Compare again")
                    .small()
                    .ghost()
                    .on_click(cx.listener(|v, _, window, cx| v.read(window, cx)))
            });
        let body = match (&self.grid, &self.done) {
            _ if busy => line(self.status(), muted).into_any_element(),
            (Some(_), Some(s)) if s.differences.is_empty() => {
                line(format!("All {} objects are the same.", grouped(s.same as u64)), cx.theme().foreground).into_any_element()
            }
            (Some(g), Some(_)) => v_resizable("schemas")
                .child(resizable_panel().size(px(260.0)).child(div().size_full().child(kept(g, window))))
                .child(resizable_panel().child(self.texts(cx)))
                .into_any_element(),
            _ => div().into_any_element(),
        };
        let partial = !busy && self.done.as_ref().is_some_and(|s| !s.complete);
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .child(bar)
            .children(self.error.clone().map(|e| line(format!("The databases could not be compared: {e}"), danger)))
            .children(partial.then(|| {
                line("A login may not see every definition (it lacks VIEW DEFINITION), so something may be missing here.".into(), warning)
            }))
            .child(div().flex_1().min_h_0().child(body))
    }
}
