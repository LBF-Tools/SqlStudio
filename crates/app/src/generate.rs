//! The dialog that scripts many objects at once.

use crate::ask::notice;
use crate::grid::{counted, grouped};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::*;
use meta::{Catalog, Generate, Kind, Object, Progress, Server};
use session::Engine;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

/// A script longer than this belongs in a file, not in the editor.
const MOST_TEXT: usize = 20 << 20;

const GROUPS: [(&str, &[Kind]); 7] = [
    ("Tables", &[Kind::Table]),
    ("Views", &[Kind::View]),
    ("Procedures", &[Kind::Procedure]),
    ("Functions", &[Kind::ScalarFunction, Kind::TableFunction]),
    ("Types", &[Kind::Type, Kind::TableType]),
    ("Sequences and synonyms", &[Kind::Sequence, Kind::Synonym]),
    ("Triggers", &[Kind::Trigger, Kind::DatabaseTrigger]),
];

type ToTab = Rc<dyn Fn(String, &mut App)>;

struct Form {
    engine: Rc<Engine>,
    server: Arc<Server>,
    database: String,
    catalog: Arc<Catalog>,
    kinds: [bool; GROUPS.len()],
    options: Generate,
    /// Only names that contain this.
    filter: Entity<InputState>,
    /// Counted once per change, since there may be many thousands.
    picked: usize,
    running: Option<Arc<Progress>>,
    to_tab: ToTab,
    _events: Subscription,
}

pub fn open(
    engine: Rc<Engine>,
    server: Arc<Server>,
    database: String,
    catalog: Arc<Catalog>,
    to_tab: impl Fn(String, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let filter = cx.new(|cx| InputState::new(window, cx).placeholder("All names, or part of a name such as sales."));
    let title = format!("Script objects of {database}");
    let form = cx.new(|cx| {
        let events = cx.subscribe(&filter, |f: &mut Form, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                f.count(cx);
            }
        });
        let mut f = Form {
            engine,
            server,
            database,
            catalog,
            kinds: [true; GROUPS.len()],
            options: Generate::default(),
            filter,
            picked: 0,
            running: None,
            to_tab: Rc::new(to_tab),
            _events: events,
        };
        f.count(cx);
        f
    });
    // Enter in the field would close it.
    window.open_dialog(cx, move |d, _, _| d.title(title.clone()).w(px(560.0)).on_ok(|_, _, _| false).child(form.clone()));
}

impl Drop for Form {
    /// Closing the dialog stops the work.
    fn drop(&mut self) {
        if let Some(p) = &self.running {
            p.stop.store(true, Relaxed);
        }
    }
}

