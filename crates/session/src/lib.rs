//! Query tabs without a window.
//!
//! Each [`Session`] owns one connection and runs on the engine's threads. The
//! UI sends requests and reads [`Update`]s; it never waits for the server.

use results::{ResultSet, Storage};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tds::{Cancel, Connection, Error, Event, Message, Options, Work};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};
use tsql::sqlcmd::{self, Piece};

mod many;

pub use many::Many;

/// Threads shared by every session.
pub struct Engine {
    runtime: Runtime,
}

/// SQL to run, and where it sits in the editor.
#[derive(Clone, Debug, Default)]
pub struct Script {
    pub text: String,
    /// Editor line the text starts on, from 0. Not 0 when a selection is run,
    /// and `None` for SQL that is not in the editor.
    pub first_line: Option<u32>,
    pub mode: Mode,
    /// What to do instead of running the text, for a script that was written for
    /// `sqlcmd`. The text is then only what the user sees of it.
    pub steps: Option<Vec<Step>>,
}

/// See [`sqlcmd::Step`]. Here it is known how to connect.
#[derive(Clone, Debug)]
pub enum Step {
    Run(Piece),
    Connect { name: String, options: Box<Options>, at: sqlcmd::Place },
    OnError { exit: bool },
}

impl Script {
    fn all_steps(&self) -> std::borrow::Cow<'_, [Step]> {
        if let Some(s) = &self.steps {
            return s.into();
        }
        let piece = |b: tsql::Batch| {
            let line = |l: u32| (0, sqlcmd::Place { file: None, line: l + self.text[..b.text.start].matches('\n').count() as u32 });
            Step::Run(Piece {
                text: self.text[b.text.clone()].into(),
                count: b.count,
                lines: self.first_line.map(line).into_iter().collect(),
            })
        };
        tsql::batches(&self.text, &tsql::lex(&self.text)).into_iter().map(piece).collect::<Vec<_>>().into()
    }
}

/// What to do with a script.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    Run,
    /// Only check the syntax.
    Check,
    /// Ask how it would be run, without running it.
    Estimate,
    /// Run it, and ask how that was done.
    RunWithPlan,
}

impl Mode {
    /// Whether the script really runs.
    pub fn runs(self) -> bool {
        matches!(self, Mode::Run | Mode::RunWithPlan)
    }

    /// The setting of the connection that does it.
    fn setting(self) -> Option<&'static str> {
        match self {
            Mode::Run => None,
            Mode::Check => Some("PARSEONLY"),
            Mode::Estimate => Some("SHOWPLAN_XML"),
            Mode::RunWithPlan => Some("STATISTICS XML"),
        }
    }

    /// Why a script cannot be handled without running it. The server obeys these
    /// settings even while they are on, so a script that turns one off would run
    /// for real from there.
    fn refusal(self, script: &str, tokens: &[tsql::Token]) -> Option<String> {
        let (words, wish): (&[&str], _) = match self {
            Mode::Check => (&["PARSEONLY"], "checked"),
            Mode::Estimate => (&["SHOWPLAN_XML", "SHOWPLAN_ALL", "SHOWPLAN_TEXT"], "estimated"),
            _ => return None,
        };
        let sets_it = |t: &&tsql::Token| t.kind == tsql::Kind::Word && words.iter().any(|w| t.text(script).eq_ignore_ascii_case(w));
        tokens
            .iter()
            .find(sets_it)
            .map(|t| format!("This script sets {} itself, so it cannot be {wish} without running it.", t.text(script).to_uppercase()))
    }
}

/// What a session is asked to do. Requests wait for the one before them.
enum Request {
    Script(Script),
    /// SQL of our own, such as `USE`. Shows nothing but an error.
    Quiet(String),
    /// Whether a transaction is open, asked of the server itself.
    Transaction(oneshot::Sender<bool>),
}

/// Rows of text. NULL is `None`.
type Table = Vec<Vec<Option<String>>>;

