# Build SqlStudio in Rust, driver permitting

Build SqlStudio as a single native Rust program: GPUI 0.3 with the gpui-kit components for the interface, a results grid you draw yourself, Microsoft's `mssql-tds` crate as the driver, and your own T-SQL lexer for completion. SSMS is heavy because of the platform under it: only about **14% of its 1.9 GB core is SQL Server code**, and the rest is Visual Studio shell, .NET runtimes, Roslyn, Team Explorer and debugger parts. On your machine, a GPUI test window with a real SQL editor and a tree opened in **299 ms with 66 MB of private memory**, against 595 ms and 142 MB for the WPF equivalent, from a 34.5 MB executable. That evidence covers startup and memory only. **No test so far has connected to a SQL Server**, so driver behaviour, query speed, grid scrolling and typing latency are all unproven, and the young driver is the biggest risk. The gap in the market is real but narrowing: Azure Data Studio is retired, Microsoft's replacement is an extension in a stack of about 1.4 GiB, and small new clients keep appearing. Several live products already use the name "SQL Studio", so treat SqlStudio as a codename.

How to read the evidence: "measured locally" means tests run on your machine on 22 December 2026, recorded in [local measurements](../research_notes/SqlStudio%20lightweight%20SSMS%20alternative/local_stack_measurements.md) and [T-SQL tooling notes](../research_notes/SqlStudio%20lightweight%20SSMS%20alternative/tsql_editor_and_plans.md). Statements about published products come from the linked pages. Design advice without a link is this report's judgement.

## Visual Studio, not SQL Server, fills the 2 GB

Your "2 GB with the fewest packages" figure holds up. Summing the required packages in Microsoft's own SSMS 22.13.2 installer catalog gives **1,882 MB installed** for the core alone ([SSMS 22 channel manifest](https://aka.ms/ssms/22/release/channel)). A separate estimate for 22.12.1 gives 1,674 MB for the core and 4,077 MB with every workload ([Fastero](https://fastero.com/blog/ssms)). The proportions matter more than the exact total, because the catalog sum probably counts some duplicate x86 and x64 variants.

| Part of the SSMS core | Installed | Share |
|---|---|---|
| Visual Studio shell (editor, UI, project system, NuGet) | 586 MB | 31% |
| Two .NET runtimes (8 and 10) | 387 MB | 21% |
| Roslyn C#/VB language services | 297 MB | 16% |
| **SQL Server-specific code** | **259 MB** | **14%** |
| Team Explorer and Git | 178 MB | 9% |
| Debugger and diagnostics | 174 MB | 9% |

