# T-SQL "smart" features: IntelliSense, formatting, execution plans, data editing (state: 22 December 2026)

**Scope update:** raw performance now decides the stack and a Rust client is likely. ScriptDom (.NET) is kept as the baseline. Rust tooling is in section 3 and the final recommendation is in section 9.

Conventions:
- **Cited Findings** = read in the linked source. "(snippet)" = seen only in search-result text, page not opened.
- **[LOCAL TEST]** = measured by this researcher on 2026-12-22, Core Ultra 5 225H, Windows 11. Other processes were running and builds used the GNU toolchain, so treat timings as order-of-magnitude. ScriptDom 180.154.0 (`TSql170Parser`, .NET 11.0.1); Rust 1.100.1 release builds.
- **Inferences** = design judgement, not sourced.

## 1. What are the weaknesses of SSMS IntelliSense, and what do SQL Prompt, dbForge SQL Complete and DataGrip do better?

### Takeaway
Documented SSMS weaknesses: it can stop working when there is a syntax error above the cursor, it supports only a limited statement list, its object cache is per-window and refreshed manually, and it is off in SQLCMD mode. Competitors win on foreign-key JOIN suggestions, aliases, ranking, column pickers, wildcard expansion and safety warnings. The gap has narrowed in 2026: SSMS now ships a GA formatter, hot exit, a JSON viewer and Markdown/JSON/Excel export, so "SSMS has no formatter" is **stale**.

