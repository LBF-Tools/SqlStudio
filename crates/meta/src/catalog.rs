//! The names in one database, held compactly.

use results::Needle;
use std::collections::HashMap;
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(u8)]
pub enum Kind {
    Table,
    View,
    Procedure,
    ScalarFunction,
    TableFunction,
    /// Aggregates and functions or procedures written in .NET.
    Clr,
    Trigger,
    DatabaseTrigger,
    TableType,
    Type,
    Sequence,
    Synonym,
}

impl Kind {
    pub const ALL: [Kind; 12] = [
        Kind::Table,
        Kind::View,
        Kind::Procedure,
        Kind::ScalarFunction,
        Kind::TableFunction,
        Kind::Clr,
        Kind::Trigger,
        Kind::DatabaseTrigger,
        Kind::TableType,
        Kind::Type,
        Kind::Sequence,
        Kind::Synonym,
    ];

    /// From `sys.objects.type`.
    pub(crate) fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "U" => Kind::Table,
            "V" => Kind::View,
            "P" => Kind::Procedure,
            "FN" => Kind::ScalarFunction,
            "IF" | "TF" => Kind::TableFunction,
            "PC" | "FS" | "FT" | "AF" | "TA" => Kind::Clr,
            "TR" => Kind::Trigger,
            // Ours: these are not in sys.objects.
            "DT" => Kind::DatabaseTrigger,
            "TT" => Kind::TableType,
            "UT" => Kind::Type,
            "SO" => Kind::Sequence,
            "SN" => Kind::Synonym,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Table => "table",
            Kind::View => "view",
            Kind::Procedure => "procedure",
            Kind::ScalarFunction => "scalar function",
            Kind::TableFunction => "table function",
            Kind::Clr => ".NET object",
            Kind::Trigger => "trigger",
            Kind::DatabaseTrigger => "database trigger",
            Kind::TableType => "table type",
            Kind::Type => "type",
            Kind::Sequence => "sequence",
            Kind::Synonym => "synonym",
        }
    }

    /// Its text is stored in the database as it was written.
    pub fn is_module(self) -> bool {
        matches!(self, Kind::View | Kind::Procedure | Kind::ScalarFunction | Kind::TableFunction | Kind::Trigger | Kind::DatabaseTrigger)
    }

    pub fn has_columns(self) -> bool {
        matches!(self, Kind::Table | Kind::View | Kind::TableFunction | Kind::TableType)
    }

    pub fn has_parameters(self) -> bool {
        matches!(self, Kind::Procedure | Kind::ScalarFunction | Kind::TableFunction)
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Object {
    /// `object_id`, or `user_type_id` for a type.
    pub id: i32,
    /// Empty for database triggers.
    pub schema: Box<str>,
    pub name: Box<str>,
    pub kind: Kind,
    /// The table or view of a trigger, otherwise 0.
    pub parent: i32,
    /// `modify_date` as digits, only for comparing.
    pub modified: u64,
}

impl Object {
    /// `dbo.Orders`, for people.
    pub fn title(&self) -> String {
        if self.schema.is_empty() { self.name.to_string() } else { format!("{}.{}", self.schema, self.name) }
    }

    /// `[dbo].[Orders]`, for scripts.
    pub fn quoted(&self) -> String {
        let name = crate::quote(&self.name);
        if self.schema.is_empty() { name } else { format!("{}.{name}", crate::quote(&self.schema)) }
    }
}

/// A column without its owner. Names and types repeat a lot, so they are
/// numbers into a list of texts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Column {
    pub name: u32,
    pub type_name: u32,
    pub flags: u8,
}

pub(crate) const NULLABLE: u8 = 1;
pub(crate) const IDENTITY: u8 = 2;
pub(crate) const COMPUTED: u8 = 4;
pub(crate) const PRIMARY: u8 = 8;
/// Of a parameter: the procedure gives it back.
pub(crate) const OUTPUT: u8 = 16;

/// Columns or parameters of all objects, one object after the other.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Lists {
    pub all: Vec<Column>,
    /// Where those of an object are.
    pub ranges: HashMap<i32, Range<u32>>,
}