/// What the server told us when we connected.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Info {
    pub version: Option<(u8, u8, u16)>,
    pub encrypted: bool,
    /// The server's number for the session.
    pub number: i32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Completed,
    /// Some statement failed.
    Errors,
    Cancelled,
    /// The connection is gone. Temp tables and open transactions went with it.
    Lost,
}

#[derive(Debug)]
pub enum Update {
    Connected(Info),
    /// The session is over.
    ConnectFailed(Error),
    Started,
    Results(Arc<ResultSet>),
    /// An execution plan, as Showplan XML.
    Plan(String),
    RowsAffected(u64),
    Message(Note),
    /// Sent after connecting and after every batch.
    State {
        database: String,
        in_transaction: bool,
    },
    /// What the run did, right before it is finished.
    Statistics(Work),
    Finished {
        outcome: Outcome,
        elapsed: Duration,
    },
    /// The connection went away while nothing was running, and the session is
    /// over. A script that was given to it since then did not run.
    WentAway,
    /// Something other than the user's script failed, such as changing the database.
    Refused(String),
}

/// A server message placed in the script.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Note {
    pub message: Message,
    /// The file it is in, if that is one that the script includes.
    pub file: Option<Arc<str>>,
    /// Its line in the editor or in that file, from 1. `None` for errors inside a
    /// procedure.
    pub line: Option<u32>,
    /// Line the batch starts on, from 1.
    pub batch_line: Option<u32>,
}

/// How long the server may take for our own small requests.
const QUIET_TIMEOUT: Duration = Duration::from_secs(10);

impl Note {
    /// The heading SSMS shows above an error, or `None` for plain output.
    pub fn heading(&self) -> Option<String> {
        let m = &self.message;
        if !m.is_error() {
            return None;
        }
        if m.number == 0 {
            // Ours, not the server's.
            return self.line.map(|l| format!("Line {l}{}", self.file.as_ref().map(|f| format!(" of {f}")).unwrap_or_default()));
        }
        let file = self.file.as_ref().map(|f| format!(" of {f}")).unwrap_or_default();
        let place = match (&m.procedure, self.line) {
            (Some(p), _) => {
                let batch = self.batch_line.map(|l| format!(" [Batch Start Line {l}{file}]")).unwrap_or_default();
                format!("Procedure {}, Line {}{batch}", as_written(p), m.line.unwrap_or(0))
            }
            (None, Some(l)) => format!("Line {l}{file}"),
            (None, None) => "Line unknown".into(),
        };
        Some(format!("Msg {}, Level {}, State {}, {place}", m.number, m.severity, m.state))
    }
}

/// Servers before 2019 fill the name of a temporary procedure up to 128 characters:
/// `#p`, many underscores and a number of eight digits.
fn as_written(name: &str) -> &str {
    let end = name.len().saturating_sub(8);
    match (name.get(..end), name.get(end..)) {
        (Some(start), Some(number)) if name.starts_with('#') && start.ends_with("___") && number.bytes().all(|b| b.is_ascii_hexdigit()) => {
            start.trim_end_matches('_')
        }
        _ => name,
    }
}

/// A query tab's connection. Dropping it cancels the query and disconnects.
pub struct Session {
    requests: UnboundedSender<Request>,
    running: Arc<Mutex<Running>>,
    abandon: watch::Sender<bool>,
}

#[derive(Default)]
struct Running {
    cancel: Cancel,
    /// Scripts sent but not finished.
    busy: bool,
}

impl Engine {
    pub fn new() -> std::io::Result<Self> {
        let runtime = Builder::new_multi_thread().worker_threads(3).thread_name("session").enable_all().build()?;
        Ok(Self { runtime })
    }

    /// Starts connecting. Everything that happens arrives through the receiver,
    /// which can be read from any executor.
    pub fn open(&self, options: Options, memory: usize) -> (Session, UnboundedReceiver<Update>) {
        let (updates, receiver) = unbounded_channel();
        let (requests, asked) = unbounded_channel();
        let running = Arc::new(Mutex::new(Running::default()));
        let r = running.clone();
        let (abandon, abandoned) = watch::channel(false);
        self.runtime.spawn(async move { work(options, memory, asked, updates, r, abandoned).await });
        (Session { requests, running, abandon }, receiver)
    }

