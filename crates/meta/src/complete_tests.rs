//! What is suggested where. `|` marks the caret.
//!
//! Each case lists what the menu shows: `A; B` are the first entries in that
//! order, `+A` is anywhere in it, `-A` is not in it, and `none` is no menu.
use super::*;
use crate::catalog::{COMPUTED, Column, IDENTITY, Link, NULLABLE, OUTPUT, PRIMARY};

fn catalog(objects: &[(i32, Kind, &str, &str, &[&str])], links: &[(i32, i32, &str, &str)]) -> Arc<Catalog> {
    let mut c = Catalog { complete: true, has_columns: true, ..Default::default() };
    for (id, kind, schema, name, columns) in objects {
        let list: Vec<Column> = columns
            .iter()
            .map(|d| {
                let mut words = d.split(' ');
                let (name, ty) = (words.next().unwrap(), words.next().unwrap_or("int"));
                let flags = words.map(|w| match w {
                    "key" => PRIMARY,
                    "null" => NULLABLE,
                    "identity" => IDENTITY,
                    "computed" => COMPUTED,
                    _ => OUTPUT,
                });
                Column { name: c.texts.add(name), type_name: c.texts.add(ty), flags: flags.sum() }
            })
            .collect();
        if kind.has_columns() {
            c.columns.add(*id, &list)
        } else {
            c.parameters.add(*id, &list)
        }
        c.objects.push(Object { id: *id, schema: (*schema).into(), name: (*name).into(), kind: *kind, parent: 0, modified: 1 });
    }
    for (from, to, a, b) in links {
        let pair = (c.texts.add(a), c.texts.add(b));
        match c.links.iter_mut().find(|l| l.from == *from && l.to == *to) {
            Some(l) => l.pairs.push(pair),
            None => c.links.push(Link { from: *from, to: *to, pairs: vec![pair] }),
        }
    }
    c.index();
    Arc::new(c)
}

pub(crate) fn world() -> World {
    let current = catalog(
        &[
            (
                1,
                Kind::Table,
                "dbo",
                "Customers",
                &["Id int key identity", "Name nvarchar(100)", "Email varchar(100) null", "CreatedAt datetime2(7)"],
            ),
            (
                2,
                Kind::Table,
                "dbo",
                "Orders",
                &["Id int key identity", "CustomerId int", "OrderDate date", "Total decimal(18,2) null", "Year int computed"],
            ),
            (3, Kind::Table, "dbo", "OrderLines", &["OrderId int key", "LineNo int key", "ProductId int", "Qty int", "Order int null"]),
            (4, Kind::Table, "stock", "Products", &["Id int key", "Name nvarchar(50)", "Unit Price money"]),
            (5, Kind::Table, "stock", "Product Groups", &["Id int key", "Group nvarchar(20)"]),
            (6, Kind::View, "dbo", "OrderTotals", &["OrderId int", "Total decimal(38,2)"]),
            (7, Kind::Procedure, "dbo", "GetOrders", &["@CustomerId int", "@From date", "@Count int output"]),
            (8, Kind::Procedure, "stock", "Restock", &["@ProductId int"]),
            (9, Kind::ScalarFunction, "dbo", "NetPrice", &["@Price money"]),
            (10, Kind::TableFunction, "dbo", "SplitIds", &["value int"]),
            (11, Kind::Synonym, "dbo", "Archive", &[]),
            (12, Kind::Type, "dbo", "Phone", &[]),
            (13, Kind::Table, "dbo", "Shipments", &["Id int key", "OrderId int", "LineNo int", "Carrier nvarchar(20)"]),
            (14, Kind::Table, "dbo", "Categories", &["CategoryCode char(3) key", "Id int", "Title nvarchar(20)"]),
            (15, Kind::Table, "dbo", "Tags", &["CategoryCode char(3)", "Id int", "Tag nvarchar(20)"]),
        ],
        &[
            (2, 1, "CustomerId", "Id"),
            (3, 2, "OrderId", "Id"),
            (3, 4, "ProductId", "Id"),
            (13, 3, "OrderId", "OrderId"),
            (13, 3, "LineNo", "LineNo"),
        ],
    );
    let other = catalog(
        &[(1, Kind::Table, "dbo", "Logs", &["At datetime", "Text nvarchar(max)"]), (2, Kind::Table, "audit", "Events", &["What int"])],
        &[],
    );
    let system = catalog(
        &[
            (1, Kind::View, "sys", "objects", &["name sysname", "object_id int", "type char(2)"]),
            (2, Kind::View, "INFORMATION_SCHEMA", "TABLES", &["TABLE_NAME sysname"]),
            (3, Kind::Procedure, "sys", "sp_help", &["@objname nvarchar(776)"]),
            (4, Kind::Procedure, "sys", "sp_helptext", &["@objname nvarchar(776)"]),
        ],
        &[],
    );
    World {
        current: Some(current),
        others: vec![("Logging".into(), other)],
        databases: ["master", "Shop", "Logging"].map(String::from).into(),
        system: Some(system),
    }
}

