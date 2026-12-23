//! Measures what the budgets in docs/PRODUCT.md are about, in the real window:
//! `-S server -d database -measure <file>`. Run it with `cargo xtask measure`.
//!
//! Times of drawing are those of the UI thread. What the graphics card does
//! after that is not in them.

use super::*;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::task::Poll;
use std::time::{Duration, Instant};

const OBJECTS: &str = "SqlStudioMany";
/// As many as a budget asks for.
const ROWS: u64 = 1_000_000;
const COLUMNS: usize = 200;

/// Milliseconds, and what they are allowed to be.
struct Times {
    what: &'static str,
    budget: f64,
    all: Vec<f64>,
}

impl Times {
    fn new(what: &'static str, budget: f64) -> Self {
        Self { what, budget, all: vec![] }
    }
    fn add(&mut self, t: Duration) {
        self.all.push(t.as_secs_f64() * 1000.0);
    }
    fn write(mut self, out: &mut String) {
        self.all.sort_by(f64::total_cmp);
        let n = self.all.len();
        if n == 0 {
            let _ = writeln!(out, "{}|0|||||{}", self.what, self.budget);
            return;
        }
        let at = |p: f64| self.all[((n as f64 * p) as usize).min(n - 1)];
        let _ = writeln!(out, "{}|{n}|{:.2}|{:.2}|{:.2}|{:.2}|{}", self.what, at(0.5), at(0.95), at(0.99), self.all[n - 1], self.budget);
    }
}

