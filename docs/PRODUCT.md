# SqlStudio: product scope

*SqlStudio is a codename. At least four live products are already called "SQL Studio", so the public name must change before release. The name lives in one constant and never appears in crate names, settings paths or file formats.*

## What it is

A native Windows client for Microsoft SQL Server, built for application developers. It opens in well under a second, installs without admin rights, and behaves like SSMS where habits matter.

It replaces SSMS for a developer's normal day. It does not try to replace it for server administration.

## Why it can be small

About 14% of SSMS's core install (259 MB of roughly 1.8 GB) is SQL Server code. The rest is the Visual Studio shell, Roslyn, .NET runtimes, Git tooling and debuggers. Dropping that platform removes most of the size without removing developer features.

## Principles

1. **Speed is a feature with a budget.** Every budget below is measured by a script. A change that breaks one is a bug.
2. **The UI thread never waits.** No network, disk or parsing work happens on it.
3. **SSMS habits work on day one.** Same shortcuts, same F5 behaviour, same `GO` handling, same session defaults.
4. **Never lie about data.** Truncated, partial, stale or unsupported things are labelled as such.
5. **Nothing destructive happens silently.** Edits are previewed, unsafe statements are questioned, open transactions are visible.
6. **SQL Server only.** Supporting many databases is how competing tools end up shallow.

## Performance budgets

These are targets. "Today" is the M7 app on the development machine.

| Budget | Target | Today |
|---|---|---|
| Launch to first usable frame (warm, median) | 250 ms or less | 207 ms. It was 173 ms on 2026-12-24, but that program is as slow today |
| Private memory, one connection, idle | 100 MB or less | 63 MB; 77 MB with 50,000 objects known (M4) |
| Installer download | 20 MB or less | 19.3 MB. 7.2 MB of that is the installer framework |
| Grid scroll, 1M rows x 200 columns, p99 frame | 7 ms or less | 3.5 ms |
| Key press to painted character, p99 | 16 ms or less | 7.5 ms; 8.1 ms with 30% of the CPU busy |
| Completion popup with 50,000 objects cached | 16 ms or less | 6.6 ms at worst |
| First rows on screen after they reach the client | 50 ms or less | 11 ms in the middle, 22 ms at worst |
| Cancel click to cancelled query, local server | 250 ms or less | 9 ms at worst |
| Longest UI-thread task in normal use | 8 ms or less | 6.9 ms at worst in 8 runs, while typing. Opening the first script of 50 kB takes 20 ms once |

Measured on 2026-12-27 with the changes after `c3c92e1`, each as the worst of all runs. Drawing times are those of the UI thread, without the graphics card.

With a large build beside it, the window can still stand still for 100 ms and more. That comes from a lock in Windows' window system that all programs share: a program that only posts messages to itself sees such pauses too. `cargo xtask measure` shows for every long wait how much of it the app worked itself.

## Scope

No usage survey of SSMS features was found. This tiering is a judgement based on what Microsoft put in its developer-focused VS Code extension and on what SSMS add-ins have sold for years. Revisit it once real people use the app.

### 1.0: the daily driver

| Area | Included |
|---|---|
| **Connect** | Saved and recent connections, groups and colours; Windows and SQL sign-in; encryption modes and certificate prompt; LocalDB and named instances; paste a connection string |
| **Object Explorer** | Databases, tables, columns, keys, indexes, constraints, triggers, views, procedures, functions, types, sequences, synonyms; filter; instant search across all names |
| **Editor** | Tabs, multi-cursor, block selection, folding, find and replace, comment/uncomment, snippets, formatter, line numbers; open and save `.sql`; tabs and unsaved text restored after a restart or crash |
| **Completion** | Tables, columns, aliases, CTEs, temp tables, procedures and parameters; `JOIN` suggestions from foreign keys; `*` expansion; keeps working when other SQL in the file is broken |
| **Run** | F5 for selection or all; run current statement (separate shortcut); `GO` and `GO n`; cancel; parse only; database switcher; visible open transactions; "run like my application" toggle (`ARITHABORT OFF`) |
| **Results** | Several grids per run; range selection; Messages with correct line numbers; results to text; sort, filter and find on fetched rows; totals for the selection; copy as text, CSV, JSON, Markdown, `INSERT` or `IN` list; export to CSV, JSON and Excel; JSON, XML and long-text viewer |
| **Plans** | Estimated and actual plans; time per operator; estimated versus actual rows; warnings; missing indexes; open and save `.sqlplan` |
| **Data editing** | Edit rows in the grid, preview the exact SQL, apply in one transaction, detect conflicts |
| **Scripting** | Script as CREATE, ALTER, DROP, SELECT, INSERT, UPDATE, EXEC; generate scripts for many objects, with data if wanted |
| **Safety** | Warning for UPDATE or DELETE without WHERE; production marking per connection; query history |
| **App** | Dark and light themes, SSMS keymap, per-user install, updates |

