//! The dialogs that back up a database and make one from a backup.
//!
//! Closing them does not stop what was begun: half a restore is no database.

use crate::ask::{ask, notice};
use crate::grid::grouped;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use meta::{Backup, BackupFacts, BackupFile, BackupKind, BackupSet, Restore, Server, Work, chain};
use session::Engine;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

type ToTab = Rc<dyn Fn(String, &mut App)>;

/// What the dialogs need from the tree.
#[derive(Clone)]
pub struct Place {
    pub engine: Rc<Engine>,
    pub server: Arc<Server>,
    pub production: bool,
    /// Opens a script in a new tab.
    pub to_tab: ToTab,
    /// There may be another database now.
    pub done: Rc<dyn Fn(&mut App)>,
}

impl Place {
    pub fn title(&self) -> String {
        let server = &self.server.options().server;
        if self.production { format!("PRODUCTION: {server}") } else { server.clone() }
    }
}

thread_local! {
    /// Backups, restores and imports that run now. Only the thread of the window counts them.
    static RUNNING: Cell<usize> = const { Cell::new(0) };
}

pub fn is_running() -> bool {
    RUNNING.get() > 0
}

/// Counts one as running until it is dropped.
pub struct Running;
impl Running {
    pub fn new() -> Self {
        RUNNING.set(RUNNING.get() + 1);
        Self
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.set(RUNNING.get() - 1);
    }
}

/// Whether paths of the server are paths of this computer.
fn is_local(server: &str) -> bool {
    let server = server.trim().to_lowercase();
    let server = server.strip_prefix("tcp:").unwrap_or(&server);
    let host = server.split(['\\', ',']).next().unwrap_or("").trim();
    let me = std::env::var("COMPUTERNAME").unwrap_or_default().to_lowercase();
    ["(localdb)", ".", "(local)", "localhost", "127.0.0.1", "::1"].contains(&host) || !me.is_empty() && host == me
}

fn documents() -> PathBuf {
    std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Documents")).filter(|p| p.is_dir()).unwrap_or_default()
}

/// Says what a path is, because it is easily taken for one of this computer.
fn about_path(server: &str) -> String {
    if is_local(server) {
        "The server itself opens this file, so its account needs access to the folder.".into()
    } else {
        format!("A path on {server}, not on this computer. The server itself opens the file.")
    }
}

fn megabytes(bytes: i64) -> String {
    const MB: i64 = 1 << 20;
    if bytes < 10 * MB { format!("{:.1} MB", bytes as f64 / MB as f64) } else { format!("{} MB", grouped((bytes / MB) as u64)) }
}

/// Starts something long and shows how far it is, in the dialog as long as that
/// is open. How it ended is said in any case.
fn start<F: Render + HasWork, R: std::future::Future<Output = Result<(), tds::Error>> + Send + 'static>(
    place: &Place,
    work: Arc<Work>,
    job: R,
    said: (String, String),
    window: &mut Window,
    cx: &mut Context<F>,
) {
    let running = Running::new();
    let (job, me, done) = (place.engine.spawn(job), cx.entity().downgrade(), place.done.clone());
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let more = this.update(cx, |f, cx| {
                cx.notify();
                f.work().is_some()
            });
            if !more.unwrap_or(false) {
                return;
            }
        }
    })
    .detach();
    window
        .spawn(cx, async move |cx| {
            let result = job.await;
            drop(running);
            let _ = cx.update(|window, cx| {
                let open = me
                    .update(cx, |f, cx| {
                        *f.work() = None;
                        cx.notify();
                    })
                    .is_ok();
                let Ok(result) = result else { return };
                match result {
                    Ok(()) => {
                        if open {
                            window.close_dialog(cx);
                        }
                        notice(said.0, false, window, cx);
                    }
                    Err(_) if work.cancel.is_cancelled() => notice(format!("{} was stopped.", said.1), false, window, cx),
                    Err(e) => notice(format!("{} failed: {e}", said.1), true, window, cx),
                }
                done(cx);
            });
        })
        .detach();
}

trait HasWork {
    fn work(&mut self) -> &mut Option<Arc<Work>>;
}

