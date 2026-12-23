//! Caret cases. `|` marks the caret. Every case also runs with broken SQL
//! around it, because that is the normal state of a script being edited.
use tsql::{Context, call_at, complete, star_at};

/// Compact form: `context prefix | source, source`.
fn describe(marked: &str) -> String {
    let caret = marked.find('|').expect("no caret");
    let sql = marked.replacen('|', "", 1);
    let c = complete(&sql, caret);
    let q = |v: &[String]| v.join(".");
    let ctx = match &c.context {
        Context::None => "none".into(),
        Context::Statement => "statement".into(),
        Context::Table { qualifier } => format!("table({})", q(qualifier)),
        Context::Member { qualifier } => format!("member({})", q(qualifier)),
        Context::Expression => "expr".into(),
        Context::JoinCondition => "on".into(),
        Context::InsertColumns { table } => format!("insert({})", q(table)),
        Context::Procedure { qualifier } => format!("proc({})", q(qualifier)),
        Context::Variable => "variable".into(),
        Context::AfterTable => "after".into(),
        Context::NewName => "new".into(),
        Context::Type => "type".into(),
        Context::Arguments { procedure, given } => {
            format!("args({}{})", q(procedure), given.iter().map(|g| format!(" {g}")).collect::<String>())
        }
        Context::AfterInsert { table } => format!("after-insert({})", q(table)),
    };
    let sources: Vec<String> = c
        .sources
        .iter()
        .map(|s| {
            let mut o = if s.outer { "^".to_string() } else { String::new() };
            o += &if s.name.is_empty() { "()".into() } else { q(&s.name) };
            if let Some(a) = &s.alias {
                o += &format!(" {a}")
            }
            if let Some(c) = &s.columns {
                o += &format!("[{}]", c.join(" "))
            }
            o
        })
        .collect();
    format!("{ctx} {} | {}", c.prefix, sources.join(", ")).replace("  ", " ")
}

