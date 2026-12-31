//! The dialog for databases as files, `.dacpac` and `.bacpac`. Microsoft's
//! `SqlPackage` does the work; whoever does not have it can download it here.

use crate::ask::notice;
use crate::backup::{Place, Running};
use crate::shared::Shared;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::*;
use meta::dac::{self, Dac, DacProgress, find_tool};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

/// Microsoft has the terms only on the page of the same program for developers.
const LICENCE: &str = "https://www.nuget.org/packages/Microsoft.SqlPackage/170.6.60/license";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum What {
    Structure,
    WithRows,
    Script,
    Create,
}

impl What {
    fn label(self, database: &str) -> String {
        match self {
            Self::Structure => format!("Save the structure of {database} (.dacpac)"),
            Self::WithRows => format!("Save the structure and all rows of {database} (.bacpac)"),
            Self::Script => format!("Write a script that gives {database} the structure of a .dacpac"),
            Self::Create => "Make a new database from a .dacpac or .bacpac".into(),
        }
    }
}

/// A download that goes on.
#[derive(Default)]
struct Fetch {
    bytes: AtomicU64,
    progress: DacProgress,
}

pub struct DacForm {
    place: Place,
    /// The database it was opened for, if any.
    database: Option<String>,
    what: What,
    /// For a new database.
    name: Entity<InputState>,
    tool: Option<PathBuf>,
    fetch: Option<Arc<Fetch>>,
    work: Option<Arc<DacProgress>>,
    error: Option<String>,
}

impl Drop for DacForm {
    fn drop(&mut self) {
        // The download was only for this. What it does for a database goes on.
        if let Some(f) = &self.fetch {
            f.progress.stop.store(true, Relaxed);
        }
    }
}

fn folder(cx: &App) -> PathBuf {
    cx.global::<Shared>().folder.join("tools").join("sqlpackage")
}

pub fn open(place: Place, database: Option<String>, window: &mut Window, cx: &mut App) {
    let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name of the new database"));
    let what = if database.is_some() { What::Structure } else { What::Create };
    let tool = find_tool(&folder(cx));
    let title = format!("Database files on {}", place.title());
    let form = cx.new(|_| DacForm { place, database, what, name, tool, fetch: None, work: None, error: None });
    #[cfg(test)]
    testing::FORM.set(Some(form.clone()));
    window.open_dialog(cx, move |d, _, _| d.title(title.clone()).w(px(600.0)).on_ok(|_, _, _| false).child(form.clone()));
}

/// Counts what comes, and gives up when nobody wants it any more.
struct Counted<'a>(std::fs::File, &'a Fetch);

impl Write for Counted<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.1.progress.stop.load(Relaxed) {
            return Err(std::io::Error::other("stopped"));
        }
        let n = self.0.write(b)?;
        self.1.bytes.fetch_add(n as u64, Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// Fetches the program from Microsoft and unpacks it into a folder of ours.
fn download(to: &Path, fetch: &Fetch) -> Result<PathBuf, String> {
    let broken = |e: std::io::Error| format!("{} could not be written: {e}", to.display());
    let part = to.with_extension("part");
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir_all(&part).map_err(broken)?;
    let zip = to.with_extension("zip");
    let done = (|| {
        let mut file = Counted(std::fs::File::create(&zip).map_err(broken)?, fetch);
        crate::update::fetch(dac::PLACE.0, dac::PLACE.1, &mut file).map_err(|e| e.to_string())?;
        drop(file);
        *fetch.progress.line.lock().unwrap_or_else(PoisonError::into_inner) = "Unpacking...".into();
        // Windows has had a program for that since 2018. Not whatever `tar` comes first.
        let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into())).join(r"System32\tar.exe");
        use std::os::windows::process::CommandExt as _;
        let out =
            Command::new(tar).arg("-xf").arg(&zip).arg("-C").arg(&part).creation_flags(0x0800_0000).output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("It could not be unpacked: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        // A folder that is there is whole.
        let _ = std::fs::remove_dir_all(to);
        std::fs::rename(&part, to).map_err(broken)?;
        find_tool(to).ok_or_else(|| "The download has no SqlPackage in it.".to_string())
    })();
    let _ = std::fs::remove_file(&zip);
    let _ = std::fs::remove_dir_all(&part);
    done
}

impl DacForm {
    fn is_busy(&self) -> bool {
        self.work.is_some() || self.fetch.is_some()
    }