    /// Runs other work on the same threads, such as reading the catalog. It goes
    /// on to its end even when nobody waits for the answer any more.
    pub fn spawn<T: Send + 'static>(&self, work: impl Future<Output = T> + Send + 'static) -> oneshot::Receiver<T> {
        let (reply, receiver) = oneshot::channel();
        self.runtime.spawn(async move {
            let _ = reply.send(work.await);
        });
        receiver
    }
}

impl Session {
    /// Runs a script. Returns false if one is already running or the session is over.
    pub fn run(&self, script: Script) -> bool {
        let mut r = lock(&self.running);
        if r.busy {
            return false;
        }
        // A fresh token, so cancelling twice cannot stop the next query.
        *r = Running { cancel: Cancel::default(), busy: true };
        let sent = self.requests.send(Request::Script(script)).is_ok();
        r.busy = sent;
        sent
    }

    /// Runs SQL of our own after what is running now. Only a failure and the
    /// new state are reported.
    pub fn run_quietly(&self, sql: String) {
        let _ = self.requests.send(Request::Quiet(sql));
    }

    /// Asks the server whether a transaction is open. No answer means that the
    /// session is over.
    pub fn has_transaction(&self) -> oneshot::Receiver<bool> {
        let (reply, receiver) = oneshot::channel();
        let _ = self.requests.send(Request::Transaction(reply));
        receiver
    }

    pub fn is_running(&self) -> bool {
        lock(&self.running).busy
    }

    /// Stops the running script, or gives up connecting.
    pub fn cancel(&self) {
        lock(&self.running).cancel.cancel();
    }

    /// Drops the connection without waiting for the server, for when it does
    /// not confirm a cancel. The server undoes unfinished work on its own.
    pub fn disconnect(&self) {
        self.abandon.send_replace(true);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel();
        self.disconnect();
    }
}

fn lock(r: &Mutex<Running>) -> std::sync::MutexGuard<'_, Running> {
    r.lock().unwrap_or_else(PoisonError::into_inner)
}

fn first_table(events: &[Event]) -> Table {
    let Some(set) = events.iter().find_map(|e| if let Event::Results(s) = e { Some(s) } else { None }) else { return vec![] };
    let cell = |r, c| set.full_text(r, c).ok().flatten();
    (0..set.rows()).map(|r| (0..set.columns().len()).map(|c| cell(r, c)).collect()).collect()
}

/// Where the lines of a text are.
#[derive(Clone, Debug, Default)]
enum Lines {
    #[default]
    Nowhere,
    /// See [`Piece`].
    Of(Arc<[(u32, sqlcmd::Place)]>),
}

/// Where the current batch sits, shared with the callback for what arrives.
#[derive(Default)]
struct Place {
    lines: Lines,
    errors: u64,
    /// A plan that is still arriving.
    plan: Option<Arc<ResultSet>>,
    plans: usize,
}

/// Plans kept from one run. A loop makes one for every statement in every round,
/// and nobody looks at thousands of them.
const MOST_PLANS: usize = 200;

/// Plans arrive as a result set of one column with this name.
fn is_plan(s: &ResultSet) -> bool {
    matches!(s.columns(), [c] if c.name == "Microsoft SQL Server 2005 XML Showplan")
}

impl Place {
    /// Takes the plan that has arrived, once something else follows it.
    fn finished_plan(&mut self) -> Option<Update> {
        let set = self.plan.take()?;
        self.plans += 1;
        if self.plans > MOST_PLANS {
            return None;
        }
        let xml: String = (0..set.rows()).filter_map(|r| set.full_text(r, 0).ok().flatten()).collect();
        (!xml.is_empty()).then_some(Update::Plan(xml))
    }
}

type Emit = Arc<dyn Fn(Event) + Send + Sync>;