The dependency chains traced for Roslyn, Team Explorer and .NET 8 do not pass through any SQL feature. Roslyn arrives through the managed debugger packages, although SSMS dropped its T-SQL debugger in version 18 ([Microsoft Q&A](https://learn.microsoft.com/en-us/answers/questions/1276699/can-we-get-the-t-sql-debugger-back)). SMO, the library behind most object scripting, is only 7.7 MB of the total. The footprint is a platform choice, so a purpose-built program can be a small fraction of the size without giving up developer features.

Size is only part of the complaint. The best startup figure found is one blogger's **8.6 seconds from icon click to connection dialog** for SSMS 22 Preview 3 on a high-end desktop ([VladDBA](https://vladdba.com/2025/10/16/sql-server-management-studio-22-preview-3-first-impressions/)). Microsoft has shipped startup improvements since then, without publishing numbers ([release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)). SSMS 21 once took about 60 seconds to expand table nodes in large databases before a fix ([SSMS 21 notes](https://learn.microsoft.com/en-us/ssms/release-notes-21)). Installing or updating needs administrator rights ([requirements](https://learn.microsoft.com/en-us/ssms/system-requirements)), and some users name that as the reason they stay on old versions ([Ozar comments](https://www.brentozar.com/archive/2026/02/i-just-dont-understand-why-you-dont-update-ssms/)). SSMS was not installed or timed on your machine, so any "x times faster than SSMS" claim still needs a benchmark.

## Developers need the query half of SSMS, not the admin half

No survey or telemetry on SSMS feature use was found, so the ranking below is a judgement from two proxies. One is what Microsoft put in its developer-focused [MSSQL extension](https://learn.microsoft.com/en-us/sql/tools/visual-studio-code-extensions/mssql/mssql-extension-visual-studio-code?view=sql-server-ver17). The other is what add-in vendors have sold for years to fill gaps ([SQL Complete vs SSMSBoost](https://www.devart.com/dbforge/sql/sqlcomplete/ssmsboost-addin-for-ssms-vs-sql-complete.html), [SSMS Tools Pack](https://www.ssmstoolspack.com/Features)). Your own habits should override it.

| Tier | Features |
|---|---|
| **Must have (daily)** | Saved connections with all authentication and encryption modes; Object Explorer with instant filter; multi-tab editor with run-selection, cancel and `GO`; schema- and foreign-key-aware completion; several result grids plus Messages; copy with headers and CSV/JSON/Excel export; estimated and actual plans; Script As; Select Top N; Edit Top N; tab restore; query history; dark theme; SSMS shortcuts |
| **Should have (weekly)** | Table designer; Generate Scripts; backup/restore; flat-file import; formatter; snippets; tab colour per server; warning on UPDATE/DELETE without WHERE; grid find and totals; activity and blocking view; live query statistics; Query Store; SQLCMD mode; SQL Agent view |
| **Could have (monthly)** | Database diagram; schema compare and DACPAC; permissions editing; plan compare; multi-server queries; T-SQL debugger; AI assistance |
| **Leave to SSMS** | SSAS/SSIS/SSRS, replication, Always On wizards, Maintenance Plans, Database Mail, Tuning Advisor, classic Profiler, project system |

Two points change what "better than SSMS" means. First, SSMS closed several old gaps in 2026: a formatter, schema compare, and Excel, JSON and Markdown export are now standard, and restoring unsaved tabs is in preview ([release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)). Competing on those features alone will not win anyone over.

Second, completion is still weak. Microsoft documents that an error above the cursor can stop IntelliSense working, and that objects created by another connection stay invisible until a manual refresh ([troubleshooting page](https://learn.microsoft.com/en-us/ssms/scripting/troubleshooting-intellisense)). Brent Ozar notes that it does not suggest foreign-key relationships for joins ([Ozar](https://www.brentozar.com/?p=357340)). The openings are therefore **speed, size, completion quality and an install without admin rights**.

Familiarity decides whether people switch. F5 must run the selection or the whole script, Ctrl+L and Ctrl+M must handle plans, and each result set needs its own grid ([shortcut list](https://learn.microsoft.com/en-us/ssms/sql-server-management-studio-keyboard-shortcuts), [query results](https://learn.microsoft.com/en-us/ssms/quickstarts/work-with-query-results)). One hidden default deserves special care: SSMS sets `ARITHABORT ON` while most applications leave it OFF, so the same query can get a different plan ([Microsoft](https://learn.microsoft.com/en-us/troubleshoot/sql/performance/troubleshoot-application-slow-ssms-fast)). Matching SSMS by default and offering a visible "run like my application" switch would be a cheap, real improvement.

## Alternatives are either shallow, heavy or weeks old

Azure Data Studio, the previous light option, was **retired on 28 February 2026** ([Microsoft](https://learn.microsoft.com/en-us/azure-data-studio/whats-happening-azure-data-studio)). It was never small: its last ZIP unpacks to 679 MiB ([final release](https://github.com/microsoft/azuredatastudio/releases/tag/final)). The strongest free competitor today is VS Code with the MSSQL extension, which gained plan comparison, live statistics, backup and data editing during 2026 ([changelog](https://raw.githubusercontent.com/microsoft/vscode-mssql/main/extensions/mssql/CHANGELOG.md)). It has 10.14 million installs but rates only 3.16 out of 5, and recent reviews complain of slowness ([Marketplace](https://marketplace.visualstudio.com/items?itemName=ms-mssql.mssql)).

| Tool | Technology | Size | Main limit for SQL Server work |
|---|---|---|---|
| [VS Code](https://code.visualstudio.com/sha/download?build=stable&os=win32-x64-archive) + [MSSQL](https://github.com/microsoft/vscode-mssql/releases/tag/mssql-v1.48.1) | Electron + .NET service | 966 + 425 MiB unpacked | Lives inside an editor; no SQL Agent |
| [HeidiSQL](https://github.com/HeidiSQL/HeidiSQL/releases/tag/v12.23) | Native Delphi | 81 MiB unpacked | Shallow; [trigger editor not compatible](https://github.com/HeidiSQL/HeidiSQL/issues/42) |
| [DBX](https://github.com/t8y2/dbx/releases) | Rust + WebView2 | 91 MiB unpacked | [No Entra sign-in](https://github.com/t8y2/dbx/issues/8913); [LocalDB fails](https://github.com/t8y2/dbx/issues/14094) |
| [DBeaver CE](https://github.com/dbeaver/dbeaver/releases/tag/26.3.1) | Java | 210 MiB unpacked | SQL Server [plans](https://dbeaver.com/docs/dbeaver/Query-Execution-Plan/) and [Entra/Kerberos](https://dbeaver.com/docs/dbeaver/Database-driver-Microsoft-SQL-Server/) are paid |
| [DataGrip](https://www.jetbrains.com/datagrip/) | JVM | 3,441 MiB unpacked | Larger than SSMS core; paid for commercial use |
| [dbForge Studio](https://www.devart.com/dbforge/sql/studio/editions.html) | Closed source | 146 MB download | Deep, but $249.95 and up beyond the free edition |
| [Locus](https://github.com/sao-coding/locus) | Rust + GPUI | 20.2 MB installer | Multi-engine and young; reaches SQL Server through a bundled Go helper |

The unfilled position is **a free, native, dedicated Windows client with working Windows and Entra sign-in, correct `GO` and message handling, actual plans and strong completion, in under about 100 MB**. No established tool was confirmed to meet all of that, though HeidiSQL's and TablePlus's authentication support could not be verified and none of these apps was run.

The window will not stay open. Several clients already use GPUI, and Locus, [DBDelve](https://dbdelve.github.io/) and [dbento](https://github.com/PhongGuy/dbento) support SQL Server. One project published on 20 December 2026 pairs a Rust GPU interface with a .NET driver process and claims plans, grid editing and schema compare ([stescobedo92/SqlStudio](https://github.com/stescobedo92/SqlStudio)). A small Rust client is no longer novel, so depth on SQL Server has to be the difference.

**The name is taken.** That same project calls itself "SQL Studio". So do a [Windows SQL Server client](https://github.com/FaridMursudov/SqlStudio-releases), a [macOS SQL Server client](https://apps.apple.com/app/id597182608) and a [3,697-star database explorer](https://github.com/frectonz/sql-studio) that ships `sql-studio.exe`. [EMS SQL Management Studio](https://www.sqlmanager.net/products/mssql/studio) and [Jam SQL Studio](https://jamsql.com/) are close neighbours. Keep the name out of settings paths, file associations and package identifiers until you choose a public one. No trademark register was checked.

## Rust wins on startup and memory; the rest is unproven

### GPUI opens twice as fast as WPF with a real editor

All six test programs were launched in interleaved rounds on your machine, ten samples each, with an unrelated compile using about 32% of the CPU ([local measurements](../research_notes/SqlStudio%20lightweight%20SSMS%20alternative/local_stack_measurements.md)).

| Test program | Median start | Private memory | Program size | What it contained |
|---|---|---|---|---|
| Raw Win32/Direct2D | 116 ms | 46 MB | 0.3 MB | Painted text only |
| **GPUI 0.3 + gpui-kit 1.1** | **299 ms** | **66 MB** | 34.5 MB | Real SQL editor and tree |
| Slint 1.19.1 | 305 ms | 71 MB | 13.9 MB | Plain text box and list |
| egui 0.38.1 | 343 ms | 304 MB | 12.9 MB | Plain text box and list |
| WPF, .NET 11 | 595 ms | 142 MB | 6.2 MB + runtime | Editor, tree, SQL connection object |
| Avalonia 12.2, .NET 10 | 662 ms | 110 MB | 51.0 MB + runtime | Editor, tree, SQL connection object |

GPUI, Slint and egui overlap on launch time, so **GPUI wins on what it already includes**. Its kit has a dockable layout, a tree, and an editor with multiple cursors, column selection, folding and completion hooks ([editor docs](https://gpui-kit.com/component/editor/)). Raw Win32 marks the floor, but you would have to write every control. The GPUI result misses the proposed 250 ms target by about 50 ms before tuning. The .NET programs also created a SQL connection object and the Rust ones did not, which tilts the comparison somewhat toward Rust.

The best counter-argument is Avalonia compiled ahead of time to native code (Native AOT). One published test recorded 155 ms for a one-button window, from a single run ([Dawloom](https://dawloom.com/blog/tauri-vs-electron-vs-wpf-benchmark/)). It could not be built here because no linker was installed, so it remains unmeasured rather than beaten. Microsoft also says its .NET driver does not yet have full support for that build mode ([SqlClient 8.0.0 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/8.0/8.0.0.md)).

A .NET build would, however, bring a mature driver, SMO and DacFx. Rust gives those up for speed and size, which is the right trade under your brief but not a free one.

### The results grid must be one custom-drawn element

GPUI slows down badly with thousands of live elements. A Linux benchmark by the author of a competing framework measured 11.7 ms per hover at 3,500 elements and 118.9 ms at 33,000 ([zortax](https://blog.zortax.de/posts/benchmarking-gui-frameworks)). A maximised grid of 60 rows by 30 columns lands in that zone. The kit's own table cannot select cell ranges either ([comparison](https://gpui-kit.com/docs/comparison/)).

Draw the grid as **one element that paints only visible cells**. DBeaver takes the same approach with its own canvas grid ([source](https://github.com/dbeaver/dbeaver/blob/devel/plugins/org.jkiss.dbeaver.ui.editors.data/src/org/jkiss/dbeaver/ui/controls/lightgrid/LightGrid.java)). Behind it, store results in typed column pages, format text only when shown, spill to disk past a memory limit, and pause reading when the store falls behind. None of this has been scrolled or timed yet.

### MSVC is the better-supported toolchain, not a requirement

GPUI's documentation asks for Microsoft's C++ build tools and a Windows SDK, and says its steps do not cover the GNU toolchain ([GPUI on Windows](https://gpui.rs/docs/platforms/windows/)). On your machine that proved avoidable. **GPUI 0.3 built and ran with the GNU toolchain already installed**, using a 40-line stand-in for the shader compiler set through `GPUI_FXC_PATH`. `mssql-tds` 0.5.0 also compiled, although the test never called it, so full linking and connecting remain unproven. MSVC is still the safer choice for releases, because it is what GPUI documents and the only Windows target in Microsoft's driver repository ([rust-toolchain.toml](https://github.com/microsoft/mssql-rs/blob/main/rust-toolchain.toml)). Users never need either.

### Microsoft's Rust driver fits best and worries most

| Need | `mssql-tds` 0.5.0 | Tiberius 0.13 | ODBC Driver 18 |
|---|---|---|---|
| Extra install | None | None | Separate MSI |
| Windows sign-in / Strict encryption / LocalDB | Yes / yes / yes | Yes / no / manual | Yes / yes / yes |
| PRINT and informational messages | Yes, at statement boundaries | Not exposed | Yes, at statement boundaries |
| Results after a mid-batch error | Yes | Not tested | Yes |
| Cancel and keep the connection | Yes | [Open bug #459](https://github.com/prisma/tiberius/issues) | Yes |

These entries come from documentation and source code, not from running the drivers ([mssql-tds docs](https://docs.rs/mssql-tds/0.5.0/mssql_tds/), [Tiberius README](https://github.com/prisma/tiberius/blob/main/README.md), [ODBC features](https://learn.microsoft.com/en-us/sql/connect/odbc/windows/features-of-the-microsoft-odbc-driver-for-sql-server-on-windows)). `mssql-tds` also lets the application decode values straight into its own column storage, which suits the grid design above.

Its weakness is youth. It shipped **five 0.x releases in eleven weeks** ([crates.io](https://crates.io/api/v1/crates/mssql-tds)), support is through GitHub issues only ([SUPPORT.md](https://github.com/microsoft/mssql-rs/blob/main/SUPPORT.md)), and outside contributions are not accepted ([CONTRIBUTING.md](https://github.com/microsoft/mssql-rs/blob/main/CONTRIBUTING.md)). Messages are held until a statement ends, so a long procedure that reports progress with `RAISERROR ... WITH NOWAIT` may look frozen. ODBC has the same boundary limit, so switching to it would not fix that; a small patch to the crate would. Encryption also defaults to Strict, which fails on servers that speak only the older protocol ([connection behaviour](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds/docs/connection-behavior.md)).

Two Rust-interface clients, Locus and stescobedo92's, reach SQL Server through a Go or .NET helper instead of a Rust driver. Locus gives no reason, but it is a warning worth heeding. No published benchmark compares any Rust driver with Microsoft's .NET driver, so **"Rust fetches rows faster" is an assumption**.

### Completion needs your own lexer, not a borrowed parser

Completion runs on SQL that is broken most of the time, and that defeats every parser tested locally ([T-SQL tooling notes](../research_notes/SqlStudio%20lightweight%20SSMS%20alternative/tsql_editor_and_plans.md)). Microsoft's ScriptDom parsed all six large real scripts without an error, but it drops the statement being typed, and sometimes the whole procedure around it. The `tree-sitter-mssql` grammar misreads `SELECT o. FROM dbo.Orders o` and loses the FROM clause, which is one of the two most common completion positions. `sqlparser-rs` failed on the main body of all five large procedures.

The recommended design is a hand-written tolerant lexer, a statement splitter and a scope builder that looks both before and after the cursor, fed by a local metadata cache. A minimal lexer read a 1 MB script in about 1.1 ms, against 145 ms for ScriptDom's. That prototype only finds token boundaries, so the finished version will be slower. The scope builder itself is still an untested design.

For formatting, print the same tokens with new whitespace and refuse to save if any token changed. The `sqlformat` crate failed exactly that check, turning `@@SPID` into `@@ SPID`. Use ScriptDom in automated tests only. Add tree-sitter later for folding and outline, at a cost of about 10 MB.

### Catalog queries replace SMO; tables are the hard part

A few set-based queries can load a whole database's object names, with columns fetched in the background. The change date in [`sys.objects`](https://learn.microsoft.com/en-us/sql/relational-databases/system-catalog-views/sys-objects-transact-sql) finds altered objects, but not dropped ones, so object IDs need comparing too. A separate metadata connection with a short lock timeout keeps a blocked server from freezing the tree.

Scripting procedures and views is mostly reading stored text, with one trap: after `sp_rename`, the stored definition keeps the old name ([sp_rename](https://learn.microsoft.com/en-us/sql/relational-databases/system-stored-procedures/sp-rename-transact-sql)). Tables are the real work. SMO's table scripter alone runs to **5,176 lines** ([tablebase.cs](https://github.com/microsoft/sqlmanagementobjects/blob/main/src/Microsoft/SqlServer/Management/Smo/tablebase.cs)), and its MIT licence allows porting. Cover common tables first and print "not scripted" for anything unsupported, because a silently wrong script is worse than none. DACPAC and schema compare have no realistic Rust replacement, so offer Microsoft's [SqlPackage](https://aka.ms/sqlpackage-windows), a 49.3 MB ZIP, as an optional download.

### Execution plans and data editing can beat SSMS

Plans carry the least technical risk. The server returns XML through [`SHOWPLAN_XML`](https://learn.microsoft.com/en-us/sql/t-sql/statements/set-showplan-xml-transact-sql) and [`STATISTICS XML`](https://learn.microsoft.com/en-us/sql/t-sql/statements/set-statistics-xml-transact-sql). [Performance Studio](https://github.com/erikdarlingdata/PerformanceStudio) offers an MIT-licensed layout of about 100 lines, 37 analysis rules and reusable Microsoft icons. Lead with each operator's own elapsed time, since estimated cost and line width can mislead ([Erik Darling](https://erikdarling.com/understand-your-plan-operator-times-in-sql-server-execution-plans/)).

Editing has clear room for improvement. SSMS commits each row as soon as you leave it ([docs](https://learn.microsoft.com/en-us/ssms/visual-db-tools/work-with-data-in-the-results-pane-visual-database-tools)), and without a primary key it matches on every column, which has a documented failure ([KB 925719](https://learn.microsoft.com/en-us/troubleshoot/sql/ssms/error-use-ssms-update-row-table)). SqlStudio should hold edits locally, show the exact script, apply it in one transaction, and roll back unless every statement changes exactly one row. Tables without a usable key should open read-only.

### LocalDB covers most tests, with one trap

SQL Server 2025 LocalDB is the natural default test server, at about 65 MB. Use **cumulative update 3 or later**, because the original release crashes on vector and regular-expression features ([ErikEJ](https://erikej.github.io/sqlserver/localdb/2026/03/13/localdb-sqlserver-2025.html)). It needs administrator rights once, and it was not found on your machine. LocalDB cannot exercise TCP, certificates or Strict encryption, so those need Express or Developer edition.

Compare lexer output with ScriptDom and table scripts with SMO as test-only tools. Treat startup and memory as release gates too: PlatypusDB's published method is a good model, and its installer grew from 5.4 to 20 MB within weeks ([benchmarks](https://github.com/platypus-labs/platypus-db/blob/HEAD/docs/dev/BENCHMARKS.md)).

## Recommendation: commit to Rust, conditional on the driver

| Layer | Choose | Fallback |
|---|---|---|
| Interface | GPUI 0.3 + gpui-kit 1.1, exact versions pinned | Avalonia with Native AOT |
| Results grid | Custom, single painted element | None; every stack needs this |
| Driver | `mssql-tds` pinned at 0.5.0, behind a narrow interface | ODBC Driver 18, or a .NET engine with SqlClient |
| Language tools | Own lexer, splitter, scope builder and formatter | ScriptDom compiled to a native library (untested) |
| Metadata and scripting | Catalog queries and own scripter | SMO in an optional helper |
| DACPAC and schema compare | Optional SqlPackage download | Leave to SSMS |
| Plans | Own renderer, porting MIT-licensed logic | Save and open `.sqlplan` in another tool |
| Installer | [Velopack](https://docs.velopack.io/packaging/installer), per user, no admin rights (Rust support not yet checked) | Portable ZIP |

Keep the driver, result store, metadata cache and language tools free of any interface dependency. That way a failed bet on GPUI or on the driver costs one layer, not the product. Realistic targets are **under 100 MB on disk, under 300 ms to a usable window, and 60–100 MB idle**, all of which still have to survive adding a live driver and real data.

Settle the driver before building features on it. If it loses connections on cancel, use ODBC or a .NET engine. If live messages cannot be patched simply, the .NET driver is the alternative to test, though its immediate delivery was not confirmed either. If fetch speed turns out equal, Rust still stands on startup, memory and size. If GPUI shows Windows faults you cannot work around, move to Avalonia and keep the core.

## Open questions only running code or you can answer

| Question | Why it matters | Who or what settles it |
|---|---|---|
| Does `mssql-tds` connect, stream, cancel and recover against a real server? | The whole stack depends on it | Test against LocalDB and a TCP server |
| How late do PRINT and NOWAIT messages arrive? | Long scripts look frozen | Same test |
| Is Rust faster than SqlClient for large results? | Speed is the reason for the stack | Side-by-side benchmark |
| Does the grid scroll smoothly at 1M rows and 200 columns? | It is the most visible feature | Prototype on your machine |
| What is typing latency in a 50,000-line script? | Published figures conflict | Same prototype |
| Does it work over Remote Desktop or without a GPU? | GPUI requires Direct3D 11 and documents no software fallback | Test on a virtual machine |
| How fast does SSMS start on your machine? | Needed for any honest comparison | Install and time it |
| Which servers and sign-in methods do you use? | Azure SQL, Entra and old versions change the driver work | You |
| Which weekly features do you really use? | The tiers are inferred | You |
| Will it be public, and under what name and licence? | Affects naming, signing and reusable code | You |

## Risks, ranked by the damage they could do

| Risk | Likelihood | Consequence | Limit the damage by |
|---|---|---|---|
| Driver changes or faults | High | Broken upgrades, lost connections | Pinning the version, one adapter module, readiness to carry a patched copy |
| Loss of SMO makes scripting slow to finish | High | Missing or wrong CREATE scripts | Round-trip tests, comparison with SMO, explicit "not scripted" notes |
| Completion takes longer than planned | Medium | No advantage over SSMS | Prototyping it early; testing every case with broken SQL above and below |
| GPUI is pre-1.0 | Medium | Breaking changes and [open Windows bugs](https://github.com/zed-industries/gpui/issues) | Pinned versions, a thin wrapper, no interface code in the core |
| Speed fades as features arrive | Medium | The main selling point disappears | Startup, memory and size checks on every release |
| Competitors fill the gap first | Medium | Less reason for others to switch | Depth on SQL Server instead of many engines |
| Unsigned builds trigger Windows warnings | High if public | Users abandon the install | Code signing before any public release |
| Licence contamination | Low | Legal exposure | Copying nothing from GPL or unlicensed projects; not bundling [sp_WhoIsActive](https://github.com/amachanic/sp_whoisactive) (GPL-3.0) |

The interface choice now rests on measurements from your own machine. The driver choice rests on reading its code. Until that changes, SqlStudio is a well-supported bet, not a proven design.
