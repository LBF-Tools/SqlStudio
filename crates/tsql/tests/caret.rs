//! Caret cases. `|` marks the caret. Every case also runs with broken SQL
//! around it, because that is the normal state of a script being edited.
use tsql::{Context, complete};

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
fn surrounded_by_broken_sql() {
    let (mut bad, mut n) = (vec![], 0);
    for (sql, want) in CASES.iter().chain(HARDER) {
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
    for (sql, _) in CASES.iter().chain(HARDER) {
        let sql = sql.replace('|', "");
        for end in (0..=sql.len()).filter(|i| sql.is_char_boundary(*i)) {
            for caret in (0..=end).filter(|i| sql.is_char_boundary(*i)) {
                let _ = complete(&sql[..end], caret);
            }
        }
    }
}
