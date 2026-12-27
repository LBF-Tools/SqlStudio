//! Execution plans.
//!
//! [`Plan::parse`] reads what SQL Server and SSMS call Showplan XML. Unknown
//! operators and attributes are kept, and a file that stops in the middle gives
//! the plan up to there.

mod findings;
mod layout;
mod read;
mod time;

pub use findings::count;
pub use layout::Layout;
pub use read::Property;

use std::sync::Arc;

/// Everything in one plan file, or in one answer of the server.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// The text it was read from, for saving it and for looking up details.
    pub source: Arc<str>,
    /// In the order of the script, those inside procedures and IFs included.
    pub statements: Vec<Statement>,
    /// SQL Server's version, such as `16.0.4222.2`.
    pub build: String,
    /// The text ended too early or has a mistake in it.
    pub broken: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Statement {
    pub text: String,
    /// `SELECT`, `INSERT` and so on, or `COND` for an IF.
    pub kind: String,
    /// In the server's own unit, which only compares.
    pub cost: f64,
    pub rows: f64,
    /// Preorder: a parent comes before its children, and the first is the root.
    /// Empty for statements without a plan, such as SET.
    pub nodes: Vec<Node>,
    pub dop: u32,
    pub serial_reason: String,
    pub compile_ms: f64,
    pub compile_cpu_ms: f64,
    pub time: Option<Time>,
    pub memory: Option<Memory>,
    /// Longest first.
    pub waits: Vec<Wait>,
    pub missing: Vec<MissingIndex>,
    pub parameters: Vec<Parameter>,
    pub findings: Vec<Finding>,
    /// It ran, so times and row counts are real.
    pub actual: bool,
    abort_reason: String,
    /// Where its element starts in the source.
    at: usize,
    plan_at: Option<usize>,
}

/// Milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Time {
    pub elapsed: f64,
    pub cpu: f64,
    /// Spent in scalar functions.
    pub functions: f64,
}

/// Kilobytes, except for the wait.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Memory {
    pub granted: f64,
    pub used: Option<f64>,
    pub waited_ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Wait {
    pub name: String,
    pub ms: f64,
    pub count: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parameter {
    pub name: String,
    pub type_name: String,
    /// What the plan was made for.
    pub compiled: Option<String>,
    /// What it ran with.
    pub runtime: Option<String>,
}

/// An index the optimizer would have liked. All names are quoted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MissingIndex {
    /// How much cheaper the query would be, in percent.
    pub impact: f64,
    pub database: String,
    pub schema: String,
    pub table: String,
    pub equal: Vec<String>,
    pub unequal: Vec<String>,
    pub include: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

/// Something worth knowing, from SQL Server or worked out here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub title: String,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct Node {
    /// The server's number for it.
    pub id: i32,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// How it is done, such as `Hash Match`.
    pub physical: String,
    /// What it is for, such as `Inner Join`.
    pub logical: String,
    /// The table and index it works on: `dbo.Orders`, `PK_Orders`.
    pub object: Option<Object>,
    pub batch_mode: bool,
    pub parallel: bool,
    /// Rows of one execution, as estimated.
    pub estimated_rows: f64,
    pub estimated_executions: f64,
    /// Rows it has to read to find those.
    pub estimated_read: Option<f64>,
    pub estimated_rebinds: f64,
    pub estimated_rewinds: f64,
    /// Rows in the table.
    pub table_rows: Option<f64>,
    /// Of this operator and everything below it.
    pub total_cost: f64,
    /// Of this operator alone.
    pub cost: f64,
    pub actual: Option<Actual>,
    /// The filter that is checked on every row.
    pub predicate: String,
    /// What an index is searched for.
    pub seek: String,
    pub findings: Vec<Finding>,
    /// Its part of the whole statement, 0 to 1. By time if it ran, else by cost.
    pub share: f64,
    /// The element that describes it, such as `NestedLoops`.
    body: String,
    many_to_many: bool,
    /// Works out a range because the types of a comparison differ.
    mismatched: bool,
    adaptive: bool,
    /// An exchange that gives every row to every thread.
    broadcast: bool,
    at: usize,
}