fn run(marked: &str, asked: bool, w: &World) -> Vec<Suggestion> {
    let caret = marked.find('|').expect("no caret");
    suggest(&marked.replacen('|', "", 1), caret, w, asked).items
}

fn check(cases: &[(&str, &str)], asked: bool) {
    let w = world();
    let mut bad = vec![];
    for (sql, want) in cases {
        let got = run(sql, asked, &w);
        let labels: Vec<&str> = got.iter().map(|g| g.label.as_str()).collect();
        let mut place = 0;
        let ok = if *want == "none" {
            labels.is_empty()
        } else {
            want.split("; ").all(|x| match x.split_at(1) {
                ("+", name) => labels.contains(&name),
                ("-", name) => !labels.contains(&name),
                _ => {
                    place += 1;
                    labels.get(place - 1) == Some(&x)
                }
            })
        };
        if !ok {
            bad.push(format!("\n  {sql}\n    want {want}\n    got  {}", labels.iter().take(14).copied().collect::<Vec<_>>().join(", ")));
        }
    }
    assert!(bad.is_empty(), "{} of {} failed:{}", bad.len(), cases.len(), bad.concat());
}

/// While typing.
const TYPING: &[(&str, &str)] = &[
    // Tables.
    ("SELECT * FROM |", "Archive; +Orders; +Products; +SplitIds; +stock; +Shop; -GetOrders; -NetPrice"),
    ("SELECT * FROM Or|", "Orders; OrderLines; OrderTotals; -Customers"),
    ("SELECT * FROM ord|", "Orders; OrderLines; OrderTotals"),
    ("SELECT * FROM ol|", "OrderLines"),
    ("SELECT * FROM pg|", "Product Groups"),
    ("SELECT * FROM lines|", "OrderLines"),
    ("SELECT * FROM dbo.|", "+Orders; +Customers; +SplitIds; -Products; -GetOrders"),
    ("SELECT * FROM dbo.Cu|", "Customers"),
    ("SELECT * FROM stock.|", "Product Groups; Products; -Orders"),
    ("SELECT * FROM STOCK.P|", "Products; Product Groups"),
    ("SELECT * FROM [Or|", "Orders; OrderLines"),
    ("SELECT * FROM sto|", "stock"),
    ("SELECT * FROM Logg|", "Logging"),
    ("SELECT * FROM Logging.|", "+audit; +dbo"),
    ("SELECT * FROM Logging.dbo.|", "Logs; -Events"),
    ("SELECT * FROM Logging..|", "+Logs; +Events"),
    ("SELECT * FROM Logging.audit.E|", "Events"),
    ("SELECT * FROM Unknown.dbo.|", "none"),
    ("SELECT * FROM sys.|", "objects"),
    ("SELECT * FROM sys.obj|", "objects"),
    ("SELECT * FROM information_schema.|", "TABLES"),
    ("SELECT * FROM OPENJ|", "OPENJSON"),
    ("SELECT * FROM xyz|", "none"),
    ("SELECT * FROM dbo.Orders o, |", "+Customers; +OrderLines"),
    ("DELETE FROM |", "+Orders; -SplitIds; -GetOrders"),
    ("DELETE |", "+FROM; +Orders"),
    ("UPDATE |", "+Orders; -SplitIds"),
    ("UPDATE Cu|", "Customers"),
    ("INSERT |", "+INTO; +Orders"),
    ("INSERT INTO |", "+Orders; -SplitIds"),
    ("INSERT INTO Ord|", "Orders; OrderLines"),
    ("TRUNCATE TABLE |", "+Orders"),
    ("DROP TABLE |", "+Orders; +IF EXISTS"),
    ("ALTER TABLE dbo.Or|", "Orders; OrderLines"),
    ("MERGE INTO |", "+Orders"),
    ("SELECT * FROM dbo.Orders o CROSS APPLY |", "+SplitIds"),
    // Names made in the script.
    ("WITH recent AS (SELECT Id FROM dbo.Orders) SELECT * FROM |", "recent; +Orders"),
    ("WITH recent AS (SELECT Id FROM dbo.Orders) SELECT * FROM re|", "recent"),
    ("SELECT 1 AS a INTO #work; SELECT * FROM |", "#work"),
    ("SELECT 1 AS a INTO #work; SELECT * FROM #|", "#work"),
    ("DECLARE @t TABLE (a int); SELECT * FROM @|", "@t"),
    ("SELECT 1 AS a, 2 AS b INTO #work; SELECT w.| FROM #work w", "a; b"),
    ("WITH r (x, y) AS (SELECT 1, 2) SELECT r.| FROM r", "x; y"),
    ("WITH r AS (SELECT * FROM dbo.Customers) SELECT r.| FROM r", "Id; Name; Email"),
    ("WITH r AS (SELECT * FROM dbo.Customers), q AS (SELECT *, 1 AS One FROM r) SELECT q.| FROM q", "Id; Name; Email; CreatedAt; One"),
    ("SELECT d.| FROM (SELECT *, 2 AS Two FROM dbo.OrderTotals) d", "OrderId; Total; Two"),
    ("SELECT * INTO #copy FROM dbo.OrderTotals; SELECT c.| FROM #copy c", "OrderId; Total"),
    ("SELECT d.| FROM (SELECT t.* FROM dbo.OrderTotals t) d", "OrderId; Total"),
    ("SELECT d.|, o.Id FROM dbo.Orders o JOIN (SELECT * FROM dbo.Tags) d ON 1 = 1", "CategoryCode; Id; Tag; -OrderDate"),
    ("CREATE TABLE #t (Id int, Name nvarchar(10)); INSERT INTO #t (|", "Id; Name"),
    // Columns of an alias.
    ("SELECT o.| FROM dbo.Orders o", "Id; CustomerId; OrderDate; Total; Year"),
    ("SELECT O.| FROM dbo.Orders o", "Id; CustomerId"),
    ("SELECT o.cu| FROM dbo.Orders o", "CustomerId; -Id"),
    ("SELECT o.date| FROM dbo.Orders o", "OrderDate"),
    ("SELECT o.oD| FROM dbo.Orders o", "OrderDate"),
    ("SELECT Orders.| FROM Orders", "Id; CustomerId"),
    ("SELECT dbo.Orders.| FROM dbo.Orders", "Id; CustomerId"),
    ("SELECT x.| FROM dbo.Orders o", "none"),
    ("SELECT p.| FROM stock.Products p", "Id; Name; Unit"),
    ("SELECT l.| FROM Logging.dbo.Logs l", "At; Text"),
    ("SELECT s.| FROM sys.objects s", "name; object_id; type"),
    ("SELECT v.| FROM dbo.OrderTotals v", "OrderId; Total"),
    ("SELECT f.| FROM dbo.SplitIds('1,2') f", "value"),
    ("SELECT * FROM dbo.Orders o WHERE o.|", "Id; CustomerId"),
    ("SELECT * FROM dbo.Orders o JOIN dbo.Customers c ON c.| = o.CustomerId", "Id; Name"),
    ("SELECT d.| FROM (SELECT Id, Total AS Sum1 FROM dbo.Orders) d", "Id; Sum1"),
    ("UPDATE o SET o.| FROM dbo.Orders o", "Id; CustomerId"),
    ("UPDATE dbo.Orders SET Total = 1 OUTPUT inserted.|", "Id; CustomerId"),
    ("DELETE FROM dbo.Orders OUTPUT deleted.T|", "Total"),
    ("SELECT * FROM dbo.Customers c WHERE EXISTS (SELECT 1 FROM dbo.Orders o WHERE o.CustomerId = c.|)", "Id; Name; Email"),
    ("SELECT * FROM dbo.Orders o ORDER BY o.O|", "OrderDate"),
    // Columns without an alias.
    ("SELECT | FROM dbo.Orders", "Id; CustomerId; OrderDate; Total; Year"),
    ("SELECT Id, | FROM dbo.Orders", "Id; CustomerId"),
    ("SELECT cust| FROM dbo.Orders", "CustomerId"),
    ("SELECT * FROM dbo.Orders WHERE |", "Id; CustomerId"),
    ("SELECT * FROM dbo.Orders WHERE Tot|", "Total"),
    ("SELECT * FROM dbo.Orders WHERE Id = 1 AND |", "Id; CustomerId"),
    ("SELECT * FROM dbo.Orders GROUP BY |", "Id; CustomerId"),
    ("SELECT * FROM dbo.Orders ORDER BY Ord|", "OrderDate"),
    ("SELECT nam| FROM dbo.Orders o JOIN dbo.Customers c ON c.Id = o.CustomerId", "Name"),
    ("UPDATE dbo.Orders SET |", "Id; CustomerId"),
    ("UPDATE dbo.Orders SET Tot|", "Total"),
    ("UPDATE dbo.Orders SET Total = 1, Ord|", "OrderDate"),
    ("UPDATE dbo.Orders SET Total = 1 WHERE |", "Id"),
    ("DELETE FROM dbo.Orders WHERE Cus|", "CustomerId"),
    ("SELECT SUM(To|) FROM dbo.Orders", "Total"),
    ("SELECT CASE WHEN Tot| FROM dbo.Orders", "Total"),
    ("SELECT ROW_NUMBER() OVER (PARTITION BY Cus|) FROM dbo.Orders", "CustomerId"),
    ("IF EXISTS (SELECT 1 FROM dbo.Orders WHERE Cus|", "CustomerId"),
    // Before FROM is written.
    ("SELECT Carr|", "Carrier"),
    ("SELECT Emai|", "Email"),
    ("SELECT Id, Carr|", "Carrier"),
    ("SELECT |", "none"),
    // Joins.
    ("SELECT * FROM dbo.Orders o JOIN |", "dbo.Customers c ON c.Id = o.CustomerId; dbo.OrderLines ol ON ol.OrderId = o.Id; +Shipments"),
    ("SELECT * FROM dbo.Orders o INNER JOIN Cu|", "dbo.Customers c ON c.Id = o.CustomerId; Customers"),
    ("SELECT * FROM dbo.Orders JOIN |", "dbo.Customers c ON c.Id = Orders.CustomerId"),
    ("SELECT * FROM dbo.OrderLines ol LEFT JOIN Pro|", "stock.Products p ON p.Id = ol.ProductId; Products"),
    ("SELECT * FROM dbo.OrderLines ol JOIN Ship|", "dbo.Shipments s ON s.OrderId = ol.OrderId AND s.[LineNo] = ol.[LineNo]"),
    ("SELECT * FROM dbo.Orders c JOIN Cust|", "dbo.Customers c2 ON c2.Id = c.CustomerId"),
    ("SELECT * FROM dbo.Orders o JOIN dbo.Customers c ON |", "c.Id = o.CustomerId"),
    ("SELECT * FROM dbo.Customers c JOIN dbo.Orders o ON |", "o.CustomerId = c.Id"),
    ("SELECT * FROM dbo.OrderLines a JOIN dbo.Shipments b ON |", "b.OrderId = a.OrderId AND b.[LineNo] = a.[LineNo]"),
    ("SELECT * FROM dbo.Categories c JOIN dbo.Tags t ON |", "t.CategoryCode = c.CategoryCode; -t.Id = c.Id"),
    ("SELECT * FROM dbo.Orders o JOIN dbo.OrderLines l ON l.OrderId = o.Id JOIN stock.Products p ON |", "p.Id = l.ProductId"),
    // INSERT.
    ("INSERT INTO dbo.Orders |", "All 3 columns with VALUES; +VALUES; +SELECT"),
    ("INSERT INTO dbo.Orders (|", "All 3 columns with VALUES; CustomerId; OrderDate; Total; Id; -Year"),
    ("INSERT INTO dbo.Orders (CustomerId, |", "OrderDate; Total; Id; -CustomerId; -Year"),
    ("INSERT INTO dbo.Orders (Tot|", "Total"),
    ("INSERT INTO dbo.Orders (CustomerId) VA|", "VALUES"),
    ("INSERT INTO dbo.Orders (CustomerId) SEL|", "SELECT"),
    // Procedures.
    ("EXEC |", "GetOrders; Restock; -sp_help; -Orders"),
    ("EXEC Get|", "GetOrders"),
    ("EXEC stock.|", "Restock; -GetOrders"),
    ("EXEC sp_h|", "sp_help; sp_helptext"),
    ("EXEC dbo.GetOrders |", "@CustomerId; @From; @Count"),
    ("EXEC GetOrders @CustomerId = 1, |", "@From; @Count; -@CustomerId"),
    ("EXEC GetOrders @Fr|", "@From"),
    ("EXEC sp_help |", "@objname"),
    ("ALTER PROCEDURE |", "GetOrders; Restock"),
    // Variables.
    ("DECLARE @id int, @name int; SELECT @|", "@id; @name"),
    ("DECLARE @id int; SELECT * FROM dbo.Orders WHERE Id = @i|", "@id"),
    ("SELECT @@ro|", "@@ROWCOUNT"),
    ("SELECT @@|", "+@@TRANCOUNT; +@@VERSION"),
    ("DECLARE @x int; SET @|", "@x"),
    // Functions.
    ("SELECT getd|", "GETDATE"),
    ("SELECT ISNU|", "ISNULL; ISNUMERIC"),
    ("SELECT * FROM dbo.Orders WHERE OrderDate > DATEA|", "DATEADD"),
    ("SELECT DATEADD(|", "year; quarter; month"),
    ("SELECT DATEADD(mo|", "month"),
    ("SELECT DATEDIFF(da|, OrderDate, GETDATE()) FROM dbo.Orders", "dayofyear"),
    ("SELECT DATEADD(day, |) FROM dbo.Orders", "Id; -year"),
    ("SELECT dbo.|", "NetPrice; -Orders"),
    ("SELECT dbo.Ne| FROM dbo.Orders", "NetPrice"),
    ("SELECT Net|", "NetPrice"),
    // Types.
    ("DECLARE @a |", "bigint; +int; +nvarchar(50); +Phone; +TABLE ("),
    ("DECLARE @a nv|", "nvarchar(50); nvarchar(max)"),
    ("DECLARE @a dec|", "decimal(18, 2)"),
    ("SELECT CAST(Total AS mo|) FROM dbo.Orders", "money"),
    ("SELECT CONVERT(va|", "varchar(50); varchar(max); varbinary(50)"),
    ("CREATE TABLE dbo.New (Id big|", "bigint"),
    ("CREATE PROC dbo.P @phone Ph|", "Phone"),
    // Words.
    ("SEL|", "SELECT"),
    ("INS|", "INSERT INTO"),
    ("BEGIN TR|", "TRAN; TRY"),
    ("SELECT 1; UPD|", "UPDATE"),
    ("SELECT * FROM dbo.Orders WH|", "WHERE"),
    ("SELECT * FROM dbo.Orders o WHE|", "WHERE"),
    ("SELECT * FROM dbo.Orders o LE|", "LEFT JOIN"),
    ("SELECT * FROM dbo.Orders o INN|", "INNER JOIN"),
    ("SELECT Id FR|", "FROM"),
    ("SELECT * FR|", "FROM"),
    ("SELECT Id, Total FRO| dbo.Orders", "FROM"),
    ("SELECT * FROM dbo.Orders WHERE Id = 1 AN|", "AND"),
    ("SELECT * FROM dbo.Orders WHERE Id = 1 ORD|", "ORDER BY"),
    ("SELECT * FROM dbo.Orders WHERE Total IS |", "NULL; NOT NULL"),
    ("SELECT * FROM dbo.Orders ORDER BY Id DE|", "DESC"),
    ("SELECT * FROM dbo.Orders GROUP |", "BY"),
    ("SELECT * FROM dbo.Orders o LEFT |", "JOIN; OUTER JOIN"),
    ("SELECT CASE WHEN Id = 1 TH|", "THEN"),
    ("CREATE |", "+TABLE; +PROCEDURE"),
    ("DROP PR|", "PROCEDURE"),
    ("SET NOC|", "NOCOUNT ON"),
    ("USE |", "Logging; master; Shop"),
    ("USE Sh|", "Shop"),
    ("SELECT DIS|", "DISTINCT"),
    ("SELECT TO| FROM dbo.Customers", "TOP (100); TOP (1)"),
    ("UPDATE dbo.Orders SET Total = 1 WH|", "WHERE"),
];

