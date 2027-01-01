//! The queries of a database that took the most time, from Query Store.

use crate::grid::{Grid, GridEvent, counted, grouped};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, resizable::resizable_panel, resizable::v_resizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use meta::{Server, StoreState, TopQuery, query_rows, quote};
use session::Engine;
use std::rc::Rc;
use std::sync::Arc;

const PERIODS: [(&str, u32); 3] = [("Last hour", 1), ("Last day", 24), ("Last 7 days", 24 * 7)];

pub enum StoreEvent {
    /// The status bar has news.
    Changed,
    /// A script for a new tab.
    Open(String),
    /// Plans of one query, each with what to call it.
    Plans {
        title: String,
        plans: Vec<(String, String)>,
    },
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

pub struct StoreView {
    engine: Rc<Engine>,
    server: Arc<Server>,
    database: String,
    hours: u32,
    reading: bool,
    /// Counts readings, so that an old one cannot replace a newer one.
    asked: u64,
    error: Option<String>,
    state: Option<StoreState>,
    queries: Vec<TopQuery>,
    grid: Option<Entity<Grid>>,
    chosen: Option<TopQuery>,
    text: Entity<EditorState>,
    focus: FocusHandle,
    grid_events: Option<Subscription>,
}

impl EventEmitter<StoreEvent> for StoreView {}

impl StoreView {
    pub fn new(engine: Rc<Engine>, server: Arc<Server>, database: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| {
            let mut e = EditorState::new(window, cx).language("sql").line_number(true);
            e.set_highlighter_factory(crate::highlight::factory(), cx);
            e
        });
        let mut v = Self {
            engine,
            server,
            database,
            hours: 24,
            reading: false,
            asked: 0,
            error: None,
            state: None,
            queries: vec![],
            grid: None,
            chosen: None,
            text,
            focus: cx.focus_handle(),
            grid_events: None,
        };
        v.read(window, cx);
        v
    }