/// A line of its own: beside the buttons there is no room for it.
pub fn progress(work: Option<&Arc<Work>>, cx: &App) -> Option<AnyElement> {
    let work = work?.clone();
    let text = if work.cancel.is_cancelled() {
        "Stopping...".into()
    } else {
        format!("{}% done. You can close this, it goes on.", work.percent.load(Relaxed))
    };
    let stop =
        Button::new("work-stop").icon(Icon::new(IconName::Square)).label("Stop").ghost().on_click(move |_, _, _| work.cancel.cancel());
    let line = div().flex().items_center().gap_2().child(div().flex_1().min_w_0().text_color(cx.theme().muted_foreground).child(text));
    Some(line.child(stop).into_any_element())
}

// ---- Backing up ------------------------------------------------------------------

struct BackupForm {
    place: Place,
    backup: Backup,
    file: Entity<InputState>,
    /// The name we proposed, which follows the kind until somebody changes it.
    proposed: String,
    facts: Option<BackupFacts>,
    error: Option<String>,
    work: Option<Arc<Work>>,
}

impl HasWork for BackupForm {
    fn work(&mut self) -> &mut Option<Arc<Work>> {
        &mut self.work
    }
}

pub fn back_up(place: Place, database: String, window: &mut Window, cx: &mut App) {
    let title = format!("Back up {database}");
    let file = cx.new(|cx| InputState::new(window, cx).placeholder("Path of the backup file"));
    let form = cx.new(|cx| {
        let f = BackupForm {
            place,
            backup: Backup { database, verify: true, ..Default::default() },
            file,
            proposed: String::new(),
            facts: None,
            error: None,
            work: None,
        };
        f.look(window, cx);
        f
    });
    #[cfg(test)]
    testing::BACKUP.set(Some(form.clone()));
    // Enter in a field would close it.
    window.open_dialog(cx, move |d, _, _| d.title(title.clone()).w(px(620.0)).on_ok(|_, _, _| false).child(form.clone()));
}

impl BackupForm {
    fn look(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (server, database) = (self.place.server.clone(), self.backup.database.clone());
        let work = self.place.engine.spawn(async move { server.backup_facts(&database).await });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |f, window, cx| {
                match done {
                    Ok(facts) => {
                        f.backup.compress = facts.can_compress;
                        f.facts = Some(facts);
                        f.propose(window, cx);
                    }
                    Err(e) => f.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Fills in a path that is not used yet, unless somebody has typed one.
    fn propose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(facts) = &self.facts else { return };
        if self.file.read(cx).value() != self.proposed.as_str() {
            return;
        }
        let clean = |c: char| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { '_' } else { c };
        let name: String = self.backup.database.chars().map(clean).collect();
        let time = facts.now.replace(' ', "_").replace(':', "");
        let (kind, ending) = match self.backup.kind {
            BackupKind::Full => ("", "bak"),
            BackupKind::Differential => ("_diff", "bak"),
            BackupKind::Log => ("_log", "trn"),
        };
        let file = format!("{name}_{time}{kind}.{ending}");
        let server = &self.place.server.options().server;
        self.proposed = match &facts.folder {
            Some(f) => {
                let slash = if f.contains('/') { '/' } else { '\\' };
                format!("{}{slash}{file}", f.trim_end_matches(['/', '\\']))
            }
            // LocalDB runs as the user, so their folder will do.
            None if server.to_lowercase().starts_with("(localdb)") => documents().join(file).display().to_string(),
            // The server puts a bare name into its own folder.
            None => file,
        };
        let text = self.proposed.clone();
        self.file.update(cx, |i, cx| i.set_value(text, window, cx));
    }

    fn set_kind(&mut self, kind: BackupKind, window: &mut Window, cx: &mut Context<Self>) {
        self.backup.kind = kind;
        self.propose(window, cx);
        cx.notify();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = PathBuf::from(self.file.read(cx).value().to_string());
        let folder = now.parent().filter(|p| p.is_dir()).map_or_else(documents, Path::to_path_buf);
        let name = now.file_name().map(|n| n.to_string_lossy().into_owned());
        let asked = cx.prompt_for_new_path(&folder, name.as_deref());
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = asked.await else { return };
            let _ = this.update_in(cx, |f, window, cx| f.file.update(cx, |i, cx| i.set_value(path.display().to_string(), window, cx)));
        })
        .detach();
    }

