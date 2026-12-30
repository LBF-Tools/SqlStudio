//! One script on many servers at once.

use crate::{Engine, Mode, Note, Outcome, Place, Run, Script, Step, Update, listener};
use results::{ResultSet, Storage, fits, join};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tds::{Cancel, Connection, Message, Options, Work};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

/// Servers asked at the same time.
const AT_ONCE: usize = 8;

/// A run on many servers. Dropping it stops them all.
pub struct Many {
    cancel: Cancel,
    abandon: watch::Sender<bool>,
}

impl Many {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Does not wait for servers that do not confirm a cancel.
    pub fn disconnect(&self) {
        self.abandon.send_replace(true);
    }
}

impl Drop for Many {
    fn drop(&mut self) {
        self.cancel();
        self.disconnect();
    }
}

/// The batch a result came from, and which one of that batch it was. Counted through, an
/// error on one server would put all that comes later beside something else.
type At = (usize, usize);

/// How it went on one server.
struct Answer {
    /// Its place in the list.
    number: usize,
    outcome: Outcome,
    results: Vec<(At, Arc<ResultSet>)>,
    work: Work,
}

impl Engine {
    /// Runs a script on every server, each with its name and over a connection of
    /// its own. What a server says arrives when it has finished. The results come
    /// last: those with the same columns are joined, with the name in front.
    pub fn run_on_many(&self, targets: Vec<(String, Options)>, script: Script, memory: usize) -> (Many, UnboundedReceiver<Update>) {
        let (updates, receiver) = unbounded_channel();
        let (abandon, abandoned) = watch::channel(false);
        let cancel = Cancel::default();
        let many = Many { cancel: cancel.clone(), abandon };
        self.runtime.spawn(all(targets, script, memory, cancel, abandoned, updates));
        (many, receiver)
    }
}

async fn all(
    targets: Vec<(String, Options)>,
    mut script: Script,
    memory: usize,
    cancel: Cancel,
    abandoned: watch::Receiver<bool>,
    updates: UnboundedSender<Update>,
) {
    let started = Instant::now();
    let _ = updates.send(Update::Started);
    script.mode = Mode::Run;
    if script.steps.iter().flatten().any(|s| matches!(s, Step::Connect { .. })) {
        say(&updates, "This script connects to servers by itself, so it cannot run on several of them.".into(), true);
        let _ = updates.send(Update::Finished { outcome: Outcome::Errors, elapsed: started.elapsed() });
        return;
    }
    let (script, storage, free) = (Arc::new(script), Arc::new(Storage::new(memory)), Arc::new(Semaphore::new(AT_ONCE)));
    let mut work = JoinSet::new();
    for (number, (name, options)) in targets.iter().cloned().enumerate() {
        let (script, storage, free) = (script.clone(), storage.clone(), free.clone());
        let (cancel, abandoned, updates) = (cancel.clone(), abandoned.clone(), updates.clone());
        work.spawn(async move {
            // It is never closed.
            let _place = free.acquire_owned().await;
            one(number, name, options, script, storage, cancel, abandoned, updates).await
        });
    }
    let mut answers = vec![];
    while let Some(a) = work.join_next().await {
        // A failure of ours on one server is no reason to lose the others.
        answers.extend(a.ok());
    }
    let missing = targets.len() - answers.len();
    if missing > 0 {
        say(&updates, format!("{missing} servers gave no answer because of a failure in this program."), true);
    }
    answers.sort_by_key(|a| a.number);

    let mut total = Work::default();
    for a in &answers {
        let waited = total.waited.max(a.work.waited);
        total += a.work;
        // They waited at the same time.
        total.waited = waited;
    }
    let any = |o: Outcome| answers.iter().any(|a| a.outcome == o);
    let mut outcome = if any(Outcome::Cancelled) {
        Outcome::Cancelled
    } else if missing > 0 || any(Outcome::Errors) {
        Outcome::Errors
    } else {
        Outcome::Completed
    };
    let names: Vec<String> = targets.into_iter().map(|t| t.0).collect();
    let sets = answers.into_iter().map(|a| (names[a.number].clone(), a.results)).collect();
    let joined = tokio::task::spawn_blocking(move || join_all(sets, &storage)).await;
    match joined.map_err(std::io::Error::other).and_then(|j| j) {
        Ok((sets, notes)) => {
            notes.into_iter().for_each(|n| say(&updates, n, false));
            sets.into_iter().for_each(|s| drop(updates.send(Update::Results(s))));
        }
        Err(e) => {
            say(&updates, format!("The results could not be put together: {e}"), true);
            outcome = Outcome::Errors;
        }
    }
    let _ = updates.send(Update::Statistics(total));
    let _ = updates.send(Update::Finished { outcome, elapsed: started.elapsed() });
}