impl Form {
    fn objects<'a>(&'a self, cx: &App) -> impl Iterator<Item = &'a Object> + use<'a> {
        let needle = results::Needle::new(self.filter.read(cx).value().trim());
        let kinds = GROUPS.iter().zip(self.kinds).filter(|g| g.1).flat_map(|g| g.0.1);
        let all = kinds.flat_map(|k| &self.catalog.objects()[self.catalog.of_kind(*k)]);
        // A trigger comes with its table, so it follows the table's name.
        all.filter(move |o| {
            let owner = self.catalog.object(o.parent).filter(|_| o.kind == Kind::Trigger).unwrap_or(o);
            needle.is_in(&owner.title())
        })
    }

    fn count(&mut self, cx: &mut Context<Self>) {
        self.picked = self.objects(cx).count();
        cx.notify();
    }

    fn ask_for_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Documents")).filter(|p| p.is_dir()).unwrap_or_default();
        let asked = cx.prompt_for_new_path(&folder, Some(&format!("{}.sql", self.database)));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut path))) = asked.await else { return };
            if path.extension().is_none() {
                path.set_extension("sql");
            }
            let _ = this.update_in(cx, |f, window, cx| f.start(Some(path), window, cx));
        })
        .detach();
    }

    fn start(&mut self, file: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let picked: Vec<Object> = self.objects(cx).cloned().collect();
        let progress = Arc::new(Progress::default());
        progress.total.store(picked.len(), Relaxed);
        self.running = Some(progress.clone());
        let (server, database, catalog, options) = (self.server.clone(), self.database.clone(), self.catalog.clone(), self.options);
        let (p, to) = (progress.clone(), file.clone());
        let work = self.engine.spawn(async move {
            // Written beside the file and swapped in, so that a stopped script
            // leaves nothing that looks complete.
            let part = to.as_ref().map(|t| t.with_extension("sql.part"));
            let mut text = vec![];
            let done = match &part {
                Some(part) => match std::fs::File::create(part) {
                    Ok(f) => {
                        let mut out = std::io::BufWriter::new(f);
                        // Without the mark, sqlcmd misreads everything but English.
                        let mark = std::io::Write::write_all(&mut out, "\u{feff}".as_bytes()).map_err(tds::Error::Disk);
                        match mark {
                            Ok(()) => server.generate(&database, &catalog, &picked, options, &mut out, &p).await,
                            e => e,
                        }
                    }
                    Err(e) => Err(tds::Error::Disk(e)),
                },
                None => server.generate(&database, &catalog, &picked, options, &mut text, &p).await,
            };
            let done = match (done, &to, &part) {
                (Ok(()), Some(to), Some(part)) => std::fs::rename(part, to).map_err(tds::Error::Disk),
                (done, _, part) => {
                    part.iter().for_each(|p| drop(std::fs::remove_file(p)));
                    done
                }
            };
            done.map(|()| String::from_utf8_lossy(&text).into_owned()).map_err(|e| e.to_string())
        });
        // Shows how far it is.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                if !this
                    .update(cx, |f, cx| {
                        cx.notify();
                        f.running.is_some()
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
        })
        .detach();
        let to_tab = self.to_tab.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |f, window, cx| {
                f.running = None;
                cx.notify();
                match done {
                    Ok(text) if file.is_none() && text.len() > MOST_TEXT => {
                        notice("The script is too long for a tab. Save it to a file instead.".into(), false, window, cx);
                    }
                    Ok(text) => {
                        window.close_dialog(cx);
                        match &file {
                            Some(f) => notice(format!("The script was saved to {}.", f.display()), false, window, cx),
                            None => cx.defer(move |cx| to_tab(text, cx)),
                        }
                    }
                    Err(_) if progress.stop.load(Relaxed) => {
                        notice("The script was stopped, and nothing was saved.".into(), false, window, cx)
                    }
                    Err(e) => notice(format!("The script could not be made: {e}"), true, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.running.is_some();
        let kinds = GROUPS.iter().enumerate().map(|(i, (name, kinds))| {
            let count: usize = kinds.iter().map(|k| self.catalog.of_kind(*k).len()).sum();
            let box_ = Checkbox::new(*name)
                .label(format!("{name} ({})", grouped(count as u64)))
                .checked(self.kinds[i] && count > 0)
                .disabled(count == 0);
            div().w(px(250.0)).child(box_.on_click(cx.listener(move |f, on: &bool, _, cx| {
                f.kinds[i] = *on;
                f.count(cx);
            })))
        });
        let kinds = div().flex().flex_wrap().gap_y_2().children(kinds);
        let option = |id: &'static str, on: bool, set: fn(&mut Generate, bool), cx: &mut Context<Self>| {
            Checkbox::new(id).label(id).checked(on).on_click(cx.listener(move |f, on: &bool, _, cx| {
                set(&mut f.options, *on);
                cx.notify();
            }))
        };
        let state = match &self.running {
            Some(p) => format!("{} of {} objects", grouped(p.done.load(Relaxed) as u64), grouped(p.total.load(Relaxed) as u64)),
            None => counted(self.picked as u64, "object", "objects"),
        };
        let nothing = busy || self.picked == 0;
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(kinds)
            .child(Input::new(&self.filter).small())
            .child(option("Include the rows of the tables", self.options.data, |o, on| o.data = on, cx))
            .child(option("Drop objects first if they exist", self.options.drop, |o, on| o.drop = on, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_color(cx.theme().muted_foreground).child(state))
                    .children(busy.then(|| {
                        Button::new("stop").icon(Icon::new(IconName::Square)).label("Stop").ghost().on_click(cx.listener(|f, _, _, _| {
                            if let Some(p) = &f.running {
                                p.stop.store(true, Relaxed);
                            }
                        }))
                    }))
                    .child(
                        Button::new("to-file")
                            .icon(Icon::new(IconName::Download))
                            .label("Save to file...")
                            .outline()
                            .disabled(nothing)
                            .on_click(cx.listener(|f, _, window, cx| f.ask_for_file(window, cx))),
                    )
                    .child(
                        div().debug_selector(|| "to-tab".into()).child(
                            Button::new("to-tab")
                                .icon(Icon::new(IconName::FileCode))
                                .label("Open in a tab")
                                .primary()
                                .disabled(nothing)
                                .on_click(cx.listener(|f, _, window, cx| f.start(None, window, cx))),
                        ),
                    ),
            )
    }
}
