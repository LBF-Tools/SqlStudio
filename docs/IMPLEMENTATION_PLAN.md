# SqlStudio: implementation plan

Written for Claude to follow across sessions. Scope and budgets are in [PRODUCT.md](PRODUCT.md). Evidence is in `reports/` and `research_notes/`.

**Status on 2027-01-01: everything planned is built. What is still open needs a decision, a person at the screen, or a server that is not here.**

---

## 1. Decisions

| Topic | Decision | Why | Fallback |
|---|---|---|---|
| Language | Rust, one process, no .NET shipped | Fastest measured option that still has ready-made parts | Avalonia with Native AOT |
| UI | GPUI 0.3 + gpui-kit 1.1, versions pinned exactly | 299 ms launch and 66 MB private here, about half of WPF; includes editor, tree, docking, menus | `gpui-fast` build flag, then the language fallback |
| Results grid | Our own, painted as **one** GPUI element | GPUI slows down badly with thousands of live elements, and the kit's table has no range selection | none; this is needed in any stack |
| SQL driver | Microsoft `mssql-tds` `=0.5.0` behind our own trait | Only Rust driver found with per-statement results, continue-after-error, Windows sign-in, LocalDB and TDS 8 | ODBC Driver 18 |
| T-SQL language | Our own lexer, statement splitter and scope builder | Existing Rust parsers fail on broken or procedural T-SQL | add `tree-sitter-mssql` for outline only |
| Metadata and scripting | Direct catalog queries | SMO is .NET only | optional `SqlPackage` download for DACPAC |
| Plan viewer | Port layout and rules from Microsoft's and Performance Studio's MIT code | Small, well-understood problem | none needed |
| Updates and installer | Velopack, per user, no admin rights | Delta updates | Inno Setup |
| Toolchain | GNU works today; move to MSVC if Build Tools get installed | GPUI only documents MSVC | stay on GNU |

### Not proven yet

Everything below rests on reading code and documentation, not on running it. Milestone 0 exists to settle these.

1. `mssql-tds` against a real server: correctness, speed, cancellation. It compiles here, but nothing has called it yet. Two similar Rust apps (Locus and another "SqlStudio") reach SQL Server through a Go or .NET helper instead of a Rust driver, which is a warning sign.
2. When `PRINT` and `RAISERROR ... WITH NOWAIT` messages arrive. The driver has no live callback.
3. Scrolling a huge grid smoothly in GPUI.
4. Typing latency in the gpui-kit editor with a large script.
5. A scope builder that stays useful on broken SQL.

### Licence rules

- Safe to port from with attribution: SQL Tools Service, SMO, vscode-mssql, Performance Studio (all MIT), DBeaver (Apache-2.0).
- **Never copy from:** OpenDBDiff (GPL-2.0), sp_WhoIsActive (GPL-3.0), PoorMansTSqlFormatter (AGPL), `stescobedo92/SqlStudio` (no licence found).
- Don't ship `Microsoft.SqlServer.Types`; its terms forbid redistribution.
- `cargo deny` checks licences and advisories from milestone 0.

---

## 2. Architecture

```
app            GPUI shell, editor host, grid, tree, plan view, dialogs
 ├─ session    one actor per query tab: run, cancel, messages, history
 │   ├─ tds        driver trait + mssql-tds adapter, connection strings
 │   └─ results    column pages, spill file, formatting, copy, export
 ├─ local      settings, query history, unsaved tabs, script files
 ├─ meta       catalog cache, object tree model, search, scripting
 ├─ plan       showplan parser, layout, analysis rules
 ├─ edit       changes to rows: checking, SQL, conflicts, applying
 └─ tsql       lexer, batches, statements, scope, completion, formatter
xtask          check, deny, seed, bench, measure, package
```

Rules:

- Only `app` may depend on GPUI. Everything else is testable without a window, and survives a UI change.
- `tsql`, `markup` and `plan` do no I/O at all.
- Only `tds` may name a driver type.
- Crate names carry no product name.

### Threads and data flow

```
UI thread ──commands──▶ session actor ──▶ driver task ──▶ SQL Server
    ▲                                         │
    └── snapshot + revision ◀── result store ◀┘   (bounded channel)
```

- GPUI owns the UI thread. A small tokio runtime runs everything else.
- Each query tab is an actor that owns one non-pooled connection. A tab that fails cannot affect another. Tabs never reconnect silently, because temp tables and transactions would vanish.
- Object Explorer and completion share a separate metadata connection per server and database, with a short lock timeout.
- The UI reads immutable snapshots and repaints at most once per frame, however fast rows arrive.
- The reader never pauses: rows past the memory budget go to disk, so the server is not held up.

### Result store

- Pages of about 4,096 rows, stored by column: plain arrays for fixed-width types, offsets plus one byte buffer for text and binary, a bitmap for NULLs.
- The driver decodes straight into pages through its `RowWriter`. Text is stored as UTF-8. Other values are formatted only for visible cells.
- Each run has a memory budget (256 MB). Pages past it go straight to a temp file that Windows deletes on close. Reading one back takes about 0.3 ms at worst, so the UI thread may do it.
- Long values keep their first 64 KB in the page and the rest in the temp file, up to a configurable limit. A cut value is always marked, with its true length.
- No row cap. Rows are streamed and virtualised.

Type rules that must not be wrong: `decimal(38)` as a 128-bit integer plus scale; `money` as a scaled integer, never a float; `datetime` rounded to .000/.003/.007; `datetimeoffset` never converted to local time; `FOR XML` and `FOR JSON` fragments joined; `hierarchyid` and spatial shown as hex until a decoder exists.

### Grid

- One element paints backgrounds, lines and text for visible cells only.
- Scroll position is a row number plus an offset. Total pixel height is never used, because 32-bit floats lose whole-pixel accuracy at roughly 760,000 rows.
- Column positions are prefix sums, found by binary search.
- Selection is a list of ranges, so selecting everything costs nothing.
- Frozen header and row numbers, keyboard navigation, resize, auto-fit from visible rows.

### T-SQL engine

1. **Lexer:** incremental by line; handles nested comments, `[x]]y]`, `N'..'`, `#temp`, `@var`, `GO`. Drives colouring.
2. **Batches and statements:** split on `GO` first, then on statement keywords outside parentheses. An error in one statement never affects another.
3. **Scope builder:** for the statement at the caret, reads both directions and records sources, aliases, CTEs, derived tables and temp tables.
4. **Ranking:** fits the context, then in scope, then linked by foreign key, then recently used, then match quality.
5. **Never touches the network.** It shows what is cached and updates in place.

The formatter changes only whitespace and keyword case. It compares tokens before and after, and refuses to change the text if they differ.

### Metadata cache

- Names load when a database is opened. Columns, keys and parameters follow in the background. Procedure text loads on demand.
- The cache is saved to disk, so completion works immediately on the next launch.
- Refresh uses `modify_date` plus an ID comparison, since `modify_date` does not reveal drops. It also runs after DDL executed from the app.
- Missing permissions are normal. Show what is visible and say that some objects may be hidden.
- Features are gated on version, then on whether the catalog column exists. Older servers must never see a query that uses a newer column.

### Files and secrets

- Data folder: `%LocalAppData%\<app id>`, where the app ID is a neutral constant, not "SqlStudio".
- Connections and settings are readable JSON without secrets.
- Passwords go in Windows Credential Manager.
- Passwords and connection strings never reach logs, history or crash reports.

---

## 3. Working rules