impl Lists {
    pub fn of(&self, id: i32) -> &[Column] {
        self.ranges.get(&id).map_or(&[], |r| &self.all[r.start as usize..r.end as usize])
    }

    pub fn add(&mut self, id: i32, list: &[Column]) {
        let start = self.all.len() as u32;
        self.all.extend_from_slice(list);
        self.ranges.insert(id, start..self.all.len() as u32);
    }
}

/// A foreign key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    pub from: i32,
    pub to: i32,
    /// Column of `from` and column of `to`, as numbers into the texts.
    pub pairs: Vec<(u32, u32)>,
}

/// How two tables belong together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relation<'a> {
    /// The other table.
    pub other: i32,
    /// This table's column and the other's.
    pub pairs: Vec<(&'a str, &'a str)>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ColumnInfo<'a> {
    pub name: &'a str,
    pub type_name: &'a str,
    pub nullable: bool,
    pub identity: bool,
    pub computed: bool,
    pub primary_key: bool,
    /// Only for parameters.
    pub output: bool,
}

/// Each text once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Texts {
    pub list: Vec<Box<str>>,
    index: HashMap<Box<str>, u32>,
}

impl Texts {
    pub fn add(&mut self, t: &str) -> u32 {
        if let Some(i) = self.index.get(t) {
            return *i;
        }
        let i = self.list.len() as u32;
        self.list.push(t.into());
        self.index.insert(t.into(), i);
        i
    }
}

/// Everything known about one database without asking again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    /// Changes when the database is restored or created again.
    pub(crate) identity: String,
    /// False when the login may not see every definition, so that objects may
    /// be missing without a trace.
    pub complete: bool,
    /// Sorted by kind, schema and name.
    pub(crate) objects: Vec<Object>,
    pub(crate) by_id: HashMap<(i32, bool), u32>,
    pub(crate) texts: Texts,
    pub(crate) columns: Lists,
    pub(crate) parameters: Lists,
    pub(crate) links: Vec<Link>,
    /// Columns, parameters and keys are read after the names, so they may still
    /// be missing.
    pub has_columns: bool,
}

/// What a search found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hit {
    /// Place in [`Catalog::objects`].
    pub object: u32,
    /// Place among the object's columns, when a column matched.
    pub column: Option<u32>,
}

impl Catalog {
    pub(crate) fn index(&mut self) {
        self.objects.sort_unstable_by(|a, b| {
            let lower = |s: &str| s.to_lowercase();
            (a.kind, lower(&a.schema), lower(&a.name), a.id).cmp(&(b.kind, lower(&b.schema), lower(&b.name), b.id))
        });
        // Types have numbers of their own, which may equal those of objects.
        self.by_id = self.objects.iter().enumerate().map(|(i, o)| ((o.id, o.kind == Kind::Type), i as u32)).collect();
    }

    pub fn objects(&self) -> &[Object] {
        &self.objects
    }

    pub fn object(&self, id: i32) -> Option<&Object> {
        self.by_id.get(&(id, false)).map(|i| &self.objects[*i as usize])
    }

    /// Types have numbers of their own, so the kind is needed too.
    pub fn find(&self, id: i32, kind: Kind) -> Option<&Object> {
        self.by_id.get(&(id, kind == Kind::Type)).map(|i| &self.objects[*i as usize]).filter(|o| o.kind == kind)
    }

    /// Places of the objects of one kind, which lie together.
    pub fn of_kind(&self, kind: Kind) -> Range<usize> {
        self.objects.partition_point(|o| o.kind < kind)..self.objects.partition_point(|o| o.kind <= kind)
    }