    /// Draws again while something goes on.
    fn watch(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let busy = this.update(cx, |f, cx| {
                    cx.notify();
                    f.is_busy()
                });
                if !busy.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    fn get_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (fetch, to) = (Arc::new(Fetch::default()), folder(cx));
        (self.fetch, self.error) = (Some(fetch.clone()), None);
        let work = cx.background_executor().spawn(async move { (download(&to, &fetch), fetch) });
        cx.spawn_in(window, async move |this, cx| {
            let (done, fetch) = work.await;
            let _ = this.update(cx, |f, cx| {
                f.fetch = None;
                match done {
                    Ok(t) => f.tool = Some(t),
                    Err(_) if fetch.progress.stop.load(Relaxed) => {}
                    Err(e) => f.error = Some(format!("SqlPackage could not be downloaded: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
        self.watch(cx);
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(w) = &self.work {
            w.stop.store(true, Relaxed);
        }
        if let Some(f) = &self.fetch {
            f.progress.stop.store(true, Relaxed);
        }
        cx.notify();
    }

    /// Asks for the file, and then begins.
    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new_name = self.name.read(cx).value().trim().to_string();
        if self.what == What::Create && new_name.is_empty() {
            self.error = Some("The new database needs a name.".into());
            return cx.notify();
        }
        let ending = if self.what == What::WithRows { "bacpac" } else { "dacpac" };
        let home = std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Documents")).filter(|p| p.is_dir()).unwrap_or_default();
        let saves = matches!(self.what, What::Structure | What::WithRows);
        let to =
            saves.then(|| cx.prompt_for_new_path(&home, Some(&format!("{}.{ending}", self.database.as_deref().unwrap_or("database")))));
        let from =
            (!saves).then(|| cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None }));
        cx.spawn_in(window, async move |this, cx| {
            let path = match (to, from) {
                (Some(to), _) => to.await.ok().and_then(Result::ok).flatten().map(|mut p| {
                    // The program goes by the ending.
                    if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ending)) {
                        p.as_mut_os_string().push(format!(".{ending}"));
                    }
                    p
                }),
                (_, Some(from)) => from.await.ok().and_then(Result::ok).flatten().and_then(|p| p.into_iter().next()),
                _ => None,
            };
            let Some(path) = path else { return };
            let _ = this.update_in(cx, |f, window, cx| f.begin(path, window, cx));
        })
        .detach();
    }

    fn begin(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tool) = self.tool.clone().filter(|_| !self.is_busy()) else { return };
        let database = self.database.clone().unwrap_or_default();
        let script = std::env::temp_dir().join(format!("dac-script-{}-{}.sql", std::process::id(), self.what as u8));
        let what = match self.what {
            What::Structure => Dac::Structure { database, file: file.clone() },
            What::WithRows => Dac::WithRows { database, file: file.clone() },
            What::Script => Dac::Script { file: file.clone(), database, script: script.clone() },
            What::Create => Dac::Create { file: file.clone(), database: self.name.read(cx).value().trim().to_string() },
        };
        let progress = Arc::new(DacProgress::default());
        (self.work, self.error) = (Some(progress.clone()), None);
        let (server, engine) = (self.place.server.clone(), self.place.engine.clone());
        let new = if let Dac::Create { database, .. } = &what { Some(database.clone()) } else { None };
        // It only adds to one that is there, which is not what was asked for.
        let taken = engine.spawn(async move {
            let Some(name) = new else { return Ok(()) };
            match server.databases().await {
                Ok(all) if all.iter().any(|d| d.name.eq_ignore_ascii_case(&name)) => {
                    Err(format!("There is a database {name} already. Choose another name."))
                }
                Ok(_) => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        });
        let (options, p) = (self.place.server.options().clone(), progress.clone());
        // The window asks before it closes while one is running.
        let running = Running::new();
        let (done, to_tab) = (self.place.done.clone(), self.place.to_tab.clone());
        let background = cx.background_executor().clone();
        window
            .spawn(cx, {
                let me = cx.entity().downgrade();
                async move |cx| {
                    let result = match taken.await {
                        Ok(Ok(())) => {
                            let job = what.clone();
                            background.spawn(async move { job.run(&tool, &options, &p) }).await
                        }
                        Ok(Err(e)) => Err(e),
                        Err(_) => Err("The server could not be asked.".into()),
                    };
                    drop(running);
                    let text =
                        if let (Dac::Script { .. }, Ok(true)) = (&what, &result) { std::fs::read_to_string(&script).ok() } else { None };
                    let _ = std::fs::remove_file(&script);
                    let _ = cx.update(|window, cx| {
                        let open = me.update(cx, |f, cx| {
                            f.work = None;
                            f.error = result.as_ref().err().cloned();
                            cx.notify();
                        });
                        let what = match (&result, &what) {
                            (Ok(false), Dac::Create { database, .. }) => {
                                format!("It was stopped. {database} may be there and is not whole. Remove it before you try again.")
                            }
                            (Ok(false), _) => "It was stopped, and nothing was written.".into(),
                            (Ok(true), Dac::Structure { .. } | Dac::WithRows { .. }) => format!("Saved to {}.", file.display()),
                            (Ok(true), Dac::Create { database, .. }) => format!("{database} is there."),
                            (Ok(true), Dac::Script { .. }) => "The script is in a new tab. Read it before you run it.".into(),
                            // The dialog says it, if it is still there.
                            (Err(e), _) if open.is_err() => return notice(format!("SqlPackage failed: {e}"), true, window, cx),
                            (Err(_), _) => return,
                        };
                        if open.is_ok() && matches!(result, Ok(true)) {
                            window.close_dialog(cx);
                        }
                        notice(what, false, window, cx);
                        done(cx);
                        if let Some(t) = text {
                            to_tab(t.trim_start_matches('\u{feff}').to_string(), cx);
                        }
                    });
                }
            })
            .detach();
        self.watch(cx);
        cx.notify();
    }
}

impl Render for DacForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let quiet = |t: String| div().text_sm().text_color(muted).child(t);
        let busy = self.is_busy();
        let database = self.database.clone().unwrap_or_default();
        let choices: &[What] =
            if self.database.is_some() { &[What::Structure, What::WithRows, What::Script, What::Create] } else { &[What::Create] };
        let radios = choices.iter().map(|w| {
            let w = *w;
            let r = Radio::new(("dac", w as usize)).label(w.label(&database)).checked(self.what == w).disabled(busy);
            r.on_click(cx.listener(move |f, _, _, cx| {
                (f.what, f.error) = (w, None);
                cx.notify();
            }))
        });
        let about = match self.what {
            What::Structure => "Tables, views, procedures and the like, without rows.",
            What::WithRows => "Other people should not change rows meanwhile, or the file may not fit together.",
            What::Script => "The script is only opened. It adds and changes, and names what could lose rows.",
            What::Create => "A .dacpac makes empty tables, a .bacpac fills them as well.",
        };
        let line = |p: &DacProgress| p.line.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let state = match (&self.work, &self.fetch) {
            (Some(w), _) if w.stop.load(Relaxed) => Some("Stopping...".to_string()),
            (Some(w), _) => Some(match line(w) {
                l if l.is_empty() => "Starting SqlPackage, which takes a few seconds...".into(),
                l => l,
            }),
            (_, Some(f)) => Some(match line(&f.progress) {
                l if l.is_empty() => format!("Downloading: {:.1} MB", f.bytes.load(Relaxed) as f64 / 1_048_576.0),
                l => l,
            }),
            _ => None,
        };
        let stop = busy.then(|| {
            Button::new("dac-stop")
                .icon(Icon::new(IconName::Square))
                .label("Stop")
                .outline()
                .on_click(cx.listener(|f, _, _, cx| f.stop(cx)))
        });
        let missing = self.tool.is_none();
        let go = if missing {
            Button::new("dac-get")
                .icon(Icon::new(IconName::Download))
                .label("Download SqlPackage")
                .primary()
                .disabled(busy)
                .on_click(cx.listener(|f, _, window, cx| f.get_tool(window, cx)))
        } else {
            Button::new("dac-go")
                .icon(Icon::new(IconName::Folder))
                .label("Choose a file...")
                .primary()
                .disabled(busy)
                .on_click(cx.listener(|f, _, window, cx| f.choose_file(window, cx)))
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(radios)
            .child(quiet(about.into()))
            .children((self.what == What::Create).then(|| Input::new(&self.name).disabled(busy)))
            .children(missing.then(|| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(quiet(
                        "This needs SqlPackage, a free program by Microsoft that is not on this computer. It is about 50 MB to download and takes 130 MB. \
                         By downloading it you accept Microsoft's licence terms. It goes into the folder of this app and nowhere else."
                            .into(),
                    ))
                    .child(div().flex().child(Button::new("dac-licence").icon(Icon::new(IconName::ScrollText)).label("Read the terms").small().link().on_click(|_, _, cx| cx.open_url(LICENCE))))
            }))
            .children(self.error.clone().map(|e| div().text_sm().text_color(danger).child(e)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().text_sm().text_color(muted).child(state.unwrap_or_default()))
                    .children(stop)
                    .child(go),
            )
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    // GPUI exports a macro of the same name through the glob above.
    use std::cell::RefCell;
    use std::prelude::v1::test;

    thread_local! {
        pub(super) static FORM: RefCell<Option<Entity<DacForm>>> = const { RefCell::new(None) };
    }

    pub fn form() -> Entity<DacForm> {
        FORM.with_borrow(|f| f.clone().unwrap())
    }

    impl DacForm {
        /// As if the file had been chosen. `what` counts from the top.
        pub fn go(&mut self, what: usize, file: PathBuf, tool: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
            self.what = [What::Structure, What::WithRows, What::Script, What::Create][what];
            self.tool = Some(tool);
            self.begin(file, window, cx);
        }
        pub fn is_done(&self) -> bool {
            !self.is_busy()
        }
        pub fn error(&self) -> Option<&str> {
            self.error.as_deref()
        }
        pub fn set_name(&self, name: &str, window: &mut Window, cx: &mut App) {
            self.name.update(cx, |n, cx| n.set_value(name.to_string(), window, cx));
        }
    }

    /// Needs the internet and 180 MB, so it only runs when asked for.
    #[test]
    #[ignore = "downloads 50 MB from Microsoft"]
    fn the_program_is_fetched() {
        let to = std::env::temp_dir().join(format!("dac-tool-{}", std::process::id())).join("sqlpackage");
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        let fetch = Fetch::default();
        let tool = download(&to, &fetch).unwrap();
        assert!(tool.starts_with(&to) && fetch.bytes.load(Relaxed) > 40_000_000);
        assert_eq!(std::fs::read_dir(to.parent().unwrap()).unwrap().count(), 1, "only the folder itself is left");
        std::fs::remove_dir_all(to.parent().unwrap()).unwrap();
    }
}