/// What an operator works on. Names are not quoted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Object {
    pub database: String,
    pub schema: String,
    pub table: String,
    pub index: String,
    pub alias: String,
}

impl Object {
    /// `dbo.Orders`, or just `#work`.
    pub fn title(&self) -> String {
        let table = &self.table;
        if self.schema.is_empty() || self.table.starts_with(['#', '@']) { table.into() } else { format!("{}.{table}", self.schema) }
    }
}

/// What happened when it ran, for all threads together.
#[derive(Clone, Debug, Default)]
pub struct Actual {
    pub rows: f64,
    pub rows_read: f64,
    pub executions: f64,
    pub rebinds: f64,
    pub rewinds: f64,
    pub logical_reads: f64,
    pub physical_reads: f64,
    /// As the server reports it: with everything below it, in row mode.
    pub elapsed: f64,
    pub cpu: f64,
    /// Without what is below it.
    pub self_elapsed: f64,
    pub self_cpu: f64,
    /// Older servers report no times.
    pub has_time: bool,
    pub threads: Vec<Thread>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Thread {
    pub id: u32,
    pub rows: f64,
    pub executions: f64,
    pub elapsed: f64,
    pub cpu: f64,
}

impl Plan {
    /// Reads a plan.
    ///
    /// # Errors
    /// When the text is no plan at all.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut plan = read::read(text)?;
        for s in &mut plan.statements {
            time::fill(s);
            findings::find(s);
        }
        Ok(plan)
    }

    /// For a query that is still running. Nothing can be said about it yet: every
    /// operator would seem to have found far fewer rows than expected.
    pub fn while_running(mut self) -> Self {
        for s in &mut self.statements {
            s.findings.clear();
            s.nodes.iter_mut().for_each(|n| n.findings.clear());
        }
        self
    }

    /// Every detail of an operator, in the order of the file.
    pub fn properties(&self, statement: usize, node: usize) -> Vec<Property> {
        let at = self.statements.get(statement).and_then(|s| s.nodes.get(node)).map(|n| n.at);
        at.map(|a| read::properties(&self.source, a)).unwrap_or_default()
    }

    /// The same for the statement as a whole.
    pub fn statement_properties(&self, statement: usize) -> Vec<Property> {
        let Some(s) = self.statements.get(statement) else { return vec![] };
        let mut out = read::properties(&self.source, s.at);
        if let Some(at) = s.plan_at {
            out.retain(|p| p.name != "Query plan");
            out.extend(read::properties(&self.source, at));
        }
        out
    }

    /// The text for a `.sqlplan` file. Files are written as UTF-16, as SSMS does.
    pub fn to_file(&self) -> String {
        let t = self.source.trim_start_matches('\u{feff}').trim_start();
        let body = if t.starts_with("<?xml") { t.split_once("?>").map_or(t, |x| x.1) } else { t };
        format!("<?xml version=\"1.0\" encoding=\"utf-16\"?>\r\n{}", body.trim_start())
    }
}

impl Statement {
    /// The operators that took the longest or cost the most, those first.
    pub fn slowest(&self, most: usize) -> Vec<usize> {
        let mut all: Vec<usize> = (0..self.nodes.len()).filter(|i| self.nodes[*i].share >= 0.005).collect();
        all.sort_by(|a, b| self.nodes[*b].share.total_cmp(&self.nodes[*a].share));
        all.truncate(most);
        all
    }

    /// Whether shares are parts of the time. Otherwise they are parts of the
    /// estimated cost.
    pub fn by_time(&self) -> bool {
        self.actual && self.nodes.iter().any(|n| n.actual.as_ref().is_some_and(|a| a.elapsed > 0.0))
    }

    /// Everything found, worst first, with the operator it is about.
    pub fn all_findings(&self) -> Vec<(Option<usize>, &Finding)> {
        let own = self.findings.iter().map(|f| (None, f));
        let mut all: Vec<_> =
            own.chain(self.nodes.iter().enumerate().flat_map(|(i, n)| n.findings.iter().map(move |f| (Some(i), f)))).collect();
        all.sort_by_key(|x| std::cmp::Reverse(x.1.severity));
        all
    }

