//! What a name in the script is: for hovering, for parameter help and for
//! going to its definition.

use crate::builtin;
use crate::catalog::{Catalog, Kind, Object};
use crate::complete::{Builder, World};
use std::ops::Range;
use tsql::{Completion, Context, Kind as Token, Source, complete, lex};

/// Details for a name, in Markdown.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Description {
    /// The name in the script.
    pub range: Range<usize>,
    pub text: String,
}

/// A function or procedure whose arguments are being written.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Signature {
    pub name: String,
    pub parameters: Vec<String>,
    /// Which one the caret is at. May be past the last one.
    pub active: usize,
    /// A procedure, which has no brackets around its arguments.
    pub exec: bool,
}

/// Where a name leads.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Definition {
    /// Elsewhere in the script.
    Here(Range<usize>),
    /// An object, and the database it is in when that is another one.
    Object(Option<String>, Object),
}

/// A name in the script and what it stands for.
enum Meaning<'a> {
    Object(&'a Catalog, &'a Object, Option<String>),
    Column { source: Source, name: String, detail: String },
    Source(Source),
    Variable(String),
    Function(&'static str),
}

/// Rows of a table shown when hovering over it.
const SHOWN: usize = 25;

fn meaning<'a>(src: &'a str, world: &'a World, c: &'a Completion) -> Option<Meaning<'a>> {
    let b = Builder::lookup(src, world, c);
    let word = unquoted(&src[c.replace.clone()]);
    if word.is_empty() {
        return None;
    }
    let with = |qualifier: &[String]| -> Vec<String> { qualifier.iter().cloned().chain([word.clone()]).collect() };
    let database = |name: &[String]| if name.len() > 2 { name.get(name.len() - 3).filter(|d| !d.is_empty()).cloned() } else { None };
    let object = |name: Vec<String>, fits: &dyn Fn(Kind) -> bool| {
        let found = b.find(&name, fits);
        found.map(|(c, o)| Meaning::Object(c, o, database(&name)))
    };
    let labelled = |label: &str| c.sources.iter().find(|s| s.label().eq_ignore_ascii_case(label)).cloned();
    let column = |s: &Source, name: &str| {
        let found = b.columns_of(s).into_iter().find(|x| x.0.eq_ignore_ascii_case(name));
        found.map(|(name, detail)| Meaning::Column { source: s.clone(), name, detail })
    };
    let any = |_: Kind| true;
    let local = || c.locals.iter().find(|l| l.label().eq_ignore_ascii_case(&word)).cloned().map(Meaning::Source);
    match &c.context {
        Context::Table { qualifier } => (if qualifier.is_empty() { local() } else { None }).or_else(|| object(with(qualifier), &any)),
        Context::Procedure { qualifier } => object(with(qualifier), &|k| k == Kind::Procedure),
        Context::Member { qualifier } => {
            if let [label] = qualifier.as_slice()
                && let Some(s) = labelled(label)
            {
                return column(&s, &word);
            }
            // `dbo.Orders.Id`, or a function such as `dbo.NetPrice`.
            let named = c.sources.iter().find(|s| s.alias.is_none() && s.name.len() >= qualifier.len() && s.name.ends_with(qualifier));
            named.and_then(|s| column(s, &word)).or_else(|| object(with(qualifier), &any))
        }
        Context::Variable | Context::Arguments { .. } if word.starts_with('@') => Some(Meaning::Variable(word)),
        Context::InsertColumns { table } => {
            let s = c.sources.iter().find(|s| s.name == *table)?;
            column(s, &word)
        }
        Context::None | Context::NewName | Context::Type => None,
        _ => {
            let from_columns = || c.sources.iter().find_map(|s| column(s, &word));
            let function = || {
                let call = src[c.replace.end..].trim_start().starts_with('(');
                let named = |f: &&&str| f.split('(').next().is_some_and(|n| n.eq_ignore_ascii_case(&word));
                builtin::FUNCTIONS.iter().find(named).filter(|_| call).map(|f| Meaning::Function(f))
            };
            // The name behind an alias says more than the alias.
            labelled(&word).map(Meaning::Source).or_else(function).or_else(from_columns)
        }
    }
}

/// The analysis at the end of the word at `offset`.
fn at_word(src: &str, offset: usize) -> Option<Completion> {
    let t = lex(src);
    let touches = |k: &&tsql::Token| {
        k.start as usize <= offset && offset <= k.end as usize && matches!(k.kind, Token::Word | Token::Quoted | Token::Variable)
    };
    // Between two names, as in `a|.b`, the one that starts here is not meant.
    let word = t.iter().find(touches)?;
    Some(complete(src, word.end as usize))
}

fn unquoted(t: &str) -> String {
    if let Some(inner) = t.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        inner.replace("]]", "]")
    } else {
        t.trim_matches('"').into()
    }
}