1. Work on the first unchecked item. Finish a milestone's exit criteria before starting the next.
2. Write the test with the code. A bug fix starts with a failing test.
3. Run `cargo xtask check` before calling anything done: format, clippy with warnings as errors, unit tests, `cargo deny`.
4. Run `cargo xtask bench` after touching launch, grid, editor, driver or completion. Record the result in `docs/bench.csv`.
5. A broken budget is fixed or raised with the user. It is never quietly relaxed.
6. Check every server feature against a real SQL Server, not only a mock.
7. Tick items here as they finish, and add surprises to the decision log.
8. Upgrade GPUI, gpui-kit or `mssql-tds` only as its own change, with a full bench run.
9. Ask before installing anything system-wide, committing or pushing.

Tests by type:

| What | How |
|---|---|
| `tsql` | Caret-marker cases (`SELECT o.| FROM dbo.Orders o`), each repeated with broken SQL above and below; fuzzing; comparison with ScriptDom in a development-only .NET tool |
| `tds`, `session` | LocalDB; TCP, certificates and Strict encryption need Express or Developer edition |
| `results` | Round-trip of every type at its limits; memory limits with generated data |
| `meta` scripting | Script, create in an empty database, script again, compare; also compare with SMO in the development-only tool |
| `plan` | Saved `.sqlplan` files, including unknown elements |
| `app` | GPUI headless tests for behaviour; scripted real-window runs for timing |

---

## 4. Milestones

### M0: prove the risky parts

Goal: find out now if a main decision is wrong. The spike code is throwaway.

**Setup**
- [x] `git init`, workspace, toolchain pin, `xtask setup` and `xtask check`
- [x] `cargo deny`: known holes, licenses and origins, with `deny.toml`. A part of `cargo xtask check`
- [x] Turn `spikes/fxc-shim` into a build tool so GPUI builds from a clean checkout
- [x] Install LocalDB 2025 CU3 or later (**needs user approval and admin rights**; the original 2025 build crashes on vector and regex)
- [x] `xtask seed`: a 50,000-object database, a table with every data type, and a 5-million-row table. A database that exists is left alone
- [x] `xtask bench`: launch time, memory and exe size, appended to `docs/bench.csv`
- [x] Extend it to grid scrolling, typing and completion: `cargo xtask measure`
- [x] Find out what fills the 34.5 MB GPUI exe: the bundled SQL grammar was 13 MB of it. Without it, 21.2 MB

**Spike A: driver**
- [x] Connect to LocalDB with Windows sign-in
- [x] `SELECT 1; RAISERROR('e',16,1); SELECT 2` gives both results, in order, with the right line number
- [x] Measure when a `NOWAIT` message arrives from inside a procedure with `NOCOUNT ON`
- [x] Cancel a long scan and a `WAITFOR`, then reuse the connection
- [x] Read 5 million mixed rows; compare time and memory with SqlClient 8
- [x] Read one 500 MB value. Works, but needs chunked reads to avoid holding it twice
- [x] Read every type in the type table correctly (one row, checked by eye; full round-trip tests come with `results` in M1)
- [x] Repeat these checks on older versions: LocalDB 2016, 2017, 2019 and 2022, also over TCP
- [x] Encryption with a server older than 2025: 2019 and 2022, each with a certificate that it made up and with a trusted one (`servers.yml`). Strict works from 2022 on

**Spike B: grid**
- [x] 1M x 200 generated cells painted as one element, with range selection
- [x] Measure scroll p99, and typing latency in a 50,000-line script
- [x] Scaling of 100, 125, 150 and 200%, also changed while it runs, as on the way to another monitor
- [ ] Try it over Remote Desktop and with two real monitors

**Spike C: completion**
- [x] Lexer and splitter match ScriptDom on the research scripts. About 5.6 ms per MB, slightly over the 5 ms goal
- [x] Scope builder passes 40 caret cases, including `SELECT o.| FROM dbo.Orders o` with broken SQL around it

**Go or no-go**

| Result | Then |
|---|---|
| Live messages need only a small driver patch | Carry a patched copy and request the feature upstream |
| Live messages can't be patched in | ODBC won't help, it has the same limit. Test SqlClient's behaviour, then choose with the user between late messages and a small .NET helper process |
| Cancelling loses connections, or types are wrong and can't be patched | Switch the adapter to ODBC Driver 18 and repeat spike A |
| Grid misses 7 ms p99 | Profile, then try `gpui-fast`; if both fail, stop and review the UI choice with the user |
| Rust driver is no faster than SqlClient | Continue; launch time and memory still justify Rust |
| Scope builder is unreliable | Test `tree-sitter-mssql` as a second source |

**Exit:** all three spikes measured, decisions in section 1 confirmed or changed, results shown to the user.

### M1: connect, run, see results

- [x] Crates from section 2 (`tsql`, `results`, `tds`, `session`, `profiles`, `app`)
- [x] Dependency rules checked by `xtask check`
- [x] App shell: window, tabs, status bar, dark and light themes
- Docking moves to M3, when Object Explorer gives it something to dock. The command palette moves to M2
- [x] Connection screen: server, sign-in, database, encryption, certificate prompt; saved connections; Credential Manager. Encryption is always set explicitly, because the driver defaults to Strict and older servers reject it
- [x] Connection string parser with ADO.NET keywords; pasting one fills the form
- [x] Session actor: connect, run, stream, cancel, close
- [x] Result store with paging, memory budget and spill file
- [x] Grid: scroll, select, copy, resize
- [x] Editor with our lexer's colouring; F5 on selection or all; `GO` and `GO n`
- [x] Messages with correct line numbers, including when only a selection was run

- [ ] Alt+Break checked by hand. The app asks the keyboard itself for this key, so neither tests nor `tools/hand` can press it
- [x] Launch 183 ms (budget 250 ms), 61 MB private, exe 29.2 MB; 5 million rows read in 1.7-1.9 s
- [x] Grid scrolling measured in the real app, not only in the M0 spike: `cargo xtask measure`
- [x] Tried against other servers: the user's SQL Server 2025 over the network, and LocalDB from 2016 on. The user has not named an older one

**Exit:** connect to LocalDB, run a multi-batch script with errors, scroll 5 million rows, cancel midway. Launch, memory and grid budgets pass.

### M2: comfortable all day

- [x] SSMS keymap from PRODUCT.md, user-configurable. One table in `commands.rs` feeds the menus, the command palette, the shortcuts and the settings file. Plans (Ctrl+L, Ctrl+M) came with M5, completion keys with M4, F8 with M3
- [x] SSMS session defaults, plus the "run like my application" toggle
- [x] Database switcher that follows `USE`. The list comes from a connection of its own, so the session's state does not matter
- [x] Open-transaction indicator, and a check with `@@TRANCOUNT` before closing a tab. Closing the window relies on the driver's hint, because Windows wants an answer at once
- [x] Run current statement; parse only; query shortcuts such as Alt+F1
- [x] Open, save, encoding detection, recent files
- [x] Tabs and unsaved text restored after a crash. Restored tabs connect when a query is run, not by themselves
- [x] Query history: searchable, size-limited, can be turned off per connection. Passwords are replaced before anything is written
- [x] Results: sort, filter, find, selection totals, all copy formats, CSV, JSON and streamed Excel export, value viewer, results to text
- [x] UPDATE or DELETE without WHERE warning; production marking per connection
- [x] Snippets, comment and case commands

Not checked yet:

docs/CHECKLIST.md has these, step by step:

