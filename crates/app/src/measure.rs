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

#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(milliseconds: u32) -> u32;
}

/// Waits longer than this are looked into.
const STALL: Duration = Duration::from_millis(9);
/// A question that took longer to ask says nothing about the window.
const LATE: Duration = Duration::from_millis(1);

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

/// What was going on since when.
type Stage = Arc<std::sync::Mutex<Vec<(Instant, &'static str)>>>;
/// Here the measurement draws as well, so everything is drawn twice.
const TIMING: &str = "timing single frames";
const OPENING: &str = "putting in a script";
type Work = (Entity<Workspace>, AsyncWindowContext, Stage);

/// What is going on, for the waits of the UI thread.
fn stage(w: &Work, name: &'static str) {
    w.2.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((Instant::now(), name));
}

/// What to blame for a wait that began at this time and is over now. One that
/// began just before a script was put in waited for that.
fn stage_since(all: &Stage, asked: Instant) -> &'static str {
    let all = all.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let first = all.iter().rposition(|s| s.0 <= asked).unwrap_or(0);
    let during = &all[first..];
    during.iter().find(|s| s.1 == OPENING).or(during.first()).map_or("", |s| s.1)
}

/// Presses a key and draws what comes of it. The window draws it once more by
/// itself, so this is not for looking at waits.
fn press(w: &mut Work, key: &'static str, letter: Option<char>) -> Duration {
    let start = Instant::now();
    send(w, key, letter);
    let _ = w.1.update(|window, cx| window.draw(cx).clear(cx));
    start.elapsed()
}