/// The menu stays shut, because Enter or Tab would do something unwanted.
const QUIET: &[&str] = &[
    // An alias is being made up.
    "SELECT * FROM dbo.Orders o|",
    "SELECT * FROM dbo.Orders c|",
    "SELECT * FROM dbo.Orders i|",
    "SELECT * FROM dbo.Orders w|",
    "SELECT * FROM dbo.Orders AS or|",
    "SELECT Total t| FROM dbo.Orders",
    "SELECT Total AS To| FROM dbo.Orders",
    "SELECT * FROM (SELECT 1 a) d|",
    "SELECT * FROM dbo.Orders ol|",
    // The word is complete.
    "SELECT * FROM dbo.Orders o WHERE o|",
    "SELECT o| FROM dbo.Orders o",
    "SELECT o.Id| FROM dbo.Orders o",
    "SELECT Id| FROM dbo.Orders",
    "SELECT|",
    "SELECT * FROM dbo.Orders WHERE|",
    "SELECT * FROM dbo.Orders WHERE Id = 1 AND|",
    "DECLARE @id int; SELECT @id|",
    "EXEC dbo.GetOrders @From|",
    "DECLARE @a int|",
    // New names.
    "CREATE TABLE |",
    "CREATE TABLE dbo.Or|",
    "CREATE OR ALTER PROCEDURE dbo.Get|",
    "DECLARE @|",
    "DECLARE @cust|",
    "WITH |",
    "WITH ord|",
    "SELECT 1 AS |",
    "SELECT 1 INTO #o|",
    "ALTER TABLE dbo.Orders ADD CONSTRAINT |",
    // Text, comments and numbers.
    "SELECT 'Or|",
    "SELECT 'Orders|'",
    "SELECT 1 -- Or|",
    "SELECT /* Or| */ 1",
    "SELECT 1|",
    "SELECT TOP 10|",
    "SELECT * FROM dbo.Orders WHERE Id = 12|",
    // Between things.
    "|",
    "SELECT 1; |",
    "SELECT * FROM dbo.Orders |",
    "SELECT * FROM dbo.Orders o |",
    "SELECT Id | FROM dbo.Orders",
    "SELECT * FROM dbo.Orders WHERE Id = 1 |",
    "PRINT |",
];