- [ ] An exported workbook opened in Excel itself. Microsoft's Open XML validator finds no errors, but Excel is not installed here
- [x] The Windows file dialogs: opening, saving, cancelling, replacing (`tools/hand`)
- [x] Ctrl+K chords, Ctrl+F5, Alt+F1 and Ctrl+Tab as Windows sends them

**Exit:** the user does a normal day's querying in it and lists what sent them back to SSMS. That list is triaged before M3.

### M3: Object Explorer and scripting

- [x] Metadata cache with disk snapshot and incremental refresh. It also refreshes after a script that may have changed objects
- [x] Virtualised tree with lazy loading, and a clear state for missing permissions. The search box filters by kind; folders have no filter of their own
- [x] Instant search across every cached name, columns included
- [x] Select top N, script as SELECT, INSERT, UPDATE, DELETE and EXEC, drag names into the editor
- [x] Script procedures, views, functions and triggers from their stored text, fixing the old name left behind by `sp_rename`
- [x] Table scripting: types, identity, computed columns, defaults, checks, keys, indexes, foreign keys, compression, partitions, temporal tables, columnstore, masks, extended properties
- [x] `-- not scripted: <feature>` whenever something unsupported is present
- [x] Generate scripts for many objects in dependency order, with optional data
- [x] Side panel that can be resized and hidden (F8). Free docking is dropped: one panel has nothing to dock with

Measured with `cargo xtask seed` and `cargo run --release -p meta --example measure`, 50,000 objects and 250,000 columns on LocalDB:

| | |
|---|---|
| Names, first time | 0.8 s |
| Columns, parameters and foreign keys, first time, in the background | 1.9 s |
| Names on the next start, from disk | 20 ms |
| Refresh with nothing changed | 0.26 s |
| Search | 1 to 10 ms, off the UI thread |
| Opening the folder with 30,000 tables, debug build | 26 ms |
| Script tables | about 13 ms each |

Not checked yet:

- [x] Older servers: LocalDB 2016 SP2, 2017, 2019 and 2022. A test checks for each version that it has what we believe it has
- [x] The scripts against SMO's: SMO scripts a database and the copy that our script made of it, and says the same of both (`crates/meta/examples/copy.rs`, then `tools/smo`). It found masks with quotes, XML schema collections, descriptions outside of tables, and the order of triggers. The round-trip test covers them now, with 24 views of the catalog column by column

**Exit:** the 50,000-object database opens without a UI pause. Every seeded table passes the round-trip test.

### M4: completion and formatting

- [x] Completion through gpui-kit's `CompletionProvider`, ranked by how well the name fits and how likely its kind is. Ranking by what was used recently is left out until someone misses it
- [x] Whole `JOIN` clauses and `ON` conditions from foreign keys, also with several columns; `*` with Tab; the column list of an `INSERT` with `VALUES`
- [x] Temp tables, table variables, CTEs, subqueries (also through `*`), procedure parameters, names in other databases (read when a script mentions them), SQL Server's own views and procedures
- [x] Columns offered before FROM is written, from every table
- [x] No menu where Enter or Tab would do harm: on a finished word, while an alias or a new name is made up, in text, comments and numbers
- [x] Parameter help, hover details, go to definition (F12, Ctrl+click)
- [x] Formatter with the token check, for the whole text or the selected lines
- [x] Syntax checking with `SET PARSEONLY` on a connection of its own. Kept: 0.3 ms for a query, 25 ms for a 400 kB script, 400 ms after the last key

| Measured | |
|---|---|
| Suggestions with 50,000 objects | 0.1 to 2 ms, worst 2.7 ms |
| The same at the end of a 400 kB script | 3 to 7 ms, worst 10.3 ms. Texts over 100 kB are looked at in the background |
| Formatting | 1 MB in 20 to 30 ms |
| Caret cases | 116 for the context and about 230 for the suggestions, and 3,510 combinations with broken SQL around them |
| Formatted scripts | 1,086 real and test scripts: none changed, all stable the second time. SQL Server reads each of them as it did before |

Not checked yet:

- [x] Hovering and Ctrl+click with the mouse as Windows sends it

**Exit:** 300 caret cases pass. Completion meets its budget with 50,000 objects. The formatter changes no tokens in any test script.

### M5: execution plans

- [x] Estimated and actual plans. The setting is switched off again after success, error and cancel; if that fails, the session is closed. A script that sets `SHOWPLAN` itself is refused, because it would run the rest for real
- [x] Plan reader that keeps unknown operators, attributes and warnings, and what came before the end of a cut-off file. It reads the text as a whole rather than streaming: the largest real plan takes under a millisecond
- [x] Picture with zoom, drag, wheel and keyboard. Only what is visible is drawn
- [x] Card for each operator: time by itself, share, actual and expected rows, warnings
- [x] The five slowest operators, everything worth looking at, missing indexes as a script
- [x] All details of an operator; opening and saving `.sqlplan` (UTF-16, as SSMS writes it); a plan found in the results opens as a plan
- [x] SQL Server's own warnings and 22 rules, most of them with limits from Performance Studio (MIT, see `THIRD_PARTY_NOTICES.md`)

| Measured | |
|---|---|
| Real plans read | 77 of 77, all 447 operators, 7 ms together |
| A frame while moving 1,000 operators, debug build | 5.5 ms at 100%, 4.9 ms with all of them visible |
| Plans kept from one run | the first 200. A loop makes one for every statement in every round |

Left out on purpose:

- `USE` is not followed in an estimate. SQL Server does not, and SSMS does not either
- Comparing two plans and live statistics are for later, as planned

Not checked yet:

- [x] Plans from SQL Server 2012, 2016 and 2019. 56 more, from 2005 to 2019, are read without losing an operator, and six of them are test plans now. They showed three false alarms about row estimates, all in plans with several threads

**Exit:** all saved plans render. A 1,000-operator plan pans within the frame budget.

### M6: data editing

- [x] Row identity: primary key, then the shortest unique index without NULLs or a filter, otherwise read-only
- [x] Changed cells, new rows and rows to delete in colour. Nothing is sent until it is applied, and every step can be undone
- [x] The SQL is shown first; it is one transaction, and each statement must change exactly one row. There is one way to write, `edit::Script`, and what is shown is what is sent
- [x] Conflicts: each row is read again under an update lock and compared value by value, `rowversion` included. Comparing in `WHERE` would miss case, spaces at the end, `xml` and `text`
- [x] Identity, computed, generated and `rowversion` columns are left to the server, defaults are used where nothing was typed. Triggers and cascades are named in the preview. NULL has its own key (Ctrl+0)
- [x] A filter and a number of rows instead of a fixed top 200
- [x] Copy and paste of blocks, also from Excel, all of it or nothing; long values in a window

| Measured | |
|---|---|
| Opening a table with 1,000 rows or fewer | 0.1 s the first time, 4 ms after that |
| Types written and read back exactly | 32, with their largest and smallest values |
| Kinds of keys | 16 |

What is checked before anything is sent, because the server would store something else without a word: too many decimals, dates in another order than year, month, day, letters that a `varchar` cannot hold.

Left out on purpose:

- `sql_variant` and CLR types (`geometry`, `hierarchyid`) are shown and not edited. A `hierarchyid` can be a key
- Views, and inserting your own identity values. Both need SQL
- Rows are not restored after a restart. They would be out of date

**Exit:** tests cover conflicts, triggers, composite keys and every editable type. No path writes without a preview.

### M7: release 1.0