/// Turns what a connection says into updates.
fn listener(send: impl Fn(Update) + Send + Sync + 'static, place: Arc<Mutex<Place>>) -> Emit {
    Arc::new(move |e| {
        let mut p = locked(&place);
        if let Some(plan) = p.finished_plan() {
            send(plan);
        }
        send(match e {
            Event::Results(s) if is_plan(&s) => {
                p.plan = Some(s);
                return;
            }
            Event::Results(s) => Update::Results(s),
            Event::RowsAffected(n) => Update::RowsAffected(n),
            Event::Message(m) => {
                p.errors += u64::from(m.is_error());
                Update::Message(note(m, &p.lines))
            }
        });
    })
}

fn locked(p: &Mutex<Place>) -> std::sync::MutexGuard<'_, Place> {
    p.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn work(
    options: Options,
    memory: usize,
    mut requests: UnboundedReceiver<Request>,
    updates: UnboundedSender<Update>,
    running: Arc<Mutex<Running>>,
    mut abandoned: watch::Receiver<bool>,
) {
    let place = Arc::new(Mutex::new(Place::default()));
    let out = updates.clone();
    let send = move |u| {
        let _ = out.send(u);
    };
    let emit = listener(send.clone(), place.clone());
    let (cancel, e) = (lock(&running).cancel.clone(), emit.clone());
    let mut c = match Connection::connect(&options, &cancel, move |x| e(x)).await {
        Ok(c) => c,
        Err(e) => return send(Update::ConnectFailed(e)),
    };
    send(Update::Connected(Info { version: c.server_version(), encrypted: c.is_encrypted(), number: c.number() }));
    send(state(&c));

    let mut look = tokio::time::interval(LOOK_EVERY);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // A server that restarts and a computer that slept are noticed here, not
        // when the next query fails.
        let request = tokio::select! {
            biased;
            r = requests.recv() => r,
            _ = look.tick() => {
                if c.went_away() {
                    return send(Update::WentAway);
                }
                continue;
            }
        };
        let Some(request) = request else { break };
        if matches!(request, Request::Script(_)) && c.went_away() {
            lock(&running).busy = false;
            return send(Update::WentAway);
        }
        let script = match request {
            Request::Script(s) => s,
            Request::Quiet(sql) => {
                let r = quietly(&mut c, &sql, &mut abandoned).await;
                send(state(&c));
                if let Err(e) = r {
                    send(Update::Refused(e.to_string()));
                }
                if c.is_dead() || *abandoned.borrow() {
                    return send(Update::Finished { outcome: Outcome::Lost, elapsed: Duration::ZERO });
                }
                continue;
            }
            Request::Transaction(reply) => {
                // With `SET NOEXEC ON` and the like there is no answer, so
                // use what the driver saw.
                let answer = quietly(&mut c, "SELECT @@TRANCOUNT", &mut abandoned).await.ok();
                let count = answer.and_then(|e| first_table(&e).first()?.first()?.as_deref()?.parse::<i32>().ok());
                let _ = reply.send(count.map_or(c.in_transaction(), |n| n > 0));
                continue;
            }
        };
        let started = Instant::now();
        send(Update::Started);
        let run = Run {
            script: &script,
            cancel: lock(&running).cancel.clone(),
            // Results of the previous run live on for as long as the UI shows them.
            storage: Arc::new(Storage::new(memory)),
            place: &place,
            emit: &emit,
            send: &send,
        };
        let (outcome, done) = run.all(&mut c, &mut abandoned).await;
        lock(&running).busy = false;
        send(Update::Statistics(done));
        send(Update::Finished { outcome, elapsed: started.elapsed() });
        if outcome == Outcome::Lost {
            return; // never reconnect silently
        }
    }
    c.close().await;
}

/// One script on its way through a connection.
struct Run<'a> {
    script: &'a Script,
    cancel: Cancel,
    storage: Arc<Storage>,
    place: &'a Arc<Mutex<Place>>,
    emit: &'a Emit,
    send: &'a (dyn Fn(Update) + Send + Sync),
}