const CASES: &[(&str, &str)] = &[
    // The two most common positions.
    ("SELECT o.| FROM dbo.Orders o", "member(o) | dbo.Orders o"),
    ("SELECT | FROM dbo.Orders o", "expr | dbo.Orders o"),
    ("SELECT o.Cu| FROM dbo.Orders o", "member(o) Cu | dbo.Orders o"),
    ("SELECT Id, | FROM dbo.Orders", "expr | dbo.Orders"),
    ("SELECT o.\nFROM dbo.Orders o WHERE o.|", "member(o) | dbo.Orders o"),
    // Tables.
    ("SELECT * FROM |", "table() | "),
    ("SELECT * FROM Or|", "table() Or | "),
    ("SELECT * FROM dbo.|", "table(dbo) | "),
    ("SELECT * FROM Sales..Or|", "table(Sales.) Or | "),
    ("SELECT * FROM dbo.A a, |", "table() | dbo.A a"),
    ("SELECT * FROM dbo.A a JOIN |", "table() | dbo.A a"),
    ("SELECT * FROM dbo.A a CROSS APPLY |", "table() | dbo.A a"),
    ("SELECT * FROM dbo.A |", "after | dbo.A"),
    ("SELECT * FROM dbo.A WITH (NOLOCK) JOIN dbo.B b ON b.|", "member(b) | dbo.A, dbo.B b"),
    // Joins.
    ("SELECT * FROM dbo.A a JOIN dbo.B b ON |", "on | dbo.A a, dbo.B b"),
    ("SELECT * FROM dbo.A a JOIN dbo.B b ON a.Id = b.|", "member(b) | dbo.A a, dbo.B b"),
    ("SELECT | FROM (dbo.A a JOIN dbo.B b ON a.x = b.x) JOIN C ON 1=1", "expr | dbo.A a, dbo.B b, C"),
    ("SELECT x.| FROM dbo.Fn(1, 2) x", "member(x) | dbo.Fn x"),
    // Other clauses.
    ("SELECT * FROM dbo.A a WHERE |", "expr | dbo.A a"),
    ("SELECT * FROM dbo.A a ORDER BY a.|", "member(a) | dbo.A a"),
    ("SELECT Id FROM dbo.A GROUP BY I|", "expr I | dbo.A"),
    ("SELECT CASE WHEN a.x = 1 THEN | END FROM dbo.A a", "expr | dbo.A a"),
    // Subqueries see their parents, marked ^.
    ("SELECT * FROM dbo.A a WHERE EXISTS (SELECT 1 FROM dbo.B b WHERE b.x = a.|)", "member(a) | dbo.B b, ^dbo.A a"),
    ("SELECT * FROM dbo.A a WHERE a.Id IN (SELECT | FROM dbo.B)", "expr | dbo.B, ^dbo.A a"),
    ("SELECT d.| FROM (SELECT Id, Name AS N, 1+1 AS Two, x.y FROM dbo.A) d", "member(d) | () d[Id N Two y]"),
    ("SELECT d.| FROM (SELECT * FROM dbo.A) AS d", "member(d) | () d[*]"),
    ("SELECT v.| FROM (VALUES (1, 2)) v (a, b)", "member(v) | () v[a b]"),
    ("SELECT a FROM dbo.A UNION ALL SELECT | FROM dbo.B", "expr | dbo.B"),
    ("SELECT | FROM dbo.A UNION SELECT b FROM dbo.B", "expr | dbo.A"),
    // CTEs.
    ("WITH c AS (SELECT Id, Total = SUM(x) FROM dbo.A) SELECT c.| FROM c", "member(c) | c[Id Total]"),
    ("WITH c (p, q) AS (SELECT 1, 2) SELECT | FROM c", "expr | c[p q]"),
    ("WITH a AS (SELECT 1 x), b AS (SELECT | FROM a) SELECT * FROM b", "expr | a[x]"),
    // Changes.
    ("INSERT INTO dbo.A (|) VALUES (1)", "insert(dbo.A) | dbo.A"),
    ("INSERT dbo.A (Id, |", "insert(dbo.A) | dbo.A"),
    ("INSERT INTO dbo.A (Id) SELECT b.| FROM dbo.B b", "member(b) | dbo.A, dbo.B b"),
    ("UPDATE dbo.A SET |", "expr | dbo.A"),
    ("UPDATE o SET o.| FROM dbo.Orders o", "member(o) | dbo.Orders o"),
    ("DELETE FROM dbo.A WHERE |", "expr | dbo.A"),
    ("DELETE o FROM dbo.Orders o WHERE o.|", "member(o) | dbo.Orders o"),
    ("MERGE dbo.A AS t USING dbo.B AS s ON t.Id = s.|", "member(s) | dbo.A t, dbo.B s"),
    // Procedures and variables.
    ("EXEC dbo.|", "proc(dbo) | "),
    ("DECLARE @id int; SELECT * FROM dbo.A WHERE Id = @i|", "variable @i | dbo.A"),
    // Quoting.
    ("SELECT [o r].| FROM [my db].[dbo].[Order]]s] AS [o r]", "member(o r) | my db.dbo.Order]s o r"),
    ("SELECT * FROM [Or|", "table() Or | "),
    // Nothing to offer.
    ("SELECT 'it''s | here' FROM dbo.A", "none | "),
    ("SELECT 1 /* a /* b */ | */ FROM dbo.A", "none | "),
    ("SELECT 1 -- note |", "none | "),
];

