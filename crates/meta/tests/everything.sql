-- One database with every feature that scripts must keep. Used by server.rs.
ALTER DATABASE CURRENT ADD FILEGROUP Extra;
GO
CREATE SCHEMA sales;
GO
CREATE SCHEMA [odd ]] name];
GO
CREATE TYPE dbo.Phone FROM varchar(20) NOT NULL;
CREATE TYPE sales.Note FROM nvarchar(max) NULL;
CREATE TYPE dbo.IdList AS TABLE (Id int NOT NULL PRIMARY KEY CLUSTERED, Name nvarchar(20) COLLATE Latin1_General_BIN2 NULL DEFAULT N'x', CHECK (Id > 0), UNIQUE NONCLUSTERED (Name DESC), INDEX ix NONCLUSTERED (Name, Id));
CREATE SEQUENCE sales.Numbers AS bigint START WITH 100 INCREMENT BY 5 MINVALUE 100 MAXVALUE 100000 CYCLE CACHE 20;
CREATE SEQUENCE dbo.Plain AS decimal(10, 0) NO CACHE;
CREATE PARTITION FUNCTION ByYear (date) AS RANGE RIGHT FOR VALUES ('2024-01-01', '2025-01-01', '2026-01-01');
CREATE PARTITION SCHEME YearScheme AS PARTITION ByYear ALL TO ([PRIMARY]);
CREATE PARTITION FUNCTION ByName (nvarchar(20)) AS RANGE LEFT FOR VALUES (N'g''x', N'س');
CREATE PARTITION SCHEME NameScheme AS PARTITION ByName ALL TO ([PRIMARY]);
GO
CREATE FUNCTION dbo.Twice (@a int) RETURNS int WITH SCHEMABINDING AS BEGIN RETURN @a * 2 END;
GO
-- Every type.
CREATE TABLE dbo.AllTypes (
    c_bigint bigint, c_int int NOT NULL, c_smallint smallint, c_tinyint tinyint, c_bit bit, c_decimal decimal(38, 10), c_numeric numeric(5, 0),
    c_money money, c_smallmoney smallmoney, c_float float, c_float24 float(24), c_real real, c_date date, c_time time(3), c_datetime datetime,
    c_smalldatetime smalldatetime, c_datetime2 datetime2(7), c_dt2 datetime2(0), c_offset datetimeoffset(5), c_char char(10), c_varchar varchar(8000),
    c_varcharmax varchar(max), c_nchar nchar(4), c_nvarchar nvarchar(4000), c_nvarcharmax nvarchar(max), c_text text, c_ntext ntext,
    c_binary binary(8), c_varbinary varbinary(100), c_varbinarymax varbinary(max), c_image image, c_guid uniqueidentifier, c_xml xml,
    c_variant sql_variant, c_hierarchy hierarchyid, c_geography geography, c_geometry geometry, c_sysname sysname, c_phone dbo.Phone, c_note sales.Note,
    c_collated nvarchar(10) COLLATE Persian_100_CI_AI, c_version rowversion
);
-- Identity, computed columns, defaults, checks, keys.
CREATE TABLE sales.Customers (
    Id int IDENTITY(10, 5) NOT FOR REPLICATION NOT NULL CONSTRAINT PK_Customers PRIMARY KEY CLUSTERED WITH (FILLFACTOR = 80, PAD_INDEX = ON),
    Name nvarchar(100) NOT NULL CONSTRAINT DF_Name DEFAULT (N'it''s'),
    Code varchar(10) NOT NULL DEFAULT 'A',
    Total AS (Id * 2),
    Kept AS (ISNULL(Id, 0) + 1) PERSISTED NOT NULL,
    KeptNull AS (LEN(Name)) PERSISTED,
    Mark uniqueidentifier ROWGUIDCOL NOT NULL DEFAULT NEWID(),
    Email varchar(100) MASKED WITH (FUNCTION = 'email()') NULL,
    Age int NULL CONSTRAINT CK_Age CHECK (Age >= 0 AND Age < 150),
    Sparse1 int SPARSE NULL, Sparse2 varchar(5) SPARSE NULL, Rest xml COLUMN_SET FOR ALL_SPARSE_COLUMNS,
    CHECK (LEN(Code) > 0),
    CONSTRAINT UQ_Code UNIQUE NONCLUSTERED (Code DESC, Name) WITH (IGNORE_DUP_KEY = ON),
    CONSTRAINT CK_Twice CHECK (dbo.Twice(Age) < 1000)
);
-- Only system names.
CREATE TABLE dbo.Unnamed (Id int PRIMARY KEY NONCLUSTERED, Parent int NULL REFERENCES dbo.Unnamed (Id), Value int DEFAULT 1 CHECK (Value <> 7), UNIQUE CLUSTERED (Value));
-- Heap on another filegroup, large values elsewhere, compression, lock escalation.
CREATE TABLE dbo.Heap (a int NOT NULL, b nvarchar(max) NULL) ON [PRIMARY] TEXTIMAGE_ON Extra;
ALTER TABLE dbo.Heap REBUILD WITH (DATA_COMPRESSION = PAGE);
ALTER TABLE dbo.Heap SET (LOCK_ESCALATION = AUTO);
CREATE TABLE dbo.OnExtra (a int NOT NULL, b int NULL, c nvarchar(max), CONSTRAINT PK_OnExtra PRIMARY KEY NONCLUSTERED (a) ON [PRIMARY]) ON Extra TEXTIMAGE_ON [PRIMARY];
CREATE INDEX IX_Default ON dbo.OnExtra (b) ON [PRIMARY];
CREATE INDEX IX_Same ON dbo.OnExtra (b, a);
CREATE TABLE dbo.Moved (a int NOT NULL, b int NULL, CONSTRAINT UQ_Moved UNIQUE NONCLUSTERED (b) ON Extra);
CREATE CLUSTERED INDEX CX ON dbo.Moved (a) ON Extra;
-- Partitioned, with different compression per partition.
CREATE TABLE sales.Orders (
    Id int NOT NULL, OrderDate date NOT NULL, CustomerId int NOT NULL, Amount decimal(18, 2) NULL, Status tinyint NOT NULL,
    CONSTRAINT PK_Orders PRIMARY KEY CLUSTERED (OrderDate, Id DESC) WITH (DATA_COMPRESSION = PAGE ON PARTITIONS (1 TO 2), DATA_COMPRESSION = ROW ON PARTITIONS (4)) ON YearScheme (OrderDate)
);
CREATE TABLE dbo.PartitionedHeap (n nvarchar(20) NOT NULL, v int NULL) ON NameScheme (n);
CREATE NONCLUSTERED INDEX IX_Customer ON sales.Orders (CustomerId, OrderDate DESC) INCLUDE (Amount, Status) WHERE (Status > 0 AND CustomerId IS NOT NULL) WITH (FILLFACTOR = 70, ALLOW_PAGE_LOCKS = OFF, STATISTICS_NORECOMPUTE = ON, DATA_COMPRESSION = PAGE) ON [PRIMARY];
CREATE UNIQUE NONCLUSTERED INDEX [IX odd ]] name] ON sales.Orders (Id, OrderDate) WITH (ALLOW_ROW_LOCKS = OFF, OPTIMIZE_FOR_SEQUENTIAL_KEY = ON);
CREATE NONCLUSTERED INDEX IX_Off ON sales.Orders (Amount) ON Extra;
ALTER INDEX IX_Off ON sales.Orders DISABLE;
-- Columnstore.
CREATE TABLE dbo.Facts (Id int NOT NULL, Day date NOT NULL, Value float NULL, INDEX CCI CLUSTERED COLUMNSTORE WITH (COMPRESSION_DELAY = 10));
CREATE TABLE dbo.Archive (Id int NOT NULL, Day date NOT NULL);
CREATE CLUSTERED COLUMNSTORE INDEX CCI_Archive ON dbo.Archive ORDER (Day) WITH (DATA_COMPRESSION = COLUMNSTORE_ARCHIVE);
CREATE TABLE dbo.Mixed (Id int NOT NULL PRIMARY KEY, a int NULL, b int NULL);
CREATE NONCLUSTERED COLUMNSTORE INDEX NCCI ON dbo.Mixed (a, b) WHERE (a > 1);
-- Foreign keys of every sort.
CREATE TABLE sales.OrderLines (
    OrderDate date NOT NULL, OrderId int NOT NULL, Line int NOT NULL, CustomerId int NULL DEFAULT 10,
    CONSTRAINT PK_Lines PRIMARY KEY (OrderDate, OrderId, Line),
    CONSTRAINT FK_Order FOREIGN KEY (OrderDate, OrderId) REFERENCES sales.Orders (OrderDate, Id) ON DELETE CASCADE ON UPDATE NO ACTION,
    CONSTRAINT FK_Customer FOREIGN KEY (CustomerId) REFERENCES sales.Customers (Id) ON DELETE SET NULL ON UPDATE SET DEFAULT NOT FOR REPLICATION
);
ALTER TABLE sales.Orders WITH NOCHECK ADD CONSTRAINT FK_Untrusted FOREIGN KEY (CustomerId) REFERENCES sales.Customers (Id);
ALTER TABLE sales.Orders WITH NOCHECK ADD CONSTRAINT FK_Off FOREIGN KEY (CustomerId) REFERENCES sales.Customers (Id);
ALTER TABLE sales.Orders NOCHECK CONSTRAINT FK_Off;
ALTER TABLE sales.Orders WITH NOCHECK ADD CONSTRAINT CK_Untrusted CHECK (Amount >= 0);
ALTER TABLE sales.Orders WITH NOCHECK ADD CONSTRAINT CK_Off CHECK NOT FOR REPLICATION (Amount >= -1);
ALTER TABLE sales.Orders NOCHECK CONSTRAINT CK_Off;
-- Temporal.
CREATE TABLE dbo.Prices (
    Id int NOT NULL PRIMARY KEY CLUSTERED, Price money NOT NULL,
    ValidFrom datetime2(3) GENERATED ALWAYS AS ROW START HIDDEN NOT NULL, ValidTo datetime2(3) GENERATED ALWAYS AS ROW END NOT NULL,
    PERIOD FOR SYSTEM_TIME (ValidFrom, ValidTo)
) WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = dbo.PricesHistory, HISTORY_RETENTION_PERIOD = 6 MONTHS));
-- Names that need quotes.
CREATE TABLE [odd ]] name].[select] ([from] int NOT NULL, [a]]b] int NULL, [with space] AS ([from] + 1), CONSTRAINT [PK 'x'] PRIMARY KEY ([from]));
GO
SET ANSI_NULLS OFF;
GO
CREATE TABLE dbo.OldNulls (a int NULL);
GO
SET ANSI_NULLS ON;
GO
CREATE SYNONYM dbo.Orders FOR sales.Orders;
CREATE SYNONYM dbo.Elsewhere FOR [other server].[db].dbo.[a table];
GO
-- Views that need each other, in an order that names do not give.
CREATE VIEW dbo.z_first WITH SCHEMABINDING AS SELECT CustomerId, COUNT_BIG(*) AS n FROM sales.Orders GROUP BY CustomerId;
GO
CREATE UNIQUE CLUSTERED INDEX IX_View ON dbo.z_first (CustomerId);
GO
CREATE NONCLUSTERED INDEX IX_View2 ON dbo.z_first (n);
GO
CREATE VIEW dbo.a_second AS SELECT * FROM dbo.z_first /* comment 'x' */;
GO
SET QUOTED_IDENTIFIER OFF;
GO
CREATE PROCEDURE dbo.OldSettings AS SELECT "text" AS a;
GO
SET QUOTED_IDENTIFIER ON;
GO
CREATE PROCEDURE sales.GetOrders @Id int, @Name nvarchar(50) = N'x', @Ids dbo.IdList READONLY, @Total money OUTPUT AS
-- dbo.OldName in a comment
SELECT @Total = SUM(Amount) FROM sales.Orders WHERE Id = @Id;
GO
CREATE PROC BeforeRename AS SELECT 'BeforeRename' AS a;
GO
EXEC sp_rename 'dbo.BeforeRename', 'After Rename';
GO
CREATE FUNCTION dbo.Split (@a nvarchar(max)) RETURNS TABLE AS RETURN SELECT @a AS part;
GO
CREATE FUNCTION dbo.Multi (@a int) RETURNS @t TABLE (x int, y nvarchar(5)) AS BEGIN INSERT @t VALUES (@a, N'a'); RETURN END;
GO
CREATE TRIGGER sales.AfterOrder ON sales.Orders AFTER INSERT, UPDATE AS SET NOCOUNT ON;
GO
CREATE TRIGGER sales.[Off] ON sales.Orders AFTER DELETE AS SET NOCOUNT ON;
GO
DISABLE TRIGGER sales.[Off] ON sales.Orders;
GO
CREATE TRIGGER OnDatabase ON DATABASE FOR DROP_SYNONYM AS SET NOCOUNT ON;
GO
EXEC sp_addextendedproperty N'MS_Description', N'It''s the customers', N'SCHEMA', N'sales', N'TABLE', N'Customers';
EXEC sp_addextendedproperty N'MS_Description', N'سلام', N'SCHEMA', N'sales', N'TABLE', N'Customers', N'COLUMN', N'Name';
EXEC sp_addextendedproperty N'Why', N'fast', N'SCHEMA', N'sales', N'TABLE', N'Orders', N'INDEX', N'IX_Customer';
EXEC sp_addextendedproperty N'Why', N'rule', N'SCHEMA', N'sales', N'TABLE', N'Customers', N'CONSTRAINT', N'CK_Age';
EXEC sp_addextendedproperty N'MS_Description', N'a view', N'SCHEMA', N'dbo', N'VIEW', N'a_second';
GO
-- What SMO found missing: see tools/smo.
CREATE XML SCHEMA COLLECTION [odd ]] name].[Shape's] AS N'<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema"><xs:element name="a" type="xs:int"/></xs:schema>';
GO
CREATE TABLE dbo.Extras (
    Id int NOT NULL PRIMARY KEY, Doc xml (CONTENT [odd ]] name].[Shape's]) NULL, Whole xml (DOCUMENT [odd ]] name].[Shape's]) NULL,
    Phone varchar(20) MASKED WITH (FUNCTION = 'partial(1,"x''y",2)') NULL, Age int MASKED WITH (FUNCTION = 'random(1, 12)') NULL
);
GO
EXEC sp_settriggerorder N'sales.AfterOrder', 'first', 'INSERT'; EXEC sp_settriggerorder N'sales.AfterOrder', 'last', 'UPDATE';
EXEC sp_settriggerorder N'OnDatabase', 'first', 'DROP_SYNONYM', 'DATABASE';
EXEC sp_addextendedproperty N'd', N'a parameter', N'SCHEMA', N'sales', N'PROCEDURE', N'GetOrders', N'PARAMETER', N'@Id';
EXEC sp_addextendedproperty N'd', N'a procedure', N'SCHEMA', N'sales', N'PROCEDURE', N'GetOrders';
EXEC sp_addextendedproperty N'd', N'a function', N'SCHEMA', N'dbo', N'FUNCTION', N'Split';
EXEC sp_addextendedproperty N'd', N'a trigger', N'SCHEMA', N'sales', N'TABLE', N'Orders', N'TRIGGER', N'AfterOrder';
EXEC sp_addextendedproperty N'd', N'on the database', N'TRIGGER', N'OnDatabase';
EXEC sp_addextendedproperty N'd', N'a sequence', N'SCHEMA', N'sales', N'SEQUENCE', N'Numbers';
EXEC sp_addextendedproperty N'd', N'a synonym', N'SCHEMA', N'dbo', N'SYNONYM', N'Elsewhere';
EXEC sp_addextendedproperty N'd', N'a type', N'SCHEMA', N'sales', N'TYPE', N'Note';
EXEC sp_addextendedproperty N'd', N'a table type', N'SCHEMA', N'dbo', N'TYPE', N'IdList';
EXEC sp_addextendedproperty N'd', N'a schema', N'SCHEMA', N'sales';
GO
-- Rows, at the limits of their types.
INSERT dbo.AllTypes (c_bigint, c_int, c_decimal, c_money, c_float, c_real, c_date, c_time, c_datetime, c_smalldatetime, c_datetime2, c_offset, c_char, c_varchar, c_nvarcharmax,
    c_text, c_ntext, c_binary, c_varbinarymax, c_image, c_guid, c_xml, c_hierarchy, c_geography, c_geometry, c_sysname, c_phone, c_collated)