/// Ctrl+Space or Ctrl+J: the user wants to see what there is.
const ASKED: &[(&str, &str)] = &[
    ("|", "+SELECT; +GetOrders"),
    ("SELECT | FROM dbo.Orders o", "Id; CustomerId; +o; +GETDATE; +CASE; +NetPrice"),
    ("SELECT Id| FROM dbo.Orders", "Id"),
    ("SELECT * FROM dbo.Orders o |", "+WHERE; +INNER JOIN; +ORDER BY"),
    ("SELECT * FROM dbo.Orders o W|", "WHERE"),
    ("SELECT Id | FROM dbo.Orders", "+FROM; +AS"),
    ("SELECT |", "+GETDATE; +TOP (100); -Id"),
    ("SELECT C| ", "+CustomerId; +CASE; +COUNT"),
    ("CREATE TABLE |", "none"),
    ("SELECT 'x|'", "none"),
    ("SELECT *| FROM dbo.Orders", "All 5 columns"),
    ("SELECT * FROM dbo.Orders WHERE Id = 1 |", "+AND; +ORDER BY; -Id"),
];

#[test]
fn while_typing() {
    check(TYPING, false);
}

#[test]
fn stays_out_of_the_way() {
    let cases: Vec<(&str, &str)> = QUIET.iter().map(|q| (*q, "none")).collect();
    check(&cases, false);
}

