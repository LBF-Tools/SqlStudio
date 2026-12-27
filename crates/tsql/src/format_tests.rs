use super::*;

fn ok(src: &str) -> String {
    let out = format(src, 0).unwrap_or_else(|e| panic!("{e:?}: {src}"));
    assert_eq!(format(&out, 0).as_deref(), Ok(out.as_str()), "a second time changes it");
    out
}

#[test]
fn short_queries_stay_on_a_line() {
    assert_eq!(ok("select  *\nfrom dbo.Orders\nwhere Id=1"), "SELECT * FROM dbo.Orders WHERE Id = 1");
    assert_eq!(ok("select count( * ),-1, 2-1 , a.b\tfrom t"), "SELECT count(*), -1, 2 - 1, a.b FROM t");
}

#[test]
fn clauses_go_below_each_other() {
    let src = "select o.Id, c.Name, sum(o.Total) as Total from dbo.Orders o inner join dbo.Customers c on c.Id=o.CustomerId left join x on x.a=1 and x.b between 1 and 2 where o.Total>10 and (c.Name like 'a%' or c.Name is null) group by o.Id, c.Name order by Total desc;";
    let want = "SELECT o.Id, c.Name, sum(o.Total) AS Total
FROM dbo.Orders o
INNER JOIN dbo.Customers c ON c.Id = o.CustomerId
LEFT JOIN x ON x.a = 1 AND x.b BETWEEN 1 AND 2
WHERE o.Total > 10 AND (c.Name LIKE 'a%' OR c.Name IS NULL)
GROUP BY o.Id, c.Name
ORDER BY Total DESC;";
    assert_eq!(ok(src), want);
}

#[test]
fn long_lists_and_conditions_break() {
    let src = "select FirstColumnOfTheTable, AnotherColumn, SecondColumnOfTheTable, ThirdColumnOfTheTable, FourthColumnOfTheTable from t where FirstColumnOfTheTable = 'something' and SecondColumnOfTheTable = 'something' and ThirdColumn = 1";
    let want = "SELECT
    FirstColumnOfTheTable,
    AnotherColumn,
    SecondColumnOfTheTable,
    ThirdColumnOfTheTable,
    FourthColumnOfTheTable
FROM t
WHERE FirstColumnOfTheTable = 'something'
    AND SecondColumnOfTheTable = 'something'
    AND ThirdColumn = 1";
    assert_eq!(ok(src), want);
}

#[test]
fn blocks_are_indented() {
    let src = "create procedure dbo.P @a int, @b int as begin set nocount on\nif @a=1 select 1 else if @a=2 begin select 2 end else select 3\n\n\nbegin try exec dbo.Q @a, @b=2 end try begin catch throw; end catch\nwhile @a<3 set @a=@a+1\nselect 4 end\ngo\nselect 1";
    let want = "CREATE PROCEDURE dbo.P @a int, @b int
AS
BEGIN
    SET NOCOUNT ON
    IF @a = 1
        SELECT 1
    ELSE IF @a = 2
    BEGIN
        SELECT 2
    END
    ELSE
        SELECT 3

    BEGIN TRY
        EXEC dbo.Q @a, @b = 2
    END TRY
    BEGIN CATCH
        THROW;
    END CATCH
    WHILE @a < 3
        SET @a = @a + 1
    SELECT 4
END
GO
SELECT 1";
    assert_eq!(ok(src), want);
}

#[test]
fn comments_stay_where_they_belong() {
    let src = "-- top\n\n/* block */\nselect a, -- first\n b -- second\n-- about from\nfrom t /* inline */ where x=1 -- end\n\n-- alone\n\nselect 2\nif 1=1\nbegin\nselect 3\n-- last inside\nend\n-- bye";
    let want = "-- top

/* block */
SELECT
    a, -- first
    b -- second
-- about from
FROM t /* inline */
WHERE x = 1 -- end

-- alone

SELECT 2
IF 1 = 1
BEGIN
    SELECT 3
    -- last inside
END
-- bye";
    assert_eq!(ok(src), want);
}

