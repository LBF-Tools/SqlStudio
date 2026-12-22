# SSMS as of December 2026: footprint, pain points, feature inventory, developer usage

Compiled 2026-12-22. Evidence labels used below:
- **[calc]** = computed for this note from Microsoft's own SSMS 22.13.2 installer catalog. Not a published figure; method given in section 1.
- **[snippet]** = seen only in a search-engine summary of the page. Microsoft's Developer Community pages are script-rendered and could not be opened directly, so treat vote counts as approximate and undated.
- **[old]** = source predates SSMS 21 (May 2025) and may be outdated.

## 1. Version, requirements, size, architecture, and what accounts for the disk size

### Takeaway
The latest release is SSMS 22.13.2 (16 Dec 2026), a 64-bit app on the Visual Studio 2026 (18.x) shell that needs .NET Framework 4.8. A minimal core install is about 1.7-1.9 GB, and a full install measured 3.67 GB plus a 1.08 GB cache. Only about 14% of the core payload is SQL Server-specific code; the rest is Visual Studio shell, .NET runtimes, Roslyn, Team Explorer and debugger components.

### Cited Findings

**Versions and cadence**
- Latest is 22.13.2, released 16 Dec 2026, updated to Visual Studio 18.13.2 — [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)
- SSMS 21.0.0 GA was 19 May 2025, on Visual Studio 2022 (17.14), and was the first 64-bit release. It introduced the Visual Studio Installer, Git, dark theme (selected windows), the modern connection dialog, integrated terminal and Copilot (preview). The last SSMS 21 release is 21.6.17 (14 Oct 2025) — [SSMS 21 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-21)
- SSMS 22.0.0 GA was 11 Nov 2025, on Visual Studio 18.0. It added initial Arm64 support, a JSON viewer, results-grid zoom, plan in a new tab and new themes — [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)
- 22.x milestones, all from the [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22):

| Version | Date | Developer-relevant change |
|---|---|---|
| 22.4.1 | 18 Mar 2026 | Group Object Explorer by schema; save grid as Excel/JSON/Markdown/XML; Database DevOps workload (preview); "improved startup time" |
| 22.6.0 | 12 May 2026 | Column data type shown in grid tooltip |
| 22.7.0 | 9 Jun 2026 | T-SQL formatter (preview); schema compare (preview) |
| 22.7.1 | 16 Jun 2026 | Fixed large scripts causing excessive editor memory use and hangs |
| 22.9.0 | 11 Aug 2026 | Connection import/export |
| 22.10.2 | 28 Sep 2026 | GA: formatter, schema compare, Database DevOps, Copilot agent mode; option to keep actual plans on by default; "include headers" checkbox on save |
| 22.11.0 | 13 Oct 2026 | Faster modern connection dialog startup |
| 22.12.1 | 17 Nov 2026 | Hot Exit (preview: auto-save and reopen unsaved tabs); redesigned Generate Scripts (preview) with object search; local containers (preview) |
| 22.13.0 | 8 Dec 2026 | Hot Exit restores connection context; faster Object Explorer context menus and database expansion; SqlClient 6.1.8, SMO 181.48.0 |