    pub fn layout(&self) -> Layout {
        Layout::new(&self.nodes)
    }

    /// How often a node really ran: once, or once for each row of the other side
    /// of a loop. The server counts every thread. Those that share the work, below
    /// an exchange, ran only once together.
    fn runs(&self, node: usize) -> f64 {
        let Some(a) = &self.nodes[node].actual else { return 1.0 };
        let (mut i, mut shared) = (node, false);
        while let Some(p) = self.nodes[i].parent {
            if self.nodes[p].is_loop() && self.nodes[p].children.first() != Some(&i) {
                return if shared { a.threads.iter().map(|t| t.executions).fold(1.0, f64::max) } else { a.executions };
            }
            shared |= self.nodes[p].is_exchange();
            i = p;
        }
        1.0
    }

    /// What the rows of a node come from, as long as that is only one thing.
    fn sources(&self, node: usize) -> impl Iterator<Item = &Node> {
        std::iter::successors(Some(node), |i| if let [one] = self.nodes[*i].children[..] { Some(one) } else { None })
            .map(|i| &self.nodes[i])
    }
}

impl Node {
    fn is_loop(&self) -> bool {
        self.physical == "Nested Loops" || self.body == "NestedLoops" || self.body == "Apply"
    }

    fn is_exchange(&self) -> bool {
        self.physical == "Parallelism"
    }

    /// How much of the expected rows have come, 0 to 1. More than expected is 1.
    pub fn progress(&self) -> Option<f64> {
        let a = self.actual.as_ref()?;
        let expected = self.estimated_total();
        Some(if expected > 0.0 { (a.rows / expected).min(1.0) } else { 0.0 })
    }

    /// Estimated rows of all executions, to compare with the actual ones.
    pub fn estimated_total(&self) -> f64 {
        self.estimated_rows * self.estimated_executions.max(1.0)
    }
}

/// Operators that only one of two plans has, such as `Index Seek on dbo.Orders.IX_Date`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Difference {
    pub only_first: Vec<String>,
    pub only_second: Vec<String>,
}

impl Difference {
    /// Compares what two statements do, not where in the plan they do it.
    pub fn of(a: &Statement, b: &Statement) -> Self {
        let name = |n: &Node| match &n.object {
            Some(o) if !o.index.is_empty() => format!("{} on {}.{}", n.physical, o.title(), o.index),
            Some(o) => format!("{} on {}", n.physical, o.title()),
            None => n.physical.clone(),
        };
        let (mut only_first, mut only_second) = (vec![], b.nodes.iter().map(name).collect::<Vec<_>>());
        for n in a.nodes.iter().map(name) {
            match only_second.iter().position(|o| *o == n) {
                Some(i) => drop(only_second.remove(i)),
                None => only_first.push(n),
            }
        }
        Self { only_first, only_second }
    }
}

impl MissingIndex {
    /// The statement that makes it.
    pub fn script(&self) -> String {
        let plain = |t: &str| t.trim_matches(['[', ']']).chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect::<String>();
        let keys: Vec<&String> = self.equal.iter().chain(&self.unequal).collect();
        let mut name = format!("IX_{}", plain(&self.table));
        for k in &keys {
            name = format!("{name}_{}", plain(k));
        }
        let name: String = name.chars().take(120).collect();
        let list = |c: &[String]| c.join(", ");
        let keys = keys.into_iter().cloned().collect::<Vec<_>>();
        let include = if self.include.is_empty() { String::new() } else { format!("\nINCLUDE ({})", list(&self.include)) };
        format!(
            "-- SQL Server expects this query to become {:.0}% cheaper. Look at the indexes that\n-- the table already has first: one of them may only need another column.\nUSE {}\nGO\nCREATE INDEX [{name}]\nON {}.{} ({}){include};\n",
            self.impact,
            self.database,
            self.schema,
            self.table,
            list(&keys)
        )
    }
}