    pub fn status(&self) -> String {
        match self.state {
            _ if self.reading => "Reading Query Store...".into(),
            _ if self.error.is_some() => "Query Store could not be read".into(),
            Some(StoreState::On | StoreState::ReadOnly) => {
                let (shown, all) = (self.queries.len() as u64, self.queries.first().map_or(0, |q| q.of.max(0) as u64));
                let first = if all > shown { format!("The first {} of ", grouped(shown)) } else { String::new() };
                format!("{first}{}. F5 reads again", counted(all, "query", "queries"))
            }
            _ => "There is no Query Store here".into(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.grid {
            Some(g) => g.update(cx, |g, cx| g.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    pub fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.asked += 1;
        self.reading = true;
        let (server, database, hours, number) = (self.server.clone(), self.database.clone(), self.hours, self.asked);
        let work = self.engine.spawn(async move { server.top_queries(&database, hours).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                if v.asked != number {
                    return;
                }
                v.reading = false;
                match done {
                    Ok((state, queries)) => {
                        (v.state, v.error) = (Some(state), None);
                        v.fill(queries, window, cx);
                    }
                    Err(e) => v.error = Some(e.to_string()),
                }
                cx.emit(StoreEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        cx.emit(StoreEvent::Changed);
        cx.notify();
    }

    fn fill(&mut self, queries: Vec<TopQuery>, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.queries, queries);
        let set = query_rows(&self.queries);
        if let Some(g) = &self.grid {
            let new = &self.queries;
            let same = |r: u64| {
                let id = old.get(usize::try_from(r).ok()?)?.id;
                new.iter().position(|q| q.id == id).map(|i| i as u64)
            };
            g.update(cx, |g, cx| g.replace(set, same, cx));
        } else {
            let grid = cx.new(|cx| {
                let mut g = Grid::new(set, cx);
                g.of_queries = true;
                g
            });
            self.grid_events = Some(cx.subscribe_in(&grid, window, |v, _, e: &GridEvent, window, cx| match e {
                GridEvent::Moved => v.choose(window, cx),
                GridEvent::Failed(text) => cx.emit(StoreEvent::Notice { text: text.clone(), error: true }),
                GridEvent::Note(text) => cx.emit(StoreEvent::Notice { text: text.clone(), error: false }),
                GridEvent::Open { title, text } => cx.emit(StoreEvent::Value { title: title.clone(), text: text.clone() }),
                GridEvent::Edited => {}
                GridEvent::Changed => {
                    cx.emit(StoreEvent::Changed);
                    cx.notify();
                }
            }));
            if self.focus.is_focused(window) {
                grid.update(cx, |g, cx| g.focus(window, cx));
            }
            self.grid = Some(grid);
        }
        self.choose(window, cx);
    }

    /// Reads the whole text of the query that is chosen now.
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.grid.as_ref().and_then(|g| g.read(cx).chosen()).and_then(|r| usize::try_from(r).ok());
        let now = row.and_then(|r| self.queries.get(r)).cloned();
        let same = now.as_ref().map(|q| q.id) == self.chosen.as_ref().map(|q| q.id);
        self.chosen = now;
        cx.notify();
        if same {
            return;
        }
        self.show_text(String::new(), window, cx);
        let Some(id) = self.chosen.as_ref().map(|q| q.id) else { return };
        let (server, database) = (self.server.clone(), self.database.clone());
        let work = self.engine.spawn(async move { server.stored_text(&database, id).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |v, window, cx| {
                if v.chosen.as_ref().is_some_and(|q| q.id == id) {
                    let text = match done {
                        Ok(t) => t.unwrap_or_else(|| "-- It is not remembered any more.".into()),
                        Err(e) => format!("-- {e}"),
                    };
                    v.show_text(text, window, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_text(&self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.text.update(cx, |e, cx| e.set_value(text, window, cx));
    }

    fn open_plans(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(q) = self.chosen.clone() else { return };
        let (server, database, hours, id) = (self.server.clone(), self.database.clone(), self.hours, q.id);
        let work = self.engine.spawn(async move { server.stored_plans(&database, id, hours).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update(cx, |_, cx| {
                cx.emit(match done {
                    Ok(p) if p.is_empty() => StoreEvent::Notice { text: "Its plans are not remembered any more.".into(), error: false },
                    Ok(plans) => {
                        let name = |p: &meta::StoredPlan| {
                            let forced = if p.forced { ", forced" } else { "" };
                            let runs = if p.runs == 1 { "1 run".into() } else { format!("{} runs", p.runs) };
                            format!("Plan {}: {:.1} ms on average, {runs}{forced}", p.id, p.average)
                        };
                        StoreEvent::Plans {
                            title: format!("Plans of query {id}"),
                            plans: plans.iter().map(|p| (name(p), p.text.clone())).collect(),
                        }
                    }
                    Err(e) => StoreEvent::Notice { text: format!("The plans could not be read: {e}"), error: true },
                });
            });
        })
        .detach();
    }

    fn details(&self, cx: &mut Context<Self>) -> AnyElement {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let Some(q) = &self.chosen else {
            return div().p_3().text_sm().text_color(muted).child("Choose a query to see all of it.").into_any_element();
        };
        let place = if q.module.is_empty() { String::new() } else { format!(" in {}", q.module) };
        let about = format!("Query {}{place}: {:.1} ms on average, {} runs", q.id, q.average, q.runs);
        let plans = if q.plans == 1 { "Its plan".into() } else { format!("Its {} plans", q.plans) };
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
            .child(div().flex_1().min_w_0().truncate().child(about))
            .child(
                Button::new("store-plans")
                    .debug_selector(|| "store-plans".into())
                    .label(plans)
                    .small()
                    .ghost()
                    .on_click(cx.listener(|v, _, window, cx| v.open_plans(window, cx))),
            )
            .child(
                Button::new("store-open")
                    .icon(Icon::new(IconName::FileCode))
                    .label("Open as a query")
                    .small()
                    .ghost()
                    .on_click(cx.listener(|v, _, _, cx| cx.emit(StoreEvent::Open(v.text.read(cx).text().to_string())))),
            );
        let text = Editor::new(&self.text).readonly(true).h(relative(1.0)).bordered(false).font_family("Consolas").text_size(px(13.0));
        div().size_full().flex().flex_col().child(bar).child(div().flex_1().min_h_0().child(text)).into_any_element()
    }

    #[cfg(test)]
    pub fn grid(&self) -> Option<&Entity<Grid>> {
        self.grid.as_ref()
    }
    #[cfg(test)]
    pub fn queries(&self) -> &[TopQuery] {
        &self.queries
    }
    #[cfg(test)]
    pub fn is_reading(&self) -> bool {
        self.reading
    }
    #[cfg(test)]
    pub fn shown_sql(&self, cx: &App) -> String {
        self.text.read(cx).text().to_string()
    }
}

impl Render for StoreView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border, danger) = (cx.theme().muted_foreground, cx.theme().border, cx.theme().danger);
        let periods = PERIODS.map(|(name, hours)| {
            let b = Button::new(name).label(name).small().aria_selected(self.hours == hours);
            let b = if self.hours == hours { b.secondary() } else { b.ghost() };
            b.on_click(cx.listener(move |v, _, window, cx| {
                v.hours = hours;
                v.read(window, cx);
            }))
        });
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .children(periods)
            .child(div().flex_1())
            .child(
                Button::new("store-read")
                    .icon(Icon::new(IconName::RefreshCw))
                    .label("Read again")
                    .tooltip("Read again (F5)")
                    .small()
                    .ghost()
                    .disabled(self.reading)
                    .on_click(cx.listener(|v, _, window, cx| v.read(window, cx))),
            );
        let line = |t: &str, color| div().flex_none().px_3().py_1().text_sm().text_color(color).child(t.to_string());
        let turn_on = format!("ALTER DATABASE {} SET QUERY_STORE = ON;", quote(&self.database));
        let body = match self.state {
            Some(StoreState::Unknown) => line("Query Store came with SQL Server 2016. This server is older.", muted).into_any_element(),
            Some(StoreState::Off) => div()
                .p_3()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .text_color(muted)
                .child("Query Store is off in this database, so nothing is remembered about its queries.")
                .child("It can be switched on with a statement. From then on it takes some space in the database, 1 GB at most by default.")
                .child(
                    Button::new("store-on")
                        .icon(Icon::new(IconName::FileCode))
                        .label("Open that as a query")
                        .small()
                        .outline()
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(StoreEvent::Open(turn_on.clone())))),
                )
                .into_any_element(),
            _ => match &self.grid {
                None => line(if self.error.is_some() { "" } else { "Reading Query Store..." }, muted).into_any_element(),
                Some(g) => {
                    let list = div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .when(self.queries.is_empty() && !self.reading, |d| d.child(line("No query ran in this time.", muted)))
                        .child(div().flex_1().min_h_0().child(g.clone()));
                    v_resizable("store")
                        .child(resizable_panel().child(list))
                        .child(resizable_panel().size(px(240.0)).child(self.details(cx)))
                        .into_any_element()
                }
            },
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .child(bar)
            .children(self.error.as_ref().map(|e| line(&format!("{e} Press F5 to try again."), danger)))
            .when(self.state == Some(StoreState::ReadOnly), |d| {
                d.child(line("Query Store adds nothing at the moment, for example because it is full. What is here is from before.", muted))
            })
            .child(div().flex_1().min_h_0().child(body))
    }
}