/// Lets everything else that waits for the UI thread go first.
async fn others() {
    let mut waited = false;
    std::future::poll_fn(move |cx| {
        if std::mem::replace(&mut waited, true) {
            return Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

type Stage = Arc<std::sync::Mutex<&'static str>>;
type Work = (Entity<Workspace>, AsyncWindowContext, Stage);

/// What is going on, for the waits of the UI thread.
fn stage(w: &Work, name: &'static str) {
    *w.2.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = name;
}

/// Presses a key and draws what comes of it.
fn press(w: &mut Work, key: &'static str, letter: Option<char>) -> Duration {
    let mut k = Keystroke::parse(key).unwrap_or_default();
    if let Some(c) = letter {
        (k.key, k.key_char) = (c.to_lowercase().to_string(), Some(c.to_string()));
    }
    let start = Instant::now();
    let _ = w.1.update(|window, cx| {
        window.dispatch_keystroke(k, cx);
        window.draw(cx).clear(cx);
    });
    start.elapsed()
}

fn read<R>(w: &mut Work, f: impl FnOnce(&Workspace, &App) -> R) -> R {
    w.0.read_with(&w.1, |w, cx| f(w, cx))
}

async fn until(w: &mut Work, seconds: u64, what: &str, done: impl Fn(&Workspace, &App) -> bool) -> Result<(), String> {
    let start = Instant::now();
    while !read(w, &done) {
        if start.elapsed() > Duration::from_secs(seconds) {
            return Err(format!("{what} took more than {seconds} s"));
        }
        w.1.background_executor().timer(Duration::from_millis(2)).await;
    }
    Ok(())
}

fn tab(w: &Workspace) -> &Entity<QueryTab> {
    &w.tabs[w.active]
}
fn idle(w: &Workspace, cx: &App) -> bool {
    tab(w).read(cx).status == Status::Ready && tab(w).read(cx).outcome().is_some()
}

/// Puts a script into the editor, with the caret at its end.
fn write(w: &mut Work, text: String) {
    let before = *w.2.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    stage(w, "putting in a script");
    let me = w.0.clone();
    let _ = w.1.update(|window, cx| {
        let editor = tab(me.read(cx)).read(cx).editor.clone();
        editor.update(cx, |e, cx| {
            e.set_value(text, window, cx);
            e.focus(window, cx);
        });
        window.draw(cx).clear(cx);
    });
    press(w, "ctrl-end", None);
    stage(w, before);
}

async fn all(w: &mut Work, out: &mut String) -> Result<(), String> {
    until(w, 60, "connecting", |w, cx| !w.connecting && !w.tabs.is_empty() && tab(w).read(cx).status == Status::Ready).await?;
    let pause = Duration::from_millis(15);
    let timer = |w: &Work, t: Duration| w.1.background_executor().timer(t);

    // Typing at the end of a script of 2,000 lines, about 100 kB.
    let mut typing = Times::new("Key press to drawn character", 16.0);
    stage(w, "typing");
    let script: String = (0..500)
        .map(|i| format!("SELECT o.id, o.name AS name_{i}\nFROM dbo.orders AS o -- {i}\nWHERE o.id = {i} AND o.name LIKE N'%a%'\nGO\n"))
        .collect();
    write(w, script);
    for c in "select a.name, count(*) as n from sys.objects a group by a.name order by n desc ".repeat(4).chars() {
        typing.add(if c == ' ' { press(w, "space", Some(c)) } else { press(w, "a", Some(c)) });
        timer(w, pause).await;
    }
    typing.write(out);

    // Suggestions while 50,000 objects are known.
    stage(w, "suggesting");
    let mut popup = Times::new("Completion popup", 16.0);
    write(w, String::new());
    if read(w, |w, cx| tab(w).read(cx).database == OBJECTS) {
        until(w, 120, "reading the names", |w, cx| {
            let t = tab(w).read(cx);
            let Some(login) = &t.login else { return false };
            w.explorer.read(cx).world(login, &t.database).0.current.is_some_and(|c| c.has_columns)
        })
        .await?;
        for round in 0..25 {
            write(w, "SELECT * FROM ".into());
            timer(w, pause).await;
            let start = Instant::now();
            press(w, "a", Some(['t', 'v', 'o', 'c', 'p'][round % 5]));
            loop {
                if read(w, |w, cx| tab(w).read(cx).editor.read(cx).completion_menu_state().open) {
                    let _ = w.1.update(|window, cx| window.draw(cx).clear(cx));
                    popup.add(start.elapsed());
                    break;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    let text = read(w, |w, cx| tab(w).read(cx).text(cx));
                    return Err(format!("no suggestions came in round {round} for {text:?}"));
                }
                others().await;
            }
            press(w, "escape", None);
        }
    }
    popup.write(out);

    // From the first word of a result to its rows on the screen. The window draws
    // by itself here, as it does for people.
    stage(w, "running small queries");
    let mut first = Times::new("Rows arrived to rows drawn", 50.0);
    let mut whole = Times::new("F5 to rows drawn, with server", f64::NAN);
    write(w, "SELECT TOP 1000 object_id, name, type FROM sys.all_objects".into());
    for round in 0..30 {
        let before = read(w, |w, cx| tab(w).read(cx).first_result(cx));
        let start = Instant::now();
        press(w, "f5", None);
        let shown = loop {
            let now = read(w, |w, cx| tab(w).read(cx).first_result(cx)).filter(|r| !before.as_ref().is_some_and(|b| Arc::ptr_eq(b, r)));
            if let Some(t) = now.and_then(|r| r.time_to_show()) {
                break t;
            }
            if start.elapsed() > Duration::from_secs(20) {
                return Err("no rows were drawn".into());
            }
            timer(w, Duration::from_millis(1)).await;
        };
        // The server prepares its plan the first time.
        if round > 0 {
            first.add(shown);
            whole.add(start.elapsed());
        }
        until(w, 20, "a small query", idle).await?;
        timer(w, pause).await;
    }
    first.write(out);
    whole.write(out);

    stage(w, "cancelling");
    let mut stop = Times::new("Cancel to cancelled", 250.0);
    write(w, "SELECT COUNT_BIG(*) FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c".into());
    for _ in 0..8 {
        press(w, "f5", None);
        timer(w, Duration::from_millis(600)).await;
        let start = Instant::now();
        press(w, "shift-escape", None);
        while !read(w, idle) {
            if start.elapsed() > Duration::from_secs(20) {
                return Err("the query did not stop".into());
            }
            others().await;
        }
        stop.add(start.elapsed());
    }
    stop.write(out);

    // Moving through a large result by wheel, by page and by jumps.
    let columns: Vec<String> =
        (0..COLUMNS).map(|c| if c % 4 == 3 { format!("CONCAT('text ', n % {c}) c{c}") } else { format!("n + {c} c{c}") }).collect();
    write(
        w,
        format!(
            "WITH d AS (SELECT 1 x FROM (VALUES (1),(1),(1),(1),(1),(1),(1),(1),(1),(1)) v(x)), n AS (SELECT TOP {ROWS} CAST(ROW_NUMBER() OVER (ORDER BY (SELECT 1)) AS int) n FROM d a, d b, d c, d e, d f, d g)\nSELECT {} FROM n",
            columns.join(", ")
        ),
    );
    stage(w, "receiving a million rows");
    let start = Instant::now();
    press(w, "f5", None);
    let mut arriving = Times::new("Frame while rows arrive", 7.0);
    while !read(w, idle) {
        if start.elapsed() > Duration::from_secs(400) {
            return Err("the large result took too long".into());
        }
        let t = Instant::now();
        let _ = w.1.update(|window, cx| window.draw(cx).clear(cx));
        arriving.add(t.elapsed());
        timer(w, pause).await;
    }
    arriving.write(out);
    let rows = read(w, |w, cx| tab(w).read(cx).row_count(cx).unwrap_or(0));
    let _ = writeln!(out, "Rows in the large result|1|{rows}||||{ROWS}\nSeconds to read them|1|{:.1}||||", start.elapsed().as_secs_f64());
    if rows != ROWS {
        return Err(format!("{rows} rows came"));
    }
    press(w, "f6", None);
    stage(w, "scrolling");
    let mut scroll = Times::new("Grid scroll frame", 7.0);
    let middle = w.1.update(|window, _| {
        let s = window.viewport_size();
        point(s.width * 0.6, s.height * 0.75)
    });
    let middle = middle.map_err(|e| e.to_string())?;
    let place = |w: &mut Work| read(w, |w, cx| tab(w).read(cx).shown_place(cx));
    let before = place(w);
    for i in 0..1200 {
        let (x, y) = if i % 6 == 5 { (-90.0, 0.0) } else { (0.0, if i % 100 < 80 { -140.0 } else { 75.0 }) };
        let e = ScrollEvent { position: middle, delta: ScrollDelta::Pixels(point(px(x), px(y))), ..Default::default() };
        let start = Instant::now();
        let _ = w.1.update(|window, cx| {
            window.dispatch_event(PlatformInput::Scroll(e), cx);
            window.draw(cx).clear(cx);
        });
        scroll.add(start.elapsed());
        if i % 4 == 0 {
            timer(w, Duration::from_millis(1)).await;
        }
    }
    if place(w) == before {
        return Err("the grid did not move".into());
    }
    scroll.write(out);
    let mut jumps = Times::new("Grid jump frame", 16.0);
    for i in 0..200 {
        jumps.add(press(w, ["ctrl-end", "pageup", "pageup", "ctrl-home", "pagedown", "end", "home"][i % 7], None));
        timer(w, Duration::from_millis(1)).await;
    }
    jumps.write(out);
    let _ = writeln!(out, "Private MB with the large result|1|{}||||", crate::bench::private_mb());
    Ok(())
}

/// Measures everything, writes the file and ends the program.
pub fn start(file: PathBuf, window: &mut Window, cx: &mut Context<Workspace>) {
    let me = cx.entity();
    // How long something had to wait for the UI thread, all the time.
    let (ask, mut asked) = tokio::sync::mpsc::unbounded_channel::<(Instant, std::sync::mpsc::Sender<Duration>)>();
    let running = Arc::new(AtomicBool::new(true));
    let still = running.clone();
    let name = Stage::new(std::sync::Mutex::new("starting"));
    let named = name.clone();
    let waits = std::thread::spawn(move || {
        let mut all = vec![];
        while still.load(Relaxed) {
            let (answer, answered) = std::sync::mpsc::channel();
            let during = *named.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if ask.send((Instant::now(), answer)).is_err() {
                break;
            }
            all.extend(answered.recv().map(|t| (during, t)));
            std::thread::sleep(Duration::from_millis(1));
        }
        all
    });
    cx.spawn_in(window, async move |_, _| {
        while let Some((at, answer)) = asked.recv().await {
            let _ = answer.send(at.elapsed());
        }
    })
    .detach();
    window
        .spawn(cx, async move |cx| {
            let mut out = String::new();
            let mut w = (me, cx.clone(), name);
            let result = all(&mut w, &mut out).await;
            running.store(false, Relaxed);
            let waits = cx.background_executor().spawn(async move { waits.join().unwrap_or_default() }).await;
            let mut stages: Vec<Times> = vec![];
            for (during, t) in waits {
                if stages.last().is_none_or(|s| s.what != during) && !stages.iter().any(|s| s.what == during) {
                    // Starting and opening a script are not what the budget is about.
                    stages.push(Times::new(during, if ["starting", "putting in a script"].contains(&during) { f64::NAN } else { 8.0 }));
                }
                stages.iter_mut().filter(|s| s.what == during).for_each(|s| s.add(t));
            }
            let _ = writeln!(out, "Waits for the UI thread while...||||||");
            stages.into_iter().for_each(|s| s.write(&mut out));
            if let Err(e) = result {
                let _ = writeln!(out, "FAILED|{e}");
            }
            let _ = std::fs::write(&file, out);
            std::process::exit(0);
        })
        .detach();
}