/// Places where the menu has to stay shut, or offers something of its own.
const SPECIAL: &[(&str, &str)] = &[
    ("SELECT o.Id AS | FROM dbo.Orders o", "new | "),
    ("SELECT SUM(x) AS To|, 2 FROM dbo.A", "new To | "),
    ("SELECT * FROM dbo.A AS |", "new | "),
    ("SELECT CAST(a.x AS |) FROM dbo.A a", "type | dbo.A a"),
    ("SELECT CAST(a.x AS nv|) FROM dbo.A a", "type nv | dbo.A a"),
    ("SELECT CONVERT(|, a.x) FROM dbo.A a", "type | dbo.A a"),
    ("SELECT TRY_CAST(x AS |", "type | "),
    ("DECLARE @a |", "type | "),
    ("DECLARE @a int = 1, @b |", "type | "),
    ("DECLARE @a AS |", "type | "),
    ("DECLARE @|", "new @ | "),
    ("DECLARE @a int, @b|", "new @b | "),
    ("CREATE TABLE |", "new | "),
    ("CREATE TABLE dbo.|", "new | "),
    ("CREATE TABLE dbo.X (Id |", "type | "),
    ("CREATE TABLE dbo.X (Id int NOT NULL, Name nv|", "type nv | "),
    ("CREATE OR ALTER PROCEDURE dbo.|", "new | "),
    ("CREATE PROC dbo.P @Id |", "type | "),
    ("CREATE PROC dbo.P (@Id int, @Name |", "type | "),
    ("CREATE FUNCTION dbo.F (@Id |) RETURNS int", "type | "),
    ("ALTER TABLE |", "table() | "),
    ("DROP TABLE |", "table() | "),
    ("TRUNCATE TABLE dbo.|", "table(dbo) | "),
    ("ALTER PROCEDURE |", "proc() | "),
    ("CREATE VIEW dbo.V AS SELECT | FROM dbo.A", "expr | dbo.A"),
    ("WITH |", "new | "),
    ("WITH a AS (SELECT 1 x), |", "new | "),
    ("WITH a AS (SELECT 1 x) SELECT x, | FROM a", "expr | a[x]"),
    ("SELECT TOP 10| FROM dbo.A", "none | "),
    ("SELECT 1.5| FROM dbo.A", "none | "),
    ("EXEC dbo.GetOrders |", "args(dbo.GetOrders) | "),
    ("EXEC dbo.GetOrders @|", "args(dbo.GetOrders) @ | "),
    ("EXEC dbo.GetOrders @Id = 1, |", "args(dbo.GetOrders @Id) | "),
    ("EXEC dbo.GetOrders @Id = 1, @Na|", "args(dbo.GetOrders @Id) @Na | "),
    ("EXEC @r = dbo.GetOrders |", "args(dbo.GetOrders) | "),
    ("DECLARE @x int; EXEC dbo.GetOrders @Id = @|", "variable @ | "),
    ("INSERT INTO dbo.A |", "after-insert(dbo.A) | dbo.A"),
    ("INSERT dbo.A |", "after-insert(dbo.A) | dbo.A"),
    ("INSERT INTO dbo.A (Id) |", "expr | dbo.A"),
    ("ALTER TABLE dbo.A ADD CONSTRAINT |", "new | "),
];

