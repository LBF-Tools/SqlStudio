//! What to suggest at the caret, best first.
//!
//! Everything comes from memory. What is not known yet is simply left out, so
//! that typing never waits for a server.

use crate::builtin;
use crate::catalog::{Catalog, ColumnInfo, Kind, Object};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use tsql::{Completion, Context, Source, SourceKind, complete, written};

/// What is known around the script.
#[derive(Clone, Default)]
pub struct World {
    /// The database the tab is on.
    pub current: Option<Arc<Catalog>>,
    /// Other databases of the server whose names are known.
    pub others: Vec<(String, Arc<Catalog>)>,
    pub databases: Vec<String>,
    /// SQL Server's own objects.
    pub system: Option<Arc<Catalog>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    /// A whole join, or a whole join condition.
    Join,
    Column,
    /// Every column at once.
    AllColumns,
    Alias,
    Table,
    View,
    Procedure,
    Function,
    Parameter,
    Variable,
    Type,
    Schema,
    Database,
    Word,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Suggestion {
    pub label: String,
    /// What goes into the script instead of the typed word.
    pub insert: String,
    /// Where it is from or what type it has.
    pub detail: String,
    pub what: What,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Suggestions {
    /// Bytes of the script that a suggestion replaces.
    pub replace: Range<usize>,
    pub items: Vec<Suggestion>,
    /// The typed word, for showing what matched.
    pub prefix: String,
    /// A database that is named here, but whose objects are not known yet.
    pub missing: Option<String>,
}

fn count(n: usize) -> String {
    format!("{n} column{}", if n == 1 { "" } else { "s" })
}

/// More than anyone reads, and few enough to show at once.
const MOST: usize = 200;

/// Suggests for `caret`, a byte offset. `asked` is true when the user asked
/// for suggestions, rather than just typed: then nothing is held back.
pub fn suggest(src: &str, caret: usize, world: &World, asked: bool) -> Suggestions {
    if asked && let Some((replace, insert)) = expand_star(src, caret, world) {
        let label = format!("All {}", count(insert.split(", ").count()));
        let all = Suggestion { label, insert, detail: "instead of *".into(), what: What::AllColumns };
        return Suggestions { replace, items: vec![all], ..Default::default() };
    }
    let c = complete(src, caret);
    let mut b = Builder { src, world, c: &c, prefix: c.prefix.to_lowercase(), found: vec![], seen: HashSet::new() };
    b.fill(src, asked);
    let missing = b.missing();
    let mut found = b.found;
    // The word is finished: Enter should make a new line, not a suggestion. A
    // longer table name may still be wanted, so tables stay.
    let settled = |f: &Found| f.score.0 == 0 && !matches!(f.item.what, What::Table | What::View | What::Procedure | What::Function);
    if !asked && !c.prefix.is_empty() && found.iter().any(settled) {
        found.clear();
    }
    let typed = !c.prefix.is_empty();
    // While typing, the shortest name is the closest. Before that, the alphabet.
    found.sort_by_cached_key(|f| (f.score, if typed { f.item.label.len() } else { 0 }, f.item.label.to_lowercase()));
    found.truncate(MOST);
    Suggestions { replace: c.replace.clone(), items: found.into_iter().map(|f| f.item).collect(), prefix: c.prefix, missing }
}

struct Found {
    /// How well the name fits, plus how likely the kind is; then the place
    /// among its equals, such as the order of columns in a table.
    score: (u16, u16, u32),
    item: Suggestion,
}

pub(crate) struct Builder<'a> {
    src: &'a str,
    world: &'a World,
    pub(crate) c: &'a Completion,
    prefix: String,
    found: Vec<Found>,
    seen: HashSet<(String, String)>,
}

/// Their first argument is a part of a date.
const DATE_FUNCTIONS: &[&str] = &["DATEADD", "DATEDIFF", "DATEDIFF_BIG", "DATEPART", "DATENAME", "DATETRUNC", "DATE_BUCKET"];

/// How well a name fits what was typed, which is in lower case. Smaller is
/// better. Asked about every name of a database at each key, so names in plain
/// letters are compared in place.
fn fit(prefix: &str, name: &str) -> Option<u16> {
    if prefix.is_empty() {
        return Some(1);
    }
    if !(prefix.is_ascii() && name.is_ascii()) {
        let lower = name.to_lowercase();
        return match () {
            () if lower == prefix => Some(0),
            () if lower.starts_with(prefix) => Some(1),
            () if prefix.chars().count() > 1 && lower.contains(prefix) => Some(3),
            () => None,
        };
    }
    let (p, n) = (prefix.as_bytes(), name.as_bytes());
    if n.len() >= p.len() && n[..p.len()].eq_ignore_ascii_case(p) {
        return Some(u16::from(n.len() > p.len()));
    }
    if p.len() < 2 {
        return None;
    }
    // OrderLines and order_lines are both `ol`.
    let mut found = 0;
    for (i, c) in n.iter().enumerate() {
        let before = if i == 0 { b'_' } else { n[i - 1] };
        let starts =
            c.is_ascii_alphanumeric() && (!before.is_ascii_alphanumeric() || c.is_ascii_uppercase() && !before.is_ascii_uppercase());
        if starts {
            if !c.eq_ignore_ascii_case(&p[found]) {
                break;
            }
            found += 1;
            if found == p.len() {
                return Some(2);
            }
        }
    }
    n.windows(p.len()).any(|w| w.eq_ignore_ascii_case(p)).then_some(3)
}

/// The place of a suggestion in the list. A name that is exact comes first,
/// whatever it is.
fn score(fit: u16, tier: u16) -> u16 {
    if fit == 0 { 0 } else { tier + 1 + fit * 2 }
}

impl<'a> Builder<'a> {
    fn add(&mut self, tier: u16, place: u32, what: What, label: &str, insert: String, detail: &str) {
        let Some(fit) = fit(&self.prefix, label) else { return };
        self.push(fit, tier, place, what, label, insert, detail);
    }