    pub fn columns(&self, id: i32) -> impl ExactSizeIterator<Item = ColumnInfo<'_>> {
        self.columns.of(id).iter().map(|c| self.info(c))
    }

    /// Parameters of a procedure or function, with their `@`.
    pub fn parameters(&self, id: i32) -> impl ExactSizeIterator<Item = ColumnInfo<'_>> {
        self.parameters.of(id).iter().map(|c| self.info(c))
    }

    fn info(&self, c: &Column) -> ColumnInfo<'_> {
        ColumnInfo {
            name: &self.texts.list[c.name as usize],
            type_name: &self.texts.list[c.type_name as usize],
            nullable: c.flags & NULLABLE != 0,
            identity: c.flags & IDENTITY != 0,
            computed: c.flags & COMPUTED != 0,
            primary_key: c.flags & PRIMARY != 0,
            output: c.flags & OUTPUT != 0,
        }
    }

    /// Foreign keys from and to a table.
    pub fn relations(&self, id: i32) -> Vec<Relation<'_>> {
        let text = |n: u32| &*self.texts.list[n as usize];
        let mut out = vec![];
        for l in self.links.iter().filter(|l| l.from == id || l.to == id) {
            if l.from == id {
                out.push(Relation { other: l.to, pairs: l.pairs.iter().map(|p| (text(p.0), text(p.1))).collect() });
            }
            if l.to == id && l.from != id {
                out.push(Relation { other: l.from, pairs: l.pairs.iter().map(|p| (text(p.1), text(p.0))).collect() });
            }
        }
        out
    }

    /// Finds an object by name, ignoring case. Without a schema, `dbo` wins.
    pub fn named(&self, schema: Option<&str>, name: &str, fits: impl Fn(Kind) -> bool) -> Option<&Object> {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b) || !a.is_ascii() && a.to_lowercase() == b.to_lowercase();
        let mut found = self.objects.iter().filter(|o| fits(o.kind) && same(&o.name, name));
        match schema.filter(|s| !s.is_empty()) {
            Some(s) => found.find(|o| same(&o.schema, s)),
            None => {
                let first = found.next()?;
                if first.schema.eq_ignore_ascii_case("dbo") {
                    Some(first)
                } else {
                    found.find(|o| o.schema.eq_ignore_ascii_case("dbo")).or(Some(first))
                }
            }
        }
    }

    /// Objects and columns whose name contains the text, best first.
    ///
    /// `sales.ord` looks for `ord` in schemas that contain `sales`, and for
    /// columns in tables that do. Exact names come first, then names that start
    /// with the text, then the rest. Objects come before columns.
    pub fn search(&self, text: &str, kinds: Option<&[Kind]>, columns: bool, most: usize) -> Vec<Hit> {
        let clean: String = text.trim().chars().filter(|c| !matches!(c, '[' | ']')).collect();
        if clean.is_empty() {
            return vec![];
        }
        let (owner, name) = clean.rsplit_once('.').map_or((None, clean.as_str()), |(o, n)| (Some(Needle::new(o)), n));
        let (needle, lower) = (Needle::new(name), name.to_lowercase());
        let rank = |found: &str| {
            let f = found.to_lowercase();
            if f == lower {
                0u8
            } else if f.starts_with(&lower) {
                1
            } else {
                2
            }
        };
        let wanted = |o: &Object| kinds.is_none_or(|k| k.contains(&o.kind));
        let mut found: Vec<(u8, usize, Hit)> = vec![];
        for (i, o) in self.objects.iter().enumerate() {
            if wanted(o) && needle.is_in(&o.name) && owner.as_ref().is_none_or(|n| n.is_in(&o.schema)) {
                found.push((rank(&o.name), o.name.len(), Hit { object: i as u32, column: None }));
            }
        }
        if columns {
            // Decide once per text, not once per column.
            let matches: Vec<Option<u8>> = self.texts.list.iter().map(|t| needle.is_in(t).then(|| rank(t) + 3)).collect();
            for (i, o) in self.objects.iter().enumerate().filter(|(_, o)| o.kind.has_columns() && wanted(o)) {
                if owner.as_ref().is_some_and(|n| !n.is_in(&o.name)) {
                    continue;
                }
                for (c, column) in self.columns.of(o.id).iter().enumerate() {
                    if let Some(rank) = matches[column.name as usize] {
                        found.push((rank, o.name.len(), Hit { object: i as u32, column: Some(c as u32) }));
                    }
                }
            }
        }
        // Equal ones stay in catalog order: tables first, then by name.
        found.sort_by_key(|f| (f.0, f.1));
        found.truncate(most);
        found.into_iter().map(|f| f.2).collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample() -> Catalog {
        let mut c = Catalog { complete: true, has_columns: true, identity: "x".into(), ..Default::default() };
        let mut add = |id, kind, schema: &str, name: &str, columns: &[&str]| {
            let list: Vec<Column> =
                columns.iter().map(|n| Column { name: c.texts.add(n), type_name: c.texts.add("int"), flags: NULLABLE }).collect();
            if !list.is_empty() {
                c.columns.add(id, &list);
            }
            c.objects.push(Object { id, schema: schema.into(), name: name.into(), kind, parent: 0, modified: 1 });
        };
        add(1, Kind::Procedure, "dbo", "GetOrders", &[]);
        add(2, Kind::Table, "sales", "Orders", &["Id", "CustomerId", "OrderDate"]);
        add(3, Kind::Table, "dbo", "OrderLines", &["OrderId", "Qty"]);
        add(4, Kind::View, "dbo", "order", &["Id"]);
        add(1, Kind::Type, "dbo", "Phone", &[]);
        c.parameters.add(1, &[Column { name: c.texts.add("@Id"), type_name: c.texts.add("int"), flags: OUTPUT }]);
        c.links.push(Link { from: 3, to: 2, pairs: vec![(c.texts.add("OrderId"), c.texts.add("Id"))] });
        c.index();
        c
    }

    #[test]
    fn keys_work_in_both_directions_and_names_prefer_dbo() {
        let mut c = sample();
        assert_eq!(c.relations(3), [Relation { other: 2, pairs: vec![("OrderId", "Id")] }]);
        assert_eq!(c.relations(2), [Relation { other: 3, pairs: vec![("Id", "OrderId")] }]);
        assert_eq!(c.parameters(1).next().map(|p| (p.name, p.output)), Some(("@Id", true)));
        assert_eq!(c.named(None, "ORDERS", |k| k == Kind::Table).unwrap().id, 2);
        c.objects.push(Object { id: 9, schema: "DBO".into(), name: "Orders".into(), kind: Kind::Table, parent: 0, modified: 0 });
        assert_eq!(c.named(None, "orders", |k| k == Kind::Table).unwrap().id, 9);
        assert_eq!(c.named(Some("Sales"), "orders", |_| true).unwrap().id, 2);
        assert_eq!(c.named(Some("x"), "orders", |_| true), None);
    }

    fn names(c: &Catalog, text: &str) -> Vec<String> {
        let name = |h: Hit| {
            let o = &c.objects[h.object as usize];
            h.column.map_or(o.title(), |i| format!("{}.{}", o.name, c.columns(o.id).nth(i as usize).unwrap().name))
        };
        c.search(text, None, true, 100).into_iter().map(name).collect()
    }

    #[test]
    fn the_best_match_comes_first() {
        let c = sample();
        let want = ["dbo.order", "sales.Orders", "dbo.OrderLines", "dbo.GetOrders", "Orders.OrderDate", "OrderLines.OrderId"];
        assert_eq!(names(&c, "ORDER"), want);
        assert_eq!(names(&c, "sales.ord"), ["sales.Orders"]);
        assert_eq!(names(&c, "[Orders].[cust]"), ["Orders.CustomerId"]);
        assert_eq!(names(&c, "  "), [""; 0]);
        assert_eq!(c.search("o", Some(&[Kind::Procedure]), true, 100).len(), 1);
        assert_eq!(c.search("o", None, true, 2).len(), 2);
    }

    #[test]
    fn kinds_lie_together_and_numbers_do_not_clash() {
        let c = sample();
        assert_eq!(c.objects[c.of_kind(Kind::Table)].iter().map(|o| &*o.name).collect::<Vec<_>>(), ["OrderLines", "Orders"]);
        assert_eq!(c.of_kind(Kind::Synonym).len(), 0);
        assert_eq!(&*c.object(1).unwrap().name, "GetOrders");
        assert_eq!(c.columns(2).nth(1).unwrap().name, "CustomerId");
        assert_eq!(c.columns(99).len(), 0);
    }
}
