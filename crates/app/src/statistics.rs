//! What the last runs of a tab cost, beside each other.

use results::{Column, ResultSet, Storage, Type};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tds::Work;

/// Runs that are kept, as in SSMS.
const KEPT: usize = 10;

/// One run.
#[derive(Clone, Copy, Debug)]
pub struct Cost {
    pub work: Work,
    pub results: usize,
    pub elapsed: Duration,
}

/// The newest first, with the number of each.
#[derive(Default)]
pub struct Costs {
    runs: VecDeque<(u32, Cost)>,
    count: u32,
}

type Measure = (&'static str, fn(&Cost) -> f64);

const MEASURES: [Measure; 12] = [
    ("Time in total (ms)", |c| milliseconds(c.elapsed)),
    ("Waiting for the server and the network (ms)", |c| milliseconds(c.work.waited)),
    ("Reading the answers here (ms)", |c| milliseconds(c.elapsed.saturating_sub(c.work.waited))),
    ("Requests to the server", |c| c.work.requests as f64),
    ("Results", |c| c.results as f64),
    ("Rows received", |c| c.work.rows as f64),
    ("Rows changed", |c| c.work.changed as f64),
    ("Bytes sent", |c| c.work.bytes_sent as f64),
    ("Bytes received", |c| c.work.bytes_received as f64),
    ("Packets sent", |c| c.work.packets_sent as f64),
    ("Packets received", |c| c.work.packets_received as f64),
    ("Bytes received for each row", |c| if c.work.rows == 0 { 0.0 } else { (c.work.bytes_received as f64 / c.work.rows as f64).round() }),
];

/// With one decimal, which is all that a clock is good for.
fn milliseconds(d: Duration) -> f64 {
    tenths(d.as_secs_f64() * 1000.0)
}

fn tenths(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

impl Costs {
    pub fn add(&mut self, c: Cost) {
        self.count += 1;
        self.runs.push_front((self.count, c));
        self.runs.truncate(KEPT);
    }

    /// A row for each measure, a column for each run, and the average.
    pub fn table(&self) -> Arc<ResultSet> {
        let column = |name: String, ty| Column { name, type_name: "".into(), ty, nullable: false };
        let mut columns = vec![column("Measure".into(), Type::Text)];
        columns.extend(self.runs.iter().map(|r| column(format!("Run {}", r.0), Type::Float)));
        columns.push(column("Average".into(), Type::Float));
        let (set, mut w) = ResultSet::new(columns, Arc::new(Storage::new(1 << 20)));
        for (name, of) in MEASURES {
            w.str(0, name);
            let mut sum = 0.0;
            for (i, (_, c)) in self.runs.iter().enumerate() {
                sum += of(c);
                w.f64(i + 1, of(c));
            }
            w.f64(self.runs.len() + 1, tenths(sum / self.runs.len().max(1) as f64));
            // It stays in memory, so nothing can fail.
            let _ = w.end_row();
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_run_comes_first() {
        let mut c = Costs::default();
        for n in 1..=12 {
            let work = Work { rows: n * 10, bytes_received: 100, waited: Duration::from_micros(1_260), ..Default::default() };
            c.add(Cost { work, results: 1, elapsed: Duration::from_millis(2) });
        }
        let t = c.table();
        assert_eq!(t.columns().iter().map(|c| c.name.as_str()).collect::<Vec<_>>()[..3], ["Measure", "Run 12", "Run 11"]);
        assert_eq!((t.columns().len(), t.columns().last().unwrap().name.as_str()), (12, "Average"));
        let row = |name: &str| {
            let r = (0..t.rows()).find(|r| t.full_text(*r, 0).unwrap().unwrap() == name).unwrap();
            [1, 2, 11].map(|c| t.full_text(r, c).unwrap().unwrap())
        };
        assert_eq!(row("Rows received"), ["120", "110", "75"]);
        assert_eq!(row("Waiting for the server and the network (ms)"), ["1.3", "1.3", "1.3"]);
        assert_eq!(row("Reading the answers here (ms)"), ["0.7", "0.7", "0.7"]);
    }
}