/// Lines with the names above each other.
fn aligned(rows: &[(String, String)]) -> String {
    let width = rows.iter().take(SHOWN).map(|r| r.0.chars().count()).max().unwrap_or(0).min(40);
    let mut out = String::from("```\n");
    for (name, detail) in rows.iter().take(SHOWN) {
        out.push_str(&format!("{name:width$}  {detail}\n"));
    }
    if rows.len() > SHOWN {
        out.push_str(&format!("and {} more\n", rows.len() - SHOWN));
    }
    out + "```"
}

pub fn describe(src: &str, offset: usize, world: &World) -> Option<Description> {
    let c = at_word(src, offset)?;
    let b = Builder::lookup(src, world, &c);
    let of_object = |catalog: &Catalog, o: &Object| {
        let mut text = format!("**{}** {}", o.title(), o.kind.name());
        let list = |i: crate::ColumnInfo| {
            let more =
                [(i.primary_key, "key"), (i.identity, "identity"), (i.computed, "computed"), (i.nullable, "null"), (i.output, "output")];
            let more: String = more.iter().filter(|m| m.0).map(|m| format!(", {}", m.1)).collect();
            (i.name.to_string(), format!("{}{more}", i.type_name))
        };
        let parameters: Vec<_> = catalog.parameters(o.id).map(list).collect();
        let columns: Vec<_> = catalog.columns(o.id).map(list).collect();
        for rows in [parameters, columns].iter().filter(|r| !r.is_empty()) {
            text += &format!("\n\n{}", aligned(rows));
        }
        text
    };
    let text = match meaning(src, world, &c)? {
        Meaning::Object(catalog, o, _) => of_object(catalog, o),
        Meaning::Column { source, name, detail } => {
            let owner = if source.name.is_empty() { source.label().to_string() } else { source.name.join(".") };
            format!("**{name}** {detail}\n\ncolumn of {owner}")
        }
        Meaning::Source(s) => match b.find(&s.name, |_| true).filter(|_| s.columns.is_none()) {
            Some((catalog, o)) => of_object(catalog, o),
            None => {
                let rows = b.columns_of(&s);
                let title = if s.name.is_empty() {
                    format!("**{}** subquery", s.label())
                } else {
                    format!("**{}** in this script", s.name.join("."))
                };
                if rows.is_empty() { title } else { format!("{title}\n\n{}", aligned(&rows)) }
            }
        },
        Meaning::Variable(v) => {
            let (_, text) = tsql::declared_at(src, offset, &v)?;
            format!("```\n{}\n```", &src[text])
        }
        Meaning::Function(f) => format!("```\n{f}\n```\n\nbuilt-in function"),
    };
    Some(Description { range: c.replace, text })
}

pub fn definition(src: &str, offset: usize, world: &World) -> Option<Definition> {
    let c = at_word(src, offset)?;
    let b = Builder::lookup(src, world, &c);
    let here = |name: &str| tsql::declared_at(src, offset, name).map(|d| Definition::Here(d.0));
    match meaning(src, world, &c)? {
        Meaning::Object(_, o, database) => Some(Definition::Object(database, o.clone())),
        Meaning::Variable(v) => here(&v),
        Meaning::Source(s) | Meaning::Column { source: s, .. } => {
            if s.columns.is_some() {
                return here(s.name.first()?);
            }
            let database = if s.name.len() > 2 { s.name.first().cloned() } else { None };
            b.find(&s.name, |_| true).map(|(_, o)| Definition::Object(database, o.clone()))
        }
        Meaning::Function(_) => None,
    }
}