impl Run<'_> {
    async fn all(&self, c: &mut Connection, abandoned: &mut watch::Receiver<bool>) -> (Outcome, Work) {
        *locked(self.place) = Place::default();
        let mode = self.script.mode;
        let steps = self.script.all_steps();
        let refusal = steps.iter().find_map(|s| if let Step::Run(p) = s { mode.refusal(&p.text, &tsql::lex(&p.text)) } else { None });
        if let Some(text) = refusal {
            self.fail(text, &Lines::Nowhere);
            return (Outcome::Errors, Work::default());
        }
        if let Err(e) = self.turn(c, true, abandoned).await {
            self.fail(e.to_string(), &Lines::Nowhere);
            // It may have been turned on after all, so make sure.
            let lost = c.is_dead() || *abandoned.borrow() || self.turn(c, false, abandoned).await.is_err();
            return (if lost { Outcome::Lost } else { Outcome::Errors }, Work::default());
        }
        let mut done = Work::default();
        let mut outcome = self.steps(&steps, c, abandoned, &mut done).await;
        if outcome != Outcome::Lost && self.turn(c, false, abandoned).await.is_err() {
            // A session that silently runs nothing would be worse than none.
            outcome = Outcome::Lost;
        }
        let (plans, errors) = {
            let p = locked(self.place);
            (p.plans, p.errors)
        };
        if plans > MOST_PLANS {
            let skipped = plans - MOST_PLANS;
            self.say(format!("{skipped} more execution plans were left out. Only the first {MOST_PLANS} of a run are kept."));
        }
        if outcome == Outcome::Completed && errors > 0 {
            outcome = Outcome::Errors;
        }
        (outcome, done)
    }

    /// Turns what the mode needs on or off.
    async fn turn(&self, c: &mut Connection, on: bool, abandoned: &mut watch::Receiver<bool>) -> Result<(), Error> {
        let Some(setting) = self.script.mode.setting() else { return Ok(()) };
        quietly(c, &format!("SET {setting} {}", if on { "ON" } else { "OFF" }), abandoned).await.map(|_| ())
    }

    fn fail(&self, text: String, lines: &Lines) {
        locked(self.place).errors += 1;
        let line = if matches!(lines, Lines::Nowhere) { None } else { Some(1) };
        (self.send)(Update::Message(note(Message { line, ..own_error(text) }, lines)));
    }

    fn say(&self, text: String) {
        (self.send)(Update::Message(note(Message { severity: 0, ..own_error(text) }, &Lines::Nowhere)));
    }

    async fn steps(&self, steps: &[Step], c: &mut Connection, abandoned: &mut watch::Receiver<bool>, done: &mut Work) -> Outcome {
        // The server that `:connect` named, until the script ends.
        let mut other: Option<(&str, Connection)> = None;
        let mut exit = false;
        let mut outcome = Outcome::Completed;
        for step in steps {
            let r = match step {
                Step::OnError { exit: e } => {
                    exit = *e;
                    None
                }
                Step::Connect { name, options, at } => {
                    self.leave(other.take()).await;
                    match self.connect(name, options, at, abandoned).await {
                        Ok(o) => {
                            other = Some((name, o));
                            None
                        }
                        Err(o) => Some(o),
                    }
                }
                Step::Run(p) => match &mut other {
                    Some((_, o)) => match self.piece(p, o, false, exit, abandoned, done).await {
                        // Only this one went away, not the connection of the tab.
                        Some(Outcome::Lost) if !*abandoned.borrow() => {
                            other = None;
                            Some(Outcome::Errors)
                        }
                        r => r,
                    },
                    None => self.piece(p, c, true, exit, abandoned, done).await,
                },
            };
            if let Some(o) = r {
                outcome = o;
                break;
            }
        }
        self.leave(other).await;
        outcome
    }

    async fn connect(
        &self,
        name: &str,
        options: &Options,
        at: &sqlcmd::Place,
        abandoned: &mut watch::Receiver<bool>,
    ) -> Result<Connection, Outcome> {
        self.say(format!("Connecting to {name}..."));
        let (emit, lines) = (self.emit.clone(), Lines::Of(Arc::new([(0, at.clone())])));
        locked(self.place).lines = lines.clone();
        let r = tokio::select! {
            r = Connection::connect(options, &self.cancel, move |e| emit(e)) => r,
            _ = abandoned.wait_for(|a| *a) => return Err(Outcome::Lost),
        };
        let failed = |e: Error| match e {
            Error::Cancelled => Outcome::Cancelled,
            e => {
                self.fail(format!("{name} cannot be used: {e}"), &lines);
                Outcome::Errors
            }
        };
        let mut o = r.map_err(failed)?;
        self.turn(&mut o, true, abandoned).await.map_err(failed)?;
        Ok(o)
    }

    async fn leave(&self, other: Option<(&str, Connection)>) {
        let Some((name, o)) = other else { return };
        if o.in_transaction() {
            self.say(format!("The script left a transaction open on {name}. The server undoes it."));
        }
        o.close().await;
    }

    /// Runs a batch as often as it asks for. Returns how the script ends, if it does.
    async fn piece(
        &self,
        p: &Piece,
        c: &mut Connection,
        ours: bool,
        exit: bool,
        abandoned: &mut watch::Receiver<bool>,
        done: &mut Work,
    ) -> Option<Outcome> {
        locked(self.place).lines = Lines::Of(p.lines.clone());
        for _ in 0..if self.script.mode.runs() { p.count } else { 1 } {
            let (before, errors) = (c.work(), locked(self.place).errors);
            let r = tokio::select! {
                r = c.run(&p.text, &self.cancel, &self.storage) => r,
                _ = abandoned.wait_for(|a| *a) => return Some(Outcome::Lost),
            };
            *done += c.work().since(&before);
            if let Some(plan) = locked(self.place).finished_plan() {
                (self.send)(plan);
            }
            if ours {
                (self.send)(state(c));
            }
            match r {
                Ok(()) => {}
                Err(Error::Cancelled) if !c.is_dead() => return Some(Outcome::Cancelled),
                Err(e) => {
                    self.fail(e.to_string(), &Lines::Of(p.lines.clone()));
                    return Some(if c.is_dead() { Outcome::Lost } else { Outcome::Errors });
                }
            }
            if exit && locked(self.place).errors > errors {
                self.say("The script ends here, because it says :on error exit.".into());
                return Some(Outcome::Errors);
            }
        }
        None
    }
}