    #[expect(clippy::too_many_arguments, reason = "all of a suggestion")]
    fn push(&mut self, fit: u16, tier: u16, place: u32, what: What, label: &str, insert: String, detail: &str) {
        if self.seen.insert((label.to_lowercase(), insert.clone())) {
            let item = Suggestion { label: label.into(), insert, detail: detail.into(), what };
            self.found.push(Found { score: (score(fit, tier), tier, place), item });
        }
    }

    /// Words only by their beginning, since anything else would be a surprise.
    fn words(&mut self, tier: u16, list: &[&str]) {
        for (i, w) in list.iter().enumerate() {
            if w.to_lowercase().starts_with(&self.prefix) {
                self.add(tier, i as u32, What::Word, w, (*w).into(), "");
            }
        }
    }

    /// For looking things up rather than suggesting them.
    pub(crate) fn lookup(src: &'a str, world: &'a World, c: &'a Completion) -> Self {
        Self { src, world, c, prefix: String::new(), found: vec![], seen: HashSet::new() }
    }

    fn catalog(&self) -> Option<&'a Catalog> {
        self.world.current.as_deref()
    }

    fn fill(&mut self, src: &str, asked: bool) {
        let typed = !self.prefix.is_empty();
        match &self.c.context {
            Context::None | Context::NewName => {}
            Context::Statement => {
                if typed || asked {
                    if let Some(words) = builtin::after_word(&self.c.previous) {
                        self.words(0, words);
                    }
                    self.words(3, builtin::STATEMENT);
                    // A procedure can be called without EXEC at the start of a batch.
                    if asked {
                        self.objects(4, None, &|k| k == Kind::Procedure);
                    }
                }
            }
            Context::Table { qualifier } => self.tables(qualifier),
            Context::Member { qualifier } => self.members(qualifier),
            Context::Expression => self.expression(asked),
            Context::JoinCondition => {
                self.join_conditions();
                self.expression(true);
            }
            Context::InsertColumns { table } => self.insert_columns(src, table),
            Context::AfterInsert { table } => {
                self.all_for_insert(table, true);
                self.words(3, &["VALUES", "SELECT", "EXEC", "DEFAULT VALUES", "OUTPUT", "WITH"]);
            }
            Context::Procedure { qualifier } => self.callable(qualifier),
            Context::Variable => self.variables(0),
            Context::AfterTable => {
                // Most likely an alias is being made up. One letter must never
                // bring up a word that Enter would then insert.
                if asked || self.prefix.chars().count() >= 2 {
                    self.words(3, builtin::AFTER_TABLE);
                }
            }
            Context::Type => {
                for (i, t) in builtin::TYPES.iter().enumerate() {
                    self.add(0, i as u32, What::Type, t, (*t).into(), "");
                }
                for o in
                    self.catalog().into_iter().flat_map(|c| [Kind::Type, Kind::TableType].map(|k| &c.objects()[c.of_kind(k)])).flatten()
                {
                    self.add(1, 0, What::Type, &o.name, qualified(o), o.kind.name());
                }
                if self.c.previous.starts_with('@') {
                    self.words(3, &["TABLE (", "CURSOR", "AS"]);
                }
            }
            Context::Arguments { procedure, given } => {
                if let Some((c, o)) = self.find(procedure, |k| k == Kind::Procedure) {
                    for (i, p) in c.parameters(o.id).enumerate() {
                        if !given.iter().any(|g| g.eq_ignore_ascii_case(p.name)) {
                            let output = if p.output { " OUTPUT" } else { "" };
                            self.add(0, i as u32, What::Parameter, p.name, format!("{} = ", p.name), &format!("{}{output}", p.type_name));
                        }
                    }
                }
                // `@CustomerId` in `@CustomerId = 1` is no variable of ours.
                for v in self.c.variables.iter().filter(|v| !given.iter().any(|g| g.eq_ignore_ascii_case(v))) {
                    self.add(2, 0, What::Variable, v, v.clone(), "variable");
                }
            }
        }
    }