#[test]
fn when_asked() {
    check(ASKED, true);
}

/// What the first suggestion puts into the script.
#[test]
fn what_is_inserted() {
    let w = world();
    for (sql, want) in [
        ("SELECT * FROM Or|", "SELECT * FROM dbo.Orders"),
        ("SELECT * FROM dbo.Or|", "SELECT * FROM dbo.Orders"),
        ("SELECT * FROM [Or|", "SELECT * FROM dbo.Orders"),
        ("SELECT * FROM Or|ders", "SELECT * FROM dbo.Orders"),
        ("SELECT * FROM pg|", "SELECT * FROM stock.[Product Groups]"),
        ("SELECT * FROM Logging.dbo.|", "SELECT * FROM Logging.dbo.Logs"),
        ("SELECT cust| FROM dbo.Orders o", "SELECT CustomerId FROM dbo.Orders o"),
        ("SELECT ema| FROM dbo.Orders o JOIN dbo.Customers c ON 1 = 1", "SELECT c.Email FROM dbo.Orders o JOIN dbo.Customers c ON 1 = 1"),
        ("SELECT ol.Order| FROM dbo.OrderLines ol", "SELECT ol.[Order] FROM dbo.OrderLines ol"),
        ("SELECT g.gro| FROM stock.[Product Groups] g", "SELECT g.[Group] FROM stock.[Product Groups] g"),
        ("SELECT getd|", "SELECT GETDATE()"),
        ("SELECT isnul|", "SELECT ISNULL("),
        ("SELECT isnul|(a, b)", "SELECT ISNULL(a, b)"),
        ("SELECT getd|()", "SELECT GETDATE()"),
        (
            "INSERT INTO dbo.Orders (|)",
            "INSERT INTO dbo.Orders (CustomerId, OrderDate, Total)\nVALUES (/* int */, /* date */, /* decimal(18,2) */)",
        ),
        ("EXEC getor|", "EXEC dbo.GetOrders"),
        ("EXEC dbo.GetOrders |", "EXEC dbo.GetOrders @CustomerId = "),
        ("EXEC sp_helpt|", "EXEC sp_helptext"),
        ("SELECT * FROM dbo.Orders o JOIN |", "SELECT * FROM dbo.Orders o JOIN dbo.Customers c ON c.Id = o.CustomerId"),
        (
            "INSERT INTO dbo.Orders |",
            "INSERT INTO dbo.Orders (CustomerId, OrderDate, Total)\nVALUES (/* int */, /* date */, /* decimal(18,2) */)",
        ),
        (
            "INSERT INTO dbo.Orders (|",
            "INSERT INTO dbo.Orders (CustomerId, OrderDate, Total)\nVALUES (/* int */, /* date */, /* decimal(18,2) */)",
        ),
        (
            "UPDATE o SET tot| FROM dbo.Orders o JOIN dbo.Customers c ON 1 = 1",
            "UPDATE o SET Total FROM dbo.Orders o JOIN dbo.Customers c ON 1 = 1",
        ),
    ] {
        let caret = sql.find('|').unwrap();
        let src = sql.replacen('|', "", 1);
        let s = suggest(&src, caret, &w, true);
        let first = s.items.first().unwrap_or_else(|| panic!("nothing for {sql}"));
        assert_eq!(format!("{}{}{}", &src[..s.replace.start], first.insert, &src[s.replace.end..]), want, "{sql}");
    }
}