VALUES (-9223372036854775808, 1, -1234567890123456789012345678.0123456789, -922337203685477.5808, 1.7976931348623157E+308, 3.4028235E+38, '0001-01-01', '23:59:59.999',
    '9999-12-31T23:59:59.997', '2079-06-06T23:59:00', '9999-12-31T23:59:59.9999999', '2026-12-22T01:02:03.12345+05:30', 'a', 'it''s', N'سلام 😀' + NCHAR(13) + NCHAR(10) + N'line',
    'text', N'ntext ی', 0x0102, 0xDEADBEEF, 0x01, '6F9619FF-8B86-D011-B42D-00C04FC964FF', N'<a b="1">x</a>', '/1/2/', geography::Point(35.7, 51.4, 4326), geometry::Point(1, 2, 0), N'n', '1', N'ی'),
    (NULL, 2, NULL, NULL, 0.1, 0.1, NULL, NULL, NULL, NULL, NULL, NULL, NULL, '', N'', NULL, NULL, NULL, 0x, NULL, NULL, NULL, NULL, NULL, NULL, N'', '', NULL);
INSERT sales.Customers (Name, Code, Age) VALUES (N'One', 'a', 1), (N'Two', 'b', NULL);
INSERT sales.Orders VALUES (1, '2023-05-05', 10, 1.5, 1), (2, '2026-05-05', 15, NULL, 0);
INSERT sales.OrderLines VALUES ('2023-05-05', 1, 1, 10);
INSERT dbo.Unnamed VALUES (1, NULL, 1), (2, 1, 2);
DECLARE @n bigint = NEXT VALUE FOR sales.Numbers; SET @n = NEXT VALUE FOR sales.Numbers;