/// Written after the engine first passed, to see whether it generalises.
const HARDER: &[(&str, &str)] = &[
    ("SELECT * FROM dbo.A a LEFT OUTER JOIN dbo.B b ON a.Id = b.Id AND |", "expr | dbo.A a, dbo.B b"),
    ("SELECT * FROM dbo.A a JOIN dbo.B b ON a.Id = b.Id JOIN dbo.C c ON c.|", "member(c) | dbo.A a, dbo.B b, dbo.C c"),
    ("SELECT TOP (10) WITH TIES a.| FROM dbo.A a ORDER BY a.x", "member(a) | dbo.A a"),
    ("SELECT DISTINCT TOP 5 | FROM dbo.A", "expr | dbo.A"),
    ("SELECT ROW_NUMBER() OVER (PARTITION BY a.| ORDER BY a.x) FROM dbo.A a", "member(a) | dbo.A a"),
    ("SELECT (SELECT MAX(b.|) FROM dbo.B b WHERE b.x = a.x) FROM dbo.A a", "member(b) | dbo.B b, ^dbo.A a"),
    ("SELECT * FROM dbo.A a CROSS APPLY (SELECT TOP 1 * FROM dbo.B b WHERE b.x = a.|) y", "member(a) | dbo.B b, ^dbo.A a"),
    ("SELECT y.| FROM dbo.A a CROSS APPLY (SELECT TOP 1 b.p, q = 2 FROM dbo.B b) y", "member(y) | dbo.A a, () y[p q]"),
    ("SELECT j.| FROM dbo.A a CROSS APPLY OPENJSON(a.Doc) WITH (Id int, Name nvarchar(50)) j", "member(j) | dbo.A a, OPENJSON j[Id Name]"),
    ("SELECT * FROM dbo.A PIVOT (SUM(x) FOR m IN ([1], [2])) p WHERE p.|", "member(p) | dbo.A, () p[*]"),
    ("SELECT a.|, b.y FROM dbo.A a, dbo.B b WHERE a.x = b.x", "member(a) | dbo.A a, dbo.B b"),
    ("IF EXISTS (SELECT 1 FROM dbo.A a WHERE a.|) PRINT 'x'", "member(a) | dbo.A a"),
    ("IF @x = 1 SELECT o.| FROM dbo.O o ELSE SELECT 2", "member(o) | dbo.O o"),
    ("WHILE 1 = 1 BEGIN SELECT o.| FROM dbo.O o END", "member(o) | dbo.O o"),
    ("BEGIN TRY SELECT o.| FROM dbo.O o END TRY BEGIN CATCH THROW END CATCH", "member(o) | dbo.O o"),
    ("CREATE PROCEDURE dbo.P @a int AS BEGIN SET NOCOUNT ON; SELECT o.| FROM dbo.O o END", "member(o) | dbo.O o"),
    ("CREATE VIEW dbo.V AS SELECT o.| FROM dbo.O o", "member(o) | dbo.O o"),
    ("DECLARE c CURSOR FOR SELECT o.| FROM dbo.O o", "member(o) | dbo.O o"),
    ("SELECT CASE WHEN x = 1 THEN 'a' ELSE o.| END FROM dbo.O o", "member(o) | dbo.O o"),
    ("UPDATE TOP (5) o SET x = 1 OUTPUT inserted.| FROM dbo.O o", "member(inserted) | dbo.O o"),
    (
        "MERGE INTO dbo.A t USING (SELECT Id FROM dbo.B) s ON t.Id = s.Id WHEN MATCHED THEN UPDATE SET t.x = s.|;",
        "member(s) | dbo.A t, () s[Id]",
    ),
    ("SELECT * FROM dbo.A FOR SYSTEM_TIME AS OF '2026-01-01' a WHERE a.|", "member(a) | dbo.A a"),
    ("SELECT dbo.A.| FROM dbo.A", "member(dbo.A) | dbo.A"),
    ("SELECT * FROM dbo.A a WHERE a.x = 1 |", "expr | dbo.A a"),
    ("SELECT * FROM dbo.A; |", "statement | "),
    ("SELECT 1\nGO\n|", "statement | "),
    ("SELECT * FROM dbo.A a INNER HASH JOIN dbo.B b ON b.|", "member(b) | dbo.A a, dbo.B b"),
    ("ALTER TABLE dbo.|", "table(dbo) | "),
    ("INSERT INTO dbo.A SELECT * FROM |", "table() | dbo.A"),
    ("DELETE FROM o FROM dbo.O AS o JOIN dbo.P p ON p.| = o.x", "member(p) | dbo.O o, dbo.P p"),
];

const BROKEN_ABOVE: &[&str] = &[
    "SELECT * FROM WHERE (a = \n",
    "SELECT a, b, FROM dbo.X x JOIN dbo.Y ON\n",
    "UPDATE dbo.T SET x =\n",
    "SELECT x. FROM dbo.X x\n",
    "IF @a > (SELECT MAX( FROM dbo.Q\n",
];
const BROKEN_BELOW: &[&str] = &["\nSELECT * FROM WHERE (", "\nUPDATE dbo.Z SET (((", "\nSELECT 'never closed", "\n/* never closed"];

#[test]
fn plain() {
    let bad: Vec<String> = CASES
        .iter()
        .filter_map(|(sql, want)| {
            let got = describe(sql);
            (got.trim() != want.trim()).then(|| format!("\n  {sql}\n    want {want}\n    got  {got}"))
        })
        .collect();
    assert!(bad.is_empty(), "{} of {} failed:{}", bad.len(), CASES.len(), bad.concat());
}

#[test]
fn harder() {
    let bad: Vec<String> = HARDER
        .iter()
        .filter_map(|(sql, want)| {
            let got = describe(sql);
            (got.trim() != want.trim()).then(|| format!("\n  {sql}\n    want {want}\n    got  {got}"))
        })
        .collect();
    assert!(bad.is_empty(), "{} of {} failed:{}", bad.len(), HARDER.len(), bad.concat());
}