    fn wanted(&self, cx: &App) -> Backup {
        Backup { file: self.file.read(cx).value().trim().to_string(), ..self.backup.clone() }
    }

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let b = self.wanted(cx);
        if b.file.is_empty() || self.work.is_some() {
            return;
        }
        let work = Arc::new(Work::default());
        self.work = Some(work.clone());
        let said = (format!("{} was backed up to {}.", b.database, b.file), format!("The backup of {}", b.database));
        let (server, w) = (self.place.server.clone(), work.clone());
        start(&self.place.clone(), work, async move { server.back_up(&b, &w).await }, said, window, cx);
        cx.notify();
    }
}

fn option(
    id: &'static str,
    on: bool,
    enabled: bool,
    about: &'static str,
    cx: &App,
    set: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .child(Checkbox::new(id).label(id).checked(on).disabled(!enabled).on_click(set))
        .child(div().pl_6().text_xs().text_color(cx.theme().muted_foreground).child(about))
}

impl Render for BackupForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let server = self.place.server.options().server.clone();
        let facts = self.facts.clone().unwrap_or_default();
        let (known, busy) = (self.facts.is_some(), self.work.is_some());
        let kind = |id: &'static str, k: BackupKind, enabled: bool, cx: &mut Context<Self>| {
            let b = Button::new(id).label(id).small().aria_selected(self.backup.kind == k).disabled(!enabled || busy);
            let b = if self.backup.kind == k { b.secondary() } else { b.ghost() };
            b.on_click(cx.listener(move |f, _, window, cx| f.set_kind(k, window, cx)))
        };
        let last = facts.last_full.as_ref();
        let about = match self.backup.kind {
            BackupKind::Full => "Everything. This is all that is needed to make the database again.",
            BackupKind::Differential if last.is_none() => "This needs a full backup first, and there is none yet.",
            BackupKind::Differential => "What has changed since the last full backup. To restore it, that one is needed too.",
            BackupKind::Log if !facts.keeps_log => "This database does not keep its log (recovery model SIMPLE).",
            BackupKind::Log => "The log since its last backup. To restore it, all backups since the last full one are needed.",
        };
        let last = last.map_or("There is no full backup of it yet.".to_string(), |t| format!("Last full backup: {t}."));
        let me = cx.entity().downgrade();
        let set = move |f: fn(&mut Backup, bool)| {
            let me = me.clone();
            move |on: &bool, _: &mut Window, cx: &mut App| {
                let _ = me.update(cx, |form, cx| {
                    f(&mut form.backup, *on);
                    cx.notify();
                });
            }
        };
        let allowed = !known || facts.may_backup;
        let ready = known && !busy && allowed && !self.file.read(cx).value().trim().is_empty();
        let b = &self.backup;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().when(self.place.production, |d| d.text_color(danger).font_weight(FontWeight::BOLD)).child(self.place.title()))
            .children(self.error.clone().map(|e| div().text_color(danger).child(e)))
            .when(!allowed, |d| d.child(div().text_color(danger).child("This login may not back up this database.")))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(kind("Full", BackupKind::Full, true, cx))
                    .child(kind("Differential", BackupKind::Differential, facts.last_full.is_some(), cx))
                    .child(kind("Log", BackupKind::Log, facts.keeps_log && facts.last_full.is_some(), cx)),
            )
            .child(div().text_sm().text_color(muted).child(format!("{about} {last}")))
            .child(div().flex().gap_2().child(div().flex_1().child(Input::new(&self.file).small().disabled(busy))).when(
                is_local(&server),
                |d| {
                    d.child(
                        Button::new("backup-browse")
                            .icon(Icon::new(IconName::Folder))
                            .label("Browse...")
                            .small()
                            .outline()
                            .disabled(busy)
                            .on_click(cx.listener(|f, _, window, cx| f.browse(window, cx))),
                    )
                },
            ))
            .child(div().text_xs().text_color(muted).child(format!("{} If it exists, the backup is added to it.", about_path(&server))))
            .child(option(
                "Copy only",
                b.copy_only,
                !busy && b.kind != BackupKind::Differential,
                "Your regular backups go on as if this one had not been made.",
                cx,
                set(|b, on| b.copy_only = on),
            ))
            .child(option(
                "Compress",
                b.compress,
                !busy && facts.can_compress,
                if known && !facts.can_compress { "This edition of SQL Server cannot do that." } else { "Smaller, and usually faster." },
                cx,
                set(|b, on| b.compress = on),
            ))
            .child(option(
                "Read it again afterwards",
                b.verify,
                !busy,
                "Finds out at once whether the file is damaged.",
                cx,
                set(|b, on| b.verify = on),
            ))
            .children(progress(self.work.as_ref(), cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("backup-script")
                            .icon(Icon::new(IconName::FileCode))
                            .label("Open as a query")
                            .ghost()
                            .disabled(!ready)
                            .on_click(cx.listener(|f, _, window, cx| {
                                let (text, to_tab) = (f.wanted(cx).script(), f.place.to_tab.clone());
                                window.close_dialog(cx);
                                cx.defer(move |cx| to_tab(text, cx));
                            })),
                    )
                    .child(
                        Button::new("backup-go")
                            .debug_selector(|| "backup-go".into())
                            .icon(Icon::new(IconName::Archive))
                            .label("Back up")
                            .primary()
                            .disabled(!ready)
                            .on_click(cx.listener(|f, _, window, cx| f.go(window, cx))),
                    ),
            )
    }
}

