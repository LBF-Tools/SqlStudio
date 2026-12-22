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
use tokio::sync::watch;

/// Threads shared by every session.
pub struct Engine {
    runtime: Runtime,
}

/// SQL to run, and where it sits in the editor.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Script {
    pub text: String,
    /// Editor line the text starts on, from 0. Not 0 when a selection is run.
    pub first_line: u32,
}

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
}

/// A server message placed in the editor.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Note {
    pub message: Message,
    /// Editor line, from 1. `None` for errors inside a procedure.
    pub editor_line: Option<u32>,
    /// Editor line the batch starts on, from 1.
    pub batch_line: u32,
}

impl Note {
    /// The heading SSMS shows above an error, or `None` for plain output.
    pub fn heading(&self) -> Option<String> {
        let m = &self.message;
        if !m.is_error() {
            return None;
        }
        let place = match (&m.procedure, self.editor_line) {
            (Some(p), _) => format!("Procedure {p}, Line {} [Batch Start Line {}]", m.line.unwrap_or(0), self.batch_line),
            (None, Some(l)) => format!("Line {l}"),
            (None, None) => "Line unknown".into(),
        };
        Some(format!("Msg {}, Level {}, State {}, {place}", m.number, m.severity, m.state))
    }
}

/// A query tab's connection. Dropping it cancels the query and disconnects.
pub struct Session {
    requests: UnboundedSender<Script>,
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
        let (requests, scripts) = unbounded_channel();
        let running = Arc::new(Mutex::new(Running::default()));
        let r = running.clone();
        let (abandon, abandoned) = watch::channel(false);
        self.runtime.spawn(async move { work(options, memory, scripts, updates, r, abandoned).await });
        (Session { requests, running, abandon }, receiver)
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
        let sent = self.requests.send(script).is_ok();
        r.busy = sent;
        sent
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

/// Where the current batch sits, shared with the message callback.
#[derive(Clone, Copy, Default)]
struct Place {
    /// Editor lines before the batch.
    before: u32,
    errors: bool,
}

async fn work(
    options: Options,
    memory: usize,
    mut scripts: UnboundedReceiver<Script>,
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

    while let Some(script) = scripts.recv().await {
        let started = Instant::now();
        let _ = updates.send(Update::Started);
        let cancel = lock(&running).cancel.clone();
        // Results of the previous run live on for as long as the UI shows them.
        let storage = Arc::new(Storage::new(memory));
        *place.lock().unwrap_or_else(PoisonError::into_inner) = Place::default();
        let mut outcome = Outcome::Completed;
        let tokens = tsql::lex(&script.text);
        'script: for b in tsql::batches(&script.text, &tokens) {
            let before = script.first_line + script.text[..b.text.start].matches('\n').count() as u32;
            place.lock().unwrap_or_else(PoisonError::into_inner).before = before;
            for _ in 0..b.count {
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
                        let text = e.to_string();
                        let _ = updates.send(Update::Message(note(
                            Message { number: 0, severity: 20, state: 0, procedure: None, line: None, text },
                            before,
                        )));
                        outcome = if c.is_dead() { Outcome::Lost } else { Outcome::Errors };
                        break 'script;
                    }
                }
            }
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

fn state(c: &Connection) -> Update {
    Update::State { database: c.database().to_string(), in_transaction: c.in_transaction() }
}

fn note(message: Message, before: u32) -> Note {
    // PRINT reports line 0 on some servers; that is not a place in the text.
    let line = message.line.and_then(|l| u32::try_from(l).ok()).filter(|l| *l > 0);
    let editor_line = if message.procedure.is_none() { line.map(|l| l + before) } else { None };
    Note { message, editor_line, batch_line: before + 1 }
}