- [x] An icon, in the program, the window, the taskbar and the installer
- [x] The name is SqlStudio (**user decision** on 2026-12-30)
- [x] Import connections from `.regsrvr`, Azure Data Studio and VS Code, without passwords
- [x] Velopack installer and updates (`cargo xtask package`)
- [x] A place to publish updates: the releases on GitHub (**user decision** on 2026-12-30). An installer is built there after each push
- [ ] Code signing. Recommended: SignPath Foundation, after the first version is published ([RELEASE.md](RELEASE.md))
- [x] Local crash reports with secrets removed; nothing is sent
- [x] Names and roles for screen readers in everything painted by hand; contrast theme
- [ ] A pass with Narrator itself, by hand (docs/RELEASE.md)
- [x] Soak test: 50 tabs, server killed and started again
- [x] Network loss: a relay before LocalDB cuts the line while nothing happens, during a query and while rows arrive, or lets it go silent (`crates/session/tests/network.rs`)
- [ ] Sleep and resume
- [x] Third-party notices and user guide
- [x] A measured comparison with a current SSMS 22 on the same machine (docs/COMPARISON.md)
- [x] Report the real process number to the server
- [x] What the 1.0 scope still lacked: names, groups and colours of connections, folding
- [x] All budgets measured (`cargo xtask bench` and `measure`)

**Exit:** every budget in PRODUCT.md passes on a clean Windows install. No known data-loss bug.

**State on 2026-12-27:** not released. No data-loss bug is known, and every budget is met on the development machine. Nothing was tried on a clean Windows yet. What is open needs a decision or a person at the screen.

After 1.0, follow the list in PRODUCT.md.

### After 1.0: activity view

Begun before the release, because what is open in 1.0 waits for the user.

- [x] Sessions with what they run and wait for; whoever holds up others first, followed by those who wait
- [x] The SQL of a session with the running statement marked, and what the program really sent
- [x] End a session, after a question. The time of its login is checked too, because numbers are used again
- [x] Read every 5 seconds, only while somebody can see it, and not any more after an error: a wrong password would lock the account
- [x] Without VIEW SERVER STATE it says so. The server then keeps back even one's own other sessions, so the list is empty

Not checked yet:

- [x] A login without the permissions. A SQL login that may do nothing sees only itself and is told so (LocalDB lets SQL logins in after all)
- [x] A server with 300 sessions: read in 64 ms

### After 1.0: backup and restore

- [x] Full, differential and log backups, with progress; copy only, compression where the edition has it, and reading it again
- [x] What is in a file, and which earlier backups one needs. A missing one is named before anything begins
- [x] A restore makes a new database. Replacing one needs a tick and a yes
- [x] A failed replacement leaves the old database as it was, open for everybody
- [x] Closing the dialog stops nothing. Closing the app asks

Not checked yet:

- [x] A server on another computer, into its own backup folder
- [x] Compression: 13 MB became 0.6. The backup was verified and restored
- [x] A server whose account may not write to the folder: the message says whose rights are missing
- [x] A database of 8 GB, there and back, and stopped in the middle. The percentage was cut off at the edge of the dialog; it has a line of its own now

Left out: backups in several files, on tape, in Azure or encrypted. They need a script.

### After 1.0: table designer

- [x] Columns of a table and its key: new, renamed, deleted, other types, NULL, defaults, formulas; and new tables
- [x] Always in place, in one transaction, after the SQL was shown. What needs a copy of the table is refused
- [x] What `ALTER COLUMN` forgets is written again: masks, sparse columns, collations
- [x] Indexes that stand in the way are made again as they were, with their description, and switched off if they were
- [x] Rows that would lose something in another type are counted before, by converting there and back
- [x] Nothing happens if somebody else has changed the table meanwhile
- [x] Indexes, unique constraints, foreign keys and checks. One that is only in the way comes back as it was, with its description, and whether it was switched off or trusted
- [x] A column that gets another name keeps its place in the lists, although they still have the old one

Not checked yet:

- [x] A table with 5 million rows: 3 to 5 s to count what would be lost, 5 s for fewer decimals, 33 s for a key that becomes `bigint`
- [x] Temporal tables. Their history follows and is still kept
- [x] Memory-optimized tables, on 2019 and 2022 (`servers.yml`): script, rows, import, designer and comparison. No LocalDB can make one

### After 1.0: live plans, plan comparison and Query Store

- [x] The plan of one's own query while it runs, counted every second over a second connection. The picture keeps its place and what is chosen
- [x] The plan so far of any session in the activity view
- [x] No findings and no slowest operators while a query runs: every operator would seem to have found far too few rows
- [x] The 500 queries of a database that took the most time in the last hour, day or week, with their text and plans
- [x] Several plans together, and which operators only one of them has. Also with a plan from a file

Not checked yet:

- [x] SQL Server 2016 and 2017, which count only for a session that asked for its actual plan. The app says so. What a server without these views gets was tried by pretending to be SQL Server 2014
- [x] A login without VIEW SERVER STATE: the server's own words name the permission
- [x] A Query Store with 15,000 queries in twelve periods, made for this: it opens in less than two seconds. A real one with weeks in it has not been seen
- [x] The file dialog of the comparison

### After 1.0: import of text files

- [x] Encoding, separator and a line of names are recognised, and can be changed
- [x] Types come from all rows. Numbers and dates that can be read in two ways stay texts until somebody says which
- [x] A new table, or more rows for one that exists. Columns are found by name, or by their place in a file without names
- [x] All or nothing, in one transaction. Checks, triggers and defaults work as for any other row
- [x] A value that does not fit is named with its line and column. Nothing is rounded, cut or replaced by a similar letter
- [x] It can be stopped, and goes on when the dialog is closed

Not checked yet:

- [x] A file of 2 GB with 19 million rows: 5 s to read it for the types and 57 s to import it, 23 MB of memory, a log of 200 MB
- [x] A server on another computer: SQL Server 2025 Developer, over the network and with a SQL login
- [x] Temporal tables
- [x] Always Encrypted: such a column is marked and left out, and the dialog says why
- [x] Memory-optimized tables (`servers.yml`)
- [x] Always Encrypted with a real key: values survive editing the row beside them, the designer and new indexes, and a program with the key still reads them
- [x] The file dialog

### After 1.0: SQLCMD mode, several servers and statistics

- [x] `:setvar`, `:r`, `:connect`, `:on error`, `:quit` and `:exit`, worked out before anything runs
- [x] Messages name the file and the line that they are about
- [x] A selection knows the variables that were set above it
- [x] The question before a risky script looks into included files, and at the marks of every server it goes to
- [x] Passwords in `:connect` and `:setvar` do not get into the history
- [x] One script on many saved connections, with the results joined
- [x] Time, waiting, rows, bytes and packets of the last ten runs

Left out: `!!`, because a script from somebody else could then start any program, and `:out`, `:error` and `:perftrace`.

Not checked yet:

- [x] Really different servers: pairs of 2016, 2017, 2019, 2022 and 2025 (`TEST_SQL_OTHER`). Views with other columns are shown apart
- [x] A comparison with `sqlcmd` itself (go-sqlcmd 1.11.0): 42 small scripts, `node tools/sqlcmd/compare.mjs`. 29 do the same, and 13 differ on purpose. The older `sqlcmd` that comes with ODBC, and SSMS, are not compared
- [x] An installation with the smaller, 32-bit setup: installed twice, started, and uninstalled

### After 1.0: jobs of SQL Server Agent

- [x] A list with what each job does now, its last outcome and its next run
- [x] The history of a job, each run with its steps in order
- [x] Its steps, and its schedules in words of the server
- [x] Start and stop, after a question that names the server
- [x] The role `SQLAgentReaderRole` is enough to see everything