### After 1.0, in rough order

1. Activity view: sessions, blocking, kill. **Built** on 2026-12-27, while 1.0 waits for decisions
2. Backup and restore dialogs. **Built** on 2026-12-27
3. Table designer. **Built** on 2026-12-28
4. Live query statistics, plan comparison, Query Store top queries. **Built** on 2026-12-28
5. Flat-file import. **Built** on 2026-12-28
6. SQLCMD mode, multi-server queries, client statistics. **Built** on 2026-12-28
7. SQL Agent: view jobs, start a job, read its history. **Built** on 2026-12-28
8. Live trace through Extended Events. **Built** on 2026-12-28
9. Read-only relationship diagram. **Built** on 2026-12-28
10. Compare two result sets; follow foreign keys from the grid. **Built** on 2026-12-28
11. Schema compare, without any download, and DACPAC/BACPAC through an optional download of Microsoft's `SqlPackage`. **Built** on 2026-12-28
12. Users, roles and permissions editing. **Built** on 2026-12-28

### Not planned

SSAS, SSIS and SSRS; replication; Always On wizards; Maintenance Plans; Database Mail; Policy Management; Tuning Advisor; classic Profiler; project system; built-in Git, terminal or web browser. A T-SQL debugger is also out: SSMS dropped its own in version 18.

## Supported servers

| Server | Level |
|---|---|
| SQL Server 2025, including Express and LocalDB | Tested on every change |
| SQL Server 2016 SP2, 2017, 2019 and 2022 (LocalDB) | All tests passed on 2026-12-30. To be repeated before a release |
| Older versions the user runs (exact versions to be confirmed) | Tested before each milestone closes |
| Azure SQL, Managed Instance, Fabric, and Entra sign-in | Out of scope for now (user decision, 2026-12-22) |

## SSMS behaviour to keep

| Shortcut | Action |
|---|---|
| F5, Ctrl+E, Alt+X | Run selection, or everything if nothing is selected |
| Ctrl+F5 | Parse only |
| Alt+Break | Cancel |
| Ctrl+N | New query on the current connection |
| Ctrl+R / F6 | Show or hide results / switch between editor and results |
| Ctrl+L / Ctrl+M | Estimated plan / include the actual plan in every run |
| Ctrl+D, Ctrl+T, Ctrl+Shift+F | Results to grid, to text; export the results to a file |
| Ctrl+Enter | Run the statement at the caret (not in SSMS) |
| Ctrl+Shift+P, Ctrl+Shift+H | All commands; query history (not in SSMS) |
| Alt+F1 | `sp_help` for the selected name |
| Ctrl+1, Ctrl+2 | `sp_who`, `sp_lock`; user-configurable |
| Ctrl+U | Change database |
| Ctrl+K,Ctrl+C / Ctrl+K,Ctrl+U | Comment / uncomment |
| Ctrl+Shift+U / Ctrl+Shift+L | Upper case / lower case |
| Ctrl+Shift+R | Read the names for suggestions again |
| Ctrl+Shift+C | Copy with headers |
| Ctrl+J, Ctrl+Space | Show suggestions |
| Ctrl+Shift+Space | Parameter help |
| Ctrl+K, Ctrl+I | Details of the name at the caret |
| Ctrl+K, Ctrl+D | Format the text or the selected lines |
| F12, Ctrl+click | Go to definition |
| F2, Ctrl+0, Ctrl+Delete | In rows being edited: edit the cell, set NULL, delete rows. Ctrl+S shows the SQL |
| F8 | Object Explorer |
| Ctrl+Alt+A | Activity of the server |
| Shift+Alt+arrows | Block selection |

Session defaults to keep: `ARITHABORT ON`, no execution timeout, one dedicated connection per tab, results to grid.

Defaults to change on purpose: line numbers on, tab restore on, short tab titles, open transactions shown while they are open instead of only on close.