/// Presses a key, as somebody at the keyboard does.
fn send(w: &mut Work, key: &'static str, letter: Option<char>) {
    let mut k = Keystroke::parse(key).unwrap_or_default();
    if let Some(c) = letter {
        (k.key, k.key_char) = (c.to_lowercase().to_string(), Some(c.to_string()));
    }
    let _ = w.1.update(|window, cx| window.dispatch_keystroke(k, cx));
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
    let before = w.2.lock().unwrap_or_else(std::sync::PoisonError::into_inner).last().map_or("", |s| s.1);
    stage(w, OPENING);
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

    // Opening a script of 2,000 lines, about 50 kB. The first time also loads
    // fonts and what Windows needs for writing.
    let mut open = Times::new("Opening a script of 50 kB", f64::NAN);
    let mut typing = Times::new("Key press to drawn character", 16.0);
    stage(w, TIMING);
    let script: String = (0..500)
        .map(|i| format!("SELECT o.id, o.name AS name_{i}\nFROM dbo.orders AS o -- {i}\nWHERE o.id = {i} AND o.name LIKE N'%a%'\nGO\n"))
        .collect();
    for i in 0..11 {
        // Another text each time, or nothing would be read again.
        let text = format!("-- {i}\n{script}");
        let start = Instant::now();
        write(w, text);
        if i == 0 {
            let _ = writeln!(out, "The same, first time|1|{:.2}||||", start.elapsed().as_secs_f64() * 1000.0);
        } else {
            open.add(start.elapsed());
        }
        timer(w, pause).await;
    }
    open.write(out);
    for c in "select a.name, count(*) as n from sys.objects a group by a.name order by n desc ".repeat(4).chars() {
        typing.add(if c == ' ' { press(w, "space", Some(c)) } else { press(w, "a", Some(c)) });
        timer(w, pause).await;
    }
    typing.write(out);
    // The same, faster than anybody types, and the window draws by itself.
    stage(w, "typing");
    for c in "select b.name, max(b.object_id) as m from sys.objects b group by b.name ".repeat(3).chars() {
        send(w, if c == ' ' { "space" } else { "a" }, Some(c));
        timer(w, Duration::from_millis(30)).await;
    }
    stage(w, TIMING);
    // To look for something rare, many short runs are better than a long one.
    if std::env::var_os("APP_MEASURE_TYPING").is_some() {
        return Ok(());
    }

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

    // Typing while the rows of the last query are on the screen.
    stage(w, "typing beside results");
    for c in " where object_id > 5 and name like 'a' ".repeat(4).chars() {
        send(w, if c == ' ' { "space" } else { "a" }, Some(c));
        timer(w, Duration::from_millis(30)).await;
    }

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
    stage(w, TIMING);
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
    stage(w, "scrolling");
    for i in 0..250 {
        let e = ScrollEvent {
            position: middle,
            delta: ScrollDelta::Pixels(point(px(0.0), px(if i % 50 < 40 { -140.0 } else { 75.0 }))),
            ..Default::default()
        };
        let _ = w.1.update(|window, cx| window.dispatch_event(PlatformInput::Scroll(e), cx));
        timer(w, pause).await;
    }
    stage(w, TIMING);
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
    let name = Stage::new(std::sync::Mutex::new(vec![(Instant::now(), "starting")]));
    let named = name.clone();
    let ui = crate::stall::Watched::this_thread();
    let begun = Instant::now();
    // Otherwise a wait of 3 ms takes 15.
    // SAFETY: takes no pointers. Ends with the program.
    unsafe { timeBeginPeriod(1) };
    let waits = std::thread::spawn(move || {
        // With a build beside it, this thread once stood still for 100 ms between
        // reading the clock and asking, and the window got the blame.
        crate::stall::go_first();
        let speed = crate::stall::cycles_per_millisecond();
        let (mut all, mut stalls, mut late) = (vec![], String::new(), Times::new("Questions asked too late", f64::NAN));
        while still.load(Relaxed) {
            let (answer, answered) = std::sync::mpsc::channel();
            let cycles = ui.as_ref().map_or(0, crate::stall::Watched::cycles);
            let load = crate::stall::processors();
            let at = Instant::now();
            if ask.send((at, answer)).is_err() {
                break;
            }
            if at.elapsed() > LATE {
                late.add(at.elapsed());
                let _ = answered.recv();
                continue;
            }
            // Too long: note what is going on, again and again until it is over.
            let mut seen = vec![];
            let answer = loop {
                match answered.recv_timeout(if seen.is_empty() { STALL } else { STALL / 3 }) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        seen.extend(ui.as_ref().filter(|_| seen.len() < 40).map(|u| u.stack()))
                    }
                    r => break r,
                }
            };
            let own = ui.as_ref().map_or(0, crate::stall::Watched::cycles).saturating_sub(cycles) as f64 / speed;
            let own = Duration::from_secs_f64(own / 1000.0);
            let during = stage_since(&named, at);
            if let (Ok(t), false) = (&answer, seen.is_empty()) {
                let now = crate::stall::processors();
                let busy = 100 - 100 * (now.0 - load.0) / (now.1 - load.1).max(1);
                let (t, at) = (t.as_secs_f64() * 1000.0, begun.elapsed().as_secs_f64());
                let _ = writeln!(
                    stalls,
                    "{t:.1} ms at {at:.2} s while {during}, {:.1} ms of it own work, processors {busy}% busy",
                    own.as_secs_f64() * 1000.0
                );
                for (stack, n) in seen {
                    let _ = writeln!(stalls, "  {}", stack[..n].iter().map(|a| crate::stall::place(*a)).collect::<Vec<_>>().join(" "));
                }
            }
            all.extend(answer.map(|t| (during, t, own)));
            std::thread::sleep(Duration::from_millis(1));
        }
        (all, stalls, late)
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
            let Ok((waits, stalls, late)) = cx.background_executor().spawn(async move { waits.join() }).await else {
                std::process::exit(1)
            };
            // A wait can also come from outside: a build that takes the processors,
            // or a lock in the window system, which all programs share. What the
            // thread worked itself is what we can do something about.
            for (title, own) in [("Waits for the UI thread while...", false), ("The part it worked itself while...", true)] {
                let mut stages: Vec<Times> = vec![];
                for (during, waited, worked) in &waits {
                    let i = stages.iter().position(|s| s.what == *during).unwrap_or_else(|| {
                        // Starting and opening a script are not what the budget is about.
                        stages.push(Times::new(during, if ["starting", OPENING, TIMING].contains(during) { f64::NAN } else { 8.0 }));
                        stages.len() - 1
                    });
                    stages[i].add(if own { *worked } else { *waited });
                }
                let _ = writeln!(out, "{title}||||||");
                stages.into_iter().for_each(|s| s.write(&mut out));
            }
            late.write(&mut out);
            if let Err(e) = result {
                let _ = writeln!(out, "FAILED|{e}");
            }
            let _ = std::fs::write(file.with_extension("stalls"), stalls);
            let _ = std::fs::write(&file, out);
            std::process::exit(0);
        })
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;

    #[test]
    fn a_wait_is_blamed_on_what_it_waited_for() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let all = |s: &[(u64, &'static str)]| Stage::new(std::sync::Mutex::new(s.iter().map(|(t, n)| (at(*t), *n)).collect()));
        // Asked right before a script was put in: it was not the typing.
        assert_eq!(stage_since(&all(&[(0, "typing"), (10, OPENING), (30, "typing")]), at(9)), OPENING);
        assert_eq!(stage_since(&all(&[(0, OPENING), (10, "typing")]), at(5)), OPENING);
        assert_eq!(stage_since(&all(&[(0, OPENING), (10, "typing")]), at(11)), "typing");
        assert_eq!(stage_since(&all(&[(5, "starting")]), at(1)), "starting");
    }
}