#[test]
fn stars_become_columns() {
    let w = world();
    let expand = |sql: &str| {
        let caret = sql.find('|').unwrap();
        let src = sql.replacen('|', "", 1);
        expand_star(&src, caret, &w).map(|(r, t)| format!("{}{t}{}", &src[..r.start], &src[r.end..]))
    };
    let some = |s: &str| Some(s.to_string());
    assert_eq!(expand("SELECT *| FROM dbo.Orders o"), some("SELECT Id, CustomerId, OrderDate, Total, Year FROM dbo.Orders o"));
    assert_eq!(
        expand("SELECT *| FROM dbo.OrderTotals t JOIN stock.[Product Groups] g ON 1 = 1"),
        some("SELECT t.OrderId, t.Total, g.Id, g.[Group] FROM dbo.OrderTotals t JOIN stock.[Product Groups] g ON 1 = 1")
    );
    assert_eq!(expand("SELECT 1, t.*| FROM dbo.OrderTotals t"), some("SELECT 1, t.OrderId, t.Total FROM dbo.OrderTotals t"));
    assert_eq!(expand("SELECT *| FROM dbo.Orders o JOIN dbo.Unknown u ON 1 = 1"), None, "never half of the columns");
    assert_eq!(expand("SELECT COUNT(*|) FROM dbo.Orders"), None);
}

#[test]
fn unknown_databases_are_asked_for() {
    let w = world();
    let missing = |sql: &str| suggest(&sql.replacen('|', "", 1), sql.find('|').unwrap(), &w, false).missing;
    assert_eq!(missing("SELECT * FROM shop.|").as_deref(), Some("Shop"));
    assert_eq!(missing("SELECT * FROM Shop.dbo.O|").as_deref(), Some("Shop"));
    for known in ["SELECT * FROM Logging.dbo.|", "SELECT * FROM dbo.|", "SELECT * FROM |", "SELECT Shop.| FROM dbo.Orders Shop"] {
        assert_eq!(missing(known).as_deref(), if known.contains("Shop.|") { Some("Shop") } else { None }, "{known}");
    }
}

#[test]
fn an_empty_world_is_no_problem() {
    let w = World::default();
    for (sql, _) in TYPING {
        run(sql, true, &w);
    }
    assert_eq!(run("SEL|", false, &w)[0].label, "SELECT");
}

#[test]
fn there_are_enough_cases() {
    // The plan asks for 300, together with the 116 of `tsql`.
    assert!(TYPING.len() + QUIET.len() + ASKED.len() + 116 >= 300, "{}", TYPING.len() + QUIET.len() + ASKED.len());
}