Not checked yet, because LocalDB has no Agent:

- [x] A job that really runs: its state and step in the list, starting and stopping it, one that fails, and the history of all
- [x] A history of 40,000 lines: the last 5,000 are shown after half a second
- [x] Jobs that a master server sends out, with one target (`servers.yml`)

### After 1.0: live trace

- [x] Queries, calls, errors, queries that were given up, and deadlocks
- [x] Filters by database, program, login and time, which the server applies
- [x] Every event has a number, so what was lost is counted and shown
- [x] Nothing stays on the server: not after Stop, a closed tab or a closed app, and what a crash leaves is removed by the next trace

Not checked yet:

- [x] A login with only the two permissions
- [x] What it costs a server: about 3% with one connection that sends 14,000 tiny queries a second, perhaps 17% with four that send 39,000 (that one scatters a lot), and nothing that can be seen with ordinary ones
- [x] Servers before SQL Server 2025: LocalDB 2016, 2017, 2019 and 2022

### After 1.0: diagram

- [x] Tables arrange themselves in columns, with what others refer to on the left
- [x] A whole database, or a table and its neighbours, step by step
- [x] Names only, keys, or all columns
- [x] Find, move with the keyboard, read out by a screen reader
- [x] Saved as SVG
- [x] 5,000 tables with keys all over the place are arranged in a tenth of a second

Left out: moving tables by hand and saving that. Nothing is written into the database, unlike the diagrams of SSMS.

Not checked yet:

- [x] A real design with hundreds of related tables: the public one of Ed-Fi for schools, 846 tables and 1,696 keys, in 16 ms. Read from its scripts, not from a server
- [x] The file dialog of the picture

### After 1.0: from row to row, and comparing results

- [x] From a row to the row it refers to, and to those that refer to it, also with keys of several columns
- [x] Through joins, views, procedures and other names, because the server says where a column comes from
- [x] Two results from any tabs: new, gone and changed rows, with the old and the new value
- [x] The key is guessed and can be changed
- [x] 200,000 rows are compared in a moment, also when they are on disk

Not checked yet:

- [x] Two results of 5 million rows: 0.8 s and at most 290 MB more memory (`cargo run --release -p results --example compare`)
- [x] Rows that a query reads from another database lead on there

### After 1.0: comparing databases

- [x] Tables with everything that belongs to them, views, procedures, functions, types, sequences, synonyms and triggers of the database
- [x] Between any two databases of the servers in the tree
- [x] Both scripts beside each other, with equal lines on the same height
- [x] A script that makes what is missing and replaces what has a text. A test runs it and compares again
- [x] About 270 objects a second against LocalDB, for a database with 50,000
- [x] The script also changes tables in place: columns, indexes, constraints, descriptions and triggers. It looks at the rows first, and names what would lose something. A test runs it on a table with rows and finds no difference afterwards

Not checked yet:

- [x] A database where `item` and `Item` are two tables. They were taken for one at first; now the very same name counts first
- [x] A server on another computer. The script for changed tables was run there too
- [x] Two servers of different versions: a script with rows moves a database between 2016, 2017, 2019, 2022 and 2025 in all 20 directions, and comparing finds no difference afterwards, except where a sequence goes on. Without what only the newer one knows; the older server refuses that

### After 1.0: DACPAC and BACPAC

- [x] A database into a file, with or without rows, and a new database from one
- [x] A script that gives a database the structure of a file, which runs in SQLCMD mode here
- [x] `SqlPackage` is found if it is installed, and otherwise downloaded after a question
- [x] Its parameters go to it in a file that is removed as soon as it has read them, so no password is on a command line
- [x] Its usage data is switched off
- [x] A file is only replaced by a complete one, and it can be stopped

The tests for it need `SqlPackage` in `target/tools/sqlpackage` or installed, and say that they were skipped without it.

Not checked yet:

- [x] SQL sign-in, with a password that has quotes and semicolons in it
- [x] A database of 592 MB: 18 s into a BACPAC of 115 MB. As a script with its rows 10 s and at most 93 MB of memory (`cargo run --release -p meta --example large`)
- [x] A structure of 5,000 tables with keys and indexes: 22 s into a DACPAC
- [ ] A server on another computer. A script of 50,000 objects goes at about 270 a second
- [x] The file dialog, for saving a DACPAC

### After 1.0: users, roles and permissions

- [x] Logins and server roles, users and database roles, with their members
- [x] Permissions on the whole, on schemas, objects, columns, types and logins: grant, deny and take back
- [x] New logins, users and roles; passwords; switching a login off; removing
- [x] A user that lost its login gets one again
- [x] Each change is one statement, shown before it runs. Passwords are hidden in it

Not checked yet:

- [ ] Real people and groups of a domain
- [x] A login that may change nothing. What the server refuses is shown as it says it, also where it only mentions it
- [x] A user with a password in a contained database. What belongs to the server is refused with its reason; suggestions for `sys` come from the user's own database

---

## 5. Risks