### Cited Findings
**SSMS limits (Microsoft documentation, pages updated Oct 2026)**
- An incomplete statement or other error *above* the cursor can leave IntelliSense "unable to parse the code elements, and therefore doesn't work"; the advice is to comment that code out. — [Troubleshooting IntelliSense](https://learn.microsoft.com/en-us/ssms/scripting/troubleshooting-intellisense)
- It does not cover objects created by another connection after the window connected; the user must press Ctrl+Shift+R or reconnect. It is turned off in SQLCMD mode and needs SQL Server 2008 or later. — [same page](https://learn.microsoft.com/en-us/ssms/scripting/troubleshooting-intellisense)
- It "supports only the most commonly used" statements: SELECT, INSERT, UPDATE, DELETE, DECLARE, SET, EXECUTE, CREATE TABLE/VIEW/PROCEDURE, ALTER PROCEDURE, USE. A SELECT inside CREATE FUNCTION gets none. CTEs, APPLY, PIVOT and local variables are covered. — [Supported syntax](https://learn.microsoft.com/en-us/ssms/scripting/transact-sql-syntax-supported-by-intellisense)
- User complaint (Mar 2025): typing an alias then `.` replaces the alias with an unrelated function (`SO` becomes `SOUNDEX`). One reply could not reproduce it in SSMS 20; a reply on SSMS 22 fixed it by setting completion to tab-only. — [Tech Community thread](https://techcommunity.microsoft.com/discussions/sql_server/ssms-intellisense-behaviour-is-driving-me-demented/4398411)
- SSMS starts with every object in strict alphabetical order regardless of relevance, and custom snippets mean editing raw XML (vendor-hosted, **2020, possibly stale**). — [Redgate](https://www.red-gate.com/hub/product-learning/sql-prompt/sql-intellisense-and-autocomplete-in-ssms-and-sql-prompt/)

**What SSMS 22 has since added** — all from the [SSMS 22 release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22) (latest 22.13.2, 16 Dec 2026)
- SQL Formatter: preview in 22.7.0 (9 Jun 2026), GA in 22.10.2 (28 Sep 2026). Its bug list is instructive: comments reordered or merged, required semicolons before `WITH`/`THROW` removed, leading commas producing invalid SQL, scripts with SQLCMD commands failing.
- Hot Exit (preview) in 22.12.1 (17 Nov 2026); connection-context restore added in 22.13.0 (8 Dec 2026).
- 22.7.1 fixed large scripts causing "excessive memory, leading to hangs" in the query editor.
- Copilot code completions arrived in 22.2.1 (21 Jan 2026) and were **disabled by default** from 22.5.2 (28 Apr 2026).
- I found no foreign-key JOIN suggestion feature in these notes.

**Competitor features**

| Feature | dbForge SQL Complete | DataGrip 2026.3 | SQL Prompt |
|---|---|---|---|
| JOIN / ON from foreign keys | Full JOIN clause and ON conditions, also by matching column names ([snippet](https://www.devart.com/dbforge/sql/sqlcomplete/code-completion.html)) | Builds join from FKs, operand order can be inverted ([docs](https://www.jetbrains.com/help/datagrip/2026.3/auto-completing-code.html)) | FK-based join conditions per forum reply ([snippet, old](https://forum.red-gate.com/discussion/comment/141497/)) |
| Aliases | Automatic and custom rules, live rename ([page](https://www.devart.com/dbforge/sql/sqlcomplete/features.html)) | Auto-generated plus custom alias table ([docs](https://www.jetbrains.com/help/datagrip/2026.3/auto-completing-code.html)) | "Assign aliases" option, handles self-joins ([snippet](https://www.red-gate.com/hub/product-learning/sql-prompt/using-aliases-in-sql-prompt)) |
| `SELECT *` expansion | Yes ([page](https://www.devart.com/dbforge/sql/sqlcomplete/features.html)) | Not confirmed | Tab after `*` ([snippet](https://www.red-gate.com/blog/sql-prompt-tip-wildcard/)) |
| Matching / ranking | Relevance sort, filtering while typing ([vendor](https://www.devart.com/dbforge/sql/sqlcomplete/alternative-to-ssms-intellisense.html)) | Mid-word and initials matching; local ML re-ranking ([docs](https://www.jetbrains.com/help/datagrip/2026.3/auto-completing-code.html)) | Recently used tables ranked higher ([Redgate 2020](https://www.red-gate.com/hub/product-learning/sql-prompt/sql-intellisense-and-autocomplete-in-ssms-and-sql-prompt/)) |
| Dangerous-statement warning | DELETE, DROP, TRUNCATE, UPDATE; can be per environment ([snippet](https://www.devart.com/dbforge/sql/sqlcomplete/)) | Not confirmed | UPDATE/DELETE without WHERE since 7.2 (Apr 2016), DROP/TRUNCATE since 9.5.6; skips temp tables and table variables ([snippet](https://www.red-gate.com/hub/product-learning/sql-prompt/sql-productivity-with-sql-prompt/)) |

- Devart's comparison lists these as missing in SSMS: FK joins, automatic aliases, column list by Tab, relevance sorting, linked-server suggestions, INSERT/UPDATE/EXEC template expansion, execute-current-statement, execution warnings, rename refactoring. It is competitor marketing and **partly stale** (it still says SSMS has no formatting). — [Devart](https://www.devart.com/dbforge/sql/sqlcomplete/alternative-to-ssms-intellisense.html)

### Inferences
- Highest-value differentiators, in order: (1) completion that survives broken SQL anywhere in the file; (2) `JOIN` offering whole `table alias ON fk` items; (3) alias-aware column lists with fuzzy matching; (4) automatic cache freshness; (5) `*` and INSERT-list expansion; (6) unfiltered UPDATE/DELETE guard.
- Never auto-commit a suggestion on `.` or space when the typed text already equals an in-scope alias. That removes the most emotive SSMS complaint above.
- For columns before FROM: look *ahead* in the same statement for a FROM clause. If there is none, offer columns from all tables (ranked by recent use) and add the FROM clause on accept.
- The DELETE/UPDATE warning can be done on tokens: a statement starting with `UPDATE`/`DELETE` with no `WHERE` at parenthesis depth 0, ignoring `#temp` and `@table` targets.

### Gaps
- No first-party documentation opened for SQL Prompt's current version, or for DataGrip's handling of temp tables, CTEs and columns before FROM. Cross-database behaviour of all three tools is unverified.
- No independent latency benchmark of any of these tools was found.

## 2. Which .NET and general T-SQL parsers exist, and which can power completion on invalid SQL? (baseline)

### Takeaway
ScriptDom (MIT, about 7 MB) is the most complete parser for *valid* T-SQL: it parsed every real script tested with zero errors. It cannot drive completion alone, because it drops the statement being typed from its tree. Microsoft's binder library (`Management.SqlParser`) does do completion and is redistributable, but is closed source, .NET-only and under restrictive terms.

### Cited Findings
**Microsoft.SqlServer.TransactSql.ScriptDom**
- MIT; latest 180.154.0 (NuGet, 13 Nov 2026); targets net472, net8.0, netstandard2.0/2.1. — [NuGet](https://www.nuget.org/packages/Microsoft.SqlServer.TransactSql.ScriptDom), [repo](https://github.com/microsoft/SqlScriptDOM)
- The net8.0 DLL is 6.96 MB; no package dependencies. — package contents inspected, [NuGet](https://www.nuget.org/packages/Microsoft.SqlServer.TransactSql.ScriptDom/180.154.0)
- `TSql180Parser` was added in 180.6.0. — [release notes](https://github.com/microsoft/SqlScriptDOM/blob/main/release-notes/180/180.6.0.md). Grammars run from 80 to 180 plus Fabric DW. — [grammar folder](https://github.com/microsoft/SqlScriptDOM/tree/main/SqlScriptDom/Parser/TSql)

**[LOCAL TEST] ScriptDom, synthetic query repeated** (warm medians, two rounds)

| Script | Full parse | Lexer only | Retained tree |
|---|---|---|---|
| 8 lines / 0.4 KB | 0.13–0.16 ms | 0.05 ms | 27 KB |
| 80 lines / 4.4 KB | 1.0–1.3 ms | 0.4 ms | 0.27 MB |
| 800 lines / 44 KB | 11–14 ms | 3.5–4.5 ms | 2.8 MB |
| 8,000 lines / 442 KB | 290–440 ms | 100–140 ms | 27 MB |

- Cold start: first parse in the process about 61 ms, next query with new constructs about 9 ms.

**[LOCAL TEST] ScriptDom on broken SQL**
- `SELECT o. FROM dbo.Orders o`, `... JOIN`, `... WHERE`, `UPDATE dbo.T SET`, `INSERT INTO dbo.T (`: one error each and **no statement in the tree**.
- `SELECT 1; SELECT o. FROM ...; SELECT 2;`: statements 1 and 3 survive, the broken one is missing.
- The same broken SELECT inside `CREATE PROC ... BEGIN ... END`: **the entire procedure disappears**.
- `GetTokenStream` returned tokens in every case, including an unterminated string.

**Microsoft.SqlServer.Management.SqlParser**
- Latest 181.0.0 (17 Nov 2026); net8.0 DLL 9.3 MB. — [NuGet](https://www.nuget.org/packages/Microsoft.SqlServer.Management.SqlParser)
- "Not open source"; provides parsing *and binding*. The GitHub repo's MIT licence does not cover the library. — [microsoft/SqlParser](https://github.com/microsoft/SqlParser)
- Licence shipped in the package (SMO terms): object code may be redistributed in your program if you add significant primary functionality, bind users to equally protective terms, and indemnify Microsoft. Reverse engineering is barred, and it may not become subject to a copyleft-style "Excluded License". — [package licence](https://www.nuget.org/packages/Microsoft.SqlServer.Management.SqlParser/181.0.0/License)
- SQL Tools Service uses it for completion through `Parser.IncrementalParse`, a `Binder` and `Resolver.FindCompletions`. — [TSqlLanguageService.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.LanguageService/LanguageServices/TSqlLanguageService.cs)

**ANTLR T-SQL grammar (grammars-v4)**
- MIT; the parser grammar alone is about 6,300 lines. — [TSqlParser.g4](https://github.com/antlr/grammars-v4/blob/master/sql/tsql/TSqlParser.g4)
- Bytebase (May 2024): a 1,000-line script took 143–147 s in their Go build because the procedure-body rule was ambiguous; requiring `GO` between batches cut it to 2.3 s. The Java runtime took about 850 ms. — [Bytebase](https://www.bytebase.com/blog/how-we-improved-sql-parser-speed-70x/)

**Others**
- sqlglot: MIT, very active, Python. — [repo](https://github.com/tobymao/sqlglot)
- dt-sql-parser: MIT, ANTLR4/TypeScript with completion, but **no T-SQL** in its supported list. — [repo](https://github.com/DTStack/dt-sql-parser)

### Inferences
- If the client is Rust, neither Microsoft library belongs in the shipped product: each would pull in a .NET runtime or a sidecar process.
- ScriptDom is still very valuable **at development time** as a test oracle (section 9).

### Gaps
- `Management.SqlParser` was not executed (using it means accepting its licence), so its speed and error tolerance are unmeasured.
- A Native AOT build of ScriptDom, callable from Rust through a C ABI, was not tried.

## 3. Which T-SQL language tools are usable from Rust without .NET?

### Takeaway
Two brand-new tree-sitter grammars parse real T-SQL well: `tree-sitter-mssql` (detailed tree) and `tree-sitter-tsql` (coarse structure). The older `tree-sitter-sequel-tsql` 0.4.2 fails on real scripts and is abandoned. `sqlparser-rs` rejects invalid SQL outright and could not parse any of the large procedures tested. None is sufficient for completion on its own: a minimal hand-written lexer ran roughly 60–150× faster than ScriptDom's and avoids the misreadings below.

### Cited Findings
**Inventory** (crates.io and GitHub data, 22 Dec 2026)

| Crate | Version, date | Licence | Notes |
|---|---|---|---|
| [tree-sitter-mssql](https://crates.io/crates/tree-sitter-mssql) | 1.1.1, 17 Dec 2026 | MIT | T-SQL only, SQL Server 2008 to current plus Azure SQL; fork of tree-sitter-sql. [Repo](https://github.com/alfpricot/tree-sitter-mssql) created Sep 2026, 0 stars |
| [tree-sitter-tsql](https://crates.io/crates/tree-sitter-tsql) | 0.1.0, 11 Nov 2026 | MIT | "Built for extracting structure", statement contents are a permissive token stream. [Repo](https://github.com/datagrout/tree-sitter-grammars), 3 stars |
| [tree-sitter-sequel-tsql](https://crates.io/crates/tree-sitter-sequel-tsql) | 0.4.2, 8 Feb 2026 | MIT | [Repo](https://github.com/jamie8johnson/tree-sitter-sql) had one day of activity (8 Feb 2026), 0 stars |
| [tree-sitter-sequel](https://crates.io/crates/tree-sitter-sequel) | 0.3.13, 10 Nov 2026 | MIT | [Upstream](https://github.com/DerekStride/tree-sitter-sql) general SQL grammar; a T-SQL constraints PR was merged Dec 2026 |
| [sqlparser](https://crates.io/crates/sqlparser) | 0.64.0, 9 Nov 2026 | Apache-2.0 | `MsSqlDialect`; [Apache project](https://github.com/apache/datafusion-sqlparser-rs), 3,498 stars |
| [sqruff](https://crates.io/crates/sqruff-lib) | 0.45.0, 18 Dec 2026 | Apache-2.0 | Linter, formatter and LSP server; has a [T-SQL dialect](https://github.com/quarylabs/sqruff/blob/main/docs/reference/dialects.md) and T-SQL rules; 1,437 stars |
| [polyglot-sql](https://crates.io/crates/polyglot-sql) | 0.14.11, 18 Dec 2026 | MIT | Transpiler with TSQL dialect; 1,032 stars |
| [sqlglot-rust](https://crates.io/crates/sqlglot-rust) | 0.13.2, 9 Dec 2026 | MIT | Own report: accepts 91.47% of 14,782 T-SQL statements ([README](https://docs.rs/crate/sqlglot-rust/0.13.2)) |
| [sqlformat](https://crates.io/crates/sqlformat) | 0.5.1, 30 Nov 2026 | MIT/Apache-2.0 | Token-based formatter with a `SQLServer` dialect option |
| [rigsql](https://github.com/yukonsky/rigsql) | 0.7.4, 15 Oct 2026 | MIT (crate) | Lossless-tree linter with T-SQL rules; 0 stars; not tested |

- `tree-sitter-tsql`'s README claims under 1.2% of bytes under error nodes on tSQLt, First Responder Kit and Wide World Importers, against 65–91% for "the most used" generic grammar. — [docs.rs](https://docs.rs/crate/tree-sitter-tsql/0.1.0)
- `sqlparser` is a syntax-only parser; its round trip drops comments. — [README](https://github.com/apache/datafusion-sqlparser-rs/blob/main/README.md)
- An independent Rust benchmark (340,938 statements, 13 dialects) calls sqlparser-rs "the most broadly capable" pure-Rust parser. sqlglot-rust 0.10.29 wrongly accepts 85% of invalid statements and polyglot-sql 0.11.0 wrongly accepts 50%. The headline figures are not specific to T-SQL. — [sql_ast_benchmark](https://github.com/LucaCappelletti94/sql_ast_benchmark)

**[LOCAL TEST] Six real, public T-SQL scripts** ([First Responder Kit](https://github.com/BrentOzarULTD/SQL-Server-First-Responder-Kit), [sp_QuickieStore](https://github.com/erikdarlingdata/DarlingData), [sp_WhoIsActive](https://github.com/amachanic/sp_whoisactive), [IndexOptimize](https://github.com/olahallengren/sql-server-maintenance-solution), [Northwind](https://github.com/microsoft/sql-server-samples))

| File (size) | ScriptDom parse / errors | ts-mssql parse / bytes in error | ts-tsql parse / bytes in error | sequel-tsql bytes in error | sqlparser batches parsed | Hand lexer (ScriptDom lexer) |
|---|---|---|---|---|---|---|
| IndexOptimize (193 KB) | 96 ms / 0 | 15 ms / 0.10% | 72 ms / 0% | 97% | 3 of 4 | 0.23 ms (34) |
| Northwind (1,025 KB) | 224 ms / 0 | 74 ms / 0.03% | 241 ms / 0% | 100% | 369 of 402 | 1.1 ms (145) |
| sp_Blitz (504 KB) | 106 ms / 0 | 39 ms / 0.14% | 239 ms / 0% | 100% | 2 of 3 | 0.94 ms (84) |
| sp_BlitzCache (390 KB) | 77 ms / 0 | 32 ms / 0.31% | 185 ms / 0% | 100% | 4 of 6 | 0.74 ms (49) |
| sp_QuickieStore (841 KB) | 146 ms / 0 | 84 ms / 0.08% | 423 ms / 0% | 36% | 1 of 3 | 1.5 ms (104) |
| sp_WhoIsActive (271 KB) | 27 ms / 0 | 24 ms / 0.62% | 134 ms / 0% | 98% | 2 of 3 | 0.29 ms (18) |

- sqlparser figures use `require_semicolon_stmt_delimiter = false`; with the default (`true`) Northwind drops to 128 of 402. In all five procedure files the main body failed, because `ALTER PROCEDURE` is not supported. Changing it to `CREATE PROCEDURE` did not help: parsing then stopped in the parameter list (unparenthesised parameters in three files, `OUTPUT` parameters in two). Other failures were a computed column and a `SET a, b ON` list.
- Hand lexer = a 20-line byte scanner written for this test. It finds token boundaries but does not classify keywords, so a production version will be somewhat slower.

**[LOCAL TEST] Editing speed**, one character inserted mid-file

| Script | ts-mssql full | ts-mssql incremental | ts-tsql incremental | sqlparser full | Hand lexer full |
|---|---|---|---|---|---|
| 800 lines / 44 KB | 16.5 ms | **0.10 ms** | 0.08 ms | 16.6 ms | 0.06 ms |
| 8,000 lines / 442 KB | 231 ms | **0.68 ms** | 1.1 ms | 299 ms | 0.9 ms |

**[LOCAL TEST] Broken SQL at the caret**
- `sqlparser`: returned an error and no tree for all nine broken inputs.
- `ts-mssql` on `SELECT o. FROM dbo.Orders o`: it always returns a tree, but reads `FROM` as the *column name* and `dbo` as its alias, so **the FROM clause and alias are lost**. The same happens with `SELECT  FROM ...`. These are the two most common completion positions.
- `ts-tsql`: keeps statement boundaries in every case, including inside a procedure, but gives no clause structure (just names in order).
- **Placeholder trick**: inserting a dummy identifier at the caret before parsing (`o.__c__ FROM`) fixes most cases. ts-mssql then parsed 7 of 12 test inputs cleanly and sqlparser 7 of 12. Both still failed on `UPDATE t SET |`, `INSERT INTO t (|`, unbalanced parentheses, and a *second* error elsewhere (`SELECT o.a, FROM ... WHERE o.|`).

**[LOCAL TEST] Footprint and build**
- Compiled parser archive: ts-mssql 10.3 MB, sequel-tsql 11.2 MB, ts-tsql 0.7 MB. (sqlformat test program: 1.6 MB in total.)
- `tree-sitter-sequel-tsql` 0.4.2 pins `cc ~1.2.1`, which failed to resolve alongside the current grammars; it had to be patched to build.
- `polyglot-sql` with default features had not finished compiling after several minutes, so it was dropped.

### Inferences
**Tree-sitter versus a hand-written tolerant lexer plus context analysis**

| Criterion | Tree-sitter (ts-mssql) | sqlparser-rs | Hand-written lexer + scope builder |
|---|---|---|---|
| Incomplete SQL at caret | Always a tree, sometimes a misleading one | Fails | Full control: treats `FROM` as a keyword regardless |
| Error elsewhere in file | Mostly contained | Batch lost | Contained by statement splitting |
| Per-keystroke cost | Under 1 ms incremental | Full batch re-parse | Under 1 ms, no tree to maintain |
| T-SQL coverage | About 99.4–99.97% of bytes | Weak on procedures | Only what completion needs |
| Binary size | About 10 MB | Small | Tens of KB |
| Risk | One maintainer, three months old | Mature, but not T-SQL focused | Our own code and tests |
| Best use | Outline, folding, selection, navigation | Not recommended here | Completion, colouring, splitting, guards |

- Tree-sitter's failure on `o. FROM` is structural: its error recovery picks the cheapest repair, and a non-reserved reading of `FROM` is cheap. A SQL-specific scanner simply never allows that.

### Gaps
- Tree-sitter memory use and behaviour with several simultaneous errors in very large files were not measured.
- rigsql, sqlglot-rust and polyglot-sql were not run locally. No mature Rust language server for T-SQL was found.

## 4. What architecture do successful completion engines use?

### Takeaway
The proven pattern is two layers: a tolerant structure for the text being typed and a strict parser for valid statements, with work scoped to the changed statement and metadata served from a local cache. Microsoft's own service shows the cost of the alternative: completion waits on a queued bind with timeouts of 500 ms to 2 s.

### Cited Findings
- **Supabase Postgres Language Server** (MIT, Rust, active) pairs the strict `libpg_query` parser, which rejects incomplete SQL, with tree-sitter, which always yields a tree. — [Supabase](https://supabase.com/blog/postgres-language-server) (snippet), [repo](https://github.com/supabase-community/postgres-language-server)
- **SQL Tools Service** (MIT) timing constants, useful as an upper bound to beat:
  - bind timeout 500 ms — [ConnectedBindingQueue.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.LanguageService/LanguageServices/ConnectedBindingQueue.cs)
  - default completion hard timeout 2,000 ms, then nothing is returned; on bind timeout it falls back to a plain keyword list — [CompletionService.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.LanguageService/LanguageServices/Completion/CompletionService.cs)
  - diagnostics delay 750 ms (1,000 ms for large scripts), update debounce 500 ms, hover 500 ms, large-script threshold 100,000 characters — [TSqlLanguageService.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.LanguageService/LanguageServices/TSqlLanguageService.cs)
  - its fallback keyword list filters by prefix only — [AutoCompleteHelper.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.LanguageService/LanguageServices/AutoCompleteHelper.cs)
- DataGrip's ML ranking only reorders existing items and collects its data locally; its popup may not appear if gathering options takes too long. — [JetBrains](https://www.jetbrains.com/help/datagrip/2026.3/auto-completing-code.html)

Open source to study (checked via GitHub API, 22 Dec 2026):

| Project | Licence | Last push | Why look |
|---|---|---|---|
| [postgres-language-server](https://github.com/supabase-community/postgres-language-server) | MIT | Dec 2026 | Two-parser design **in Rust** |
| [squawk-ide](https://crates.io/crates/squawk-ide) | Apache-2.0/MIT | Dec 2026 (crate) | Rust IDE features for Postgres, including completion |
| [sqltoolsservice](https://github.com/microsoft/sqltoolsservice) | MIT | Dec 2026 | T-SQL completion, `*` expansion, edit data, plan parsing (C#) |
| [pgcli](https://github.com/dbcli/pgcli) | BSD-3 | Dec 2026 | Small, readable completer (Python) |
| [sqls](https://github.com/sqls-server/sqls) | MIT | Aug 2026 | SQL language server (Go) |
| [DBeaver](https://github.com/dbeaver/dbeaver) | Apache-2.0 | Dec 2026 | Mature multi-database client (Java) |

Rust building blocks: [logos](https://crates.io/crates/logos) lexer generator (MIT/Apache-2.0), [rowan](https://crates.io/crates/rowan) lossless trees (MIT/Apache-2.0), [ropey](https://crates.io/crates/ropey) text rope (MIT/Apache-2.0), [frizbee](https://crates.io/crates/frizbee) SIMD fuzzy matcher (MIT), [nucleo-matcher](https://crates.io/crates/nucleo-matcher) (**MPL-2.0**, last release Feb 2024).

### Inferences
Proposed design (all my recommendation):
1. **Lexer**: incremental, per line, with carry-over state for block comments, strings and brackets. Handles nested comments, `GO`, SQLCMD lines, `#temp`, `@var`, `[x]]y]`, `"x"`, `0x..`.
2. **Statement splitter**: `GO` first, then statement-start keywords at parenthesis depth 0. An error in one statement must never affect another.
3. **Scope builder** for the statement at the caret: a tolerant pass that records CTEs, FROM/JOIN/APPLY sources, aliases, derived tables and subquery nesting; scans both before and after the caret.
4. **Script-level symbols**: `DECLARE @t TABLE`, `CREATE TABLE #t`, `SELECT ... INTO #t`, variables, procedure parameters, earlier CREATE statements, and `USE`.
5. **Caret context** from the preceding significant tokens: table source, column expression, after `alias.`, ON, INSERT column list, SET, EXEC parameter, data type, hint.
6. **Metadata cache** per server and database: one bulk read of `sys.schemas/objects/columns/types/foreign_keys/foreign_key_columns/indexes/parameters`, interned strings, saved to disk so the first popup is instant. Refresh by comparing `sys.objects.modify_date`, on a timer, and right after running DDL locally. Load other databases on first `db.` reference.
7. **Ranking**: context fit > in-scope > FK-linked > recent/frequent use > match quality (exact, prefix, word-initials, substring, subsequence) > system objects last.
8. **Budgets**: keystroke to popup under 16 ms with 50,000 objects; no network I/O on the completion path (show what is cached, then update in place).
9. **Tests**: a caret-marker corpus (`SELECT o.| FROM dbo.Orders o`) where every case also runs with broken SQL placed above and below.

### Gaps
- No published latency target or internal architecture was found for SQL Prompt or SQL Complete (closed source). DataGrip's internals were not researched.
- Fuzzy matching speed over 50,000 names was not measured.

## 5. Which open source T-SQL formatters exist, and under which licences?

### Takeaway
ScriptDom's generator with `PreserveComments = true` is the best formatter available: it kept every comment in all six real scripts. The common claim that ScriptDom always loses comments is **stale since version 170.168.0**, though comments are still dropped by default. In Rust there is no equal: sqruff kept all tokens but took over 2 s per file, and `sqlformat` corrupts valid T-SQL.

### Cited Findings
- ScriptDom (MIT): `PreserveComments` was added in 170.168.0. — [release notes](https://github.com/microsoft/SqlScriptDOM/blob/main/release-notes/170/170.168.0.md). It defaults to `false`. — [options XML](https://github.com/microsoft/SqlScriptDOM/blob/main/SqlScriptDom/ScriptDom/SqlServer/Settings/SqlScriptGeneratorOptions.xml)
- Comment placement around comma lists, before FROM and in procedure parameters was fixed as recently as 180.140.0. — [release notes](https://github.com/microsoft/SqlScriptDOM/blob/main/release-notes/180/180.140.0.md)
- Its options cover keyword/identifier/function casing, bracketing, tabs or spaces, comma placement, alias style, JOIN/ON line breaks, clause alignment and multi-line lists. — [options XML](https://github.com/microsoft/SqlScriptDOM/blob/main/SqlScriptDom/ScriptDom/SqlServer/Settings/SqlScriptGeneratorOptions.xml)

**[LOCAL TEST] Formatters on the six real scripts**

| Formatter | Result | Time |
|---|---|---|
| ScriptDom, `PreserveComments` on | Comment counts identical in all six (647 of 647 in sp_Blitz); all outputs re-parse with 0 errors | 24–325 ms |
| sqruff 0.45.0, layout rules only | Token stream identical on the two files tried; one unparsable section reported in each | 2.1–2.4 s for 193–271 KB |
| sqlformat 0.5.1 | **Corrupts T-SQL even with the `SQLServer` dialect**: `0xF0` becomes `0 xF0`, `@@SPID` becomes `@@ SPID`. The generic dialect also turns `[dbo]` into `[ dbo ]` | 9–38 ms |

| Other formatter | Licence | Status | Notes |
|---|---|---|---|
| [PoorMansTSqlFormatter](https://github.com/TaoK/PoorMansTSqlFormatter) | **AGPL-3.0** | Last push Jul 2023 | .NET, 84 KB package; do not copy code from it |
| [sql-formatter](https://github.com/sql-formatter-org/sql-formatter) | MIT | Active | JavaScript; has `tsql`; README says **stored procedures not supported** |
| [sqlfluff](https://github.com/sqlfluff/sqlfluff) | MIT | Active | Python linter/fixer |
| [SqlFormatter (Kristensen)](https://github.com/madskristensen/SqlFormatter) | MIT/Apache-2.0 (sources differ, see [notice](https://github.com/erikdarlingdata/PerformanceStudio/blob/main/THIRD_PARTY_NOTICES.md)) | Visual Studio extension | Thin layer over ScriptDom |
| [tsqllint](https://github.com/tsqllint/tsqllint) | MIT | Active | .NET linter, not a formatter |

### Inferences
- For Rust, write our own formatter on the same lexer: a token-stream printer that only changes whitespace, line breaks and optionally keyword case. It never needs a full parse, works on broken SQL, and cannot lose comments by design.
- Safety check: compare the non-whitespace token stream before and after (ignoring keyword case). If it differs, leave the text unchanged and say so. This check caught the `sqlformat` damage above.
- SSMS's formatter options closely match ScriptDom's option names, so SSMS is very likely built on ScriptDom. ScriptDom output can serve as a style reference.

### Gaps
- Comment *position* was not checked by eye on the large scripts, only counts and re-parsing. sqruff was not run on files over 300 KB.

## 6. Execution plans: schema, icons, layout, existing viewers, and what developers need

### Takeaway
Everything needed is available under MIT: a C# showplan parser and graph model (SQL Tools Service), about 115–120 operator icons (vscode-mssql), and a complete C#/Avalonia viewer with 37 analysis rules (Performance Studio). The layout is a simple tree algorithm, not a graph-layout problem, so a Rust port is small.

### Cited Findings
**Schema**
- Showplan is XML in namespace `http://schemas.microsoft.com/sqlserver/2004/07/showplan`. The XSD in SQL Tools Service is version 1.550 (117 KB), offered "AS IS". — [showplanxml.xsd](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/ExecutionPlan/ShowPlan/showplanxml.xsd)
- Useful content in that XSD:
  - per-thread counters: `ActualRows`, `ActualRowsRead`, `ActualExecutions`, `ActualElapsedms`, `ActualCPUms`, logical/physical reads, `UsedMemoryGrant`
  - warnings: `SpillToTempDb`, sort/hash/exchange spill details, `PlanAffectingConvert`, `NoJoinPredicate`, `ColumnsWithNoStatistics`, `ColumnsWithStaleStatistics`, `UnmatchedIndexes`, `MemoryGrantWarning`
  - `MissingIndexes`, wait stats (type, ms, count) and the memory grant block

**Icons**
- Performance Studio ships 116 plan-icon files taken from vscode-mssql under MIT, with attribution. — [THIRD_PARTY_NOTICES](https://github.com/erikdarlingdata/PerformanceStudio/blob/main/THIRD_PARTY_NOTICES.md). vscode-mssql holds 120 files in its [icons folder](https://github.com/microsoft/vscode-mssql/tree/main/extensions/mssql/src/webviews/pages/ExecutionPlan/icons); its [licence](https://github.com/microsoft/vscode-mssql/blob/main/LICENSE.txt) is MIT.
- html-query-plan's icons derive from the Fat Cow "Farm Fresh" pack, i.e. separate terms. — [README](https://github.com/JustinPealing/html-query-plan)

**Layout**
- Performance Studio: X = tree depth × 180 px; Y assigned leaf by leaf, parent aligned with its **first child** ("SSMS-style" spine), with overlap prevention. Linear time, about 100 lines. — [PlanLayoutEngine.cs](https://github.com/erikdarlingdata/PerformanceStudio/blob/main/src/PlanViewer.Core/Services/PlanLayoutEngine.cs)
- vscode-mssql: a similar layout with a "frontier" that packs subtrees more tightly; edge width `0.5 + 0.75·log10(rows)`, clamped to 0.5–6. — [executionPlanModel.ts](https://github.com/microsoft/vscode-mssql/blob/main/extensions/mssql/src/webviews/pages/ExecutionPlan/executionPlanModel.ts)

**Viewers**

| Viewer | Licence / status | Notable features |
|---|---|---|
| [Performance Studio](https://github.com/erikdarlingdata/PerformanceStudio) | MIT, very active, .NET 10, Avalonia | 37 rules with severity, missing-index CREATE scripts, minimap, divergence-coloured links, properties filter, plan comparison, repro script, Query Store, CLI, SSMS 21/22 extension |
| [vscode-mssql](https://github.com/microsoft/vscode-mssql) | MIT, active | Find node, highlight expensive operators, properties, collapse, comparison page, live statistics |
| [html-query-plan](https://github.com/JustinPealing/html-query-plan) | MIT, last push Mar 2024 | XSLT 1.0 + JavaScript; small and embeddable |
| [Azure Data Studio](https://github.com/microsoft/azuredatastudio) | MIT, **archived**; [support ended 28 Feb 2026](https://learn.microsoft.com/en-us/azure-data-studio/whats-happening-azure-data-studio) | Reference only; work continues in vscode-mssql |
| [SolarWinds Plan Explorer](https://www.solarwinds.com/free-tools/plan-explorer) | Free, closed source | Actual vs estimated cost toggle, index analysis (snippets); [2024 update](https://www.solarwinds.com/company/newsroom/press-releases/solarwinds-enhances-plan-explorer-to-help-database-pros-improve-operations-performance-and-business-outcomes) added SQL Server 2022 support; no 2026 release found |
| [PasteThePlan](https://www.brentozar.com/pastetheplan/) | Free web service | Shareable link; tabs for plan, text, AI suggestions, XML (snippet) |

**What practitioners say to look at**
- Use operator times in actual plans, not line width or estimated cost, both of which can mislead. — [Erik Darling](https://erikdarling.com/understand-your-plan-operator-times-in-sql-server-execution-plans/)
- Row-mode times are cumulative (include children); batch-mode times are per operator; mixed plans look inconsistent. — [Erik Darling](https://erikdarling.com/understand-your-plan-operator-times-in-sql-server-execution-plans/), [Microsoft](https://learn.microsoft.com/en-us/archive/blogs/sql_server_team/new-showplan-xml-properties-in-ssms-october-release) (snippet)
- Performance Studio's self-time method: batch = as reported; serial row mode = own minus direct children; parallel = per thread, excluding thread 0 (coordinator), then the maximum. Exchange operators are flagged unreliable because they absorb downstream waits. — [PlanAnalyzer.Timing.cs](https://github.com/erikdarlingdata/PerformanceStudio/blob/main/src/PlanViewer.Core/Services/PlanAnalyzer.Timing.cs)

### Inferences
- Default node card: icon, operator name, object, **self time (ms and % of query)**, actual/estimated rows with a coloured ratio badge when off by 10× or more, warning badge. Move estimated cost to the tooltip for actual plans.
- Colour by self time, not cost. Add a "top 5 operators by self time" list that jumps to the node, and a warnings list for the whole plan.
- In Rust: stream the XML with a pull parser off the UI thread into a compact node array, port the layout above, and draw visible nodes only on the GPU canvas. Tolerate unknown elements, since the schema grows with each release.
- Port rules and self-time logic from Performance Studio with MIT attribution. It is also the main benchmark to beat.

### Gaps
- Paul White's primary article on timings returned 404 at the URLs tried; his rules are cited second-hand.
- No survey ranks which plan details developers value most. The list above rests on expert opinion and tool feature sets.

## 7. Data editing: SSMS "Edit Top 200 Rows", safe DML generation, and change review

### Takeaway
SSMS commits each row silently as soon as you leave it, and with no primary key it matches on all columns, which has a documented failure mode. DataGrip's model (edits stay local, preview the DML, then submit) is safer. Even Microsoft's open source edit engine matches on key only and does not commit in a transaction, so there is clear room to do better.

### Cited Findings
**SSMS behaviour**
- Changes commit when you leave the row; Esc undoes only uncommitted edits. On conflict it offers overwrite, refresh, or keep editing. — [Work with data](https://learn.microsoft.com/en-us/ssms/visual-db-tools/work-with-data-in-the-results-pane-visual-database-tools)
- `NULL` must be typed in capitals; binary columns cannot be edited and show as `<Binary data>`; numeric precision above 27 may be truncated or unreadable; multi-table queries are listed as not updatable. — [same page](https://learn.microsoft.com/en-us/ssms/visual-db-tools/work-with-data-in-the-results-pane-visual-database-tools). A sibling page says one-to-many joins are "usually" updatable, so **Microsoft's docs conflict**. — [Rules](https://learn.microsoft.com/en-us/ssms/visual-db-tools/rules-for-updating-results-visual-database-tools)
- Expression, scalar-UDF, timestamp and BLOB columns are read-only. — [Rules](https://learn.microsoft.com/en-us/ssms/visual-db-tools/rules-for-updating-results-visual-database-tools)
- Without a primary key SSMS uses **all column values** to find the row. With text/ntext values containing `%`, `_` or `[` it generates a wrong statement, giving false concurrency errors or "alter multiple rows". — [Microsoft KB 925719](https://learn.microsoft.com/en-us/troubleshoot/sql/ssms/error-use-ssms-update-row-table)

**How SQL Tools Service does it (MIT, C#)**
- Parameterised UPDATE with `OUTPUT inserted... INTO @table`, then a SELECT to refresh the row. It first counts matches and raises an error if more than one. — [RowUpdate.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/EditData/UpdateManagement/RowUpdate.cs)
- WHERE uses key columns only; with no key it uses all updatable/identity columns. — [EditTableMetadata.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/EditData/EditTableMetadata.cs), [RowEditBase.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/EditData/UpdateManagement/RowEditBase.cs)
- Commit loops row by row, with the comment "TODO: Add support for transactional commits". — [EditSession.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/EditData/EditSession.cs)

**Server rules that shape the SQL**
- `OUTPUT` without `INTO` fails if the target has an enabled trigger for that action. `OUTPUT` values are captured **before triggers run**. For INSTEAD OF triggers it returns rows even if nothing changed. It may also return rows when the statement errors and rolls back. — [OUTPUT clause](https://learn.microsoft.com/en-us/sql/t-sql/queries/output-clause-transact-sql)
- Microsoft's optimistic pattern: `UPDATE ... OUTPUT inserted.key INTO @t WHERE key = @k AND RV = @oldRv`, then treat zero rows in `@t` as a conflict. `rowversion` changes on any update, even one that sets the same value. — [rowversion](https://learn.microsoft.com/en-us/sql/t-sql/data-types/rowversion-transact-sql)

**Review in DataGrip**
- Changes stay local until Submit (Ctrl+Enter). "Preview Pending Changes" shows the DML; revert works per selection; commit mode can be auto or manual. — [JetBrains](https://www.jetbrains.com/help/datagrip/2026.3/submitting-and-reverting-changes.html)
- The previewed DML is not always exactly what runs, because of the JDBC driver. — [JetBrains](https://www.jetbrains.com/help/datagrip/submitting-and-reverting-changes.html) (snippet)

### Inferences
Recommended rules:
- **Row identity**: primary key → unique index with no nullable key columns → otherwise read-only by default, with an explicit "edit without a key" mode that checks the match count is exactly 1.
- **Concurrency**: add `rowversion` when present. Otherwise compare the original values of edited columns (option: all comparable columns) null-safely, e.g. `EXISTS (SELECT t.c INTERSECT SELECT @old)`. Skip text/ntext/image, xml and spatial columns in that comparison.
- **Columns**: never write computed, `rowversion` or `GENERATED ALWAYS` columns. Identity is read-only for UPDATE and omitted from INSERT unless the user turns on `IDENTITY_INSERT`. Omit untouched columns in INSERT so defaults apply.
- **Execution**: one transaction with `SET XACT_ABORT ON`; order deletes, updates, inserts; check that each statement affected exactly one row; on failure roll back everything and mark the failing cell.
- **Do not trust `@@ROWCOUNT` alone** across triggers; count rows in the `OUTPUT INTO @t` table, then re-SELECT by key to show trigger and default effects.
- Type parameters from column metadata (length, precision, `datetime2` scale) to avoid false conflicts and implicit conversions.

Template (illustrative, untested):
```sql
SET XACT_ABORT ON; BEGIN TRAN;
DECLARE @t TABLE (Id int);
UPDATE dbo.Orders SET Status = @p1
OUTPUT inserted.Id INTO @t
WHERE Id = @k AND RowVer = @rv;
IF (SELECT COUNT(*) FROM @t) <> 1 THROW 50001, 'Row changed or deleted by someone else', 1;
COMMIT;
SELECT * FROM dbo.Orders WHERE Id = @k;
```
- **UX**: colour changed/new/deleted cells, a pending-change counter, a side panel with the exact script, `Ctrl+S` to apply, "copy as script instead", and a real row filter instead of a fixed top 200. Set-NULL gets its own shortcut, so the text "NULL" stays usable.

### Gaps
- I found few primary user complaints specifically about "Edit Top 200 Rows"; the weaknesses above come mainly from Microsoft's documentation. Whether the grid holds locks while open was not verified.
- SSMS's exact generated SQL was not traced.

## 8. What do developers want from a results grid?

### Takeaway
SSMS 22 now covers saving to Excel/JSON/Markdown/XML, a JSON viewer and grid zoom. The capabilities that still come from paid tools are copy as IN list, script as INSERT, aggregates on selection, in-grid search/filter and result-set comparison.

### Cited Findings
- **SSMS 22**, all from the [release notes](https://learn.microsoft.com/en-us/ssms/release-notes-22):
  - JSON viewer and grid zoom (22.0.0, 11 Nov 2025)
  - Save Results as Excel, JSON, Markdown, XML (22.4.1, 18 Mar 2026)
  - column data type in header tooltip (22.6.0, 12 May 2026)
  - include-headers checkbox in the save dialog (22.10.2)
  - custom thousands separator (22.12.1)
  - fixes for `.xlsx` files that Excel handled incorrectly and for exports that failed on null characters
- **SQL Prompt** adds Copy as IN clause (single column) and Script as INSERT (into a temp table). — [Copy as IN](https://documentation.red-gate.com/sp/sql-refactoring/refactoring-queries-and-query-results/copy-as-in-clause), [Script as INSERT](https://documentation.red-gate.com/sp/sql-refactoring/refactoring-queries-and-query-results/script-as-insert) (snippets)
- **dbForge SQL Complete**: MIN, MAX, AVG, SUM, COUNT, DISTINCT COUNT on selection; viewers for hex, text, XML, HTML, RTF, PDF, JSON, image, spatial; export to CSV, XML, HTML, XLS, JSON. — [Devart](https://www.devart.com/dbforge/sql/sqlcomplete/features.html)
- **DataGrip**: regex search that hides non-matching rows, custom aggregates, side-by-side diff of result sets, export to CSV/JSON/HTML/Markdown/Excel plus custom formats, charts, geo map, jump to related rows through foreign keys. — [JetBrains](https://lp.jetbrains.com/working-with-data/)

### Inferences
Priority for SqlStudio:
1. **Must**: virtualised grid; copy with or without headers; copy as CSV, TSV, JSON, Markdown, INSERT and IN list (quoted by column type, `N''` for Unicode, NULLs excluded from IN with a notice); status-bar aggregates on selection; in-memory sort and filter; find; JSON/XML/long-text viewer; Excel export.
2. **Should**: compare two result sets by a chosen key; pin a result; follow foreign keys to related rows; transpose a single row; hex/image viewer.
3. **Later**: charts, spatial map, custom export templates.
- Sorting and filtering must be clearly labelled as acting on fetched rows only.
- Stream `.xlsx` directly, storing long numbers and leading-zero strings as text. Test with null characters, formula-like text (`=...`) and more than 1,048,576 rows.

### Gaps
- No ranked user-demand data (e.g. Developer Community votes) was obtained; priorities are inferred from competitor feature sets.
- In-place sort/filter in the SSMS 22 grid was not found in the release notes, but its absence was not confirmed in the product.

## 9. Recommendation: which language tooling should a Rust client use?

### Takeaway
**Write our own T-SQL lexer, statement splitter and scope builder in Rust, and make them the foundation for completion, colouring, formatting and safety warnings.** Add `tree-sitter-mssql` later as an optional structural layer. Do not ship .NET; use ScriptDom only as a test oracle during development.

### Cited Findings
- The supporting evidence is in sections 2, 3 and 5: ScriptDom drops the statement being typed; tree-sitter-mssql misreads `SELECT o. FROM`; sqlparser-rs could not parse the main body of any of the five large procedures; sqlformat corrupts valid T-SQL.
- Two Rust routes to SQL Server exist for connectivity: Microsoft's own [mssql-rs](https://github.com/microsoft/mssql-rs) (MIT; includes an async TDS client and a Tiberius-style driver; not accepting external pull requests) and [tiberius](https://crates.io/crates/tiberius) 0.13.0 (MIT/Apache-2.0, 25 Sep 2026). Neither was evaluated here.

### Inferences

| Need | Use | Avoid |
|---|---|---|
| Colouring, `GO` splitting, bracket matching | Own incremental lexer | Tree-sitter highlighting as the only source |
| Completion | Own scope builder + metadata cache + fuzzy matcher (`frizbee`, MIT) | sqlparser-rs, tree-sitter alone |
| Outline, folding, expand selection, go to definition | `tree-sitter-mssql`, vendored and pinned (phase 2) | `tree-sitter-sequel-tsql` |
| Formatting | Own whitespace-only token printer with token-equality check | `sqlformat`, PoorMansTSqlFormatter (AGPL) |
| Deeper lint rules | Optional: sqruff in the background | sqruff on every keystroke or as the formatter |
| UPDATE/DELETE without WHERE | Own token check at execute time | – |
| Syntax errors | The server itself: `SET PARSEONLY ON` on a separate connection, debounced (untested idea) | A home-made full T-SQL grammar |
| Correctness tests | ScriptDom in CI: compare tokens, statement boundaries and formatter output on public scripts | Shipping it |

Suggested order:
1. Lexer + splitter, tested against ScriptDom's tokens on the six scripts above. Target: 1 MB in under 5 ms.
2. Scope builder with the caret-marker corpus; include every broken input listed in sections 2 and 3.
3. Metadata cache and ranking; FK-based JOIN items.
4. Formatter, then `tree-sitter-mssql` if outline and folding justify about 10 MB of binary.

Trade-offs to accept:
- We own T-SQL quirks: contextual keywords, optional semicolons, `WITH` ambiguity, quoted identifiers. The scope builder needs far less than a full grammar, but this is the riskiest part and should be prototyped first.
- No offline, SSMS-quality error squiggles. If those become essential, test a Native AOT build of ScriptDom loaded on demand.

### Gaps
- **Build tooling:** this machine has the Rust MSVC toolchain but **no MSVC linker** (`link.exe` not found), so tests used the installed GNU toolchain. An MSVC release build needs Visual Studio Build Tools with the C++ workload.
- `SET PARSEONLY` latency and Native AOT ScriptDom size are unmeasured.
- The scope-builder approach is a design proposal; only the lexer speed was measured.