// ---- Restoring --------------------------------------------------------------------

struct RestoreForm {
    place: Place,
    file: Entity<InputState>,
    name: Entity<InputState>,
    /// The name we proposed, which follows the backup until somebody changes it.
    proposed: String,
    /// The file that `sets` are from.
    read: String,
    sets: Vec<BackupSet>,
    chosen: i64,
    files: Vec<BackupFile>,
    places: Vec<(String, String)>,
    /// Names that are taken.
    databases: Vec<String>,
    replace: bool,
    more_follow: bool,
    reading: bool,
    /// Counts questions, so that a late answer is not taken for a newer one.
    asked: u64,
    error: Option<String>,
    work: Option<Arc<Work>>,
    _events: [Subscription; 2],
}

impl HasWork for RestoreForm {
    fn work(&mut self) -> &mut Option<Arc<Work>> {
        &mut self.work
    }
}

pub fn restore(place: Place, window: &mut Window, cx: &mut App) {
    let file = cx.new(|cx| InputState::new(window, cx).placeholder("Path of the backup file"));
    let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name of the database"));
    let form = cx.new(|cx| {
        let events = [
            cx.subscribe_in(&file, window, |f: &mut RestoreForm, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    f.look(window, cx);
                }
            }),
            cx.subscribe_in(&name, window, |f: &mut RestoreForm, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::Change) {
                    // Another name was not meant with that.
                    f.replace = false;
                    f.find_places(window, cx);
                    cx.notify();
                }
            }),
        ];
        RestoreForm {
            place,
            file,
            name,
            proposed: String::new(),
            read: String::new(),
            sets: vec![],
            chosen: 0,
            files: vec![],
            places: vec![],
            databases: vec![],
            replace: false,
            more_follow: false,
            reading: false,
            asked: 0,
            error: None,
            work: None,
            _events: events,
        }
    });
    form.read(cx).file.clone().update(cx, |f, cx| f.focus(window, cx));
    #[cfg(test)]
    testing::RESTORE.set(Some(form.clone()));
    window.open_dialog(cx, move |d, _, _| d.title("Restore a database").w(px(680.0)).on_ok(|_, _, _| false).child(form.clone()));
}

