-- Makes a small database for docs/CHECKLIST.md. Run it once, on
-- (localdb)\SqlStudioDev. The last lines remove the database again.

CREATE DATABASE SqlStudioCheck;
GO
CREATE TABLE SqlStudioCheck.dbo.Customers (
    Id int NOT NULL CONSTRAINT PK_Customers PRIMARY KEY,
    Code varchar(10) NOT NULL,
    Name nvarchar(50) NOT NULL,
    Since date NOT NULL
);
CREATE TABLE SqlStudioCheck.dbo.Orders (
    Id int NOT NULL CONSTRAINT PK_Orders PRIMARY KEY,
    CustomerId int NOT NULL,
    Number bigint NOT NULL,
    Price decimal(10, 2) NOT NULL,
    Made datetime2(3) NOT NULL,
    Pickup time(0) NULL,
    Paid bit NOT NULL,
    Note nvarchar(100) NULL
);
GO
USE SqlStudioCheck;
ALTER TABLE dbo.Orders ADD CONSTRAINT FK_Orders_Customers FOREIGN KEY (CustomerId) REFERENCES dbo.Customers (Id);
INSERT dbo.Customers (Id, Code, Name, Since) VALUES
    (1, '007', N'Müller & Söhne', '2019-03-04'),
    (2, '042', N'Łukasz <Test>', '2024-02-29');
INSERT dbo.Orders (Id, CustomerId, Number, Price, Made, Pickup, Paid, Note) VALUES
    (1, 1, 1234567890123456789, 12.50, '2026-01-31T23:59:59.123', '08:30:00', 1, N'=1+1'),
    (2, 1, 2, 1000.00, '2026-02-28T00:00:00', NULL, 0, N'two' + CHAR(13) + CHAR(10) + N'lines'),
    (3, 2, 3, -0.01, '2026-12-24T18:00:00', '18:00:00', 1, NULL),
    (4, 2, 4, 99.90, '2026-12-28T09:15:30', '23:59:59', 0, N'日本語 😀');
PRINT 'Ready: the database SqlStudioCheck has 2 customers and 4 orders.';

-- When you are done: select the two lines below, press Ctrl+K, Ctrl+U and then F5.
-- USE master; ALTER DATABASE SqlStudioCheck SET SINGLE_USER WITH ROLLBACK IMMEDIATE;
-- DROP DATABASE SqlStudioCheck;
