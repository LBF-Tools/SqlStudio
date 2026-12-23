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

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ColumnInfo<'a> {
    pub name: &'a str,
    pub type_name: &'a str,
    pub nullable: bool,
    pub identity: bool,
    pub computed: bool,
    pub primary_key: bool,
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
    pub(crate) columns: Vec<Column>,
    /// Where an object's columns are.
    pub(crate) ranges: HashMap<i32, Range<u32>>,
    /// Columns are read after the names, so they may still be missing.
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
        let range = self.ranges.get(&id).cloned().unwrap_or_default();
        self.columns[range.start as usize..range.end as usize].iter().map(|c| ColumnInfo {
            name: &self.texts.list[c.name as usize],
            type_name: &self.texts.list[c.type_name as usize],
            nullable: c.flags & NULLABLE != 0,
            identity: c.flags & IDENTITY != 0,
            computed: c.flags & COMPUTED != 0,
            primary_key: c.flags & PRIMARY != 0,
        })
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
                let Some(range) = self.ranges.get(&o.id) else { continue };
                if owner.as_ref().is_some_and(|n| !n.is_in(&o.name)) {
                    continue;
                }
                for (c, column) in self.columns[range.start as usize..range.end as usize].iter().enumerate() {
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
            let start = c.columns.len() as u32;
            for n in columns {
                let (name, type_name) = (c.texts.add(n), c.texts.add("int"));
                c.columns.push(Column { name, type_name, flags: NULLABLE });
            }
            if !columns.is_empty() {
                c.ranges.insert(id, start..c.columns.len() as u32);
            }
            c.objects.push(Object { id, schema: schema.into(), name: name.into(), kind, parent: 0, modified: 1 });
        };
        add(1, Kind::Procedure, "dbo", "GetOrders", &[]);
        add(2, Kind::Table, "sales", "Orders", &["Id", "CustomerId", "OrderDate"]);
        add(3, Kind::Table, "dbo", "OrderLines", &["OrderId", "Qty"]);
        add(4, Kind::View, "dbo", "order", &["Id"]);
        add(1, Kind::Type, "dbo", "Phone", &[]);
        c.index();
        c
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