impl RestoreForm {
    /// Reads which backups are in the file.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.file.read(cx).value().trim().to_string();
        if file.is_empty() || self.work.is_some() {
            return;
        }
        self.asked += 1;
        (self.reading, self.error, self.sets, self.files, self.places) = (true, None, vec![], vec![], vec![]);
        let (server, number, path) = (self.place.server.clone(), self.asked, file.clone());
        let work = self.place.engine.spawn(async move {
            let sets = server.backups_in(&path).await?;
            let names = server.databases().await.map(|d| d.into_iter().map(|d| d.name).collect::<Vec<_>>());
            Ok::<_, tds::Error>((sets, names.unwrap_or_default()))
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update_in(cx, |f, window, cx| {
                if f.asked != number {
                    return;
                }
                f.reading = false;
                match done {
                    Ok((sets, names)) => {
                        (f.read, f.databases, f.sets) = (file, names, sets);
                        match f.sets.last().map(|s| s.position) {
                            Some(last) => f.choose(last, window, cx),
                            None => f.error = Some("There is no backup in this file.".into()),
                        }
                    }
                    Err(e) => f.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn is_taken(&self, name: &str) -> bool {
        self.databases.iter().any(|d| d.eq_ignore_ascii_case(name))
    }

    /// Takes one of the backups, and reads which files it has.
    fn choose(&mut self, position: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.chosen = position;
        let Some(database) = self.sets.iter().find(|s| s.position == position).map(|s| s.database.clone()) else { return };
        if self.name.read(cx).value() == self.proposed.as_str() {
            // Never the name of one that is there.
            let mut name = database.clone();
            for i in 1.. {
                if !self.is_taken(&name) {
                    break;
                }
                name = if i == 1 { format!("{database}_restored") } else { format!("{database}_restored_{i}") };
            }
            self.proposed.clone_from(&name);
            self.name.update(cx, |i, cx| i.set_value(name, window, cx));
        }
        self.find_places(window, cx);
        cx.notify();
    }

    /// Reads which files the database has, and where they would go.
    fn find_places(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first = chain(&self.sets, self.chosen).ok().and_then(|c| c.first().copied());
        let Some(first) = first else {
            self.places.clear();
            return;
        };
        self.asked += 1;
        let (server, file, number, name) = (self.place.server.clone(), self.read.clone(), self.asked, self.target(cx));
        let work = self.place.engine.spawn(async move {
            let files = server.files_in(&file, first).await?;
            let places = server.places_for(&name, &files).await?;
            Ok::<_, tds::Error>((files, places))
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = work.await else { return };
            let _ = this.update(cx, |f, cx| {
                if f.asked == number {
                    match done {
                        Ok(d) => (f.files, f.places) = d,
                        Err(e) => f.error = Some(e.to_string()),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn target(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_string()
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let asked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = asked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |f, window, cx| {
                f.file.update(cx, |i, cx| i.set_value(path.display().to_string(), window, cx));
                f.look(window, cx);
            });
        })
        .detach();
    }

    /// What is to be done, or why that is not possible yet.
    fn wanted(&self, cx: &App) -> Result<Restore, String> {
        let positions = chain(&self.sets, self.chosen)?;
        let database = self.target(cx);
        if database.is_empty() {
            return Err("The database needs a name.".into());
        }
        if self.is_taken(&database) && !self.replace {
            return Err(format!("There is a database {database} already."));
        }
        if self.places.is_empty() {
            return Err("Reading which files it has...".into());
        }
        let is_log = |p: i64| self.sets.iter().any(|s| s.position == p && s.kind == Some(BackupKind::Log));
        Ok(Restore {
            file: self.read.clone(),
            sets: positions.into_iter().map(|p| (p, is_log(p))).collect(),
            database,
            files: self.places.clone(),
            replace: self.replace,
            more_follow: self.more_follow,
        })
    }

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(r) = self.wanted(cx) else { return };
        if self.work.is_some() {
            return;
        }
        if !r.replace {
            self.go_now(r, window, cx);
            return;
        }
        let when = self.sets.iter().find(|s| s.position == self.chosen).map(|s| s.finished.clone()).unwrap_or_default();
        let lines = vec![
            self.place.title(),
            format!("Everything in {} is thrown away, and the backup from {when} takes its place.", r.database),
            "Whoever uses it is disconnected. This cannot be undone.".into(),
        ];
        let me = cx.entity().downgrade();
        ask(format!("Replace {}?", r.database), lines, "Replace", window, cx, move |window, cx| {
            let _ = me.update(cx, |f, cx| f.go_now(r.clone(), window, cx));
        });
    }

    fn go_now(&mut self, r: Restore, window: &mut Window, cx: &mut Context<Self>) {
        let work = Arc::new(Work::default());
        self.work = Some(work.clone());
        let ready = if r.more_follow { "waits for more backups" } else { "is ready" };
        let said = (format!("{} was restored and {ready}.", r.database), format!("Restoring {}", r.database));
        let (server, w) = (self.place.server.clone(), work.clone());
        start(&self.place.clone(), work, async move { server.restore(&r, &w).await }, said, window, cx);
        cx.notify();
    }
}

impl Render for RestoreForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger, border, pick) = (cx.theme().muted_foreground, cx.theme().danger, cx.theme().border, cx.theme().selection);
        let server = self.place.server.options().server.clone();
        let busy = self.work.is_some();
        let (wanted, target) = (self.wanted(cx), self.target(cx));
        let sets = self.sets.iter().map(|s| {
            let kind = match s.kind {
                Some(BackupKind::Full) => "Full",
                Some(BackupKind::Differential) => "Differential",
                Some(BackupKind::Log) => "Log",
                None => "Of single files",
            };
            let copy = if s.copy_only { ", copy only" } else { "" };
            let text = format!("{}  {kind} of {} on {}, {}{copy}", s.finished, s.database, s.server, megabytes(s.bytes));
            let position = s.position;
            div()
                .id(("set", position as usize))
                .px_2()
                .py_1()
                .role(Role::ListItem)
                .aria_selected(self.chosen == position)
                .when(self.chosen == position, |d| d.bg(pick))
                .child(text)
                .when(!busy, |d| d.on_click(cx.listener(move |f, _, window, cx| f.choose(position, window, cx))))
        });
        let list = (!self.sets.is_empty()).then(|| {
            div()
                .id("sets")
                .max_h(px(180.0))
                .overflow_y_scroll()
                .border_1()
                .border_color(border)
                .text_sm()
                .children(sets.collect::<Vec<_>>())
        });
        let needs = chain(&self.sets, self.chosen).ok().filter(|c| c.len() > 1).map(|c| {
            let text = format!("Restores {} backups from this file, one after the other.", c.len());
            div().text_xs().text_color(muted).child(text)
        });
        let places: Vec<_> = self.places.iter().zip(&self.files).map(|((_, to), f)| format!("{to} ({})", megabytes(f.bytes))).collect();
        let taken = self.is_taken(&target);
        let known = !self.sets.is_empty();
        let ready = wanted.is_ok() && !busy;
        // That it is still reading is no reason to alarm anybody.
        let why = wanted.err().filter(|_| known && !busy);
        let me = cx.entity().downgrade();
        let set = move |f: fn(&mut Self, bool)| {
            let me = me.clone();
            move |on: &bool, _: &mut Window, cx: &mut App| {
                let _ = me.update(cx, |form, cx| {
                    f(form, *on);
                    cx.notify();
                });
            }
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().when(self.place.production, |d| d.text_color(danger).font_weight(FontWeight::BOLD)).child(self.place.title()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.file).small().disabled(busy)))
                    .when(is_local(&server), |d| {
                        d.child(
                            Button::new("restore-browse")
                                .icon(Icon::new(IconName::Folder))
                                .label("Browse...")
                                .small()
                                .outline()
                                .disabled(busy)
                                .on_click(cx.listener(|f, _, window, cx| f.browse(window, cx))),
                        )
                    })
                    .child(
                        Button::new("restore-look")
                            .icon(Icon::new(IconName::Eye))
                            .label("Look into it")
                            .small()
                            .outline()
                            .disabled(busy || self.reading)
                            .on_click(cx.listener(|f, _, window, cx| f.look(window, cx))),
                    ),
            )
            .child(div().text_xs().text_color(muted).child(about_path(&server)))
            .children(self.reading.then(|| div().text_color(muted).child("Reading...")))
            .children(self.error.clone().map(|e| div().text_color(danger).child(e)))
            .children(list)
            .children(needs)
            .when(known, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_color(muted).child("As"))
                        .child(div().flex_1().child(Input::new(&self.name).small().disabled(busy))),
                )
                .children(places.into_iter().map(|p| div().text_xs().text_color(muted).child(p)))
                .when(taken, |d| {
                    d.child(option(
                        "Replace the database that has this name",
                        self.replace,
                        !busy,
                        "Everything in it is thrown away. You are asked once more.",
                        cx,
                        set(|f, on| f.replace = on),
                    ))
                })
                .child(option(
                    "More backups will follow",
                    self.more_follow,
                    !busy,
                    "The database cannot be used until the last one is restored.",
                    cx,
                    set(|f, on| f.more_follow = on),
                ))
            })
            .children(why.map(|t| div().text_sm().text_color(muted).child(t)))
            .children(progress(self.work.as_ref(), cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("restore-script")
                            .icon(Icon::new(IconName::FileCode))
                            .label("Open as a query")
                            .ghost()
                            .disabled(!ready)
                            .on_click(cx.listener(|f, _, window, cx| {
                                let Ok(r) = f.wanted(cx) else { return };
                                let to_tab = f.place.to_tab.clone();
                                window.close_dialog(cx);
                                cx.defer(move |cx| to_tab(r.script(), cx));
                            })),
                    )
                    .child({
                        let b = Button::new("restore-go")
                            .debug_selector(|| "restore-go".into())
                            .icon(Icon::new(IconName::ArchiveRestore))
                            .label("Restore")
                            .disabled(!ready);
                        let b = if self.replace { b.danger() } else { b.primary() };
                        b.on_click(cx.listener(|f, _, window, cx| f.go(window, cx)))
                    }),
            )
    }
}

