# SqlStudio

A light, fast SQL Server client for Windows. It is made for a developer's normal day: write a query, press F5, read the results, look something up, change a row. It keeps the shortcuts and habits of SQL Server Management Studio (SSMS), and it starts in a fifth of a second.

> **Status: before the first release.** Everything under [What it does](#what-it-does) is built and tested, but there is no installer to download yet, so you have to [build it](#build-it).

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/pictures/light.png">
  <img alt="A query and its results, with the tree of servers and databases at the left" src="docs/pictures/dark.png">
</picture>

## How it compares

Measured on one computer with the same scripts and a local server. How, and what these numbers do not say, is in [docs/COMPARISON.md](docs/COMPARISON.md). That was before the new interface, which starts about 0.02 s later and needs 5 MB more.

| | SSMS 22 | SqlStudio |
|---|---|---|
| Start until connected | 1.92 s | 0.18 s |
| Memory, connected and idle | 535 to 541 MB | 67 to 75 MB |
| Memory with 1,000,000 rows shown | 779 to 832 MB | 166 to 168 MB |
| 1,000,000 rows of 8 columns, F5 to the end | 4.4 s | 0.35 s |
| Size on disk | 2,009 MB | 26 MB |

SSMS does far more, and part of its size is what that needs. SqlStudio does not replace it for running a server: jobs can be started but not changed, and there is no plan for regular backups. The full list is in [docs/PRODUCT.md](docs/PRODUCT.md).

## What it does

- **Connect** with Windows or SQL sign-in, to LocalDB, named instances or a pasted connection string. Saved connections have names, groups and colours, and can be imported from SSMS, Azure Data Studio and Visual Studio Code. Passwords are kept in Windows Credential Manager.
- **Write** with completion that knows tables, columns, aliases, CTEs, temp tables and parameters, suggests whole `JOIN`s from foreign keys, and keeps working when other SQL in the file is broken. There is a formatter, snippets, folding, parameter help and go to definition. Mistakes are underlined while you type.
- **Run** everything, the selection or the statement at the caret, with `GO` and `GO n`. Stop works at once. Open transactions are always visible, and unsaved text survives a crash.
- **Read results** without a row limit. Sort, filter, search and total them, copy them as text, CSV, JSON, Markdown, `INSERT` or an `IN` list, and export to CSV, JSON or Excel.
- **Go from a row to what belongs to it**: the customer of an order, or its lines, through the foreign keys. And compare two results to see which rows are new, gone or changed.
- **Look at execution plans**, estimated or actual, with the time of each operator by itself, the slowest ones first, warnings and missing indexes. `.sqlplan` files can be opened and saved.
- **Find and script objects**: a tree, instant search over every name, and scripts for one object or many, in the right order and with data if you want.
- **See how tables belong together** in a diagram that arranges itself: all of a database, or one table and its neighbours. It can be saved as SVG.
- **Compare two databases**, also on different servers: which objects are missing, new or changed, with both scripts beside each other, and a script that brings one nearer to the other. It changes tables in place, and names whatever would lose data instead of doing it.
- **Edit rows** in the grid. You see the exact SQL before anything is sent, it runs in one transaction, and a row that somebody else changed in the meantime stops it.
- **Run one script on many servers** at once and read the answers in one grid. Scripts written for `sqlcmd` run too, with `:setvar`, `:r`, `:connect` and `:on error`. Statistics show beside each other what the last ten runs cost.
- **Import text files** such as CSV into a new or an existing table. Types are found from every row, not from a sample, and either all rows are imported or none.
- **Find out why a query is slow**: watch its plan while it runs, list the queries of a database that took the most time (from Query Store), and compare two plans of a query.
- **See what a server is doing**: its sessions, who holds up whom, their SQL, and a way to end one.
- **Watch what a server is asked**, live: every query with its time, reads and program, and errors and deadlocks as they happen. Filters keep a busy server readable, and nothing stays behind on it.
- **Manage who may do what**: logins, users, roles and permissions. Every change shows its statement and runs only after a yes.
- **Look after jobs** of SQL Server Agent: which one failed, every run with its steps and messages, and a way to start or stop one.
- **Design tables**: columns, keys, indexes, foreign keys and checks, always changed in place. It counts the rows that would lose something before anything happens.
- **Save a database as a file**: its structure as a DACPAC or with all rows as a BACPAC, and make a database from one. This uses Microsoft's free `SqlPackage`, which the app downloads if you want it.
- **Back up and restore** a database. A backup never overwrites a file, and a restore makes a new database unless you say otherwise.
- **Stay safe**: `UPDATE` or `DELETE` without `WHERE` asks first, production servers are shown in red, and nothing is sent a second time by itself after a lost connection.

Nothing about you or your queries is sent anywhere. The app talks to the servers you connect to, and looks for a new version or downloads `SqlPackage` only when you ask it to. The usage data that `SqlPackage` sends to Microsoft by itself is switched off.

The [user guide](docs/USER_GUIDE.md) is two minutes of reading. [Settings](docs/SETTINGS.md) lists every command and shortcut.

## Supported servers

| Server | |
|---|---|
| SQL Server 2025, with Express and LocalDB | All tests run against LocalDB 2025 |
| SQL Server 2016 SP2, 2017, 2019 and 2022 | The same tests pass on LocalDB, without what these versions do not have. Not repeated on every change |
| Azure SQL, Managed Instance, Fabric and Entra sign-in | Not supported for now |

## Build it

You need 64-bit Windows and:

- [Rust](https://rustup.rs). The version comes from `rust-toolchain`, with the GNU toolchain. Visual Studio and the Windows SDK are not needed.
- A MinGW-w64 GCC on the `PATH`, for example from [WinLibs](https://winlibs.com), because some libraries contain C code.

```sh
cargo xtask setup             # once: checks Rust, builds a stand-in for the shader compiler
cargo run --release -p app
```

It takes the same switches as SSMS: `app.exe -S server -d database file.sql`.

## Work on it

| Command | What it does |
|---|---|
| `cargo xtask check` | Everything that has to pass: layers, format, libraries, clippy and all tests |
| `cargo xtask deny` | Only the libraries: known holes, licenses and where they come from ([deny.toml](deny.toml)) |
| `cargo xtask seed` | Makes the large test databases. Existing ones stay, unless you add `again` |
| `cargo xtask bench` | Launch time, memory and size, added to [docs/bench.csv](docs/bench.csv) |
| `cargo xtask measure` | Every other budget, in the real window |
| `cargo xtask package` | The installer, in `target/installer` |

The tests need a SQL Server they may create databases on: the LocalDB instance `SqlStudioDev` (`sqllocaldb create SqlStudioDev`), or the server named in `TEST_SQL_SERVER`. What LocalDB cannot do, such as encryption and jobs, runs [on GitHub](.github/workflows/servers.yml) with SQL Server 2019 and 2022.

The code is a set of small crates, and only `app` knows about the window:

| Crate | |
|---|---|
| `app` | The window: editor, grid, tree, plans and dialogs, with [GPUI](https://www.gpui.rs) |
| `session` | One connection for each tab: run, cancel, messages |
| `tds` | The only crate that names the driver, Microsoft's `mssql-tds` with [small changes](THIRD_PARTY_NOTICES.md) |
| `results` | Rows by column, kept in memory or on disk; copy and export |
| `tsql` | Lexer, statements, scopes and formatter |
| `meta` | What is in a database: names, search, completion and scripts |
| `plan` | Execution plans: reading, layout and findings |
| `flat` | Text files with rows: format, types and values |
| `edit` | Changes to rows: checks, SQL and conflicts |
| `local`, `profiles`, `markup` | Settings and history; saved connections; a small XML reader |

Speed is a feature with a budget: a change that breaks one of the budgets in [docs/PRODUCT.md](docs/PRODUCT.md) is a bug. How everything fits together, what is done and what is open is in [docs/IMPLEMENTATION_PLAN.md](docs/IMPLEMENTATION_PLAN.md), and the way to a release in [docs/RELEASE.md](docs/RELEASE.md).

## License

[MIT](LICENSE). Code from others is listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

SQL Server and SQL Server Management Studio are products of Microsoft, which has nothing to do with this project.