/// How often an idle connection is looked at. That costs nothing on the network.
const LOOK_EVERY: Duration = Duration::from_secs(3);

/// Runs SQL of our own, and gives up when the server takes too long.
async fn quietly(c: &mut Connection, sql: &str, abandoned: &mut watch::Receiver<bool>) -> Result<Vec<Event>, Error> {
    let cancel = Cancel::default();
    let mut run = std::pin::pin!(c.run_quietly(sql, &cancel));
    tokio::select! {
        r = &mut run => return r,
        () = tokio::time::sleep(QUIET_TIMEOUT) => cancel.cancel(),
        _ = abandoned.wait_for(|a| *a) => return Err(Error::Cancelled),
    }
    tokio::select! {
        r = &mut run => match r {
            Err(Error::Cancelled) => Err(Error::Connection("The server did not answer in time.".into())),
            r => r,
        },
        _ = abandoned.wait_for(|a| *a) => Err(Error::Cancelled),
    }
}

fn own_error(text: String) -> Message {
    Message { number: 0, severity: 20, state: 0, procedure: None, line: None, text }
}

fn state(c: &Connection) -> Update {
    Update::State { database: c.database().to_string(), in_transaction: c.in_transaction() }
}

fn note(message: Message, lines: &Lines) -> Note {
    let place = |line| if let Lines::Of(l) = lines { sqlcmd::place_of(l, line) } else { None };
    // PRINT reports line 0 on some servers; that is not a place in the text.
    let line = message.line.and_then(|l| u32::try_from(l).ok()).filter(|l| *l > 0 && message.procedure.is_none());
    let (at, start) = (line.and_then(|l| place(l - 1)), place(0));
    let file = at.as_ref().or(start.as_ref()).and_then(|p| p.file.clone());
    Note { message, file, line: at.map(|p| p.line + 1), batch_line: start.map(|p| p.line + 1) }
}