type Named = (String, Vec<(At, Arc<ResultSet>)>);

/// The first results of all servers together, then the second ones, and so on.
fn join_all(mut answers: Vec<Named>, storage: &Arc<Storage>) -> std::io::Result<(Vec<Arc<ResultSet>>, Vec<String>)> {
    let (mut out, mut notes) = (vec![], vec![]);
    let places: BTreeSet<At> = answers.iter().flat_map(|a| &a.1).map(|r| r.0).collect();
    for (n, at) in places.into_iter().enumerate() {
        let mut groups: Vec<Vec<(String, Arc<ResultSet>)>> = vec![];
        for (name, sets) in &mut answers {
            // Taken out, so that the memory is free once it is joined.
            let Ok(i) = sets.binary_search_by_key(&at, |s| s.0) else { continue };
            let set = std::mem::replace(&mut sets[i].1, ResultSet::new(vec![], storage.clone()).0);
            match groups.iter_mut().find(|g| fits(&g[0].1, &set)) {
                Some(g) => g.push((name.clone(), set)),
                None => groups.push(vec![(name.clone(), set)]),
            }
        }
        if groups.len() > 1 {
            let odd: Vec<&str> = groups[1..].iter().flatten().map(|g| g.0.as_str()).collect();
            notes.push(format!("Result {} has other columns on {}, so it is shown apart.", n + 1, odd.join(", ")));
        }
        for g in groups {
            out.push(join("Server", &g, storage)?);
        }
    }
    Ok((out, notes))
}

#[expect(clippy::too_many_arguments, reason = "all of it belongs to one task")]
async fn one(
    number: usize,
    name: String,
    options: Options,
    script: Arc<Script>,
    storage: Arc<Storage>,
    cancel: Cancel,
    mut abandoned: watch::Receiver<bool>,
    updates: UnboundedSender<Update>,
) -> Answer {
    let started = Instant::now();
    let mut answer = Answer { number, outcome: Outcome::Cancelled, results: vec![], work: Work::default() };
    if cancel.is_cancelled() {
        return answer; // it never began
    }
    let kept = Arc::new(Mutex::new(vec![]));
    let k = kept.clone();
    let send = move |u| k.lock().unwrap_or_else(PoisonError::into_inner).push(u);
    let place = Arc::new(Mutex::new(Place::default()));
    let emit = listener(send.clone(), place.clone());
    let e = emit.clone();
    let connected = tokio::select! {
        r = Connection::connect(&options, &cancel, move |x| e(x)) => r,
        _ = abandoned.wait_for(|a| *a) => return answer,
    };
    let mut c = match connected {
        Ok(c) => c,
        Err(tds::Error::Cancelled) => return answer,
        Err(e) => {
            say(&updates, format!("{name}: {e}"), true);
            answer.outcome = Outcome::Errors;
            return answer;
        }
    };
    let run = Run { script: &script, cancel, storage, place: &place, emit: &emit, send: &send };
    let (outcome, work) = run.all(&mut c, &mut abandoned).await;
    (answer.outcome, answer.work) = (outcome, work);
    if outcome == Outcome::Lost {
        // Unless we left it ourselves.
        answer.outcome = if *abandoned.borrow() { Outcome::Cancelled } else { Outcome::Errors };
    }
    let how = match answer.outcome {
        Outcome::Completed => "done",
        Outcome::Cancelled => "stopped",
        Outcome::Errors | Outcome::Lost => "failed",
    };
    say(&updates, format!("{name}: {how} after {}", seconds(started.elapsed())), false);
    let mut at = (0, 0);
    for u in std::mem::take(&mut *kept.lock().unwrap_or_else(PoisonError::into_inner)) {
        match u {
            Update::Results(s) => {
                answer.results.push((at, s));
                at.1 += 1;
            }
            // It comes after every batch.
            Update::State { .. } => at = (at.0 + 1, 0),
            u @ (Update::Message(_) | Update::RowsAffected(_)) => drop(updates.send(u)),
            _ => {}
        }
    }
    if outcome != Outcome::Lost {
        if c.in_transaction() {
            say(&updates, format!("The script left a transaction open on {name}. The server undoes it."), false);
        }
        c.close().await;
    }
    answer
}

fn seconds(d: Duration) -> String {
    if d < Duration::from_secs(1) { format!("{} ms", d.as_millis()) } else { format!("{:.1} s", d.as_secs_f64()) }
}

fn say(updates: &UnboundedSender<Update>, text: String, error: bool) {
    let message = Message { number: 0, severity: if error { 20 } else { 0 }, state: 0, procedure: None, line: None, text };
    let _ = updates.send(Update::Message(Note { message, file: None, line: None, batch_line: None }));
}
