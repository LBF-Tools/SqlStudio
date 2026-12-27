# Competing SQL Server clients and the gap for a lightweight SSMS alternative (state: 22 Dec 2026)

**How sizes were obtained.** "Download" = release-asset size from the GitHub API or HTTP `Content-Length`, read 22 Dec 2026. "Unpacked" = sum of uncompressed sizes in the ZIP/VSIX central directory of that same asset. Nothing was installed or launched, so **no startup or memory figure here is my own measurement**; the few quoted ones are attributed. MiB = 1,048,576 bytes; "MB" is the publisher's own unit. Items marked *not verified* were not confirmed either way: they are not claims of absence.

## 1. What is the status of Azure Data Studio and the VS Code MSSQL extension?

### Takeaway
Azure Data Studio (ADS) is dead: support ended 28 Feb 2026 and the repo is archived. The VS Code MSSQL extension closed most developer-feature gaps during 2026 (plans, plan compare, live stats, profiler, backup, edit data, schema compare). The remaining weaknesses are footprint, reliability and speed complaints, no SQL Agent, no debugger, and living inside VS Code. It is the strongest free competitor.

### Cited Findings
**Azure Data Studio**
- "Retired as of February 28, 2026 and no longer receives updates or security fixes" — [Microsoft Learn](https://learn.microsoft.com/en-us/azure-data-studio/whats-happening-azure-data-studio). A Microsoft blog words it differently: retired 6 Feb 2025 (the announcement), support ended 28 Feb 2026 — [Azure SQL blog](https://devblogs.microsoft.com/azure-sql/azure-data-studio-is-retired-move-your-azure-sql-workflow-to-vs-code-in-10-minutes/)
- Repo archived, 7,666 stars, 2,608 issues still open, MIT licence. Final version 1.52.0: 141.6 MiB installer; ZIP 211.3 MiB, **679 MiB unpacked** — [GitHub release](https://github.com/microsoft/azuredatastudio/releases/tag/final)
- Microsoft sends SQL Server Agent and "full administration" users to SSMS, not VS Code — [Microsoft Learn](https://learn.microsoft.com/en-us/azure-data-studio/whats-happening-azure-data-studio)
- Users miss the *standalone app*: "I still miss having a dedicated app" (Dec 2026) — [HN](https://news.ycombinator.com/item?id=50834053). Another liked it but says "it became so bug infested they had to completely abandon it" — [HN](https://news.ycombinator.com/item?id=46471767)

**MSSQL extension: features (v1.48.1, 30 Nov 2026)**
- GA: connection dialog, Object Explorer, results pane, estimated and actual plan visualizer, table designer, schema designer, schema compare, view/edit data, DACPAC/BACPAC, create/rename/drop DB, backup/restore, object search, flat-file import, XEvents-based profiler, notebooks, formatter, Copilot. Preview: Query Performance Dashboard — [Microsoft Learn](https://learn.microsoft.com/en-us/sql/tools/visual-studio-code-extensions/mssql/mssql-extension-visual-studio-code)
- Pace: edit data GA in 1.41 (Mar 2026); backup, profiler and search GA in 1.42 (Apr); plan comparison and live query statistics in 1.47 (Oct); new results grid GA in 1.48 (Nov) — [Changelog](https://raw.githubusercontent.com/microsoft/vscode-mssql/main/extensions/mssql/CHANGELOG.md). **Stale-data flag:** articles saying the extension lacks these are out of date.

**MSSQL extension: gaps versus SSMS**
- No SQL Agent UI (see above).
- No debugger in the changelog; a "debug step by step" request (Feb 2026) is closed — [#21227](https://github.com/microsoft/vscode-mssql/issues/21227). One Oct 2026 reviewer claims a release "took away the ability to debug scripts"; I could not corroborate that — [Marketplace](https://marketplace.visualstudio.com/items?itemName=ms-mssql.mssql&ssr=false#review-details)
- Open requests: whole-database script generation "like SSMS" — [#23041](https://github.com/microsoft/vscode-mssql/issues/23041); editor colour by connected database — [#22870](https://github.com/microsoft/vscode-mssql/issues/22870); IntelliSense after `SELECT * FROM` suggests only dbo tables — [#21883](https://github.com/microsoft/vscode-mssql/issues/21883); false syntax error near `THROW` — [#22353](https://github.com/microsoft/vscode-mssql/issues/22353)

**Footprint**
- Win-x64 VSIX 127.5 MiB, **425 MiB unpacked** (1,626 files) — [release](https://github.com/microsoft/vscode-mssql/releases/tag/mssql-v1.48.1). VS Code itself: 249.7 MiB installer; ZIP 347.6 MiB, **966 MiB unpacked** — [VS Code download](https://code.visualstudio.com/sha/download?build=stable&os=win32-x64-archive). Combined, about 1.4 GiB.
- Backend = SqlToolsService (C#/.NET 10): win-x64 ZIP 88.1 MiB, 331 MiB unpacked, including `Microsoft.Data.Tools.Schema.Sql.dll` at 15 MiB and Azure price JSON files of 16 and 11 MiB — [sqltoolsservice release](https://github.com/microsoft/sqltoolsservice/releases/tag/6.0.20261214.1)

**Reception**
- 10.14 M installs but a **3.16/5 average from 221 ratings** (Marketplace API, 22 Dec 2026) — [Marketplace](https://marketplace.visualstudio.com/items?itemName=ms-mssql.mssql)
- Positive: "100% replaced SSMS for my daily usage" (May 2026); "works faster than SSMS" (Oct 2026). Negative: "So slow! Caused editor to stall badly" (1.48.0, Nov 2026); "always seem to take FOREVER to load" (Nov 2026); "intellisense is a bit unreliable" (Jun 2026); setup needs "too many steps" for people who just want to query (Jun 2026) — [Marketplace reviews](https://marketplace.visualstudio.com/items?itemName=ms-mssql.mssql&ssr=false#review-details)
- Open bug: about 60 s before Explorer views load (Oct 2026, untriaged) — [#23134](https://github.com/microsoft/vscode-mssql/issues/23134)

### Inferences
- ADS's retirement left a vacancy for a *dedicated, standalone* SQL app. Microsoft's answer is an extension inside a ~1.4 GiB stack.
- A new client cannot win on feature count against MSSQL + VS Code. It can win on time-to-first-query, reliability, IntelliSense correctness and keyboard parity with SSMS.
- SqlToolsService is a tempting backend but would add ~330 MiB unpacked and a second process. Borrow ideas or individual libraries, not the whole service.

### Gaps
- No independent startup/memory benchmark of VS Code + MSSQL or SSMS 22 found.

## 2. How do the main clients compare?

### Takeaway
No established product combines small, native, free and deep on SQL Server. Small tools (HeidiSQL, DBX, TablePlus) are shallow on SQL Server. Deep tools (DataGrip, dbForge, DBeaver PRO) are heavy and/or paid. Windows/Entra authentication and execution plans are repeatedly the paywalled or missing pieces.

### Cited Findings

**Size, technology, price**

| Tool (version) | Technology | Download | Unpacked | Price / licence |
|---|---|---|---|---|
| [HeidiSQL 12.23](https://github.com/HeidiSQL/HeidiSQL/releases/tag/v12.23) | Delphi / FreePascal, native | 17.4 MiB setup; 29.1 ZIP | 81 MiB | Free, GPL-2.0 |
| [DBX 0.6.84](https://github.com/t8y2/dbx/releases) | Rust + Tauri 2 (WebView2) | 35.4 MiB setup | 91 MiB (one exe) | Free, Apache-2.0 |
| [LINQPad 9.12](https://www.linqpad.net/Purchase.aspx) | .NET | 48.9 MiB setup | 58 MiB, .NET runtime apparently not included | Free; Pro $65; Developer $99; Premium $125 promo |
| [DBeaver CE 26.3.1](https://github.com/dbeaver/dbeaver/releases/tag/26.3.1) | Java/Eclipse, bundled JRE | 114.3 MiB | 210 MiB | CE free, Apache-2.0; PRO paid |
| [TablePlus 27.5](https://tableplus.com/pricing) | Closed source, marketed as native | 119.8 MiB | not measured | $99 one-time per device; free tier: 2 tabs, 2 windows |
| [Navicat for SQL Server 17.3](https://download3.navicat.com/download/navicat17_sqlserver_en_x64.exe) | Closed source, native per [reviewer](https://kerteszmihaly.com/sql-server/best-ssms-alternatives) | 122.8 MiB | not measured | "Starts at $23/month" ([third party](https://mako.ai/guides/mssql-gui-client)) |
| [DbGate 7.4](https://github.com/dbgate/dbgate/releases/tag/v7.4.0) | Electron/JavaScript | 144.2 MiB | 564 MiB | Community GPL-3.0; [Premium](https://dbgate.io/pricing) $120/yr |
| [dbForge Studio 2026](https://www.devart.com/dbforge/sql/studio/download.html) | Closed source, Windows | 145.97 MB (vendor page) | not measured | [Express free; $249.95 / $399.95 / $549.95](https://www.devart.com/dbforge/sql/studio/editions.html) |
| [Beekeeper Studio 6.3.6](https://github.com/beekeeper-studio/beekeeper-studio/releases/tag/v6.3.6) | Electron/TypeScript | 269.3 MiB | not measured | [Community free; paid $9–18/mo billed yearly](https://www.beekeeperstudio.io/pricing) |
| [DataGrip 2026.3.2](https://www.jetbrains.com/datagrip/) | JVM + bundled runtime and CEF | **1,022.7 MiB** | **3,441 MiB** | [Free non-commercial](https://blog.jetbrains.com/datagrip/2025/10/01/datagrip-is-now-free-for-non-commercial-use/); about [$99 first year, individual](https://www.capterra.ca/software/1021524/datagrip) (third party) |
| [Jam SQL Studio](https://jamsql.com/) | Electron | not found | n/a | Free non-commercial; Pro $99/yr |

**SQL Server depth**

| Tool | Auth | Plans | Other SQL Server notes |
|---|---|---|---|
| HeidiSQL | Windows/Entra *not verified* | *not verified* | `GO` request [closed](https://github.com/HeidiSQL/HeidiSQL/issues/85); trigger editor still [not MSSQL-compatible](https://github.com/HeidiSQL/HeidiSQL/issues/42) (open since 2017); non-dbo FK creation [broken](https://github.com/HeidiSQL/HeidiSQL/issues/2467) (2026) |
| DBX | [No Entra](https://github.com/t8y2/dbx/issues/8913) (open, Sep 2026); Windows auth request [closed](https://github.com/t8y2/dbx/issues/1058); [LocalDB fails](https://github.com/t8y2/dbx/issues/14094) | [Visual explain](https://github.com/t8y2/dbx), SQL Server coverage *not verified* | [Backup/restore missing](https://github.com/t8y2/dbx/issues/3930) |
| DBeaver | [Entra and Kerberos PRO only](https://dbeaver.com/docs/dbeaver/Database-driver-Microsoft-SQL-Server/); [NTLM regression](https://github.com/dbeaver/dbeaver/issues/36172) open | [SQL Server plans PRO only](https://dbeaver.com/docs/dbeaver/Query-Execution-Plan/) | Agent jobs listed; [`CREATE OR ALTER` issue](https://github.com/dbeaver/dbeaver/issues/38738) open |
| Beekeeper | [Kerberos/Windows and Entra not in Community](https://www.beekeeperstudio.io/pricing); [NTLM with typed credentials in all](https://docs.beekeeperstudio.io/user_guide/connecting/sql-server/) | not mentioned in docs | [Long procedures truncated in editor](https://github.com/beekeeper-studio/beekeeper-studio/issues/2467) (open since 2024) |
| DbGate | [Windows-auth bug](https://github.com/dbgate/dbgate/issues/620) open since 2023; [request](https://github.com/dbgate/dbgate/issues/1440) closed 2026 | not on [comparison page](https://dbgate.io/compare) | [Large numerics rendered incorrectly](https://github.com/dbgate/dbgate/issues/1166) (open) |
| TablePlus | *not verified* | *not verified* | Until 27.3 (Oct 2026) [only the first result set was shown](https://github.com/TablePlus/TablePlus-Windows/issues/745) for SQL Server; a user cited it as a reason not to buy |
| DataGrip | [needs TCP/IP and SQL Browser enabled](https://blog.jetbrains.com/datagrip/2021/08/19/transition-from-ssms-to-datagrip-10-tips/) (2021) | [Actual plan implemented Oct 2019](https://youtrack.jetbrains.com/issue/DBE-5598) | [No T-SQL debugger or admin](https://mako.ai/guides/mssql-gui-client) (third party) |
| dbForge | *not verified* | not on edition page | [T-SQL debugger and profiler from Standard up; completion in all; compare from Professional](https://www.devart.com/dbforge/sql/studio/editions.html) |
| Navicat | *not verified* | [Visual Explain](https://www.navicat.com/en/products/navicat-for-sqlserver) | [No T-SQL debugger](https://mako.ai/guides/mssql-gui-client) (third party) |
| LINQPad | *not verified* | not on purchase page | [SQL autocompletion from Pro; grid editing and cross-database SQL Server from Developer](https://www.linqpad.net/Purchase.aspx). A C#/LINQ scratchpad, not an object manager |
| Jam SQL | [Entra device code](https://jamsql.com/) | [Graph and tree, compare](https://jamsql.com/) | Schema/data compare, `.bak` backup/restore, sessions |

**The only startup/memory measurements found** (by a competitor, PlatypusDB, but with a published method; Ryzen 7 9700X, Windows 11, 13 Nov 2026, five runs)
- PlatypusDB 0.6.1 (Tauri): 0.72 s warm start, 170 MB private memory. DBeaver CE 26.2.3: 5.2 s, 488 MB — [benchmarks](https://github.com/platypus-labs/platypus-db/blob/HEAD/docs/dev/BENCHMARKS.md)
- Of about 167 MB at rest, ~158 MB was WebView2 and only 10 MB the app. A 60-minute soak grew to ~500 MB. The installer grew from 5.4 to 20 MB in weeks and missed its own <150 MB memory target — [same source](https://github.com/platypus-labs/platypus-db/blob/HEAD/docs/dev/BENCHMARKS.md)

**Complaints**
- DBeaver: Windows Defender scanning many small files [delays launch](https://dbeaver.com/docs/dbeaver/Troubleshooting-Windows-Defender-issues/) (vendor docs); [out of memory on a large SQL Server script](https://github.com/dbeaver/dbeaver/issues/43412) (Dec 2026); ["T-SQL IntelliSense is weaker than SSMS or DataGrip"](https://mako.ai/guides/mssql-gui-client) (competitor's guide).
- DataGrip: ["Clunky and weird looking"](https://news.ycombinator.com/item?id=43023496) (HN, ex-ADS user, Feb 2025).
- dbForge: ["too slow, too many manual steps, too little support for current technologies"](https://support.devart.com/portal/en/community/topic/what-happend-to-dbforge-studio-for-sql-server) (vendor forum; quote seen via search summary only).

### Inferences
- **The gap:** a free, native, single-process Windows client with working Windows + Entra auth, `GO`/messages/multiple result sets, actual plans and good IntelliSense, under ~100 MB on disk and ~1 s start. I found no established tool meeting all of these.
- Tauri gives small downloads but a memory floor of roughly 150 MB from WebView2. A native UI (WPF, WinUI, Avalonia, Win32) is the route to a visibly lower floor, at the cost of building the editor and grid.
- Few files matter as well as total size: single-file or low-file-count packaging avoids Defender scan cost.

### Gaps
- Navicat's feature matrix, G2 and JetBrains' own price list could not be read. SQLCMD-mode support was not confirmed for any third-party client.
- TablePlus, Navicat, dbForge and Beekeeper installed sizes were not measured.

## 3. Are there open source projects trying to be a lightweight SSMS?

### Takeaway
Yes, and they multiplied in the second half of 2026, but every SQL Server-specific one found is weeks to months old, essentially single-author and has almost no users. Interest is proven; nobody has won. The most relevant one is already called **SQL Studio**.

### Cited Findings
Stars as returned by GitHub search, 22 Dec 2026.

| Project | Stack / licence | Maturity | Size | What it shows |
|---|---|---|---|---|
| [stescobedo92/SqlStudio](https://github.com/stescobedo92/SqlStudio) ("SQL Studio") | Rust GPU UI (WarpUI) + separate .NET 10 driver process. No licence detected | Created 18 Dec 2026; v1.0.0 on 20 Dec; 105 commits; 1 star | 55 MB ZIP, needs .NET 10 | Windows/SQL/Entra auth, `GO`, Ctrl+L/Ctrl+M plans, `.sqlplan` export, plan compare, grid edit, schema compare, activity monitor |
| [chaturangadev/DBManager](https://github.com/chaturangadev/DBManager) | C# / .NET 10 **WPF**, MIT | v1.0.0 on 13 Dec 2026; 2 commits; 0 stars | **67.9 MB** single exe, or **4.9 MB** with shared .NET 10 | Closest to the brief: `GO`, messages, several grids, backup/restore, table designer, edit rows. No graphical plan viewer, no Agent, no Entra listed |
| [1albion1/caracal](https://github.com/1albion1/caracal) | Tauri 2 + React + `tiberius`, MIT | v0.9.0, last release Aug 2026; 15 commits; 0 stars | 4.4 MB installer | Entra browser sign-in, actual-plan heat map. README admits **no `GO` support**, only first result set per batch, TCP only (no LocalDB) |
| [sabahettin/SQL-UI](https://github.com/sabahettin/SQL-UI) | C# WPF, AvalonEdit, ClosedXML, no licence detected | 1 commit, Sep 2026; 1 star | README: ~22 MB framework-dependent, ~187 MB self-contained | Estimated plans only |
| [FaridMursudov/SqlStudio-releases](https://github.com/FaridMursudov/SqlStudio-releases) ("SQL Studio") | Closed source (installer-only repo), Windows, SQL Server only | v1.6.1, 16 Dec 2026; 5 stars | 75.4 MB | Diagrams, object compare, unsigned installer triggers SmartScreen |

Broader open source clients that include SQL Server:
- [DBX](https://github.com/t8y2/dbx): 34,268 stars since 29 Apr 2026, 2,278 open issues, 100+ engines, Apache-2.0. Proof of demand for "tiny download", and of breadth over depth.
- [PlatypusDB](https://github.com/platypus-labs/platypus-db): 31 stars, AGPL-3.0, 2,765 commits, 20 MB. Best public performance methodology found.
- [frectonz/sql-studio](https://github.com/frectonz/sql-studio): 3,697 stars, MIT, Rust. Single command that serves a browser UI; an explorer, not an SSMS replacement.

### Inferences
- **Borrow:** DBManager's two-package approach (tiny framework-dependent exe plus self-contained exe), engine isolated from UI, conflict-safe grid edits; stescobedo92's SSMS shortcuts, `.sqlplan` export, "Production" guard and closing the session if plan mode cannot be reset; PlatypusDB's scripted startup/memory benchmark as a release gate; Caracal's Credential Manager/DPAPI storage.
- **Avoid:** `tiberius` as the driver if LocalDB, named pipes and full auth matter (Caracal lists TCP-only as a limitation; stescobedo92 pairs a Rust UI with a .NET driver process instead). Microsoft.Data.SqlClient is the safer choice for compatibility.
- **Avoid:** hard row caps presented as normal (1,000 rows per set in stescobedo92, 100,000 in DBManager); stream and virtualize instead.
- **Avoid:** multi-engine breadth early. Auth, `GO` and multi-result bugs recur in every multi-engine tool above.
- SQL-UI's 187 MB versus DBManager's 67.9 MB, both self-contained .NET 10 WPF, suggests packaging choices (compression, dependencies) swing size nearly 3x. The cause was not verified.
- Copy no code from the two unlicensed repos: without a licence, default copyright applies.

### Gaps
- None of these apps was run; features are README claims. No post-mortem of a failed "light SSMS" project was found.

## 4. What keeps developers on SSMS although they dislike it?

### Takeaway
Execution plans, a deep and filterable Object Explorer, fast ad-hoc querying across many windows, SQL Agent/admin access, and add-ins such as SQL Prompt. The dislikes are size, installer, slowness and regressions.

### Cited Findings
**Reasons to stay**
- Plans: "Ctrl-L for the query plan is everyone's bread and butter" — [Prodata, 2024](https://prodata.ie/2024/06/02/why-ssms-is-still-king-over-ads-and-fabric-explorer/)
- Same source: schema/name filters cope with projects of 1–10k objects where ADS "just crash[ed]"; multi-select on object details; dragging the Columns node inserts all columns; multiple windows across screens; editor-only font zoom; quiet messages with `SET NOCOUNT ON`; no pressure to save throwaway queries — [Prodata, 2024](https://prodata.ie/2024/06/02/why-ssms-is-still-king-over-ads-and-fabric-explorer/)
- SQL Agent and general administration remain officially SSMS-only — [Microsoft Learn](https://learn.microsoft.com/en-us/azure-data-studio/whats-happening-azure-data-studio)
- "Enough for basic SQL Server querying… for additional tasks, you'll need to go back to native SSMS" (Nov 2026) — [MSSQL extension reviews](https://marketplace.visualstudio.com/items?itemName=ms-mssql.mssql&ssr=false#review-details)
- Ecosystem: Redgate IntelliSense praised; SSMS plus Redgate utilities called "the one ring of database management" — [Ozar comments, Feb 2026](https://www.brentozar.com/archive/2026/02/i-just-dont-understand-why-you-dont-update-ssms/), [HN, 2025](https://news.ycombinator.com/item?id=43810485)

**Reasons to leave**
- "With VS Installer, the package is now 2 GB"; "absolutely horrible to install or update in an airgapped environment"; "Local admin really the only reason [we stay on old versions]"; "it pauses and blocks output a lot" — [Ozar comments](https://www.brentozar.com/archive/2026/02/i-just-dont-understand-why-you-dont-update-ssms/)
- Microsoft: minimum 4 GB disk, "typical installations require 20 GB to 50 GB of free space", 16 GB RAM recommended, admin rights required to install *or update* — [System requirements](https://learn.microsoft.com/en-us/ssms/system-requirements). The 20–50 GB text is free space, not SSMS's installed size.
- Mixed performance: some report SSMS 22 slower than 20/21 in Object Explorer; 22.5 improved startup — [SQLFingers, Apr 2026](https://www.sqlfingers.com/2026/04/ssms-22-whats-different-whats-worth-it.html), [release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)
- Removed debugger: "a huge slap in the face" (2026 comment) — [Ozar comments](https://www.brentozar.com/archive/2026/02/i-just-dont-understand-why-you-dont-update-ssms/). A volunteer moderator called it the most-voted feedback item in 2023, but added he spent more time getting it to work than he gained — [Microsoft Q&A](https://learn.microsoft.com/en-us/answers/questions/1276699/can-we-get-the-t-sql-debugger-back)

### Inferences
- Must-have for v1: F5/Ctrl+E on selection, Ctrl+L/Ctrl+M, `GO`, PRINT/messages with clickable error lines, stacked result grids, schema-filtered Object Explorer, script-as, Windows and Entra auth, unsaved-tab recovery.
- Per-user install with no admin rights is a real differentiator, not a detail: it is a stated reason people are stuck on old versions.
- Actual-plan viewing is the feature most likely to decide whether someone can stop opening SSMS. `.sqlplan` export/open gives a fallback from day one.
- Defer the debugger, Agent, SSIS/SSAS and replication: users can keep SSMS for these. Demand for a debugger is vocal, but it is costly.

### Gaps
- Reddit blocked access and search returned no threads, so r/SQLServer and r/dotnet opinion is **not** represented. Evidence is comments and reviews, not a survey.

## 5. Is the name "SqlStudio" / "SQL Studio" already used?

### Takeaway
Yes, heavily, including at least three live clients for Microsoft SQL Server named exactly "SQL Studio". Fine as a working title; not viable for release without a rename.

### Cited Findings
- **SQL Studio** (macOS, codeBuilder): SQL Server and Azure SQL client, $14.99 — [App Store](https://apps.apple.com/app/id597182608)
- **SQL Studio** (stescobedo92/SqlStudio): SQL Server desktop client, v1.0.0 on 20 Dec 2026 — [GitHub](https://github.com/stescobedo92/SqlStudio)
- **SQL Studio** (FaridMursudov): Windows SQL Server client shipping `SqlStudio-Setup.exe` — [GitHub](https://github.com/FaridMursudov/SqlStudio-releases)
- **SQL Studio** (frectonz): 3.7k stars, supports SQL Server, ships `sql-studio.exe` — [GitHub](https://github.com/frectonz/sql-studio)
- **NTXM SQL Studio**: free proprietary Windows tool — [AlternativeTo](https://alternativeto.net/software/ntxm-sql-studio/about/), [vendor](https://ntxm.org/products/techxcelerate/sql-studio/)
- **EMS SQL Management Studio for SQL Server** — [EMS](https://www.sqlmanager.net/products/mssql/studio)
- **SQL Database Studio** (Jan Prochazka): SQL Server client — [Wikipedia](https://www.wikipedia.org/wiki/SQL_Database_Studio)
- **Gulla.Episerver.SqlStudio**: Optimizely CMS add-on — [GitHub](https://github.com/tomahg/Gulla.Episerver.SqlStudio)
- Near names: **SQLPro Studio** — [SourceForge](https://sourceforge.net/app/sqlpro-studio/mac/); **Jam SQL Studio** — [site](https://jamsql.com/)
- GitHub search returns 188 repositories for `sqlstudio in:name`, many of them student projects — [GitHub search](https://github.com/search?q=sqlstudio+in%3Aname&type=repositories)
- `winget search "sql studio"` returned nothing on 22 Dec 2026, so the winget name is free (local query of the [winget source](https://github.com/microsoft/winget-pkgs)).

### Inferences
- The name is descriptive, hard to find in search and close to Microsoft's "SQL Server Management Studio". Keep it as a codename and keep it out of namespaces, settings paths and file associations that are costly to change.

### Gaps
- No trademark register (USPTO, EUIPO) was checked; this is not legal clearance.