    // ---- Objects ---------------------------------------------------------------

    /// The database and schema that a qualifier such as `Sales.dbo` names.
    fn place(&self, qualifier: &[String]) -> (Option<&'a Catalog>, Option<String>) {
        let schema = qualifier.last().filter(|s| !s.is_empty()).cloned();
        match qualifier {
            [] => (self.catalog(), None),
            [schema] => {
                let system = ["sys", "INFORMATION_SCHEMA"].iter().any(|s| s.eq_ignore_ascii_case(schema));
                (if system { self.world.system.as_deref() } else { self.catalog() }, Some(schema.clone()))
            }
            [.., database, _] => (self.database(database), schema),
        }
    }

    /// A database whose name stands before the caret, if it still has to be read.
    fn missing(&self) -> Option<String> {
        let (Context::Table { qualifier } | Context::Procedure { qualifier } | Context::Member { qualifier }) = &self.c.context else {
            return None;
        };
        let name = match qualifier.as_slice() {
            [database] | [database, _] => database,
            _ => return None,
        };
        let known = self.world.databases.iter().find(|d| d.eq_ignore_ascii_case(name))?;
        self.database(known).is_none().then(|| known.clone())
    }

    fn database(&self, name: &str) -> Option<&'a Catalog> {
        self.world.others.iter().find(|o| o.0.eq_ignore_ascii_case(name)).map(|o| &*o.1)
    }

    pub(crate) fn find(&self, name: &[String], fits: impl Fn(Kind) -> bool) -> Option<(&'a Catalog, &'a Object)> {
        let (last, qualifier) = name.split_last()?;
        let (catalog, schema) = self.place(qualifier);
        let found = catalog.and_then(|c| Some((c, c.named(schema.as_deref(), last, &fits)?)));
        // `sp_help` and the like work without `sys.`.
        found.or_else(|| {
            let system = self.world.system.as_deref().filter(|_| qualifier.is_empty() && last.to_lowercase().starts_with("sp_"))?;
            Some((system, system.named(None, last, &fits)?))
        })
    }

    /// Objects of the current database, or those of one schema in one database.
    fn objects(&mut self, tier: u16, within: Option<&[String]>, fits: &dyn Fn(Kind) -> bool) {
        let (catalog, schema) = self.place(within.unwrap_or_default());
        let Some(c) = catalog else { return };
        // There may be many thousands, and only the best are shown. So first
        // compare numbers, and write out names only for those.
        let mut best: Vec<(u16, u16, usize, u32)> = vec![];
        for kind in Kind::ALL.into_iter().filter(|k| fits(*k)) {
            for i in c.of_kind(kind) {
                let o = &c.objects()[i];
                if within.is_some() && schema.as_ref().is_some_and(|s| !o.schema.eq_ignore_ascii_case(s)) {
                    continue;
                }
                let Some(fit) = fit(&self.prefix, &o.name) else { continue };
                let later = u16::from(!o.schema.eq_ignore_ascii_case("dbo"));
                best.push((fit, later, if self.prefix.is_empty() { 0 } else { o.name.len() }, i as u32));
            }
        }
        if best.len() > MOST {
            // Objects of one kind lie in the order of the alphabet already.
            let by = |a: &(u16, u16, usize, u32), b: &(u16, u16, usize, u32)| {
                let name = |x: &(u16, u16, usize, u32)| &*c.objects()[x.3 as usize].name;
                (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)).then_with(|| {
                    let lower = |s: &'a str| s.bytes().map(|b| b.to_ascii_lowercase());
                    lower(name(a)).cmp(lower(name(b)))
                })
            };
            best.select_nth_unstable_by(MOST, by);
            best.truncate(MOST);
        }
        for (fit, later, _, i) in best {
            let o = &c.objects()[i as usize];
            // After `dbo.` only the name is missing.
            let insert = if within.is_some() { written(&o.name) } else { qualified(o) };
            self.push(fit, tier, later.into(), what(o.kind), &o.name, insert, &format!("{} {}", o.schema, o.kind.name()));
        }
    }

    fn schemas(&mut self, tier: u16, c: Option<&'a Catalog>) {
        let mut names: Vec<&str> = vec![];
        for o in c.into_iter().flat_map(|c| c.objects()) {
            // Those of one schema mostly lie together.
            if names.last() != Some(&&*o.schema) && !o.schema.is_empty() && !names.contains(&&*o.schema) {
                names.push(&o.schema);
            }
        }
        for n in names {
            self.add(tier, 0, What::Schema, n, written(n), "schema");
        }
    }

    fn databases(&mut self, tier: u16) {
        for d in &self.world.databases {
            self.add(tier, 0, What::Database, d, written(d), "database");
        }
    }

    fn tables(&mut self, qualifier: &[String]) {
        let readable = |k: Kind| matches!(k, Kind::Table | Kind::View | Kind::TableFunction | Kind::Synonym);
        let changed = |k: Kind| matches!(k, Kind::Table | Kind::View | Kind::Synonym);
        // What cannot be changed has no place after UPDATE.
        let deleting = self.c.before_previous == "DELETE";
        let reading = !deleting && matches!(self.c.previous.as_str(), "FROM" | "JOIN" | "APPLY" | "USING" | "," | ".");
        let fits: &dyn Fn(Kind) -> bool = if reading { &readable } else { &changed };
        if qualifier.is_empty() {
            if let Some(words) = builtin::after_word(&self.c.previous) {
                self.words(2, words);
            }
            for l in &self.c.locals {
                let detail = if l.kind == SourceKind::Cte { "CTE" } else { "in this script" };
                self.add(0, 0, What::Table, l.label(), written(l.label()), detail);
            }
            if self.c.previous == "JOIN" {
                self.joins();
            }
            self.objects(1, None, fits);
            self.schemas(3, self.catalog());
            self.databases(4);
            self.words(3, if self.c.previous == "TABLE" { &["IF EXISTS"] } else { &[] });
            if reading {
                self.functions(5, &["OPENJSON", "STRING_SPLIT", "GENERATE_SERIES", "OPENROWSET", "OPENQUERY"]);
            }
            return;
        }
        self.objects(1, Some(qualifier), fits);
        if let [database] = qualifier
            && let Some(c) = self.database(database)
        {
            self.schemas(2, Some(c));
        }
    }

    fn callable(&mut self, qualifier: &[String]) {
        let fits = |k: Kind| k == Kind::Procedure;
        if !qualifier.is_empty() {
            self.objects(1, Some(qualifier), &fits);
            if let [database] = qualifier
                && let Some(c) = self.database(database)
            {
                self.schemas(2, Some(c));
            }
            return;
        }
        self.objects(1, None, &fits);
        // Its own procedures are many, so they wait for `sp_`.
        if self.prefix.starts_with("sp_") || self.prefix.starts_with("xp_") {
            let system = self.world.system.as_deref();
            for o in system.into_iter().flat_map(|c| &c.objects()[c.of_kind(Kind::Procedure)]) {
                self.add(2, 0, What::Procedure, &o.name, written(&o.name), "sys procedure");
            }
        }
        self.schemas(3, self.catalog());
        self.databases(4);
        self.variables(5);
    }

    // ---- Columns -----------------------------------------------------------------

    /// The columns of a source, with their types where they are known.
    pub(crate) fn columns_of(&self, s: &Source) -> Vec<(String, String)> {
        let shown = |c: ColumnInfo| {
            let key = if c.primary_key { ", key" } else { "" };
            (c.name.to_string(), format!("{}{key}{}", c.type_name, if c.nullable { ", null" } else { "" }))
        };
        if let Some(known) = &s.columns {
            let mut out = vec![];
            for c in known {
                if c == "*" {
                    // A PIVOT has no query of its own: its columns are those of
                    // the tables beside it.
                    let beside = || self.c.sources.iter().filter(|o| *o != s && o.kind == SourceKind::Object);
                    if s.stars.is_empty() {
                        out.extend(beside().flat_map(|o| self.columns_of(o)));
                    } else {
                        out.extend(s.stars.iter().flat_map(|o| self.columns_of(o)));
                    }
                } else {
                    out.push((c.clone(), String::new()));
                }
            }
            return out;
        }
        let readable = |k: Kind| k.has_columns();
        let Some((c, o)) = self.find(&s.name, readable) else { return vec![] };
        c.columns(o.id).map(shown).collect()
    }

    fn members(&mut self, qualifier: &[String]) {
        if let [name] = qualifier {
            let source = self.c.sources.iter().find(|s| s.label().eq_ignore_ascii_case(name));
            // `inserted` and `deleted` have the columns of the changed table.
            let changed = ["inserted", "deleted"].iter().any(|n| n.eq_ignore_ascii_case(name));
            if let Some(s) = source.or_else(|| self.c.sources.iter().find(|_| changed)) {
                for (i, (c, ty)) in self.columns_of(s).into_iter().enumerate() {
                    self.add(0, i as u32, What::Column, &c, written(&c), &ty);
                }
                return;
            }
        }
        // `dbo.Orders.` names a table in full.
        if let Some(s) = self.c.sources.iter().find(|s| s.alias.is_none() && same_name(&s.name, qualifier)) {
            for (i, (c, ty)) in self.columns_of(s).into_iter().enumerate() {
                self.add(0, i as u32, What::Column, &c, written(&c), &ty);
            }
            return;
        }
        // Otherwise a schema: functions of one's own need it.
        self.objects(1, Some(qualifier), &|k| k == Kind::ScalarFunction);
        if self.found.is_empty() {
            self.objects(1, Some(qualifier), &|k| {
                matches!(k, Kind::Table | Kind::View | Kind::Procedure | Kind::TableFunction | Kind::Synonym)
            });
        }
    }

    fn expression(&mut self, asked: bool) {
        let typed = !self.prefix.is_empty();
        // Not the SET of an UPDATE, which has a table.
        if self.c.previous == "SET" && self.c.sources.is_empty() {
            self.words(1, builtin::SETTINGS);
            self.variables(0);
            return;
        }
        let date = |c: &tsql::Call| c.argument == 0 && c.name.last().is_some_and(|n| DATE_FUNCTIONS.contains(&n.to_uppercase().as_str()));
        if tsql::call_at(self.src, self.c.replace.start).is_some_and(|c| date(&c)) {
            for (i, d) in builtin::DATEPARTS.iter().enumerate() {
                self.add(0, i as u32, What::Word, d, (*d).into(), "");
            }
            return;
        }
        if let Some(words) = builtin::after_word(&self.c.previous) {
            self.words(0, words);
            return;
        }
        if self.c.previous == "USE" {
            self.databases(0);
            return;
        }
        if self.c.after_value {
            // An operator or the next clause. While a name is being made up,
            // as in `SELECT Total t`, one letter brings up nothing.
            if asked || self.prefix.chars().count() >= 2 {
                self.words(1, builtin::after_value(self.c.clause));
                self.words(4, builtin::STATEMENT);
            }
            return;
        }
        if !typed && !asked && self.c.sources.is_empty() {
            return;
        }
        self.columns(asked);
        for s in self.c.sources.iter().filter(|s| !s.label().is_empty()) {
            self.add(
                1,
                u32::from(s.outer),
                What::Alias,
                s.label(),
                written(s.label()),
                &if s.alias.is_some() { s.name.join(".") } else { "table".into() },
            );
        }
        if !typed && !asked {
            return;
        }
        self.variables(2);
        self.functions(2, &[]);
        self.objects(3, None, &|k| k == Kind::ScalarFunction);
        self.words(3, builtin::VALUE);
        match self.c.previous.as_str() {
            "SELECT" => self.words(1, &["DISTINCT", "TOP (100)", "TOP (1)"]),
            _ => self.words(4, &["SELECT", "WHEN", "THEN", "ELSE", "END"]),
        }
        if typed {
            self.words(6, builtin::after_value(self.c.clause));
        }
    }

    /// Columns of everything in reach. With more than one table they get their
    /// alias, because a bare name may be in both.
    fn columns(&mut self, asked: bool) {
        let sources: Vec<&Source> = self.c.sources.iter().collect();
        let several = sources.iter().filter(|s| !s.label().is_empty()).count() > 1;
        // The target of an INSERT gives no values, and SET names its columns alone.
        for (n, s) in sources.iter().enumerate() {
            let from = self.columns_of(s);
            for (i, (c, ty)) in from.into_iter().enumerate() {
                let insert = if several && !s.label().is_empty() && self.c.clause != "SET" {
                    format!("{}.{}", written(s.label()), written(&c))
                } else {
                    written(&c)
                };
                let detail = if several { format!("{}  {ty}", s.label()) } else { ty };
                self.add(u16::from(s.outer), (n * 1000 + i) as u32, What::Column, &c, insert, &detail);
            }
        }
        if !sources.is_empty() || self.prefix.chars().count() < if asked { 1 } else { 2 } {
            return;
        }
        // FROM is not written yet, so columns of any table may be meant.
        let Some(c) = self.catalog() else { return };
        const TABLES: usize = 60;
        let hits = c.search(&self.prefix, Some(&[Kind::Table, Kind::View]), true, usize::MAX);
        let mut taken = 0;
        for h in hits.iter().filter(|h| h.column.is_some()) {
            let o = &c.objects()[h.object as usize];
            let Some(info) = h.column.and_then(|i| c.columns(o.id).nth(i as usize)) else { continue };
            self.add(2, taken as u32, What::Column, info.name, written(info.name), &format!("{}  {}", o.title(), info.type_name));
            taken += 1;
            if taken >= TABLES {
                break;
            }
        }
    }

    // ---- Joins -------------------------------------------------------------------------

    /// Whole joins to tables that a foreign key connects with those in FROM.
    fn joins(&mut self) {
        let Some(c) = self.catalog() else { return };
        let taken: HashSet<String> = self.c.sources.iter().map(|s| s.label().to_lowercase()).collect();
        let sources: Vec<&Source> = self.c.sources.iter().filter(|s| !s.outer && s.kind == SourceKind::Object).collect();
        for (n, s) in sources.iter().rev().enumerate() {
            let Some((_, o)) = self.find(&s.name, |k| k == Kind::Table) else { continue };
            for r in c.relations(o.id) {
                let Some(other) = c.object(r.other) else { continue };
                let alias = alias_for(&other.name, &taken);
                let on: Vec<String> =
                    r.pairs.iter().map(|(a, b)| format!("{alias}.{} = {}.{}", written(b), written(s.label()), written(a))).collect();
                let text = format!("{} {alias} ON {}", qualified(other), on.join(" AND "));
                let Some(fit) = fit(&self.prefix, &other.name) else { continue };
                self.push(fit.min(1), 0, n as u32, What::Join, &text, text.clone(), "foreign key");
            }
        }
    }

    /// Whole conditions between the last table and the ones before it.
    fn join_conditions(&mut self) {
        let sources: Vec<&Source> = self.c.sources.iter().filter(|s| !s.outer && !s.label().is_empty()).collect();
        let Some((last, before)) = sources.split_last() else { return };
        let mut any = false;
        if let Some((c, o)) = self.find(&last.name, |k| k == Kind::Table) {
            for (n, s) in before.iter().rev().enumerate() {
                let Some((_, other)) = self.find(&s.name, |k| k == Kind::Table) else { continue };
                for r in c.relations(o.id).iter().filter(|r| r.other == other.id) {
                    let on: Vec<String> = r
                        .pairs
                        .iter()
                        .map(|(a, b)| format!("{}.{} = {}.{}", written(last.label()), written(a), written(s.label()), written(b)))
                        .collect();
                    let text = on.join(" AND ");
                    // Before anything else, since hardly anything else is meant.
                    let fit = if self.prefix.is_empty() { Some(0) } else { fit(&self.prefix, &text) };
                    if let Some(fit) = fit {
                        self.push(fit, 0, n as u32, What::Join, &text, text.clone(), "foreign key");
                    }
                    any = true;
                }
            }
        }
        if any {
            return;
        }
        // Without a foreign key: columns of the same name, except names that
        // nearly every table has.
        let mine = self.columns_of(last);
        for (n, s) in before.iter().rev().enumerate() {
            for (c, _) in self.columns_of(s) {
                let common = ["id", "name", "description", "createdat", "updatedat", "rowversion"].contains(&c.to_lowercase().as_str());
                if !common && mine.iter().any(|m| m.0.eq_ignore_ascii_case(&c)) {
                    let text = format!("{}.{} = {}.{}", written(last.label()), written(&c), written(s.label()), written(&c));
                    let fit = if self.prefix.is_empty() { Some(0) } else { fit(&self.prefix, &text) };
                    if let Some(fit) = fit {
                        self.push(fit, 1, n as u32, What::Join, &text, text.clone(), "same name");
                    }
                }
            }
        }
    }

    // ---- INSERT --------------------------------------------------------------------------

    fn insert_columns(&mut self, src: &str, table: &[String]) {
        let written_already: Vec<String> = src[..self.c.replace.start]
            .rsplit('(')
            .next()
            .unwrap_or("")
            .split(',')
            .map(|c| c.trim().trim_matches(['[', ']']).to_lowercase())
            .collect();
        if written_already.iter().all(String::is_empty) {
            self.all_for_insert(table, false);
        }
        let Some((c, o)) = self.find(table, |k| matches!(k, Kind::Table | Kind::View)) else {
            let local = self.c.locals.iter().find(|l| table.len() == 1 && l.label().eq_ignore_ascii_case(&table[0]));
            for (i, name) in local.and_then(|l| l.columns.clone()).into_iter().flatten().enumerate() {
                self.add(1, i as u32, What::Column, &name, written(&name), "");
            }
            return;
        };
        for (i, info) in c.columns(o.id).enumerate() {
            if !info.computed && !written_already.contains(&info.name.to_lowercase()) {
                // The server fills in an identity, so it is the last to be meant.
                let tier = if info.identity { 3 } else { 1 };
                self.add(tier, i as u32, What::Column, info.name, written(info.name), info.type_name);
            }
        }
    }

    /// The whole column list with VALUES, for `INSERT INTO table`.
    fn all_for_insert(&mut self, table: &[String], open: bool) {
        if !self.prefix.is_empty() {
            return;
        }
        let Some((c, o)) = self.find(table, |k| k == Kind::Table) else { return };
        let wanted: Vec<ColumnInfo> =
            c.columns(o.id).filter(|i| !i.computed && !i.identity && !matches!(i.type_name, "timestamp" | "rowversion")).collect();
        if wanted.is_empty() {
            return;
        }
        let names = wanted.iter().map(|i| written(i.name)).collect::<Vec<_>>().join(", ");
        let values = wanted.iter().map(|i| format!("/* {} */", i.type_name)).collect::<Vec<_>>().join(", ");
        // The editor may have written the closing bracket already. Then it
        // closes the values.
        let closed = !open && self.src[self.c.replace.end..].starts_with(')');
        let text = format!("{}{names})\nVALUES ({values}{}", if open { "(" } else { "" }, if closed { "" } else { ")" });
        self.push(1, 0, 0, What::AllColumns, &format!("All {} with VALUES", count(wanted.len())), text, "");
    }

    // ---- The rest --------------------------------------------------------------------------

    fn variables(&mut self, tier: u16) {
        for v in &self.c.variables {
            self.add(tier, 0, What::Variable, v, v.clone(), "variable");
        }
        if self.prefix.starts_with("@@") {
            for v in builtin::VARIABLES {
                self.add(tier, 1, What::Variable, v, (*v).into(), "");
            }
        }
    }

    /// Built-in functions, or only the named ones.
    fn functions(&mut self, tier: u16, only: &[&str]) {
        for f in builtin::FUNCTIONS {
            let name = f.split('(').next().unwrap_or(f);
            if only.is_empty() || only.contains(&name) {
                // Without arguments there is nothing left to type in them.
                let called = self.src[self.c.replace.end..].starts_with('(');
                let insert = match f.ends_with("()") {
                    _ if called => name.to_string(),
                    true => (*f).to_string(),
                    false => format!("{name}("),
                };
                if name.to_lowercase().starts_with(&self.prefix) {
                    self.add(tier, 9, What::Function, name, insert, &f[name.len()..]);
                }
            }
        }
    }
}