#[test]
fn tables_and_the_rest() {
    let src = "create table dbo.T(Id int not null identity(1,1) primary key,Name nvarchar(50) null, Price decimal(10,2) default (0)) on [PRIMARY]\ninsert into dbo.T(Name,Price) values('a',1),('b',2)\nupdate t set Name='x', Price=2 from dbo.T t where t.Id=1\ndelete from dbo.T where Id=2;with a as (select 1 x) select * from a";
    let want = "CREATE TABLE dbo.T(
    Id int NOT NULL identity(1, 1) PRIMARY KEY,
    Name nvarchar(50) NULL,
    Price decimal(10, 2) DEFAULT (0)
) ON [PRIMARY]
INSERT INTO dbo.T(Name, Price) VALUES ('a', 1), ('b', 2)
UPDATE t
SET Name = 'x', Price = 2
FROM dbo.T t
WHERE t.Id = 1
DELETE FROM dbo.T WHERE Id = 2;
WITH a AS (SELECT 1 x) SELECT * FROM a";
    assert_eq!(ok(src), want.replace("identity", "IDENTITY"));
}

#[test]
fn case_and_subqueries() {
    let src = "select case when a=1 then 'one' when a=2 then 'two' end x, case when SomeLongColumnName = 'some long value' then 'the first result' when SomeLongColumnName = 'another' then 'second' else 'none' end y from (select a, SomeLongColumnName from dbo.SomeLongTableName where Something = 1 and Other = 2) d";
    let want = "SELECT
    CASE WHEN a = 1 THEN 'one' WHEN a = 2 THEN 'two' END x,
    CASE
        WHEN SomeLongColumnName = 'some long value' THEN 'the first result'
        WHEN SomeLongColumnName = 'another' THEN 'second'
        ELSE 'none'
    END y
FROM (
    SELECT a, SomeLongColumnName
    FROM dbo.SomeLongTableName
    WHERE Something = 1 AND Other = 2
) d";
    assert_eq!(ok(src), want);
}

#[test]
fn names_keep_their_case_and_odd_things_their_spaces() {
    assert_eq!(
        ok("select [from], t.[key], t.Order, \"select\" from sys.objects"),
        "SELECT [from], t.[key], t.Order, \"select\" FROM sys.objects"
    );
    assert_eq!(ok("select geometry::Point(1,2,0), $(db).x, - -1, a%2"), "SELECT geometry::Point(1, 2, 0), $(db).x, - -1, a % 2");
    assert_eq!(ok("set @a||='x' select 1<<2,a>>=3,1 < 2,x=-1,~ 5"), "SET @a ||= 'x'\nSELECT 1 << 2, a >>= 3, 1 < 2, x = -1, ~ 5");
    assert_eq!(ok("\u{feff}select  1"), "\u{feff}SELECT 1");
    assert_eq!(ok("select -$-23.00,x=$+10, a-$5"), "SELECT -$-23.00, x = $+10, a - $5");
    assert_eq!(ok("goto done\ndone:\nselect 1"), "GOTO done\ndone:\nSELECT 1");
    assert_eq!(ok("select 1\r\nselect 2\r\n"), "SELECT 1\r\nSELECT 2\r\n");
    assert_eq!(ok(""), "");
}

#[test]
fn unfinished_statements_are_left_alone() {
    assert_eq!(ok("select   (1 +\n  2\ngo\nselect  2"), "select   (1 +\n  2\nGO\nSELECT 2");
    assert_eq!(format(":setvar db master\nselect 1", 0), Err(Refused::Sqlcmd));
}

#[test]
fn a_part_keeps_its_indent() {
    assert_eq!(format("select 1\nselect 2\n", 8).unwrap(), "        SELECT 1\n        SELECT 2\n");
}

#[test]
fn very_deep_nesting_is_no_problem() {
    let deep = format!("select {}1{}", "(".repeat(50_000), ")".repeat(50_000));
    assert!(format(&deep, 0).is_ok());
}