pub fn signature(src: &str, caret: usize, world: &World) -> Option<Signature> {
    let call = tsql::call_at(src, caret)?;
    let c = complete(src, caret);
    let b = Builder::lookup(src, world, &c);
    let fits = |k: Kind| if call.exec { k == Kind::Procedure } else { matches!(k, Kind::ScalarFunction | Kind::TableFunction) };
    if let Some((catalog, o)) = b.find(&call.name, fits) {
        let shown = |p: crate::ColumnInfo| format!("{} {}{}", p.name, p.type_name, if p.output { " OUTPUT" } else { "" });
        let named = call.named.as_ref().and_then(|n| catalog.parameters(o.id).position(|p| p.name.eq_ignore_ascii_case(n)));
        let parameters: Vec<String> = catalog.parameters(o.id).map(shown).collect();
        return Some(Signature { name: o.title(), parameters, active: named.unwrap_or(call.argument), exec: call.exec });
    }
    let [name] = call.name.as_slice() else { return None };
    let f = builtin::FUNCTIONS.iter().find(|f| f.split('(').next().is_some_and(|n| n.eq_ignore_ascii_case(name)))?;
    let (name, rest) = f.split_once('(')?;
    let parameters: Vec<String> = rest.trim_end_matches(')').split(", ").filter(|p| !p.is_empty()).map(str::to_string).collect();
    // `...` stands for as many as one likes.
    let active = if parameters.last().is_some_and(|p| p == "...") { call.argument.min(parameters.len() - 1) } else { call.argument };
    Some(Signature { name: name.into(), parameters, active, exec: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::complete::tests::world;

    /// `|` marks the place.
    fn at(marked: &str) -> (String, usize) {
        (marked.replacen('|', "", 1), marked.find('|').unwrap())
    }

    #[test]
    fn hovering_says_what_a_name_is() {
        let w = world();
        for (sql, want) in [
            ("SELECT o.Cust|omerId FROM dbo.Orders o", "**CustomerId** int\n\ncolumn of dbo.Orders"),
            ("SELECT Tot|al FROM dbo.Orders", "**Total** decimal(18,2), null\n\ncolumn of dbo.Orders"),
            ("SELECT * FROM dbo.Order|Totals", "**dbo.OrderTotals** view\n\n```\nOrderId  int\nTotal    decimal(38,2)\n```"),
            ("SELECT o|.Id FROM dbo.OrderTotals o", "**dbo.OrderTotals** view\n\n```\nOrderId  int\nTotal    decimal(38,2)\n```"),
            ("EXEC Get|Orders 1", "**dbo.GetOrders** procedure\n\n```\n@CustomerId  int\n@From        date\n@Count       int, output\n```"),
            ("SELECT dbo.Net|Price(1)", "**dbo.NetPrice** scalar function\n\n```\n@Price  money\n```"),
            ("DECLARE @id bigint; SELECT @i|d", "```\n@id bigint\n```"),
            ("SELECT DATE|ADD(day, 1, 2)", "```\nDATEADD(datepart, number, date)\n```\n\nbuilt-in function"),
            ("WITH r AS (SELECT Id FROM dbo.Orders) SELECT * FROM |r", "**r** in this script\n\n```\nId  \n```"),
            ("SELECT d.| Id FROM (SELECT Id FROM dbo.Orders) d", ""),
        ] {
            let (src, offset) = at(sql);
            assert_eq!(describe(&src, offset, &w).map(|d| d.text).unwrap_or_default(), want, "{sql}");
        }
        for quiet in ["SEL|ECT 1", "SELECT 'Ord|ers'", "SELECT 1 -- dbo.Ord|ers", "SELECT * FROM dbo.Unk|nown", "SELECT 1| + 2", "|"] {
            let (src, offset) = at(quiet);
            assert_eq!(describe(&src, offset, &w), None, "{quiet}");
        }
    }

    #[test]
    fn names_lead_to_their_definition() {
        let w = world();
        let go = |sql: &str| {
            let (src, offset) = at(sql);
            definition(&src, offset, &w).map(|d| match d {
                Definition::Here(r) => format!("{} {}", r.start, &src[r.clone()]),
                Definition::Object(d, o) => format!("{}{}", d.map(|d| format!("{d}:")).unwrap_or_default(), o.title()),
            })
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(go("SELECT * FROM Or|ders"), some("dbo.Orders"));
        assert_eq!(go("SELECT o|.Id FROM dbo.Orders o"), some("dbo.Orders"));
        assert_eq!(go("SELECT o.I|d FROM dbo.Orders o"), some("dbo.Orders"));
        assert_eq!(go("SELECT * FROM Logging.audit.Ev|ents"), some("Logging:audit.Events"));
        assert_eq!(go("EXEC stock.Re|stock"), some("stock.Restock"));
        assert_eq!(go("DECLARE @x int; SELECT @|x"), some("8 @x"));
        assert_eq!(go("WITH r AS (SELECT 1 a) SELECT a FROM r|"), some("5 r"));
        assert_eq!(go("SELECT 1 a INTO #t; SELECT t.a| FROM #t t"), some("16 #t"));
        assert_eq!(go("SELECT GETDATE|()"), None);
    }

    #[test]
    fn arguments_are_followed() {
        let w = world();
        let show = |sql: &str| {
            let (src, caret) = at(sql);
            signature(&src, caret, &w).map(|s| format!("{}({}) {}", s.name, s.parameters.join(", "), s.active))
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(show("SELECT DATEADD(day, |"), some("DATEADD(datepart, number, date) 1"));
        assert_eq!(show("SELECT COALESCE(1, 2, 3, |"), some("COALESCE(expression, ...) 1"));
        assert_eq!(show("EXEC dbo.GetOrders 1, |"), some("dbo.GetOrders(@CustomerId int, @From date, @Count int OUTPUT) 1"));
        assert_eq!(show("EXEC dbo.GetOrders @Count = |"), some("dbo.GetOrders(@CustomerId int, @From date, @Count int OUTPUT) 2"));
        assert_eq!(show("SELECT dbo.NetPrice(|)"), some("dbo.NetPrice(@Price money) 0"));
        assert_eq!(show("SELECT GETDATE(|"), some("GETDATE() 0"));
        assert_eq!(show("SELECT dbo.Unknown(|"), None);
        assert_eq!(show("SELECT (1 + |"), None);
    }
}