#[test]
fn special() {
    let bad: Vec<String> = SPECIAL
        .iter()
        .filter_map(|(sql, want)| {
            let got = describe(sql);
            (got.trim() != want.trim()).then(|| format!("\n  {sql}\n    want {want}\n    got  {got}"))
        })
        .collect();
    assert!(bad.is_empty(), "{} of {} failed:{}", bad.len(), SPECIAL.len(), bad.concat());
}

#[test]
fn surrounded_by_broken_sql() {
    let (mut bad, mut n) = (vec![], 0);
    for (sql, want) in CASES.iter().chain(HARDER).chain(SPECIAL) {
        for above in BROKEN_ABOVE.iter().chain(&[""]) {
            for below in BROKEN_BELOW.iter().chain(&[""]) {
                n += 1;
                let got = describe(&format!("{above}{sql}{below}"));
                if got.trim() != want.trim() {
                    bad.push(format!("\n  {above:?} + {sql} + {below:?}\n    want {want}\n    got  {got}"));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{} of {n} failed:{}", bad.len(), bad.iter().take(14).cloned().collect::<String>());
}

#[test]
fn script_defined_tables() {
    assert_eq!(
        describe("CREATE TABLE #t (Id int PRIMARY KEY, Name nvarchar(10), PRIMARY KEY (Id)); SELECT t.| FROM #t t"),
        "member(t) | #t t[Id Name]"
    );
    assert_eq!(describe("DECLARE @t TABLE (A int, B decimal(10, 2)); SELECT | FROM @t"), "expr | @t[A B]");
    assert_eq!(describe("SELECT Id, x.Name INTO #n FROM dbo.X x\nGO\nSELECT n.| FROM #n n"), "member(n) | #n n[Id Name]");
}

#[test]
fn never_panics_on_any_cut() {
    for (sql, _) in CASES.iter().chain(HARDER).chain(SPECIAL) {
        let sql = sql.replace('|', "");
        for end in (0..=sql.len()).filter(|i| sql.is_char_boundary(*i)) {
            for caret in (0..=end).filter(|i| sql.is_char_boundary(*i)) {
                let _ = complete(&sql[..end], caret);
                let _ = star_at(&sql[..end], caret);
                let _ = call_at(&sql[..end], caret);
            }
        }
    }
}

#[test]
fn stars_that_stand_for_columns() {
    let star = |marked: &str| {
        let caret = marked.find('|').unwrap();
        let sql = marked.replacen('|', "", 1);
        star_at(&sql, caret).map(|s| (sql[s.range].to_string(), s.qualifier, s.sources.len()))
    };
    let some = |t: &str, q: Option<&str>, n| Some((t.to_string(), q.map(str::to_string), n));
    assert_eq!(star("SELECT *| FROM dbo.A"), some("*", None, 1));
    assert_eq!(star("SELECT DISTINCT TOP (5) *| FROM dbo.A a, dbo.B"), some("*", None, 2));
    assert_eq!(star("SELECT TOP 5 *| FROM dbo.A"), some("*", None, 1));
    assert_eq!(star("SELECT a.Id, b.*| FROM dbo.A a, dbo.B b"), some("b.*", Some("b"), 2));
    assert_eq!(star("SELECT 1, *| FROM dbo.A"), some("*", None, 1));
    for s in ["SELECT 2 *| 3", "SELECT COUNT(*|) FROM dbo.A", "SELECT a.x *| 2 FROM dbo.A a", "SELECT * |FROM dbo.A", "SELECT '*|'"] {
        assert_eq!(star(s), None, "{s}");
    }
}

#[test]
fn calls_know_their_argument() {
    let call = |marked: &str| {
        let caret = marked.find('|').unwrap();
        call_at(&marked.replacen('|', "", 1), caret).map(|c| {
            format!(
                "{}{} {}{}",
                if c.exec { "exec " } else { "" },
                c.name.join("."),
                c.argument,
                c.named.map(|n| format!(" {n}")).unwrap_or_default()
            )
        })
    };
    for (sql, want) in [
        ("SELECT DATEADD(|", Some("DATEADD 0")),
        ("SELECT DATEADD(day, | FROM dbo.A", Some("DATEADD 1")),
        ("SELECT DATEADD(day, 1, GETDATE(|))", Some("GETDATE 0")),
        ("SELECT DATEADD(day, 1, GETDATE()|)", Some("DATEADD 2")),
        ("SELECT dbo.Fn(1, (2 + 3), |", Some("dbo.Fn 2")),
        ("SELECT ISNULL((SELECT MAX(x) FROM dbo.B), |", Some("ISNULL 1")),
        ("SELECT CONVERT(varchar(10), |", Some("CONVERT 1")),
        ("EXEC dbo.P |", Some("exec dbo.P 0")),
        ("EXEC dbo.P 1, |", Some("exec dbo.P 1")),
        ("EXEC dbo.P @a = 1, @b = |", Some("exec dbo.P 1 @b")),
        ("EXEC @r = dbo.P 1, 2, |", Some("exec dbo.P 2")),
        ("INSERT INTO dbo.A (Id, |", None),
        ("CREATE TABLE dbo.X (Id int, |", None),
        ("SELECT (1 + |", None),
        ("SELECT * FROM dbo.A WHERE Id IN (1, |", None),
        ("EXEC dbo.P|", None),
        ("EXEC dbo.P 1;|", None),
        ("SELECT 1 |", None),
        ("SELECT DATEADD(-- |", None),
    ] {
        assert_eq!(call(sql).as_deref(), want, "{sql}");
    }
}

#[test]
fn names_get_brackets_only_when_needed() {
    for (name, want) in [
        ("Orders", "Orders"),
        ("Order Lines", "[Order Lines]"),
        ("select", "[select]"),
        ("1a", "[1a]"),
        ("a]b", "[a]]b]"),
        ("#t", "#t"),
        ("قیمت", "قیمت"),
        ("", "[]"),
    ] {
        assert_eq!(tsql::written(name), want);
    }
}

#[test]
fn finds_where_names_are_made() {
    let find = |marked: &str, name: &str| {
        let at = marked.find('|').unwrap();
        let sql = marked.replacen('|', "", 1);
        tsql::declared_at(&sql, at, name).map(|(n, all)| format!("{} {}", n.start, &sql[all]))
    };
    let some = |s: &str| Some(s.to_string());
    assert_eq!(find("DECLARE @a int, @b decimal(10, 2) = 1; SELECT @b|", "@b"), some("16 @b decimal(10, 2)"));
    assert_eq!(find("DECLARE @a int\nGO\nDECLARE @a dbo.Phone; SELECT @a|", "@A"), some("26 @a dbo.Phone"));
    assert_eq!(find("CREATE PROC p @Id AS int AS SELECT @Id|", "@id"), some("14 @Id AS int"));
    assert_eq!(find("DECLARE @t TABLE (a int); SELECT * FROM @t|", "@t"), some("8 @t TABLE (a int)"));
    assert_eq!(find("SELECT @x|", "@x"), None);
    assert_eq!(find("SELECT 1 a INTO #w; SELECT * FROM #w|", "#w"), some("16 #w"));
    assert_eq!(find("WITH a AS (SELECT 1 x), b (y) AS (SELECT 2) SELECT * FROM b|", "b"), some("24 b"));
    assert_eq!(find("SELECT * FROM a|", "a"), None);
}

#[test]
fn formatting_never_changes_what_a_script_says() {
    let cases = CASES.iter().chain(HARDER).chain(SPECIAL).map(|c| c.0.replacen('|', "", 1));
    let scripts = cases.chain([include_str!("../../meta/tests/everything.sql").to_string()]);
    for sql in scripts {
        for around in ["", "\n-- a\n", " /* b */ ", "\nGO\n", "\r\nEND\r\n"] {
            let sql = format!("{around}{sql}{around}SELECT 1");
            let once = tsql::format(&sql, 0).unwrap_or_else(|e| panic!("{e:?} in {sql}"));
            assert_eq!(tsql::format(&once, 0).as_ref(), Ok(&once), "a second time changes {sql}");
        }
    }
}