/// The dialog that was opened last, for tests.
#[cfg(test)]
pub mod testing {
    use super::*;
    // GPUI exports a macro of the same name through the glob above.
    use std::cell::RefCell;
    use std::prelude::v1::test;

    thread_local! {
        pub(super) static BACKUP: RefCell<Option<Entity<BackupForm>>> = const { RefCell::new(None) };
        pub(super) static RESTORE: RefCell<Option<Entity<RestoreForm>>> = const { RefCell::new(None) };
    }

    /// The path it proposes. Empty until the server has answered.
    pub fn proposed(cx: &App) -> String {
        BACKUP.with_borrow(|f| f.as_ref().unwrap().read(cx).file.read(cx).value().to_string())
    }
    pub fn set_backup_file(path: &str, window: &mut Window, cx: &mut App) {
        let file = BACKUP.with_borrow(|f| f.as_ref().unwrap().read(cx).file.clone());
        file.update(cx, |i, cx| i.set_value(path.to_string(), window, cx));
    }

    /// How many backups are in the file, the name of the database, and whether
    /// everything is there to begin.
    pub fn restore_state(cx: &App) -> (usize, String, bool) {
        RESTORE.with_borrow(|f| {
            let f = f.as_ref().unwrap().read(cx);
            (f.sets.len(), f.target(cx), f.wanted(cx).is_ok())
        })
    }
    pub fn set_name(name: &str, replace: bool, window: &mut Window, cx: &mut App) {
        let form = RESTORE.with_borrow(|f| f.clone().unwrap());
        let field = form.read(cx).name.clone();
        field.update(cx, |i, cx| i.set_value(name.to_string(), window, cx));
        form.update(cx, |f, cx| {
            f.replace = replace;
            f.find_places(window, cx);
        });
    }

    #[test]
    fn paths_of_other_computers_are_told_apart() {
        for here in ["(localdb)\\X", ".", ".\\SQLEXPRESS", "localhost,1433", "tcp:127.0.0.1,1433", "(LOCAL)"] {
            assert!(is_local(here), "{here}");
        }
        for there in ["db1", "db1\\localhost", "10.0.0.1", "", "localhost.example.com"] {
            assert!(!is_local(there), "{there}");
        }
        assert_eq!((megabytes(1 << 19), megabytes(3000 << 20)), ("0.5 MB".into(), "3,000 MB".into()));
    }
}