fn what(k: Kind) -> What {
    match k {
        Kind::View => What::View,
        Kind::Procedure => What::Procedure,
        Kind::ScalarFunction | Kind::TableFunction => What::Function,
        _ => What::Table,
    }
}

/// `dbo.Orders`, in brackets where needed.
fn qualified(o: &Object) -> String {
    format!("{}.{}", written(&o.schema), written(&o.name))
}

/// Whether `dbo.Orders` and what was typed before the last dot are the same.
fn same_name(name: &[String], typed: &[String]) -> bool {
    let n = name.len().min(typed.len());
    n > 0 && typed.len() <= name.len() && name[name.len() - n..].iter().zip(typed).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// `ol` for OrderLines, or `ol2` when that is taken.
fn alias_for(name: &str, taken: &HashSet<String>) -> String {
    let mut last = '_';
    let mut short: String = name
        .chars()
        .filter(|c| {
            let starts = c.is_alphabetic() && (!last.is_alphanumeric() || c.is_uppercase() && !last.is_uppercase());
            last = *c;
            starts
        })
        .flat_map(char::to_lowercase)
        .take(4)
        .collect();
    if short.is_empty() {
        short = "t".into();
    }
    if written(&short).starts_with('[') {
        short.push('1'); // `as`, `or` and `in` are words of SQL
    }
    let base = short.clone();
    let mut n = 2;
    while taken.contains(&short) {
        short = format!("{base}{n}");
        n += 1;
    }
    short
}

/// The text for a `*`: every column it stands for, one after the other.
pub fn expand_star(src: &str, caret: usize, world: &World) -> Option<(Range<usize>, String)> {
    let star = tsql::star_at(src, caret)?;
    let mut c = complete(src, caret);
    c.sources.clone_from(&star.sources);
    let b = Builder { src, world, c: &c, prefix: String::new(), found: vec![], seen: HashSet::new() };
    let wanted: Vec<&Source> = match &star.qualifier {
        Some(q) => star.sources.iter().filter(|s| s.label().eq_ignore_ascii_case(q)).collect(),
        None => star.sources.iter().filter(|s| !s.outer).collect(),
    };
    let several = wanted.len() > 1 || star.qualifier.is_some();
    let mut out = vec![];
    for s in &wanted {
        let columns = b.columns_of(s);
        if columns.is_empty() {
            return None; // rather nothing than half of it
        }
        out.extend(columns.into_iter().map(|(c, _)| if several { format!("{}.{}", written(s.label()), written(&c)) } else { written(&c) }));
    }
    (!out.is_empty()).then(|| (star.range, out.join(", ")))
}

#[cfg(test)]
#[path = "complete_tests.rs"]
pub(crate) mod tests;
