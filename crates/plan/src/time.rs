//! How long each operator took by itself.
//!
//! In row mode the server reports an operator's time together with everything
//! below it, in batch mode without. Exchanges between threads mostly report how
//! long they waited, and thread 0 of a parallel plan only coordinates. The rules
//! for taking these apart are ported from Performance Studio, Copyright (c) 2026
//! Erik Darling, Darling Data LLC, MIT License (`PlanAnalyzer.Timing.cs`); they
//! go back to <https://www.sql.kiwi/2021/03/understanding-execution-plan-timings/>.

use crate::{Actual, Node, Statement, Thread};
use std::collections::HashMap;

pub(crate) fn fill(s: &mut Statement) {
    // Costs first; they are there in any case.
    for i in 0..s.nodes.len() {
        let below: f64 = s.nodes[i].children.iter().map(|c| s.nodes[*c].total_cost).sum();
        s.nodes[i].cost = (s.nodes[i].total_cost - below).max(0.0);
    }
    let own: Vec<Option<(f64, f64)>> = (0..s.nodes.len()).map(|i| s.nodes[i].actual.as_ref().map(|a| own_times(&s.nodes, i, a))).collect();
    for (n, own) in s.nodes.iter_mut().zip(own) {
        if let (Some(a), Some((elapsed, cpu))) = (&mut n.actual, own) {
            (a.self_elapsed, a.self_cpu) = (elapsed, cpu);
        }
    }
    let by_time = s.by_time();
    let longest = s.nodes.iter().filter_map(|n| n.actual.as_ref()).map(|a| a.elapsed).fold(0.0, f64::max);
    let whole =
        if by_time { s.time.map_or(0.0, |t| t.elapsed).max(longest) } else { s.nodes.first().map_or(0.0, |n| n.total_cost).max(s.cost) };
    for n in &mut s.nodes {
        let part = if by_time { n.actual.as_ref().map_or(0.0, |a| a.self_elapsed) } else { n.cost };
        n.share = if whole > 0.0 { (part / whole).clamp(0.0, 1.0) } else { 0.0 };
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Clock {
    Elapsed,
    /// For an operator that spilled: the exchange below it then reports the time
    /// of the spill as its own, so the threads below the exchange count instead.
    ElapsedBelowExchange,
    Cpu,
}

impl Clock {
    fn of(self, t: &Thread) -> f64 {
        if self == Clock::Cpu { t.cpu } else { t.elapsed }
    }
    fn total(self, a: &Actual) -> f64 {
        if self == Clock::Cpu { a.cpu } else { a.elapsed }
    }
}

fn own_times(nodes: &[Node], i: usize, a: &Actual) -> (f64, f64) {
    let n = &nodes[i];
    if n.batch_mode {
        return (a.elapsed, a.cpu);
    }
    // Only the coordinator: its time is the clock of the whole branch below.
    if n.is_exchange() && !a.threads.is_empty() && a.threads.iter().all(|t| t.id == 0) {
        return (0.0, 0.0);
    }
    // The time of a sort or hash that spilled also shows up in the exchange that
    // feeds it. It belongs to the one that spilled.
    let feeds_a_spill = n.parent.is_some_and(|p| nodes[p].spilled() && !nodes[p].is_exchange());
    if n.is_exchange() && feeds_a_spill && !n.findings.iter().any(|f| f.title == EXCHANGE_SPILL) {
        return (0.0, by_thread(nodes, i, a, Clock::Cpu).into_iter().sum());
    }
    if a.threads.len() > 1 {
        let clock = if n.spilled() { Clock::ElapsedBelowExchange } else { Clock::Elapsed };
        let elapsed = by_thread(nodes, i, a, clock).into_iter().fold(0.0, f64::max);
        return (elapsed, by_thread(nodes, i, a, Clock::Cpu).into_iter().sum());
    }
    let below = |clock| n.children.iter().map(|c| serial(nodes, *c, clock)).sum::<f64>();
    ((a.elapsed - below(Clock::Elapsed)).max(0.0), (a.cpu - below(Clock::Cpu)).max(0.0))
}

/// The threads that did the work.
fn workers(a: &Actual) -> impl Iterator<Item = &Thread> {
    let any = a.threads.iter().any(|t| t.id > 0);
    a.threads.iter().filter(move |t| !any || t.id > 0)
}

/// What a child takes off its parent when there is one thread.
fn serial(nodes: &[Node], i: usize, clock: Clock) -> f64 {
    let n = &nodes[i];
    if n.is_exchange() && !n.children.is_empty() {
        return n.children.iter().map(|c| serial(nodes, *c, clock)).fold(0.0, f64::max);
    }
    match &n.actual {
        Some(a) if n.batch_mode => {
            // Batch operators work side by side, so the times of all of them count.
            clock.total(a) + n.children.iter().filter(|c| !nodes[**c].is_exchange()).map(|c| serial(nodes, *c, clock)).sum::<f64>()
        }
        Some(a) if clock.total(a) > 0.0 => clock.total(a),
        // A Compute Scalar reports nothing, so look below it.
        _ => n.children.iter().map(|c| serial(nodes, *c, clock)).sum(),
    }
}

/// The own time on each thread.
fn by_thread(nodes: &[Node], i: usize, a: &Actual, clock: Clock) -> Vec<f64> {
    let (mut below, mut everywhere) = (HashMap::new(), 0.0);
    for c in &nodes[i].children {
        if nodes[i].is_exchange() && clock != Clock::Cpu {
            // What an exchange reads from runs on other threads.
            everywhere += slowest_thread(nodes, *c, Clock::ElapsedBelowExchange);
        } else {
            add_child(nodes, *c, clock, &mut below, &mut everywhere);
        }
    }
    workers(a).map(|t| (clock.of(t) - below.get(&t.id).copied().unwrap_or(0.0) - everywhere).max(0.0)).collect()
}

fn slowest_thread(nodes: &[Node], i: usize, clock: Clock) -> f64 {
    let (mut threads, mut everywhere) = (HashMap::new(), 0.0);
    add_child(nodes, i, clock, &mut threads, &mut everywhere);
    threads.into_values().fold(0.0, f64::max) + everywhere
}

/// What a child takes off each thread of its parent, and off all of them alike.
fn add_child(nodes: &[Node], i: usize, clock: Clock, below: &mut HashMap<u32, f64>, everywhere: &mut f64) {
    let n = &nodes[i];
    let mut add = |a: &Actual| workers(a).for_each(|t| *below.entry(t.id).or_default() += clock.of(t));
    if n.is_exchange() && !n.children.is_empty() {
        if clock == Clock::ElapsedBelowExchange {
            *everywhere += n.children.iter().map(|c| slowest_thread(nodes, *c, clock)).fold(0.0, f64::max);
        } else if let Some(a) = &n.actual {
            add(a);
        }
        return;
    }
    let deeper = match &n.actual {
        Some(a) if n.batch_mode => {
            add(a);
            n.children.iter().filter(|c| !nodes[**c].is_exchange()).copied().collect()
        }
        Some(a) if clock.total(a) > 0.0 => {
            add(a);
            vec![]
        }
        _ => n.children.clone(),
    };
    for c in deeper {
        add_child(nodes, c, clock, below, everywhere);
    }
}

impl Node {
    pub(crate) fn spilled(&self) -> bool {
        self.findings.iter().any(|f| f.title == SPILL)
    }
}

/// The title of the finding for a sort or hash that ran out of memory.
pub(crate) const SPILL: &str = "Spill to tempdb";
pub(crate) const EXCHANGE_SPILL: &str = "Exchange spill";
