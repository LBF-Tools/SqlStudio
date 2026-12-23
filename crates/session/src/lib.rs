//! Query tabs without a window.
//!
//! Each [`Session`] owns one connection and runs on the engine's threads. The
//! UI sends requests and reads [`Update`]s; it never waits for the server.

use results::{ResultSet, Storage};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tds::{Cancel, Connection, Error, Event, Message, Options};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};

/// Threads shared by every session.
pub struct Engine {
    runtime: Runtime,
}

/// SQL to run, and where it sits in the editor.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Script {
    pub text: String,
    /// Editor line the text starts on, from 0. Not 0 when a selection is run,
    /// and `None` for SQL that is not in the editor.
    pub first_line: Option<u32>,
    /// Only check the syntax.
    pub parse_only: bool,
}

/// What a session is asked to do. Requests wait for the one before them.
enum Request {
    Script(Script),
    /// SQL of our own, such as `USE`. Shows nothing but an error.
    Quiet(String),
    /// Whether a transaction is open, asked of the server itself.
    Transaction(oneshot::Sender<bool>),
}

/// Rows of text from [`Engine::query`]. NULL is `None`.
pub type Table = Vec<Vec<Option<String>>>;

/// What the server told us when we connected.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Info {
    pub version: Option<(u8, u8, u16)>,
    pub encrypted: bool,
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
    RowsAffected(u64),
    Message(Note),
    /// Sent after connecting and after every batch.
    State {
        database: String,
        in_transaction: bool,
    },
    Finished {
        outcome: Outcome,
        elapsed: Duration,
    },
    /// Something other than the user's script failed, such as changing the database.
    Refused(String),
}