- Microsoft counted 23 SSMS releases (including previews) in calendar 2025 — [SSMS roadmap](https://learn.microsoft.com/en-us/ssms/roadmap)
- Final builds of older lines: 20.2.1 (8 Apr 2025), 19.3 (10 Jan 2024), 18.12.1 (21 Jun 2022). Microsoft states only the latest release is supported — [Release history](https://learn.microsoft.com/en-us/ssms/release-history)

**Official requirements (SSMS 22)**
- Disk: "Minimum of 4 GB up to 50 GB of available space, depending on the features installed. Typical installations require 20 GB to 50 GB of free space." RAM: 4 GB minimum, 16 GB recommended. Quad-core or better recommended — [System requirements](https://learn.microsoft.com/en-us/ssms/system-requirements)
- Needs .NET Framework 4.7.2+ to install and 4.8 to run. Administrator rights are required to install or update — [System requirements](https://learn.microsoft.com/en-us/ssms/system-requirements)
- Listed OSes: Windows 11 (including Arm64), Windows Server 2019/2022/2025; supports SQL Server 2014 and later. Contradiction: Microsoft's own FAQ says "Windows 10 or later" and a 1280x800 display, versus 1366x768 on the requirements page — [System requirements](https://learn.microsoft.com/en-us/ssms/system-requirements); contradicted by [FAQ](https://learn.microsoft.com/en-us/ssms/faq)
- Arm64 gaps: no SSAS or SSIS, replication "Distributor Properties" throws, Profiler and Database Tuning Advisor run as 32-bit apps — [Known issues](https://learn.microsoft.com/en-us/ssms/known-issues), [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)

**Workloads and components**
- Only the core editor is required (Query Editor, Object Explorer, management, troubleshooting, HA/DR config), plus the VC++ redistributable and ODBC/OLE DB drivers. Other workloads: AI Assistance (GitHub Copilot), Business Intelligence (AS/IS/RS), Code tools (Git, Query Hint tool, offline help), Database DevOps (SQL projects), Hybrid and Migration — [Workload and component IDs](https://learn.microsoft.com/en-us/ssms/install/workload-component-ids)

**Measured size**

| Item (22.12.1, x64, English) | On disk | Download |
|---|---|---|
| Core SSMS | 1,674 MB | 704 MB |
| Database DevOps | +1,161 MB | 420 MB |
| AI Assistance | +881 MB | 424 MB |
| Business Intelligence | +341 MB | 102 MB |
| Code tools | +104 MB | 49 MB |
| Hybrid and Migration | +43 MB | 12 MB |
| Core + all five | 4,077 MB | 1,657 MB |

Source: third-party estimate summed from the installer catalog — [Fastero](https://fastero.com/blog/ssms). It excludes prerequisites installed only when missing: WebView2 (1,024 MB), .NET Framework 4.8 (362 MB), VC++ and drivers.
- An actual full install of SSMS 22 Preview 3 measured 3.67 GB plus 1.08 GB of download cache — [VladDBA, Oct 2025](https://vladdba.com/2025/10/16/sql-server-management-studio-22-preview-3-first-impressions/)
- A reader reported offline installs growing to about 2 GB from about 500 MB previously — [comment on Brent Ozar's post, Feb 2026](https://www.brentozar.com/?p=357340)

**What the core is made of [calc]**

Method: downloaded the live SSMS 22.13.2 channel manifest and its catalog (21,159 packages), walked *required* dependencies of `Microsoft.VisualStudio.Product.Ssms` for x64/en-US, and summed declared `installSizes`. Source data: [SSMS 22 channel manifest](https://aka.ms/ssms/22/release/channel). Grouping is by package-name pattern, so categories are approximate.

| Group (core, required only) | Installed | Download | Share |
|---|---|---|---|
| Other Visual Studio shell (editor, UI, project system, NuGet, identity...) | 586 MB | 255 MB | 31% |
| .NET 8 and .NET 10 runtimes (both, base + WindowsDesktop) | 387 MB | 162 MB | 21% |
| Roslyn C#/VB language services | 297 MB | 108 MB | 16% |
| **SQL Server-specific (`Microsoft.SqlServer.*`)** | **259 MB** | **61 MB** | **14%** |
| Team Explorer / Git | 178 MB | 54 MB | 9% |
| Debugger and diagnostics | 174 MB | 79 MB | 9% |
| **Total excluding OS prerequisites** | **1,882 MB** | **719 MB** | 100% |

- The total is about 12% above Fastero's 1,674 MB, probably because this walk counts some x86 and x64 variants that a real install would not both lay down. Trust the proportions more than the absolute number.
- Dependency chains found: Roslyn arrives via the *managed debugger* package group; Team Explorer arrives via the core editor package group; .NET 8 arrives via the minimal shell. None is reached through a SQL feature.
- Largest SQL-specific packages: `SSMS.Externals` 141 MB, `PerfTools` 27 MB, `DacFx` 27 MB, `Externals.Targeted` 26 MB, `RS.Shared` 16 MB, **SMO only 7.7 MB**.
- AI workload: GitHub Copilot 411 MB, SSMS agent 248 MB, Copilot CLI 170 MB.

**Architecture**
- Microsoft describes SSMS as "a Visual Studio-based solution", 64-bit, updated to Visual Studio 2026, not requiring a Visual Studio install — [FAQ](https://learn.microsoft.com/en-us/ssms/faq)
- Third-party extensions "are not supported"; not blocked, but related feedback is closed without investigation — [FAQ](https://learn.microsoft.com/en-us/ssms/faq)

### Inferences
- The user's "+2 GB with least required packages" claim is consistent with these numbers (about 1.7-1.9 GB core plus any missing prerequisites and cache).
- Footprint is a platform choice, not a feature cost. The SQL-specific libraries that matter to developers (SMO, DacFx, SqlClient) total tens of MB, so a purpose-built app at roughly 5-10% of SSMS's size looks feasible.
- The "20-50 GB typical" wording looks inherited from Visual Studio's page; it is far above every measured SSMS figure. Do not quote it as SSMS's real size.
- Shipping two .NET runtimes costs more disk (387 MB) than all SQL-specific code. Runtime choice (AOT, trimming, framework-dependent) will drive the replacement's size.

### Gaps
- No official Microsoft statement of actual installed size was found, and SSMS was not found in its default folders on this machine, so nothing was measured on disk.
- No measured on-disk size for SSMS 20 or 19 from a reliable source.

## 2. What users complain about

### Takeaway
The recurring complaints are slow startup and slow Object Explorer, higher memory use since 21, weak IntelliSense, lost unsaved tabs, incomplete dark theme, admin-only and complex installation, and noisy defaults. Hard numbers are scarce: startup of about 9-11 s on a high-end PC, and one user report of 2 GB versus 600 MB of RAM.

### Cited Findings

**Startup (one blogger, same PC: Ryzen 9 5950X, 128 GB RAM, NVMe; icon click to connection dialog)**
- SSMS 21 Preview 1: 11 s, "2 seconds slower than SSMS 19 and SSMS 20" (implies about 9 s for those) — [VladDBA, Nov 2024](https://vladdba.com/2024/11/14/sql-server-management-studio-21-preview-1-first-impressions/)
- SSMS 22 Preview 3: 8.6 s — [VladDBA, Oct 2025](https://vladdba.com/2025/10/16/sql-server-management-studio-22-preview-3-first-impressions/)
- Microsoft lists startup improvements in 22.4.1, and connection-dialog startup improvements in 22.3.0 and 22.11.0, without numbers — [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)

**General speed and Object Explorer**
- "Performance regression: Object Explorer takes ~60 s to expand table nodes in large databases", fixed in 21.3.6 — [SSMS 21 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-21)
- "Overall, SSMS 21 performance is poor": reporter says slower than SSMS 20 in initial load, enumerating objects and opening right-click menus; 21.4.8 was "getting better" but still somewhat slow [snippet] — [Developer Community](https://developercommunity.visualstudio.com/t/Overall-SSMS-21-performance-is-poor/10919276?sort=recent)
- An April 2026 review says multiple users find SSMS 22 slower than 20 or 21, especially Object Explorer expansion, though feedback is mixed — [sqlfingers](https://www.sqlfingers.com/2026/04/ssms-22-whats-different-whats-worth-it.html)
- Object Explorer context menus and node expansion were still being sped up in 22.13.0 (Dec 2026) — [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)
- "Edit Top 200 Rows" reported to hang in v21 [snippet] — [Developer Community](https://developercommunity.microsoft.com/t/Edit-Top-200-Rows-in-SSMS-v21-just-cau/10974442)

**Memory and stability**
- One user reports a single instance using 2 GB of RAM versus about 600 MB for SSMS 20 on the same machine [snippet] — [Developer Community](https://developercommunity.microsoft.com/t/11066658)
- A report titled "SSMS query editor leaks memory and spikes CPU when idle, causing crashes" exists; contents not read [snippet] — [Developer Community](https://developercommunity.microsoft.com/t/11115657)
- "SSMS 22.3 crashes from Object Explorer": 60 votes, closed as other product [snippet] — [Developer Community](https://developercommunity.visualstudio.com/SSMS). Separately, 22.3 crashed with Redgate SQL Prompt and SQL Search, since resolved — [sqlfingers](https://www.sqlfingers.com/2026/04/ssms-22-whats-different-whats-worth-it.html)

**IntelliSense**
- Brent Ozar: T-SQL completion has long been weak, and does not even suggest foreign-key relationships for joins — [Brent Ozar, Feb 2026](https://www.brentozar.com/?p=357340)
- Stops working for non-dbo objects in 21 unless fully qualified [snippet] — [Developer Community](https://developercommunity.visualstudio.com/t/Intellisense-stops-working-in-SSMS-21/10964593?sort=recent)
- 22.12.1 resets "Enable IntelliSense" to false at startup [snippet] — [Developer Community](https://developercommunity.visualstudio.com/t/11191479)
- Microsoft names IntelliSense and the connection dialog as key areas "we're actively looking to improve" — [Roadmap, Nov 2026](https://learn.microsoft.com/en-us/ssms/roadmap)

**Lost tabs**
- AutoRecover's reopen prompt is tied to crashes; after other unplanned shutdowns users must dig files out of the Backup Files folder [snippet] — [Greg Low, Sep 2025](https://blog.greglow.com/2025/09/18/ssms-tips-and-tricks-7-3-configure-autorecover-time-and-recover-unsaved-queries/)
- Proper restore (Hot Exit) only arrived in Nov 2026 and is still preview — [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)

**Dark theme**
- Microsoft's FAQ confirms not every window supports it; initial support covers Object Explorer, Query Editor, Results and Template Explorer — [FAQ](https://learn.microsoft.com/en-us/ssms/faq)
- Table and view designers still show white backgrounds in 22 [snippet] — [Developer Community](https://developercommunity.visualstudio.com/t/Dark-Mode-in-SQL-Server-Management-Studi/11069997?space=8&q=dark+mode+system)

**Installer and updates**
- Readers cite lack of local admin rights, slow corporate approvals, larger offline installs and harder remote installs as reasons not to upgrade — [comments, Brent Ozar, Feb 2026](https://www.brentozar.com/?p=357340)
- Open requests/complaints: "Provide self-contained offline installer" and "offline installer procedure ... is needlessly complex" [snippet] — [item 1](https://developercommunity.visualstudio.com/t/SQL-Server-Management-Studio:-Provide-se/11189954?sort=newest), [item 2](https://developercommunity.visualstudio.com/t/The-offline-installer-procedure-for-SSMS/11051798?sort=active)

**Defaults**
- "Improve SSMS default settings": 52 votes, asking for line numbers on, pinned tabs in a separate row, and the slow open-transaction check on close turned off [snippet] — [Developer Community](https://developercommunity.microsoft.com/t/Improve-SSMS-default-settings/10881703)
- A DBA's own changes: line numbers on, open Object Explorer plus a query at startup, login/server removed from tab titles, line-ending check off, open-transaction check off, "copy blank line when nothing selected" off, unlimited XML, retain CR/LF on copy, larger text column limit, Select Top 10 — [VladDBA, Nov 2025](https://vladdba.com/2025/11/16/my-sql-server-management-studio-22-configuration/)
- Encryption defaults cause certificate-trust failures on older or on-prem servers — [sqlfingers](https://www.sqlfingers.com/2026/04/ssms-22-whats-different-whats-worth-it.html), [comments, Brent Ozar](https://www.brentozar.com/?p=357340)

**Vote counts**

| Request | Votes | Date / status |
|---|---|---|
| Restore the T-SQL debugger | 2,041 | May 2022 [old] |
| Dark theme | 1,958 | May 2022 [old]; since partly delivered |
| Shortcut to run the statement under the cursor | 589 | May 2022 [old] |
| Improve default settings | 52 | [snippet] |
| Publish extensions to Marketplace | 32 | [snippet] |
| Bring back Blue theme | 12 | [snippet] |

First three from [Brent Ozar's top-10 list of feedback.azure.com](https://www.brentozar.com/archive/2022/05/the-top-feature-requests-for-sql-server/); the rest from [defaults](https://developercommunity.microsoft.com/t/Improve-SSMS-default-settings/10881703), [extensions](https://developercommunity.microsoft.com/t/Extensions-for-SSMS-on-https:marketpla/10948654), [Blue theme](https://developercommunity.visualstudio.com/t/Once-more-we-ask-for-the-Blue-Theme-bac/11027127).

### Inferences
- Vote counts on the new Developer Community site (tens) are not comparable with the old feedback site (thousands); the site changed and counts restarted.
- Most durable differentiators for a replacement: cold start under about 1 s (versus 8-11 s), Object Explorer that never blocks the UI, tab restore on by default, no-admin/portable install, FK-aware join completion.

### Gaps
- No controlled benchmark of SSMS 22.4+ startup, Object Explorer expansion or memory was found. A benchmark on the target machine is needed before publishing "x times faster" claims.
- No usable Reddit or Hacker News threads surfaced in search, so sentiment here comes from blogs, blog comments and Developer Community.

## 3. Complete feature inventory

### Takeaway
SSMS spans seven areas: connect, browse, edit/run, results, performance, design/scripting/data movement, and server administration. Microsoft closed several long-standing developer gaps during 2026 (formatter, schema compare, JSON/Excel export, tab restore), so those are now baseline rather than differentiators. The T-SQL debugger is still absent.

### Cited Findings
Unless noted, sourced from [Components and features](https://learn.microsoft.com/en-us/ssms/components-features), [Keyboard shortcuts](https://learn.microsoft.com/en-us/ssms/sql-server-management-studio-keyboard-shortcuts), [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22) and the [SSMS documentation index](https://learn.microsoft.com/en-us/ssms/).

| Area | Features present in SSMS 22 |
|---|---|
| Connect | Modern and classic dialogs; recent/favourite connections; connection-string paste; import/export; Azure/Fabric browse; Windows, SQL and Entra auth; encryption/trust-certificate options; custom connection name |
| Registered Servers / CMS | Server groups, Central Management Server, one query against many servers ([doc](https://learn.microsoft.com/en-us/ssms/register-servers/execute-statements-against-multiple-servers-simultane)) |
| Object Explorer | Full object tree, filter by name/schema, group by schema (22.4.1), Object Explorer Details with multi-select scripting (F7), rename, dependencies, custom reports |
| Query editor | Tabs, tab groups, split panes, map scrollbar, outlining, bookmarks, column selection, clipboard ring, regex find/replace, find in files, snippets/surround-with, templates with parameters (Ctrl+Shift+M), SQLCMD mode, formatter, rename tab, Git, terminal, Hot Exit (preview) |
| IntelliSense | Complete word, list members, parameter info, quick info, delimiter matching, error list ([doc](https://learn.microsoft.com/en-us/ssms/scripting/intellisense-sql-server-management-studio)) |
| Results | Grid (default), text, file (.rpt default); copy with/without headers; save as CSV/TXT/JSON/XML/Excel/Markdown; zoom; JSON and XML viewers; spatial tab; client statistics ([doc](https://learn.microsoft.com/en-us/ssms/quickstarts/work-with-query-results)) |
| Plans and tuning | Estimated, actual, live query statistics; plan in new tab; plan comparison ([doc](https://learn.microsoft.com/en-us/sql/relational-databases/performance/compare-execution-plans)); Query Store reports; Activity Monitor; Query Hint tool; Database Tuning Advisor |
| Tracing | SQL Server Profiler; XEvents sessions; XEvent Profiler |
| Visual design | Table designer, view/query designer, database diagrams (still maintained: 22.x fixed diagram editing and a relationship crash), Edit Top N Rows |
| Scripting | Script As CREATE/ALTER/DROP/SELECT/INSERT/etc.; Generate Scripts wizard (schema and/or data); redesigned version in preview |
| Data movement | Import/Export wizard (SSIS component), Import Flat File, DACPAC/BACPAC wizards |
| Database dev | SQL projects, schema compare, publish (Database DevOps workload) |
| Administration | Backup/restore, SQL Agent (jobs, alerts, operators, proxies), Maintenance Plans, Database Mail, server/database properties, logins/users/roles, Always Encrypted, data classification, error-log viewer, linked servers, replication, Always On AG wizards/dashboard, Managed Instance link, Policy Health |
| BI | SSAS, SSIS catalog, SSRS (2022 and earlier) administration |
| AI | GitHub Copilot: completions, chat, agent mode, MCP, bring-your-own-model |

- Removed: the T-SQL debugger went in SSMS 18 and Microsoft pointed users to Visual Studio; no later source shows its return — [Microsoft Q&A, 2023](https://learn.microsoft.com/en-us/answers/questions/1276699/can-we-get-the-t-sql-debugger-back)
- Database diagrams were dropped in 18.0 and restored in 18.1 after complaints [snippet] — [Brent Ozar](https://www.brentozar.com/?p=224930). One blog's claim that SSMS 21 removed diagrams is contradicted by the 22.x diagram bug fixes — [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)
- Azure Data Studio, the previous light option, retired on 28 Feb 2026; Microsoft directs users to VS Code with the MSSQL extension — [Microsoft](https://learn.microsoft.com/en-us/sql/tools/whats-happening-azure-data-studio?view=sql-server-ver17)

### Inferences
- "SSMS lacks formatting / JSON export / schema compare" is outdated marketing copy as of late 2026. Competing on those alone will not win users; speed, size and completion quality will.

### Gaps
- Which individual features sit in core versus an optional component was confirmed only where the docs state it. Treat Import/Export and Maintenance Plans as SSIS-dependent.

## 4. What developers actually use: daily, weekly, rarely

### Takeaway
No survey or telemetry on SSMS feature usage was found, so the frequency ranking is inference. Two proxies agree on the core: the feature set Microsoft built into its developer-targeted VS Code extension, and what add-in vendors have sold for years to fill SSMS gaps.

### Cited Findings

**Proxy A: Microsoft's own developer tool**
- For *developers* Microsoft lists the VS Code MSSQL extension first and SSMS third; for *DBAs* it lists SSMS first — [SQL tools overview](https://learn.microsoft.com/en-us/sql/tools/overview-sql-tools?view=sql-server-ver17)
- That extension's GA set: connection dialog, Object Explorer with filtering, results (sort/copy/export), plan visualizer, table designer, schema designer, schema compare, view/edit data, database create/rename/drop, backup/restore, object search, flat-file import, DACPAC/BACPAC, XEvents-based profiler, formatter, notebooks, local containers, Copilot. Query Store dashboard is preview. SQL Agent, replication, Always On and Maintenance Plans are not listed — [MSSQL extension overview](https://learn.microsoft.com/en-us/sql/tools/visual-studio-code-extensions/mssql/mssql-extension-visual-studio-code?view=sql-server-ver17)
- Microsoft says to use SSMS for complex administration, security management, tuning advisors/dashboards, database diagrams and table designers, Registered Servers, and live query/client statistics — [FAQ](https://learn.microsoft.com/en-us/ssms/faq)

**Proxy B: what add-ins sell (evidence of missing features)**

| Capability | SQL Complete | SSMSBoost | SSMS Tools Pack | SQL Prompt | Native in SSMS 22? |
|---|---|---|---|---|---|
| Better completion | Yes | No | - | Yes | Weak |
| Query/tab history | Yes | Yes | Yes | Yes | No (Hot Exit restores tabs only) |
| Tab/connection colouring | Yes | Yes | Yes | Yes | Partial |
| Formatter | Yes | Yes | Yes (basic) | Yes | Yes since Sep 2026 |
| Snippets | Yes | Yes | Yes | Yes | Yes, clunky multi-chord |
| Run current statement | Yes | Select it | Yes | - | Not documented |
| Dangerous-statement warning | Yes | Yes | Yes | - | No |
| Open-transaction reminder | Yes | Yes | - | - | On close only |
| Expand `SELECT *` | - | - | Yes | - | No |
| Rename/refactor aliases, objects | Yes | No | - | Yes | No |
| Go to definition | Yes | Yes | - | - | No |
| Object search | - | Yes | Data search | Separate tool | Only in new Generate Scripts |
| Grid: find | Yes | Yes | Yes | - | No |
| Grid: aggregates/stats | Yes | Yes | Yes | - | No |
| Grid: script as INSERT | Yes | Yes | Yes | - | No |
| Grid export formats | Yes | Yes | Excel | - | Yes since Mar 2026 |
| Run on many databases | Yes | No | Yes | - | Via Registered Servers |
| CRUD generation | Yes | No | Yes | - | Script As only |

Sources: [SQL Complete vs SSMSBoost (Devart, vendor-biased)](https://www.devart.com/dbforge/sql/sqlcomplete/ssmsboost-addin-for-ssms-vs-sql-complete.html), [SSMS Tools Pack features](https://www.ssmstoolspack.com/Features), [SQL Prompt](https://www.red-gate.com/products/sql-prompt/). "-" means not stated on the page read, not confirmed absent. The "Native" column is this note's reading of the SSMS docs and release notes, not a sourced comparison.

**Other signals**
- JetBrains' guide for people leaving SSMS covers finding "Edit Top 200 Rows", graphical plans, F5 vs Ctrl+Enter, and stacked result sets; it listed backup management, procedure debugging, SQL Agent/Activity Monitor and linked-server objects as missing [old, 2021; snippet] — [JetBrains](https://blog.jetbrains.com/datagrip/2021/08/19/transition-from-ssms-to-datagrip-10-tips/)

### Inferences

Proposed tiering. This is a judgement from the proxies above, not measured usage.

| Tier | Features | Frequency (inferred) |
|---|---|---|
| **Must (v1)** | Fast connect with saved connections, all auth modes and encryption options; Object Explorer (databases, tables, columns, keys, indexes, views, procs, functions, triggers) with filter and instant search; multi-tab editor with execute-selection, cancel, `GO` batches, database dropdown; schema- and FK-aware completion; multiple result grids plus Messages; copy with headers; CSV/JSON/Excel export; results to text; estimated and actual plans; Script As CREATE/ALTER/DROP/SELECT/INSERT/EXEC; Select Top N; Edit Top N; tab restore; query history; dark theme; SSMS shortcuts | Daily |
| **Should (v1.x)** | Table designer; Generate Scripts (schema + data); backup/restore dialog; flat-file import; formatter; snippets; templates; tab colouring by server; unsafe UPDATE/DELETE warning; grid find/aggregates/script as INSERT; activity view (sessions, blocking, kill); live query stats; Query Store top queries; XEvents-based live trace; SQLCMD mode; read-only SQL Agent view with start-job; `.sqlplan` open/save | Weekly |
| **Could** | Database diagram (read-only ER view); schema compare and DACPAC via DacFx; users/roles/permissions editing; plan compare; multi-server queries; T-SQL debugger; client statistics; spatial; AI assist as optional plug-in | Monthly or niche |
| **Drop** | SSAS/SSIS/SSRS, replication, Always On wizards, Managed Instance link, migration, Maintenance Plans, Database Mail, Policy Management, Tuning Advisor, classic Profiler, solution/project system, web browser, Team Explorer | Rarely (DBA/BI) |

- Backup/restore is a DBA feature by label but sits in "Should" because Microsoft included it in the developer extension; restoring a copy locally is a common developer task.
- SSMS can stay installed, or on a jump box, for the Drop tier, so the product can position as "daily driver" rather than full replacement.

### Gaps
- No quantitative usage data. A short poll of target users, or opt-in telemetry in an early build, would be the best way to validate the tiers.
- SSMSBoost and SQL Prompt install counts were not found.

## 5. Shortcuts and behaviours that form muscle memory

### Takeaway
Preserve the SSMS keymap exactly by default, along with run-selection semantics, `GO` batching, stacked result grids and SSMS's connection SET options. `ARITHABORT ON` is the most consequential hidden default because it affects which plan a developer sees.

### Cited Findings
From [Microsoft's SSMS shortcut list, Oct 2026](https://learn.microsoft.com/en-us/ssms/sql-server-management-studio-keyboard-shortcuts) unless noted.

| Priority | Shortcut | Action |
|---|---|---|
| Critical | F5 | Run selection, or everything if nothing is selected |
| Critical | Ctrl+E | Also execute. Not in Microsoft's current list; documented by the [TechNet wiki](https://learn.microsoft.com/en-us/archive/technet-wiki/23286.effective-use-of-keyboard-shortcuts-with-sql-server-management-studio) [old]. Alt+X was a third binding per a [community list](https://github.com/ktaranov/sqlserver-kit/blob/master/SSMS/SSMS_Shortcuts.md) [old] |
| Critical | Ctrl+F5 | Parse only |
| Critical | Alt+Break | Cancel query |
| Critical | Ctrl+N | New query with current connection |
| Critical | Ctrl+R | Show/hide results pane |
| Critical | Ctrl+L / Ctrl+M | Estimated plan / toggle actual plan |
| Critical | Ctrl+D / Ctrl+T / Ctrl+Shift+F | Results to grid / text / file |
| Critical | Alt+F1 | `sp_help` on selection |
| Critical | Ctrl+K,Ctrl+C / Ctrl+K,Ctrl+U | Comment / uncomment |
| Critical | Ctrl+Shift+R | Refresh IntelliSense cache |
| Critical | Ctrl+Shift+C | Copy grid with headers |
| High | Ctrl+U | Jump to database dropdown ([TechNet wiki](https://learn.microsoft.com/en-us/archive/technet-wiki/23286.effective-use-of-keyboard-shortcuts-with-sql-server-management-studio) [old]) |
| High | F6 | Toggle editor / results |
| High | F8 / F7 / F4 | Object Explorer / Details / Properties |
| High | Ctrl+1, Ctrl+2 | `sp_who`, `sp_lock`; other query shortcuts user-configurable |
| High | Ctrl+J, Tab/Enter | List members, accept completion |
| High | Ctrl+Shift+U / Ctrl+Shift+L | Upper / lower case |
| High | Shift+Alt+arrows | Column (block) selection |
| High | Ctrl+G, Ctrl+F, Ctrl+H, F3 | Go to line, find, replace, find next |
| High | Ctrl+Tab, Ctrl+F4 | Switch / close tab |
| Medium | Ctrl+Shift+M | Fill template parameters |
| Medium | Ctrl+K,Ctrl+X / Ctrl+K,Ctrl+S | Insert snippet / surround with |
| Medium | Ctrl+K,Ctrl+K / N / P | Toggle / next / previous bookmark |
| Medium | Ctrl+Alt+A, Ctrl+Alt+G, Ctrl+Alt+T | Activity Monitor, Registered Servers, Templates |
| Medium | Shift+Alt+Enter | Full screen |

**Default behaviours**
- `SET ARITHABORT ON` in SSMS versus OFF in most database applications, so the same query can get a different plan; Microsoft calls this the most common SSMS/.NET difference — [Microsoft troubleshooting](https://learn.microsoft.com/en-us/troubleshoot/sql/performance/troubleshoot-application-slow-ssms-fast)
- Results default to grid; the destination is per query window and sticks for the next run; multiple result sets each get their own grid — [Query results](https://learn.microsoft.com/en-us/ssms/quickstarts/work-with-query-results)
- Execution timeout defaults to 0 (no limit); a change to this in 21.5 was treated as a bug and reverted — [SSMS 21 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-21)
- Text results default to 256 characters per column — [VladDBA](https://vladdba.com/2025/11/16/my-sql-server-management-studio-22-configuration/). XML cells default to 2 MB [old] — [Results to Grid options, SQL 2014 docs](https://learn.microsoft.com/en-us/previous-versions/sql/2014/database-engine/options-query-results-sql-server-results-to-grid-page?view=sql-server-2014)
- With a query shortcut and nothing highlighted, only the shortcut's code runs; `GO n` repeats a batch n times; dragging a table's Columns node from Object Explorer inserts its column list [old] — [sqlserver-kit SSMS tips](https://github.com/ktaranov/sqlserver-kit/blob/master/SSMS/SSMS_Tips.md)
- Chord conflict to handle: Ctrl+M toggles the actual plan, yet Ctrl+M,Ctrl+M / Ctrl+L / Ctrl+P are also documented as outlining chords, and Ctrl+1/2/3 mean pane toggles inside Query Designer

### Inferences
- "Run current statement" (589 votes in 2022, sold by add-ins) should be a *separate* shortcut. Changing F5 to run only the current statement would break expectations and could be dangerous.
- Offer an "app settings" SET-options toggle (ARITHABORT OFF) beside the SSMS default. It is cheap and directly helps developers debugging "fast in SSMS, slow in the app".
- Keep SSMS behaviours but not its criticised defaults: turn on line numbers, tab restore and short tab titles, and make the open-transaction check non-blocking.

### Gaps
- Ctrl+E and Ctrl+U were not verified in a live SSMS 22 install; they come from older community sources. Supporting them costs nothing either way.
- Current numeric defaults for grid cell length and the full SET-option list in SSMS 22 were not found in current docs; check in a live install before cloning them.