| Risk | Early sign | Response |
|---|---|---|
| `mssql-tds` changes often (five versions in 11 weeks) and takes no outside contributions | Upgrades break the adapter | Exact pin, one adapter crate, carry patches, ODBC fallback |
| Messages arrive only when a call returns | Spike A | Small patched copy of the driver |
| GPUI is pre-1.0 with open Windows bugs | Paint, focus or monitor issues | Exact pins; UI kept out of all other crates |
| No GPU, or Remote Desktop | Spike B | Test early; tell the user the limits if it can't be fixed |
| T-SQL edge cases never end | Caret cases keep failing | Every reported failure becomes a test case |
| Table scripting is large (SMO's file alone is 5,176 lines) | Round-trip failures | Cover common tables first; name what is unsupported |
| GNU builds are undocumented for GPUI | Odd link or crash issues | Install MSVC Build Tools |
| Scope creep toward a full SSMS | 1.0 list grows | PRODUCT.md changes only with the user |

## 6. Decisions needed from the user

| Decision | Needed by | Recommendation |
|---|---|---|
| Install SQL Server LocalDB, or provide a test server | M0 | LocalDB 2025 CU3 or later |
| Install MSVC Build Tools | Optional, before M7 | Yes, before the first release |
| Which older SQL Server versions to support | M0 | Test the oldest one early; it decides protocol and encryption settings |
| Open source or commercial, and which licence | Decided: MIT, see `LICENSE` | |
| Code signing certificate | M7 | Needed for a smooth install |

## 7. Decision log

| Date | Decision |
|---|---|
| 2027-01-01 | The servers on GitHub passed in the fifth run: 171 tests on each of 2019 and 2022. They found two faults in the program. A script of a memory-optimized table with its rows failed, because everything in `meta` reads uncommitted, which such tables refuse; they are read `WITH (SNAPSHOT)`. And their indexes got lock options that they do not have. An import in one transaction works there without more. The other failures were the setup and the tests |
| 2027-01-01 | A trace removes a leftover that has its own name. A connection that gets the number of a dead one within the same tick of the clock had its name as well, and the trace could not start |
| 2027-01-01 | A command about a database, such as the diagram or a backup, means the database of the open tab if none is selected in the tree. Before, it refused, although it was plain which one was meant. It still asks if another server is selected. The panel at the left is called "Servers and databases" everywhere |
| 2027-01-01 | Keys that end at the same column share one line in the diagram, and a card is as wide as its names need. A real design showed what the made-up one could not: 300 tables that refer to one made a fan of 300 lines, and long names lost the end that tells them apart. The picture of 846 tables is a third narrower now. `TEST_DESIGN` gives the test a design as a file |
| 2027-01-01 | What LocalDB cannot do is tested on a whole SQL Server 2019 and 2022, which GitHub installs on a computer of its own (`.github/workflows/servers.yml`): encryption, memory-optimized tables, compression, the Agent, and jobs sent to a second server. Its items are ticked, because it has passed |
| 2027-01-01 | Memory-optimized tables have no locks and cannot be changed in a transaction. So their rows are edited `WITH (SNAPSHOT)`, where the server refuses whoever comes second, and the designer and the comparison say why they change nothing, instead of leaving half a change behind. Scripts make them, and table types of this kind, as what they are; a type became an ordinary one before, without a word |
| 2027-01-01 | `tools/hand` goes through the checklist on a Windows desktop that nobody sees, with real file dialogs. It found what tests with simulated windows cannot: a percentage that was cut off, and "1 numbers were kept" |
| 2027-01-01 | The share of a query in Query Store is that of all queries in the period, worked out by the server. It was that of the 500 in the list, and so far too high on a busy server. The status line says how many there are |
| 2027-01-01 | `USE` of a database that the same script makes is not underlined. The server looks for it even with `PARSEONLY` |
| 2027-01-01 | A relay before LocalDB stands for a network. LocalDB takes messages through its pipe, so the relay has to pass on whole packets; joined ones end the connection |
| 2027-01-01 | GitHub installs, starts and uninstalls each build on its own computer, the only clean Windows there is. It has no graphics card either |
| 2026-12-31 | A command of a query goes to the open tab if nothing else takes it | The search and the menus offered such commands while the keyboard was in the tree, and then nothing happened, without a word. What no tab can do is said now. In a window narrower than about 1,150 pixels the search had pushed out the buttons of the window; its width is worked out now. |
| 2026-12-30 | `cargo xtask check` runs six tests of a program at a time against the server, not one for each core. They crowded LocalDB: it locks the list of databases while one is made or dropped, and even `sp_rename` reads that list on SQL Server 2025. It takes about as long as before |
| 2026-12-30 | The interface no longer follows SSMS (**user decision**: modern and friendly, without losing speed). Title bar, menus and the search for commands share one line; the main views are icons at the left; what belongs to a query is above it and nowhere else; connecting asks for the server and hides the rest; every kind of object has a picture and a color. Three levels of background and one accent, in `look.rs`. A menu has what is used, and the rest is on a right click, behind the three dots or in the search |
| 2026-12-30 | What the new interface costs, measured in turns with the old one: 10 ms at the start (about 235 instead of 225 under load, the limit is 250), 5 MB of memory, 0.8 ms per frame while scrolling (p99 3.6, the limit is 7). Everything stays within its budget |
| 2026-12-30 | The name is SqlStudio, and stays (**user decision**) |
| 2026-12-30 | Updates come from the newest release on GitHub (**user decision**). The updater follows its redirections, which a test tries. GitHub builds the installer from the source with the exact Rust version and with actions pinned by checksum, may only read, and publishes nothing. Tests that need a server stay on the development machine |
| 2026-12-30 | LocalDB 2017 and 2022 as well (**user approval**), with the instances `SqlStudio2017` and `SqlStudio2022`. 2022 passed at once. The first LocalDB 2017 forgets a backslash and cannot make a database without being told where (KB4096875, mended in CU6), so the tests tell it. The program needed no change |
| 2026-12-30 | `exit` and `quit` end a script in SQLCMD mode without their colon, too. `sqlcmd` still knows them that way, and here the rest of the script ran after them |
| 2026-12-30 | `:connect` needs a `GO` after the SQL above it, and a variable one before it changes. `sqlcmd` sends such SQL to the new server and uses the last value for the whole batch, we did the opposite. Either may hit the wrong database, so the script is refused before anything runs |
| 2026-12-30 | Results of several servers are joined by their batch and their place in it. They were counted through, so an error on one server put everything that came later beside something else, and it was shown apart. Found with servers of different versions, where one did not know a function |
| 2026-12-30 | LocalDB 2016 SP2 and 2019 stand beside 2025 on the development machine (**user approval**), with the instances `SqlStudio2016` and `SqlStudio2019`. All tests run on them. What failed was mostly the tests themselves, which used `STRING_AGG`, graph and ledger tables. They follow the version now |
| 2026-12-30 | A statement in a plan is known by its number or its cost. While a query runs, SQL Server 2016 leaves out the number, the kind and the text, so no operator of its plan was found |
| 2026-12-30 | SQL Server 2016 and 2017 show the plan of a running query only if the run asked for its actual plan. The app says that instead of waiting for a picture that never comes. It does not turn it on by itself, because that adds a result to every statement |
| 2026-12-30 | Scripts of more than 64 objects are read over four connections, as comparisons are, and written in the same order as before. About 270 objects a second instead of 150, measured in turns while other programs used a third of the CPU. The output was the same, byte for byte, as far as both got |
| 2026-12-30 | Editing rows asks the server first what this login may do. One column that it may not read kept it from the whole table before. Now that column is left out and named, and what may not be changed, added or deleted is said before somebody types, not when they save |
| 2026-12-30 | "Access is denied" for a backup gets a sentence more: it is about the account of the server, not about whoever reads it. The number of the Windows error decides, because its words are in the language of the server |
| 2026-12-30 | What a login may not see is named, in the script and in the designer. Whoever may only read a table sees that it has a default, a check or a formula, but not how it is written. Before, the default and the foreign key were missing without a word, a computed column became an ordinary one, and a check made the script invalid. The designer and the comparison leave such a table alone |
| 2026-12-30 | A column stays even if its type is hidden. An inner join on `sys.types` made it disappear for whoever may not see the types that people made: from the tree, the completion, scripts and imports. Now the type below it is named |
| 2026-12-30 | `sys.sql_expression_dependencies` is only for those who may read the whole database, not even for `db_ddladmin` or VIEW DEFINITION. For the others the old `sys.sql_dependencies` is asked, which lacks only what was made before the thing it needs, and the script says that its order may be wrong. Before, scripts of several objects, renaming a column and comparing failed for them |
| 2026-12-30 | Rows of a table are left out of a script if an encrypted column of it needs a value. The server would refuse every one of them |
| 2026-12-30 | A key for Always Encrypted that only exists during the test: .NET lets a program be its own key store. So nothing goes into the certificates of whoever runs the tests (`crates/meta/tests/encrypted.ps1`) |
| 2026-12-28 | Scripts create encrypted columns, graph tables and ledger tables as what they are. Before, they made ordinary ones of them with a note at the end, so an encrypted column would have been readable by everybody. The keys of Always Encrypted come along, guarded by `IF NOT EXISTS`: the server only knows where a key is kept, not the key. If the login may not see a key, the script fails instead of leaving the encryption out |
| 2026-12-28 | Views and histories that the server makes for ledger tables are neither scripted nor compared. Nobody but the server can make them, and their names differ in every database |
| 2026-12-28 | A name in a subquery that `sys.columns` does not have is looked for further out. So one query asks for columns that only newer servers have, with a default beside it, where the placeholders of `meta` cannot be used. No `MAX` around such a name: it would belong to the outer query |
| 2026-12-28 | The installer has an ID of its own. It had that of the data folder, so the program went into the same folder, and installing or uninstalling deleted all saved connections and the history. Found when it was run for the first time |
| 2026-12-28 | Whoever grants something to themselves, to `sa` or to `dbo` gets no error from the server but only a message, 4624. It counts as a refusal here |
| 2026-12-28 | The user agreed to download `SqlPackage` for building and testing this. It lies in `target/tools` and is not in the repository. Everybody who uses the app is asked for themselves |
| 2026-12-28 | A backup file holds either compressed backups or others, never both. Adding one of the other kind is refused and changes nothing. The dialog suggests a new file with the time in its name, so this only happens when somebody picks an old one |
| 2026-12-28 | The script of a comparison writes changed objects in the same order as missing ones, because a missing view may need a column that a changed table only gets there. Columns that a foreign key, a computed column or a bound view depends on are left alone and named |
| 2026-12-28 | The icon is drawn from two SVG files in `assets/icon`: a simpler one for up to 32 pixels. `windres` puts it into the program, because it comes with the compiler that is needed anyway |
| 2026-12-28 | A DACPAC is never published into a database that is there. It becomes a script that somebody reads and runs, because that can lose data |
| 2026-12-28 | `SqlPackage` has a way to read its parameters from a file, but no way to write a double quote in it. Such a password is refused with a reason |
| 2026-12-28 | Changes to users and permissions run one at a time after a question, not collected as in the table designer. Each is one statement, and somebody who gets a role should not wait for the rest |
| 2026-12-28 | Databases are compared by the scripts we write for them, which are checked against SMO already. `SqlPackage` is not needed for that |
| 2026-12-28 | One script by itself also lists the XML schemas that it needs, which looks at every column of the database. For thousands of scripts that was two thirds of the time, so the comparison leaves it out |
| 2026-12-28 | Where a result column comes from is asked of `sys.dm_exec_describe_first_result_set`, once for each statement of the script. Names alone would be wrong as soon as somebody writes `AS` |
| 2026-12-28 | Two results are compared by a number for each row, so they need not be in memory. Only rows that differ are read again |
| 2026-12-28 | The diagram is made from the names that are read for completion anyway, so it asks the server nothing more |
| 2026-12-28 | Moving and zooming a picture is in `picture.rs`, for plans and diagrams alike |
| 2026-12-28 | The trace reads the memory of an Extended Events session (`ring_buffer`) every second, faster when much happens. What SSMS uses for its live view is not documented, and a file would have to lie on the server |
| 2026-12-28 | A trace is named after its connection: number and login time. So a new one can tell which others nobody owns any more, and never takes away one that is in use |
| 2026-12-28 | Jobs are read with the procedures of `msdb`, not from its tables: the roles of the Agent may only call those. They answer on LocalDB too, so everything but a running job can be tested |
| 2026-12-28 | The installer uses the 32-bit programs of the packer: 16.6 MB instead of 19.7. The app in it stays 64-bit. On a 32-bit Windows it would install and then not start, instead of saying so at once |
| 2026-12-28 | A script for `sqlcmd` is worked out as a whole before it runs, because nothing in it depends on the answers of the server. `sqlcmd` finds out in the middle that a file is missing |
| 2026-12-28 | `:connect` takes the encryption of the saved connection to the same server, but never who signs in. For an unknown server the certificate has to be trusted by Windows |
| 2026-12-28 | The password store of Windows can lose a change without an error, or show it late, when several programs change it in the same moment. Saving and removing a password now look whether it happened, and try again. A password that is stored already is always found |
| 2026-12-28 | Sixth driver patch: it counts packets and bytes. Nothing outside of it sees them |
| 2026-12-28 | Results of several servers share one temp file, so joining them copies no long value |
| 2026-12-28 | Fifth driver patch, one word: how a bulk load describes its columns is public. All values are sent as texts and the server converts them, so there is one way for every type. Only binary types cannot be filled like that |
| 2026-12-28 | The server rounds `1.26` to `1.3` for a `decimal(5, 1)` and puts `l` for `ł` into a `varchar`, both without a word. Digits are checked before sending, and each letter outside ASCII is tried once before the end |
| 2026-12-28 | A bulk load must say whether a column can be empty, exactly as the table does. Otherwise the server answers "Invalid column type from bcp client" |
| 2026-12-28 | An import is stopped by closing its connection. The server then takes everything back, and nothing half sent has to be cancelled |
| 2026-12-28 | A dialog gives the keyboard to its first button when it opens. Where Enter would do something there, the focus is set afterwards |
| 2026-12-28 | The number of a session is asked for together with its settings, so connecting takes no extra round trip. The live plan needs it, because the connection itself is busy |
| 2026-12-28 | The findings about a plan are for a query that has ended. While it runs they are left out |
| 2026-12-28 | Plans are compared by what their operators do, not by where they stand. One more join moves everything else, and would make all of it look different |
| 2026-12-28 | `ALTER COLUMN` silently drops a mask, so data that was hidden would show. The designer adds it again in the same transaction |
| 2026-12-28 | Making a clustered index anew switches all disabled indexes on. They are switched off again |
| 2026-12-28 | The server looks up columns in formulas when it reads a batch, before it runs. Statements with formulas get a batch of their own with `EXEC` |
| 2026-12-28 | A dialog does not give the keyboard back when it is closed by one of its buttons. Whoever closes it has to |
| 2026-12-27 | `RESTORE` writes over a database of the same name without a question if its log is not kept. Our script refuses that unless replacing was asked for |
| 2026-12-27 | A backup says `NOINIT`, the server's default, in so many words. The other choice would lose what is in the file |
| 2026-12-27 | A dialog of the UI library closes with Enter unless `on_ok` says no. Those with fields say no |
| 2026-12-27 | The activity uses the results grid, so sorting, filters, search and copying come with it. The grid can take newer rows and keeps the chosen session |
| 2026-12-27 | `meta` looks for functions among the catalog views too, for `sys.dm_exec_input_buffer` |
| 2026-12-27 | An estimate is compared with what really ran. Threads that share a scan below an exchange count as one, rows sent to every thread count once, and what a bitmap takes away is no wrong estimate |
| 2026-12-27 | Two texts of a script cannot be compared, but what SMO says about a database and its copy can. Our own comparison only saw the views that somebody had thought of |
| 2026-12-27 | An XML schema collection comes with a script for many objects. The script of a single table only names it, because others may use it too |
| 2026-12-27 | The shipped program is built with level 2, and with "s" or "z" where little runs. Reading rows and SQL keep level 3. Drawing the grid takes about 0.1 ms longer, nothing else changed |
| 2026-12-27 | `panic = "abort"` would make it smaller still, but a failure in one tab would close them all |
| 2026-12-27 | GPUI brings a JPEG decoder four times, 740 KB. `vendor/zune-jpeg-none` stands in for it and says that JPEG is not supported. The app only has SVG icons |
| 2026-12-27 | The tree and finished results are only drawn again when they change. Whatever is kept must watch the fields inside it, and nothing is kept while a screen reader is connected: it would hear nothing of it |
| 2026-12-27 | One run says little about the longest wait: the same program had 5 to 17 ms. Old and new are compared in turns, several times |
| 2026-12-27 | `zip` 8 has eight known holes and comes with the updater, which calls none of that code. `deny.toml` has the reason for each. Look again with every new `velopack` |
| 2026-12-24 | Fourth driver patch: the login names the real process. The driver sent 0, so `sys.dm_exec_sessions` could not say which program a session belongs to. The comparison with SSMS brought it up |
| 2026-12-24 | The pause of 89 ms while typing was not typing. The measurement blamed it on the wrong step and could not tell our work from waits inside Windows. It now counts the processor cycles of the UI thread and notes the stack of every long wait. No single task of ours came near 89 ms in over 60 runs |
| 2026-12-23 | Administrators are not asked with `HAS_DBACCESS` whether they may enter each database. Asking goes into the database, and the server's log showed it deadlocking with people's own `ALTER DATABASE` and `DROP DATABASE`. Listing also takes half the time on a busy server |
| 2026-12-23 | If the list of databases stays locked, the names alone are read. They were never refused, even with four connections creating databases all the time |
| 2026-12-23 | A busy named pipe is waited for as long as the connect timeout says, not for the driver's 5 seconds |
| 2026-12-23 | What people get is built with the profile `ship` (whole-program optimization, code for pictures and fonts made small): 27 MB instead of 41 MB. `bench` and `measure` use it too |
| 2026-12-23 | Updates are fetched with the HTTP client of Windows, for its proxy and certificates, and because the updater's own costs 4 MB |
| 2026-12-23 | An idle connection is looked at every 3 seconds without sending anything, so a restart of the server or a sleep of the computer shows at once. A script that could not be sent is still never repeated by itself: if a transaction was open before, the same text would now be committed at once |
| 2026-12-23 | Third driver patch: the check of an idle connection looks at the next byte and no longer takes it. Below TLS one missing byte breaks the connection |
| 2026-12-23 | The UI thread runs slightly above normal priority. With a build using 80% of the CPU beside it, the worst 1% of key presses went from 23 ms to 11 ms |
| 2026-12-23 | New versions are only looked for when somebody asks, and where is given when the program is built. Without it, the app says that it cannot look |
| 2026-12-23 | Crash reports keep the place of a failure and drop everything in quotes, because messages of failures can carry parts of a query |
| 2026-12-23 | The small XML reader moved out of `plan` into `markup`, because the import of registered servers needs it too |
| 2026-12-23 | A name belongs to one server, database and user. Choosing a saved connection and typing another server does not take the name along |
| 2026-12-23 | Changes to rows are applied over a connection of their own, with `XACT_ABORT` and a lock timeout of 10 seconds. Any error at all undoes everything, even one that SQL Server would continue after |
| 2026-12-23 | A trigger that runs `COMMIT` itself makes a part of the changes stay. A temp table made in the transaction shows it, because a rollback would remove it, and the user is told the truth |
| 2026-12-23 | Tables without a key are read-only. A row that cannot be told apart could change its twin |
| 2026-12-23 | The filter for rows is checked to be one condition, so that nothing can hide behind it |
| 2026-12-23 | Redrawing the grid once its size is known has to wait for the next frame. Asked for while drawing, it was lost, and a grid without a running clock beside it stayed empty |
| 2026-12-23 | Opening a plan file shows its SQL in the editor and the plan below, in an ordinary tab. A kind of tab only for plans would need its own saving, restoring and closing |
| 2026-12-23 | An operator's time is shown without what is below it. SSMS shows the sum in row mode, which makes the root look slowest in every plan |
| 2026-12-23 | A wrong estimate or uneven threads are reported where they begin, not at every operator above |
| 2026-12-23 | Plans of a run are shown when it has finished, not one by one |
| 2026-12-23 | Suggestions never take a key they were not asked for: a finished word, a new name and a pasted text close the menu, and a space opens it only after words such as FROM and JOIN |
| 2026-12-23 | Table names are inserted with their schema, columns with their alias when more than one table is in reach, and brackets only where they are needed |
| 2026-12-23 | A formatted text whose tokens differ is thrown away. Comparing tokens was not enough: `||=` and `<<` are two tokens to us and one to the server, so operators that touch must keep touching |
| 2026-12-23 | An error at the caret is not underlined, because it is only unfinished |
| 2026-12-23 | A script that names `PARSEONLY` or `NOEXEC` is not checked while typing. Turning the setting off would run the rest |
| 2026-12-23 | `msdb` shows its own tables although Microsoft ships them: people query `msdb.dbo.sysjobs` |
| 2026-12-23 | The list of databases does not wait for one that is being changed. After half a second it comes without the question whether each may be opened. Databases that are still recovering are asked about again |
| 2026-12-23 | `lsp-types` is a direct dependency of `app`, because the editor takes suggestions in its types. It was in the build already |
| 2026-12-23 | Metadata connections close after 3 idle seconds, because one that stays in a database blocks restoring, renaming and dropping it. They read uncommitted, so an open transaction never blocks the tree |
| 2026-12-23 | Never call `HAS_DBACCESS` for a sleeping database. LocalDB and Express close idle databases, and asking opens each one: 3.5 s for 20 |
| 2026-12-23 | Queries about one object use a parameter for its number, so the server reuses the plan. Without that, each table took over ten times longer |
| 2026-12-23 | An index names its filegroup whenever it differs from the table's, even if it is the default. Otherwise the server would partition it with the table |
| 2026-12-23 | A batch starts on the line after `GO`. Before, every procedure got an empty first line stored in the server |
| 2026-12-22 | Cancels wait until 250 ms after the batch has been *sent*, plus 50 ms per million bytes. The earlier 50 ms counted from before sending: a large script lost the connection, and on a busy computer Stop did nothing until pressed again. Needed a third small driver patch |
| 2026-12-22 | A script that sets `PARSEONLY` itself cannot be "parsed only": turning it off would run the rest. It is refused with an explanation |
| 2026-12-22 | "Run current statement" runs the whole IF, WHILE, BEGIN or procedure around the caret, never part of one. Checked against ScriptDom: 3,508 of 3,508 statements in six real scripts |
| 2026-12-22 | Closing the window keeps unsaved text for the next start instead of asking. Closing a tab asks |
| 2026-12-22 | Files named on the command line always go to the server named with them, even if they were open before with another connection |
| 2026-12-22 | The production mark belongs to the server, and only a click on it removes it |
| 2026-12-22 | Text sorts by Windows sort keys, like SQL Server's Windows collations, not by each column's own collation |
| 2026-12-22 | Ctrl+Shift+F exports the finished results instead of switching a mode before the run, because all rows are kept anyway |
| 2026-12-22 | Early cancels could lose the connection. Fixed with a second driver patch and a 50 ms hold-back (changed later, see above). A cancel is never sent twice, because that puts later answers out of step |
| 2026-12-22 | A cancel waits up to 2 minutes for the server to undo its work. After 2 seconds, pressing Stop again disconnects |
| 2026-12-22 | GPUI does not report the Break key. While a query runs, the app checks for Alt+Break itself. Shift+Esc also stops a query |
| 2026-12-22 | Command line switches follow SSMS: `-S server -d database file.sql` |
| 2026-12-22 | The data folder and stored passwords use the neutral ID `MsSqlDevClient` |
| 2026-12-22 | User: local and older servers only for now; Azure and Entra are out of scope. The 1.0 feature list is approved as written |
| 2026-12-22 | Driver confirmed on LocalDB 2025, with a small local patch for live messages. ODBC fallback not needed so far |
| 2026-12-22 | gpui-kit's `tree-sitter-sql` feature stays off; colouring comes from `crates/tsql` |
| 2026-12-22 | Grid text uses a glyph cache for ASCII and full shaping for the rest |
| 2026-12-22 | User approved installing LocalDB 2025. Using KB5133577 (CU11 plus security fix, 17.0.5075.4) |
| 2026-12-22 | Rust + GPUI chosen over .NET after local measurement; the user asked for performance to decide the stack |
| 2026-12-22 | GPUI and `mssql-tds` confirmed to build with the GNU toolchain, so Visual Studio is optional |