/// A server message placed in the editor.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Note {
    pub message: Message,
    /// Editor line, from 1. `None` for errors inside a procedure.
    pub editor_line: Option<u32>,
    /// Editor line the batch starts on, from 1.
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
        let place = match (&m.procedure, self.editor_line) {
            (Some(p), _) => {
                let batch = self.batch_line.map(|l| format!(" [Batch Start Line {l}]")).unwrap_or_default();
                format!("Procedure {p}, Line {}{batch}", m.line.unwrap_or(0))
            }
            (None, Some(l)) => format!("Line {l}"),
            (None, None) => "Line unknown".into(),
        };
        Some(format!("Msg {}, Level {}, State {}, {place}", m.number, m.severity, m.state))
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

    /// Runs one query on a connection of its own and returns the first result.
    /// The user's session is not touched, whatever state it is in.
    pub fn query(&self, options: Options, sql: &'static str) -> oneshot::Receiver<Result<Table, String>> {
        let (reply, receiver) = oneshot::channel();
        self.runtime.spawn(async move {
            let cancel = Cancel::default();
            let work = async {
                let mut c = Connection::connect(&options, &cancel, |_| {}).await?;
                let events = c.run_quietly(sql, &cancel).await?;
                c.close().await;
                Ok(events)
            };
            let events: Result<_, Error> = match tokio::time::timeout(QUIET_TIMEOUT * 2, work).await {
                Ok(r) => r,
                Err(_) => Err(Error::Connection("The server did not answer in time.".into())),
            };
            let _ = reply.send(events.map(|e| first_table(&e)).map_err(|e| e.to_string()));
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

/// Where the current batch sits, shared with the message callback.
#[derive(Clone, Copy, Default)]
struct Place {
    /// Editor lines before the batch.
    before: Option<u32>,
    errors: bool,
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
    let (out, p) = (updates.clone(), place.clone());
    let emit = move |e| {
        let _ = out.send(match e {
            Event::Results(s) => Update::Results(s),
            Event::RowsAffected(n) => Update::RowsAffected(n),
            Event::Message(m) => {
                let mut p = p.lock().unwrap_or_else(PoisonError::into_inner);
                p.errors |= m.is_error();
                Update::Message(note(m, p.before))
            }
        });
    };
    let cancel = lock(&running).cancel.clone();
    let mut c = match Connection::connect(&options, &cancel, emit).await {
        Ok(c) => c,
        Err(e) => {
            let _ = updates.send(Update::ConnectFailed(e));
            return;
        }
    };
    let _ = updates.send(Update::Connected(Info { version: c.server_version(), encrypted: c.is_encrypted() }));
    let _ = updates.send(state(&c));

    while let Some(request) = requests.recv().await {
        let script = match request {
            Request::Script(s) => s,
            Request::Quiet(sql) => {
                let r = quietly(&mut c, &sql, &mut abandoned).await;
                let _ = updates.send(state(&c));
                if let Err(e) = r {
                    let _ = updates.send(Update::Refused(e.to_string()));
                }
                if c.is_dead() || *abandoned.borrow() {
                    let _ = updates.send(Update::Finished { outcome: Outcome::Lost, elapsed: Duration::ZERO });
                    return;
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
        let _ = updates.send(Update::Started);
        let cancel = lock(&running).cancel.clone();
        // Results of the previous run live on for as long as the UI shows them.
        let storage = Arc::new(Storage::new(memory));
        *place.lock().unwrap_or_else(PoisonError::into_inner) = Place::default();
        let mut outcome = Outcome::Completed;
        let tokens = tsql::lex(&script.text);
        if script.parse_only {
            // The server obeys this setting while it parses, so a script that
            // turns it off would run for real.
            let sets_it = |t: &tsql::Token| t.kind == tsql::Kind::Word && t.text(&script.text).eq_ignore_ascii_case("PARSEONLY");
            let refusal = if tokens.iter().any(sets_it) {
                Some("This script sets PARSEONLY itself, so it cannot be checked without running it.".to_string())
            } else {
                quietly(&mut c, "SET PARSEONLY ON", &mut abandoned).await.err().map(|e| e.to_string())
            };
            if let Some(text) = refusal {
                let _ = updates.send(Update::Message(note(own_error(text), None)));
                lock(&running).busy = false;
                let _ = updates.send(Update::Finished { outcome: Outcome::Errors, elapsed: started.elapsed() });
                continue;
            }
        }
        'script: for b in tsql::batches(&script.text, &tokens) {
            let before = script.first_line.map(|l| l + script.text[..b.text.start].matches('\n').count() as u32);
            place.lock().unwrap_or_else(PoisonError::into_inner).before = before;
            for _ in 0..if script.parse_only { 1 } else { b.count } {
                let r = tokio::select! {
                    r = c.run(&script.text[b.text.clone()], &cancel, &storage) => r,
                    _ = abandoned.wait_for(|a| *a) => {
                        outcome = Outcome::Lost;
                        break 'script;
                    }
                };
                let _ = updates.send(state(&c));
                match r {
                    Ok(()) => {}
                    Err(Error::Cancelled) if !c.is_dead() => {
                        outcome = Outcome::Cancelled;
                        break 'script;
                    }
                    Err(e) => {
                        let _ = updates.send(Update::Message(note(own_error(e.to_string()), before)));
                        outcome = if c.is_dead() { Outcome::Lost } else { Outcome::Errors };
                        break 'script;
                    }
                }
            }
        }
        if script.parse_only && outcome != Outcome::Lost && quietly(&mut c, "SET PARSEONLY OFF", &mut abandoned).await.is_err() {
            // A session that silently runs nothing would be worse than none.
            outcome = Outcome::Lost;
        }
        if outcome == Outcome::Completed && place.lock().unwrap_or_else(PoisonError::into_inner).errors {
            outcome = Outcome::Errors;
        }
        lock(&running).busy = false;
        let _ = updates.send(Update::Finished { outcome, elapsed: started.elapsed() });
        if outcome == Outcome::Lost {
            return; // never reconnect silently
        }
    }
    c.close().await;
}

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

fn note(message: Message, before: Option<u32>) -> Note {
    // PRINT reports line 0 on some servers; that is not a place in the text.
    let line = message.line.and_then(|l| u32::try_from(l).ok()).filter(|l| *l > 0);
    let editor_line = if message.procedure.is_none() { line.zip(before).map(|(l, b)| l + b) } else { None };
    Note { message, editor_line, batch_line: before.map(|b| b + 1) }
}
