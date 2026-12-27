# Data access, metadata and scripting layer for a lightweight SQL Server client (state: 22 December 2026)

**How to read this.** "Cited Findings" are sourced. "Inferences" are my engineering judgement or general knowledge and are not sourced. Statements marked *(code read)* come from reading the published source at the version or commit given. Nothing was executed against a SQL Server, so runtime behaviour still needs a spike. Sizes are uncompressed file sizes read from the NuGet packages or HTTP `Content-Length`, unless stated otherwise.

**Short answer for a Rust client:** use Microsoft's `mssql-tds` crate behind your own driver trait and pin the exact version. Replace SMO with catalog queries. Keep DacFx/SMO only as an optional, separately downloaded sidecar. The final section has the reasoning, the biggest risks and the spike list.

---

## Rust driver 1: Microsoft `mssql-tds` / `mssql-rs` — is it good enough for an SSMS-class client?

### Takeaway
Yes on features, not yet on stability. It is the only Rust driver found that covers TDS 8 Strict, SSPI, LocalDB, named pipes, statement-by-statement results, continue-after-error, attention, native json/vector, and a zero-copy row sink. It is pre-1.0, has shipped five breaking-range minor versions in about 11 weeks, and has one gap that matters to a query window: PRINT/NOWAIT messages have no live callback.

### Cited Findings

**Maturity and support**
- Versions: 0.1.0 (2026-09-10), 0.2.0 (10-06), 0.3.0 (10-25), 0.4.0 (11-07), 0.5.0 (2026-11-25). MIT. About 216k total downloads — [crates.io API](https://crates.io/api/v1/crates/mssql-tds). The main branch already says 0.6.0 (unreleased) — [Cargo.toml](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds/Cargo.toml)
- Support is GitHub Issues only: "Support for this project is limited to the resources listed above. This project is maintained by the Microsoft SQL Server drivers team." — [SUPPORT.md](https://github.com/microsoft/mssql-rs/blob/main/SUPPORT.md)
- The repo is "not currently accepting external pull requests" — [CONTRIBUTING.md](https://github.com/microsoft/mssql-rs/blob/main/CONTRIBUTING.md). A fix you need means waiting for Microsoft or carrying a fork (MIT allows it).
- 88 open issues on 2026-12-22. The first page is mostly CI, ODBC and MARS work, plus protocol-hardening items such as #1067 (validate outer length in token parsers) — [issues](https://github.com/microsoft/mssql-rs/issues)
- The repo also holds `mssql-rs` 0.5.0 (a Tiberius-style facade), `mssql-odbc` (alpha), `mssql-mock-tds` (mock server for tests), and bindings for Python and Node — [README](https://github.com/microsoft/mssql-rs)
- The facade describes `mssql-tds` as "the official, supported implementation" and Tiberius as "community-maintained" — [mssql-rs README](https://github.com/microsoft/mssql-rs/blob/main/mssql-rs/README.md)

**API shape, streaming, multiple results** *(code read, 0.5.0 crate, `src/connection/tds_client.rs`)*
- `execute(sql, options)` positions on the first result. `advance()` returns `StatementResult::{Rows, NoRows{rows_affected}, End}` for every statement, so row counts and message-only statements are individually visible. `next_row()` / `next_row_into(writer)` stream rows — [API docs](https://docs.rs/mssql-tds/0.5.0/mssql_tds/)
- `RowWriter` is a "pluggable decode sink": typed methods are called during wire decoding, bypassing the intermediate value enum; strings and bytes arrive as `Cow` borrowed from the read buffer where possible — [docs.rs](https://docs.rs/mssql-tds/0.5.0/mssql_tds/)
- `value_destination` lets the writer supply final storage for known-length MAX values — [docs.rs](https://docs.rs/mssql-tds/0.5.0/mssql_tds/)
- Large MAX values can be read in chunks with `read_active_plp_chunk` / `try_read_active_plp_chunk` instead of being materialised — [README](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds/README.md)
- `BatchErrorMode::Continue` returns a statement error without draining, so later results in the batch stay readable. The default is `Abort`, which discards everything after the first error — [docs.rs](https://docs.rs/mssql-tds/0.5.0/mssql_tds/)

**Messages and error lines** *(code read, 0.5.0)*
- `SqlErrorInfo` and `SqlInfoMessage` both carry number, state, class, server, procedure, `line_number`, and a `diagnostic_ordinal` giving arrival order across errors and messages — [docs.rs](https://docs.rs/mssql-tds/0.5.0/mssql_tds/)
- INFO tokens are buffered on the client and read with `info_messages()` / `take_info_messages()` after a call returns — [design note](https://github.com/microsoft/mssql-rs/blob/main/docs/info-token-diagnostics.md). I found no callback, channel or stream for them.
- `advance()` returns a message-only result when it reads that statement's DONE token, not when the INFO token arrives *(code read, `advance_to_result_boundary`)*
- `database()`, `database_change_count()`, `has_active_transaction()` and `server_version()` are public — [docs.rs](https://docs.rs/mssql-tds/0.5.0/mssql_tds/)

**Cancellation and timeouts**
- `ExecuteOptions { timeout, cancel, on_error, .. }`: a `CancelHandle` "aborts the request without tearing down the connection". `cancel_query(timeout)` sends ATTENTION and waits for acknowledgement; if settlement fails the connection is retired — [client guide](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds/docs/client-guide.md)
- In the facade, dropping an in-flight future marks the connection dead — [mssql-rs README](https://github.com/microsoft/mssql-rs/blob/main/mssql-rs/README.md)

**Authentication and encryption**
- Integrated auth (`sspi` on Windows) is on by default. Azure auth is an opt-in feature `azure-authentication` (service principal, managed identity, integrated, and interactive on Windows); you can also supply your own `EntraIdTokenFactory` or a ready token — [README](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds/README.md)
- **Default encryption is Strict (TDS 8.0)**, which fails on servers that only speak TDS 7.4. Set `EncryptionSetting::On` for those — [connection behaviour](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds/docs/connection-behavior.md)
- `ClientContext` exposes `server_spn`, `application_intent`, `workstation_id`, `failover_partner`, packet size (default 8000) and access token *(code read, `client_context.rs`)*

**Transports**
- Named pipes, shared-memory-first for local targets, LocalDB, DAC (`admin:`) and SQL Browser are covered by the connection policy — [connection behaviour](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds/docs/connection-behavior.md). A `localdb.rs` transport ships in 0.5.0 *(code read)*

**Data types** *(code read, 0.5.0)*
- Typed values for all integers, real/float, decimal/numeric (`DecimalParts`), money, all six date/time types with scale, uniqueidentifier, xml, json, vector, strings and binary — [docs.rs](https://docs.rs/mssql-tds/0.5.0/mssql_tds/)
- `sql_variant` is decoded, and `RowWriter::write_variant_base_type` reports the base type.
- CLR UDTs arrive as raw bytes, with database, schema, type and assembly-qualified name in the column metadata.
- vector float16 and float32 are negotiated by default (`VectorVersion::V2`) — [client guide](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds/docs/client-guide.md)
- Documented hazard: `SqlString::decode` / `to_utf8_string` **panic** on malformed UTF-8 input (#310); `resolved_encoding` substitutes U+FFFD instead *(doc comment in `row_writer.rs`)*

**Bulk copy and MARS**
- Bulk copy is supported — [README](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds/README.md)
- `mars_enabled` exists in 0.5.0, but the MARS session layer (`transport/smp`) is in main and is absent from the 0.5.0 crate *(code read)*. Treat MARS as unreleased.

**Building on Windows**
- Edition 2024. The crate declares no minimum Rust version; the facade README asks for Rust 1.95+ — [mssql-rs README](https://github.com/microsoft/mssql-rs/blob/main/mssql-rs/README.md)
- The repo pins Rust 1.99 and lists only `*-windows-msvc` Windows targets — [rust-toolchain.toml](https://github.com/microsoft/mssql-rs/blob/main/rust-toolchain.toml)
- Default Windows TLS is an in-tree Schannel engine. OpenSSL is only a dependency on other platforms — [dependencies](https://crates.io/api/v1/crates/mssql-tds/0.5.0/dependencies)

### Inferences
- **PRINT/NOWAIT is the main functional gap.** `advance()` holds `&mut self` until a statement boundary. A procedure with `SET NOCOUNT ON` that emits `RAISERROR ... WITH NOWAIT` progress may show nothing until it ends. Fix: a small fork that forwards INFO tokens to a channel, plus an upstream feature request. Spike this first.
- **GNU toolchain:** direct Windows dependencies look like pure Rust plus system import libraries (`windows`, `windows-sys`, `winapi`, `native-tls`; the only Windows `#[link]` is `secur32`), so `x86_64-pc-windows-gnu` should build. Microsoft's repo gives no sign of testing it. MSVC is the safe choice.
- No ADO.NET-style connection string parser was found in the crate; plan to write one.
- Never decode with the panicking helper on UI-visible data; use the lossy path.

### Gaps
- Not compiled or run. GNU build, NOWAIT latency, cancel latency and Entra interactive sign-in are unverified.
- No statement of when 1.0 or formal Microsoft support will arrive.

---

## Rust driver 2: Tiberius 0.13.0 — same checklist, what is missing?

### Takeaway
Tiberius was revived in 2026 and is usable for simple apps. For an SSMS-class client it lacks server messages, Strict encryption, built-in Entra sign-in and LocalDB support, and it has an open cancellation bug.

### Cited Findings
- 0.13.0 released 2026-09-25, the first release since July 2024. MIT/Apache-2.0, about 6.75M downloads — [crates.io API](https://crates.io/api/v1/crates/tiberius). 46 open issues — [issues](https://github.com/prisma/tiberius/issues)
- 0.13 is a breaking release: `encrypt` now defaults to Required, and a **30-second command timeout is on by default** (pass `None` to disable) — [CHANGELOG](https://github.com/prisma/tiberius/blob/main/CHANGELOG.md)
- Encryption offers only Required / Off / NotSupported; no TDS 8 Strict — [README](https://github.com/prisma/tiberius/blob/main/README.md)
- Windows auth: SSPI/NTLM through `winauth`, on by default. Entra: you supply a token (`AADToken`); no built-in flows — [README](https://github.com/prisma/tiberius/blob/main/README.md), [auth.rs](https://github.com/prisma/tiberius/blob/main/src/client/auth.rs)
- The caller supplies the socket. Named pipes work through Tokio's client; shared memory is not implemented; Azure redirects must be handled by the caller — [README](https://github.com/prisma/tiberius/blob/main/README.md)
- **PRINT and low-severity RAISERROR are not exposed.** INFO tokens are decoded and logged at DEBUG, then ignored by the query stream *(code read at 35605c9: `tds/stream/token.rs`, `query.rs`)*
- Errors carry number, state, class, server, procedure and line *(code read, `token_error.rs`)*
- `cancel_query()` exists but needs `&mut Client`, so it cannot run while a result stream is borrowed — [client.rs](https://github.com/prisma/tiberius/blob/main/src/client.rs). Open bug #459: it fails and leaves the connection out of step when the attention acknowledgement arrives in a separate message — [issues](https://github.com/prisma/tiberius/issues)
- UDTs are decoded as raw bytes and `sql_variant` is decoded *(code read)*. No native json or vector type was found.
- Other open bugs that affect correctness: nullable smallmoney is indistinguishable from money (#481), numeric scale 38 (#477), FOR JSON/XML surrogate-pair corruption (#476), datetimeoffset conversion via chrono (#462) — [issues](https://github.com/prisma/tiberius/issues)
- Bulk insert and transactions are supported — [client.rs](https://github.com/prisma/tiberius/blob/main/src/client.rs)

### Inferences
- A client that did not negotiate json/vector should receive them as text, so they would display but without native typing.
- `mssql-rs` offers a Tiberius-like API, so choosing Tiberius now would only add a later migration.

### Gaps
- Whether results after a mid-batch error are readable was not tested.
- A third crate, `mssql-client` 0.20.2 (last release 2026-07-07, ~10k downloads), claims TDS 8 and streaming — [crates.io API](https://crates.io/api/v1/crates/mssql-client). I did not evaluate it in depth; adoption is low.

---

## Rust driver 3: Microsoft ODBC Driver 18 through `odbc-api` — same checklist

### Takeaway
The most mature and fully supported engine, but it needs a separate machine-wide install, which works against a small, portable app. Best kept as a fallback for awkward environments.

### Cited Findings
- Driver 18.7.1.1 (2026-09-07) is the latest for Windows. From 18.7 the installer includes the Visual C++ runtime — [download page](https://learn.microsoft.com/en-us/sql/connect/odbc/download-odbc-driver-for-sql-server)
- The x64 MSI is 10,092,544 bytes (about 9.6 MiB) — [MSI](https://go.microsoft.com/fwlink/?linkid=2378279)
- 18.7 adds float16 vector support — [release notes](https://learn.microsoft.com/en-us/sql/connect/odbc/windows/release-notes-odbc-sql-server-windows). `Encrypt` defaults to Yes, `Strict` (TDS 8) is available, and asynchronous execution uses the notification method — [features](https://learn.microsoft.com/en-us/sql/connect/odbc/windows/features-of-the-microsoft-odbc-driver-for-sql-server-on-windows)
- PRINT and RAISERROR text is read with `SQLGetDiagRec`; when it follows a SELECT it appears when `SQLMoreResults` moves on — [processing messages](https://learn.microsoft.com/en-us/sql/relational-databases/native-client-odbc-error-messages/processing-statements-that-generate-messages)
- `odbc-api` 30.1.0 (2026-11-10), MIT — [crates.io API](https://crates.io/api/v1/crates/odbc-api). It supports block cursors into row-wise or column-wise buffers, polling cursors, a background fetch thread and truncation detection — [docs.rs](https://docs.rs/odbc-api/latest/odbc_api/)
- Microsoft's Rust ODBC driver (`mssql-odbc`) is alpha and "not yet a complete, general-purpose replacement" for Driver 18 — [README](https://github.com/microsoft/mssql-rs/blob/main/mssql-odbc/README.md)

### Inferences
- Columnar block fetch maps well to a grid buffer, but variable-length MAX columns force either truncation or per-cell `SQLGetData`, which loses the bulk advantage.
- PRINT timing has the same "only at a boundary" limit as `mssql-tds`.
- MSI installation needs elevation, so it cannot be part of a no-admin or portable build.

### Gaps
- Redistribution terms: the licence URL I tried returned 404 and I did not open the MSI. Read the EULA before bundling.
- `odbc-api` coverage of multiple result sets and `SQLCancel` was not confirmed on the page read.

---

## Published performance comparisons between these drivers and Microsoft.Data.SqlClient

### Takeaway
I found no published benchmark comparing any Rust driver with SqlClient. "Rust is faster" is plausible for memory and start-up but unproven for fetch throughput. Budget a one-day benchmark before committing.

### Cited Findings
- Microsoft's harnesses compare `mssql-tds` with earlier `mssql-tds` revisions, and `mssql-odbc` with msodbcsql18. I found no SqlClient or Tiberius leg — [mssql-tds-bench](https://github.com/microsoft/mssql-rs/blob/main/mssql-tds-bench/README.md), [mssql-odbc-bench](https://github.com/microsoft/mssql-rs/blob/main/mssql-odbc-bench/README.md)
- SqlClient large-value async reads, from the long-running issue: 5.1.6 async 1,713 ms vs sync 34 ms; 7.0-preview2 async 779 ms; 7.0-preview2 with both opt-in switches 60 ms vs sync 38 ms — [dotnet/SqlClient #593](https://github.com/dotnet/SqlClient/issues/593)
- Reading SQL Server into columnar form (Feb 2026, Linux): Turbodbc 3.0 s, tuned Go ADBC 3.3 s, arrow-odbc (Rust over msodbcsql18) 4.5 s, mssql-python 23.9 s returning Python objects — [Columnar](https://columnar.tech/blog/adbc-driver-optimization-deep-dive/). The gains came from removing copies and scheduling overhead, not from changing language.
- Bulk **writes**: a crate using a Tiberius-based layer reports 1.89x–3.90x the throughput of arrow-odbc — [arrow-sql-server](https://docs.rs/crate/arrow-sql-server/0.3.2/source/docs/performance.md). Vendor-run, write path only.

### Inferences
- For an interactive client the visible costs are start-up, first-row latency, grid rendering and memory. The network and server usually dominate fetch time.
- The architecture that wins in any language: decode straight into column buffers, transcode UTF-16 lazily or with SIMD, and avoid one heap allocation per cell. `RowWriter` in `mssql-tds` is designed for this.

### Gaps
- No independent measurement of `mssql-tds` exists that I could find.

---

## .NET baseline: Microsoft.Data.SqlClient

### Takeaway
SqlClient 8.0.0 (26 Nov 2026) is the current release, needs .NET 10, and no longer drags in Azure libraries. It is about 2.3 MiB for the four core files. It is still **not** fully Native AOT supported. The 6.x/7.x assumption in the brief is out of date.

### Cited Findings
**Versions and support** — [lifecycle page](https://learn.microsoft.com/en-us/sql/connect/ado-net/sqlclient-driver-support-lifecycle)

| Line | Level | End of support | .NET |
|---|---|---|---|
| 8.0 | STS | set by the next release | .NET 10+ |
| 7.1 (7.1.2) | STS | 26 Feb 2027 | .NET 8+ |
| 7.0 (7.0.5 shipped 16 Dec 2026) | STS | ended 17 Dec 2026 | .NET 8+ |
| 6.1 (6.1.8) | **LTS** | 14 Aug 2028 | .NET 8+ |

- The matrix lists SQL Server 2017 through 2025, Azure SQL Database, Managed Instance, Synapse, and Fabric SQL database and Warehouse for all four lines — same page. SQL Server 2005 connectivity was removed in 8.0 — [8.0.0-preview1 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/8.0/8.0.0-preview1.md)

**Dependencies and size**
- Azure.Core, Azure.Identity, MSAL and WebView2 left the core package in 7.0. Entra modes need `Microsoft.Data.SqlClient.Extensions.Azure` at the same version — [7.0.0 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/7.0/7.0.0.md)
- net10.0 files: driver 1,728,960 bytes; native SNI x64 556,440; Abstractions 53,184; Logging 57,280 — [driver](https://www.nuget.org/packages/Microsoft.Data.SqlClient/8.0.0), [SNI](https://www.nuget.org/packages/Microsoft.Data.SqlClient.SNI.runtime/8.0.0). There are also five small `Microsoft.Extensions`/`System.*` packages, not measured, and 13 satellite language folders that can be dropped.
- Entra adds about 5.6 MB for the main files (Azure.Core 0.93, MSAL 1.28, broker runtime `msalruntime.dll` 3.23), plus IdentityModel packages not measured — [extension](https://www.nuget.org/packages/Microsoft.Data.SqlClient.Extensions.Azure/8.0.0)

**Trimming and Native AOT**
- 8.0 reduces warnings and allows AOT-safe auth registration, but the notes say "this is not full-driver Native AOT support" — [8.0.0 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/8.0/8.0.0.md)
- Dedicated trim/AOT tests were still a draft PR for 8.1 on 17 Nov 2026 — [#4817](https://github.com/dotnet/SqlClient/issues/4817). 7.1.1 had an AOT compilation regression, fixed in 7.1.2 (#4889, issue search).
- An older Windows AOT failure report turned out to be a missing SNI DLL in the wrong output folder — [#1941](https://github.com/dotnet/SqlClient/issues/1941)

**Behaviour changes in 8.0**
- `MultiSubnetFailover` defaults to true for TCP, and an unprefixed remote host no longer falls back to Named Pipes. Pool wait now counts against `Connect Timeout` — [networking defaults](https://github.com/dotnet/SqlClient/blob/main/doc/networking-defaults.md)
- float16 vectors return `SqlVector<Half>` by default; `Vector Type Support=v1|off` changes this — [8.0.0 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/8.0/8.0.0.md)

**Encryption** — [encryption page](https://learn.microsoft.com/en-us/sql/connect/ado-net/encryption-and-certificate-validation)
- Defaults: `Encrypt=Mandatory`, `TrustServerCertificate=false`. A self-signed developer server therefore fails until the user trusts it.
- `Strict` needs TDS 8.0 (SQL Server 2022+) and ignores `TrustServerCertificate`.

**Entra modes** — [Entra page](https://learn.microsoft.com/en-us/sql/connect/ado-net/sql/azure-active-directory-authentication)
- Integrated, Interactive (MFA), Service Principal, Device Code, Managed Identity, Default, Workload Identity. Password is deprecated. `AccessToken`/`AccessTokenCallback` work without the Azure package.
- 7.0 added `SspiContextProvider` for custom Kerberos/NTLM — [7.0.0 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/7.0/7.0.0.md)

**Async problem with large values**
- [#593](https://github.com/dotnet/SqlClient/issues/593) is still open. The fix is opt-in: set both `Switch.Microsoft.Data.SqlClient.UseCompatibilityAsyncBehaviour` and `...UseCompatibilityProcessSni` to `false` before the first connection. Setting only one has no effect.
- 8.0 leaves the async defaults unchanged — [8.0.0-preview1 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/8.0/8.0.0-preview1.md). A production hang with both switches on was reported on 13 Nov 2026 — #593.

### Inferences
- In a .NET build, read results **synchronously on one dedicated thread per tab**. That avoids #593 and suits one-session-per-tab.
- Native SNI is the default on Windows and gives shared memory, named pipes and LocalDB. Managed SNI is mainly for other platforms.

### Gaps
- No official trimmed or AOT binary size was found.

---

## SMO, DacFx, SqlToolsService, ScriptDom: which to take, and what replaces them without .NET?

### Takeaway
In a Rust process take none of them directly. Use catalog queries instead of SMO, a small hand-written lexer instead of ScriptDom for splitting and highlighting, and an optional sidecar for DacFx. SMO and ScriptDom are MIT, so their logic and grammar can be studied and ported.

### Cited Findings

| Component | Latest | Licence | Size | Notes |
|---|---|---|---|---|
| [SMO](https://www.nuget.org/packages/Microsoft.SqlServer.SqlManagementObjects/181.48.0) | 181.48.0 (9 Dec 2026) | MIT | 7.76 MB net10.0 DLLs | needs SqlClient 6.1.8+, OleDb, WMI packages |
| [DacFx](https://www.nuget.org/packages/Microsoft.SqlServer.DacFx/170.6.60) | 170.6.60 (24 Nov 2026) | Microsoft licence, "Distributable Code" | 18.5 MB neutral, 80 MB with languages | needs MSBuild, MEF, App Insights, Azure Storage |
| [ScriptDom](https://www.nuget.org/packages/Microsoft.SqlServer.TransactSql.ScriptDom/180.154.0) | 180.154.0 (13 Nov 2026) | MIT | 6.96 MB, one DLL | no dependencies |
| [SqlToolsService](https://github.com/microsoft/sqltoolsservice/releases/tag/6.0.20261214.1) | 6.0.20261214.1 | [MIT](https://github.com/microsoft/sqltoolsservice/blob/main/license.txt) | 92.3 MB win-x64 zip | the JSON-RPC engine behind VS Code mssql |
| [SqlPackage](https://aka.ms/sqlpackage-windows) | 170.6.60 | not checked | 49.3 MB zip | command-line DacFx |
| [SqlParser](https://www.nuget.org/packages/Microsoft.SqlServer.Management.SqlParser/181.0.0) | 181.0.0 | Microsoft licence file | 27 MB package | binder/IntelliSense engine |

- DacFx terms allow redistribution inside an application that adds significant functionality, if you pass on equivalent terms and indemnify Microsoft *(license.txt inside the package)*. The GitHub repo is MIT, but the package is not.
- **Licence trap:** `Microsoft.SqlServer.Types` 170.1000.7 ships a licence file titled "PRE-RELEASE SOFTWARE LICENSE TERMS ... VNEXT COMMUNITY PREVIEW" that forbids publishing the software for others to copy — [package](https://www.nuget.org/packages/Microsoft.SqlServer.Types/170.1000.7). Probably a packaging mistake, but do not ship it without clarification. DacFx depends on it.
- SMO performance: by default SMO loads few properties, and touching others causes one query per object; `SetDefaultInitFields` is the documented fix — [MS guidance (old, still the model)](https://learn.microsoft.com/en-us/previous-versions/sql/sql-server-2012/ms162187(v=sql.110)). One user traced a query "for every column in every user table" — [MSSQLTips](https://mssqltips.com/sqlservertip/3639/improve-powershell-smo-performance-for-sql-server)
- SMO is improving: async initialisation, and source generators replacing some reflection — [CHANGELOG](https://github.com/microsoft/sqlmanagementobjects/blob/main/CHANGELOG.md)
- ScriptDom has no AOT/trim annotations, and its ANTLR scanner contains a reflection-based token creator *(code read)*. The full T-SQL grammar is public: `TSql180.g`, 35,838 lines — [repo](https://github.com/microsoft/SqlScriptDOM)

**Rust-side parsing options found**
- `sqlparser` 0.64.0 (Apache-2.0, 104M downloads), `sqruff-lib` 0.45.0 (Apache-2.0), `tree-sitter-sequel-tsql` 0.4.2, `tree-sitter-mssql` 1.1.1, `tree-sitter-tsql` 0.1.0 (MIT) — [crates.io search](https://crates.io/search?q=tsql). The T-SQL tree-sitter crates have very few downloads.
- Precedent for wrapping a .NET parser as a native DLL: `kql-language-tools` calls Microsoft's Kusto parser from Rust through a .NET Native AOT library — [docs.rs](https://docs.rs/crate/kql-language-tools/latest/source/src/ffi.rs)

### Inferences

| Need | Without .NET | Sidecar worthwhile? |
|---|---|---|
| GO splitting, highlighting, SQLCMD | own lexer (a few hundred lines) | No |
| Completion | own tolerant tokenizer plus metadata cache | No |
| Syntax check | server-side `SET PARSEONLY` / `SET NOEXEC` | No |
| Formatting, refactoring | `sqruff`, or ScriptDom compiled to a native DLL (needs a spike) | Maybe |
| Object Explorer | catalog queries | No |
| CREATE scripts for common objects | own scripter | No |
| Rare objects, full-database scripting | own scripter grows slowly | Yes, SMO |
| dacpac/bacpac, schema compare, publish | no realistic replacement | Yes, `SqlPackage.exe` |

- **Sidecar verdict: sensible, if it is optional.** Download it on first use, start it on demand, talk over stdio, kill it when idle. The core app keeps its size and start-up time. Do not put it on the path of connect, browse, query or simple scripting.
- Prefer running `SqlPackage.exe` as a plain child process over hosting SqlToolsService; it is a simpler contract for dacpac work.
- SMO and DacFx should be treated as not trimmable and not AOT-able (MEF, MSBuild, reflection).

### Gaps
- No official AOT statement for SMO or DacFx was found.
- Coverage of T-SQL by the Rust parsers was not tested.

---

## Executing scripts correctly

### Takeaway
Copy the design of Microsoft's own open-source engine: split on GO client-side, one non-pooled connection per tab, treat errors as ordered messages, and map error lines by adding the batch's start line. The lexer and executor are MIT.

### Cited Findings

**GO**
- GO is a client command. `GO [count]` repeats the batch. It cannot share a line with T-SQL, comments are allowed after it, and `GO;` is an error — [GO](https://learn.microsoft.com/en-us/sql/t-sql/language-elements/sql-server-utilities-statements-go)
- The MIT lexer recognises GO only at the start of a line (after spaces or tabs), case-insensitively. It handles nested block comments, line comments, and quoted text with doubled closing characters — [Lexer.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ManagedBatchParser/BatchParser/Lexer.cs)
- For `GO n`, a failed iteration is reported and the loop continues; cancellation stops it — [Batch.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/QueryExecution/Batch.cs)

**SET options and the plan cache**
- Plan-cache keys include ANSI_PADDING, ANSI_NULLS, ANSI_WARNINGS, CONCAT_NULL_YIELDS_NULL, QUOTED_IDENTIFIER, ANSI_NULL_DFLT_ON, ARITHABORT, plus language and date settings — [Sommarskog](https://www.sommarskog.se/query-plan-mysteries.html)
- Drivers and SSMS agree on all of these except **ARITHABORT: OFF for applications, ON in SSMS**. That gives SSMS its own cached plan and causes "slow in the app, fast in SSMS". With ANSI_WARNINGS ON, ARITHABORT has "zero" effect on results — same source. He advises unticking it in SSMS.
- Other SSMS defaults: ROWCOUNT 0, TEXTSIZE 2,147,483,647, no execution timeout, separator GO, and a check for open transactions when closing a tab — [SSMS options](https://learn.microsoft.com/en-us/ssms/menu-help/options-query-execution)

**Sessions**
- SSMS query editors use explicitly non-pooled connections, to keep the session ID and session state stable. Other features share the pool — [SSMS pooling](https://learn.microsoft.com/en-us/ssms/connection-pooling-sql-server-management-studio)
- `USE` is not available in Azure SQL Database or Fabric SQL database; you must reconnect — [GO page note](https://learn.microsoft.com/en-us/sql/t-sql/language-elements/sql-server-utilities-statements-go)
- The MIT engine detects database changes through message 5701 and hides that message — [Query.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/QueryExecution/Query.cs)
- `sys.dm_exec_sessions.open_transaction_count` reports open transactions (2012+) — [docs](https://learn.microsoft.com/en-us/sql/relational-databases/system-dynamic-management-objects/sys-dm-exec-sessions-transact-sql)

**Messages, errors, counts (.NET)**
- PRINT and severity ≤10 raise `InfoMessage`. With `FireInfoMessageEventOnUserErrors=true`, severity ≤16 also arrives as messages and the batch continues; 17+ still throws — [connection events](https://learn.microsoft.com/en-us/sql/connect/ado-net/connection-events). Microsoft's engine sets this to true — Query.cs
- You must advance through every result until `NextResult` returns false, or trailing errors and messages are lost — [8.0.0-preview1 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/8.0/8.0.0-preview1.md)
- Row counts come from `SqlCommand.StatementCompleted`, not from the reader — Batch.cs
- Line mapping: absolute line = server line + batch start line. For errors inside a procedure, keep the procedure's own line and append "[Batch Start Line n]" — Batch.cs
- User cancellation shows up as an error with class 11, number 0 — Batch.cs

**SQLCMD mode**
- SSMS supports `:r`, `:setvar`, `:connect`, `:on error`, `:out`, `:error`, `:exit`, `:quit`, `!!` and `GO n`. Others are ignored with a message. Variables are case-sensitive, and IntelliSense is off — [SSMS SQLCMD](https://learn.microsoft.com/en-us/ssms/scripting/sqlcmd-scripts-query-editor)

**Client statistics**
- SqlClient exposes 18 counters (rows, round trips, bytes, network time) through `StatisticsEnabled` / `RetrieveStatistics()` — [provider statistics](https://learn.microsoft.com/en-us/sql/connect/ado-net/sql/provider-statistics-sql-server)

### Inferences
- **Recommended default:** match SSMS (ARITHABORT ON) for familiarity, but show a visible one-click "run like my application" toggle. This is a real improvement over SSMS.
- In Rust, map this to: `BatchErrorMode::Continue`, `advance()` until `End`, `database_change_count()` instead of 5701, `has_active_transaction()` for the close-tab prompt, and a `CancelHandle` held by the UI.
- Treat `has_active_transaction()` as a hint and confirm with `@@TRANCOUNT` before closing a tab.
- No equivalent of `RetrieveStatistics` was found in `mssql-tds`; count rows, results, round trips and time yourself.
- Do not transparently reconnect a query tab. Temp tables, SET options and open transactions would vanish silently. Disable session recovery for tabs (`connect_retry_count = 0`).
- When the user runs a selection, add the selection's start line to error lines too.
- `!!` runs operating-system commands; keep SQLCMD mode off by default and warn on opened files.

### Gaps
- Whether SqlClient delivers NOWAIT messages immediately was not confirmed by a primary source.

---

## Streaming results without exhausting memory; rendering every type

### Takeaway
Decode straight into typed column pages, cap each cell, spill old pages to a temp file, and stop reading when the consumer falls behind. Format text only for visible cells.

### Cited Findings
- Microsoft's engine writes each row to a temp file as it is read and keeps only a list of row offsets in memory — [ServiceBufferFileStreamWriter.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/QueryExecution/DataStorage/ServiceBufferFileStreamWriter.cs), [ResultSet.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/QueryExecution/ResultSet.cs)
- Its cell caps, described as "de facto standard as per SSMS": 65,535 characters for text and binary, 2,097,152 for XML — [QueryExecutionSettings.cs](https://github.com/microsoft/sqltoolsservice/blob/main/src/Microsoft.SqlTools.ServiceLayer/SqlContext/QueryExecutionSettings.cs). Older SSMS docs agree, with XML options of 1, 2, 5 MB or unlimited — [2014 docs](https://learn.microsoft.com/en-us/previous-versions/sql/2014/database-engine/options-query-results-sql-server-results-to-grid-page?view=sql-server-2014)
- FOR XML and FOR JSON results arrive as many rows under fixed column names (`XML_F52E2B61-18A1-11d1-B105-00805F49916B`, `JSON_F52E...`) and must be joined — ResultSet.cs
- .NET: `CommandBehavior.SequentialAccess` with `GetStream`, `GetTextReader`, `GetXmlReader`; columns must be read in order — [streaming](https://learn.microsoft.com/en-us/sql/connect/ado-net/sqlclient-streaming-support)
- json is exposed as string or `SqlJson` — [json](https://learn.microsoft.com/en-us/sql/connect/ado-net/sql/json-data-sql-server). Vectors are shown as JSON arrays — [vector](https://learn.microsoft.com/en-us/sql/connect/ado-net/sql/vector-data-sql-server)
- Community UDT decoder without native DLLs: `dotMorten.Microsoft.SqlServer.Types` 2.5.0, Apache-2.0, last published 2022 — [NuGet](https://www.nuget.org/packages/dotMorten.Microsoft.SqlServer.Types/2.5.0)

### Inferences (design)
- **Pages:** about 4,096 rows per page; fixed-width types in plain arrays with a null bitmap; strings and binary as offsets plus one byte arena. Keep UTF-16 or codepage bytes raw and convert on display.
- **Caps:** store the first 64 KB of a cell plus its true length, skip the rest of the value on the wire, and re-fetch on demand.
- **Spill:** keep a memory budget per tab (for example 256 MB), then write whole pages to a delete-on-close temp file.
- **Backpressure:** a bounded channel between reader and store. When it is full, stop reading; TCP flow control then pauses the server. Side effect: the server shows ASYNC_NETWORK_IO and may hold locks, so show "paused" and offer cancel.

| Type | Rendering rule |
|---|---|
| datetime2, time, datetimeoffset | use the column's scale; 100 ns precision; never convert to local time |
| datetime | 1/300 s ticks; round to .000/.003/.007 |
| decimal(38) | 128-bit integer plus scale. .NET `decimal` overflows; use `SqlDecimal` |
| money | scaled 64-bit integer, four decimals; never via float |
| float, real | shortest round-trip text for copy/export |
| varbinary | 0x hex, truncated for display |
| xml, json | raw text; pretty-print only in a viewer |
| vector | JSON array, elided in the grid |
| hierarchyid, geography, geometry | decode the documented binary format to `/1/2/` or WKT; until then show hex and offer a server-side `.ToString()` |
| sql_variant | show the value; base type in the tooltip |
| other CLR UDT | hex, with the type name from metadata |

### Gaps
- SSMS 22's current maximum for non-XML cells was not confirmed; forum posts say it was raised to about 2 million.
- The CLR UDT binary specification was not reviewed.

---

## Object Explorer and IntelliSense metadata at scale

### Takeaway
Load a whole database's names in a few set-based queries, cache them, and refresh using `modify_date` plus an ID comparison. Expect partial visibility and treat it as normal.

### Cited Findings
- `sys.objects.modify_date` changes on ALTER, and for tables and views also when an index is created or altered — [sys.objects](https://learn.microsoft.com/en-us/sql/relational-databases/system-catalog-views/sys-objects-transact-sql)
- Catalog views return only objects the user owns or has some permission on; others are silently missing. `VIEW DEFINITION` widens this, and SQL Server 2022 adds `VIEW SECURITY DEFINITION` and `VIEW PERFORMANCE DEFINITION` — [metadata visibility](https://learn.microsoft.com/en-us/sql/relational-databases/security/metadata-visibility-configuration)
- `sys.sql_expression_dependencies` needs VIEW DEFINITION on the database plus SELECT on the view, by default only `db_owner`. IDs are NULL for cross-database and caller-dependent references, and temp tables are not tracked — [docs](https://learn.microsoft.com/en-us/sql/relational-databases/system-catalog-views/sys-sql-expression-dependencies-transact-sql)
- `SERVERPROPERTY('EngineEdition')`: 2 Standard, 3 Enterprise, 4 Express, 5 Azure SQL Database, 6 Synapse, 8 Managed Instance, 11 Synapse serverless or Fabric, 12 Fabric SQL database — [SERVERPROPERTY](https://learn.microsoft.com/en-us/sql/t-sql/functions/serverproperty-transact-sql)
- Azure SQL always reports version `12.00.xxxx`, so version checks for new features are wrong there — [SqlClient 7.1.0 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/7.1/7.1.0.md)
- Fabric Warehouse lacks triggers, synonyms, `SET ROWCOUNT`, `SET TRANSACTION ISOLATION LEVEL`, FOR XML and vector — [surface area](https://learn.microsoft.com/en-us/fabric/data-warehouse/tsql-surface-area). Fabric SQL and Warehouse require Entra sign-in — [lifecycle page](https://learn.microsoft.com/en-us/sql/connect/ado-net/sqlclient-driver-support-lifecycle)
- `sys.dm_exec_describe_first_result_set` with browse information returns source table, unique-key membership and updatability, useful for an editable grid — [docs](https://learn.microsoft.com/en-us/sql/relational-databases/system-dynamic-management-objects/sys-dm-exec-describe-first-result-set-transact-sql)
- SMO 181 requires SQL Server 2008 or later — [CHANGELOG](https://github.com/microsoft/sqlmanagementobjects/blob/main/CHANGELOG.md)

### Inferences (design; SQL untested)
```sql
-- 1. All names in one round trip
SELECT o.object_id, o.schema_id, o.name, o.type, o.parent_object_id, o.modify_date
FROM sys.objects AS o WHERE o.is_ms_shipped = 0;

-- 2. All columns (IntelliSense); stream it, in the background
SELECT c.object_id, c.column_id, c.name, c.user_type_id, c.system_type_id,
       c.max_length, c.precision, c.scale, c.is_nullable, c.is_identity, c.is_computed
FROM sys.columns AS c JOIN sys.objects AS o ON o.object_id = c.object_id
WHERE o.is_ms_shipped = 0;

-- 3. Incremental refresh
SELECT COUNT_BIG(*), MAX(modify_date) FROM sys.objects WHERE is_ms_shipped = 0;  -- cheap probe
SELECT object_id, schema_id, name, type, modify_date FROM sys.objects
WHERE modify_date >= @last_seen AND is_ms_shipped = 0;                           -- changed
SELECT object_id FROM sys.objects WHERE is_ms_shipped = 0;                       -- find drops
```
- `modify_date` does not reveal drops, so compare ID sets. It is server local time; store the server's own value and use `>=`.
- Load names on expand, columns in the background, and module text, parameters and dependencies only on demand.
- Virtualise the tree and filter client-side. Tens of thousands of names are only a few megabytes.
- Use a separate metadata connection with a short `LOCK_TIMEOUT`, so a blocked schema lock never freezes the UI.
- Gate features on EngineEdition first, then version, then whether the catalog column exists.
- Suggested support floor: SQL Server 2016+ best effort, 2017+ tested. Azure SQL Database needs one connection per database.
- `COL_NAME`/`OBJECT_NAME` calls per row are slower than joins; join to `sys.schemas` and `sys.types` client-side from cached lists.

### Gaps
- No timing data for these queries on very large databases; measure with a generated 50k-object schema.

---

## Scripting objects without SMO

### Takeaway
Modules (procedures, views, functions, triggers) are easy. Tables are where the work is. Build a scripter for common tables, detect unsupported features, and say so rather than emit a wrong script.

### Cited Findings
- `sys.sql_modules` gives the exact source text plus `uses_ansi_nulls` and `uses_quoted_identifier`, which must be re-emitted. `definition` is NULL for encrypted modules — [sys.sql_modules](https://learn.microsoft.com/en-us/sql/relational-databases/system-catalog-views/sys-sql-modules-transact-sql)
- After `sp_rename` the stored definition keeps the **old** name, so a naive script recreates the wrong object — [sp_rename](https://learn.microsoft.com/en-us/sql/relational-databases/system-stored-procedures/sp-rename-transact-sql)
- SMO's own table scripter alone is 5,176 lines, a fair measure of the full problem — [tablebase.cs](https://github.com/microsoft/sqlmanagementobjects/blob/main/src/Microsoft/SqlServer/Management/Smo/tablebase.cs)

**Sources to learn from**

| Project | Licence | Use |
|---|---|---|
| [SMO](https://github.com/microsoft/sqlmanagementobjects) (`Smo/`, `SqlEnum/xml/`) | MIT | best reference; may be ported |
| [SchemaZen](https://github.com/sethreno/schemazen) | MIT | small, readable catalog scripter in C# |
| [sqldef](https://github.com/sqldef/sqldef) | MIT (parser part separate) | compact Go catalog queries |
| [DBeaver](https://github.com/dbeaver/dbeaver) | Apache-2.0 | metadata for many versions |
| [mssql-scripter](https://github.com/microsoft/mssql-scripter) | MIT | wraps SMO; use for comparing output |
| [OpenDBDiff](https://github.com/OpenDBDiff/OpenDBDiff) | **GPL-2.0** | read only; do not copy into a non-GPL app |
| [sp_GenerateTableDDLScript](https://github.com/EitanBlumin/sp_GenerateTableDDLScript) | not checked | T-SQL approach |

### Inferences — table edge cases, in suggested order
1. Types: alias types vs base types; `nvarchar` length is bytes ÷ 2; `-1` means max; collation only when it differs from the database.
2. IDENTITY seed/increment and NOT FOR REPLICATION; computed columns and PERSISTED; ROWGUIDCOL; SPARSE.
3. Defaults and checks: system-named or not (`is_system_named`), disabled, untrusted (`WITH NOCHECK`).
4. Keys and indexes: key order, DESC, INCLUDE, filter, fill factor, compression, filegroup or partition scheme, UNIQUE constraint vs index.
5. Foreign keys: scripted after all tables, because of cycles; cascade actions; disabled/untrusted state.
6. Columnstore (ordered), XML, spatial, full-text, json and vector indexes.
7. Temporal tables and history table, ledger, memory-optimised, graph node/edge, FILESTREAM/FileTable, external tables, masking, Always Encrypted columns.
8. Extended properties, permissions, triggers and their enabled state.
- **Testing:** script → create in an empty database → script again → compare, and also compare with SMO output in CI. SMO as a test-only dependency costs users nothing.
- Emit `-- not scripted: <feature>` when an unsupported feature is present.

### Gaps
- Licence of the widely used `sp_GetDDL` script was not verified.

---

## Plans, live statistics and activity monitoring

### Takeaway
All of it is plain T-SQL over two connections. Plans need `SHOWPLAN`; monitoring needs server-level state permission.

### Cited Findings
- Estimated plan: `SET SHOWPLAN_XML ON` must be the only statement in its batch; statements are then not executed — [docs](https://learn.microsoft.com/en-us/sql/t-sql/statements/set-showplan-xml-transact-sql)
- Actual plan: `SET STATISTICS XML ON`; results come back normally with plan XML after each statement — [docs](https://learn.microsoft.com/en-us/sql/t-sql/statements/set-statistics-xml-transact-sql). Both need SHOWPLAN on every database referenced.
- Plan result sets are recognised by the column name `Microsoft SQL Server 2005 XML Showplan` — ResultSet.cs. Microsoft's engine sends the SET ON and OFF as separate batches around the user's batches — Query.cs
- Live progress: poll `sys.dm_exec_query_profiles` from a second session — [docs](https://learn.microsoft.com/en-us/sql/relational-databases/system-dynamic-management-objects/sys-dm-exec-query-profiles-transact-sql)
- Lightweight profiling is **on by default from SQL Server 2019** and in Azure SQL Database; on 2016 SP1 and 2017 it needs trace flag 7412. It lacks CPU figures — [profiling](https://learn.microsoft.com/en-us/sql/relational-databases/performance/query-profiling-infrastructure)
- `sys.dm_exec_query_statistics_xml(session_id)` returns the in-flight plan. On 2016/2017 install KB 4078596 first, because of a possible access violation — same page
- `sys.dm_exec_query_plan_stats` returns the last actual plan if `LAST_QUERY_PLAN_STATS` is ON — same page
- Permissions: `VIEW SERVER STATE` up to 2019, `VIEW SERVER PERFORMANCE STATE` from 2022. Without it a user sees only their own session. In Azure SQL Database `sys.dm_exec_requests` is documented as limited to the current connection — [dm_exec_requests](https://learn.microsoft.com/en-us/sql/relational-databases/system-dynamic-management-objects/sys-dm-exec-requests-transact-sql)
- Licences: sp_WhoIsActive is **GPL-3.0** — [repo](https://github.com/amachanic/sp_whoisactive). First Responder Kit is MIT — [repo](https://github.com/BrentOzarULTD/SQL-Server-First-Responder-Kit)

### Inferences
- Activity view: join `sys.dm_exec_sessions`, `dm_exec_requests`, `dm_exec_sql_text`, `dm_os_waiting_tasks` and `dm_tran_locks` on demand; poll every 2–5 s only while visible.
- Always send `SHOWPLAN_XML OFF` in a cleanup path that also runs after cancel or error; otherwise later queries silently do not execute.
- Launch user-installed diagnostic procedures; do not bundle sp_WhoIsActive in a non-GPL product.

### Gaps
- The Azure SQL Database wording on `dm_exec_requests` conflicts with common practice (`VIEW DATABASE STATE`); test it.

---

## Storing credentials and importing connections

### Takeaway
Store secrets in Windows Credential Manager, keep connection profiles in a plain file without secrets, and import server names rather than passwords.

### Cited Findings
- A Credential Manager secret is limited to 5×512 = 2,560 bytes — [CREDENTIAL structure](https://learn.microsoft.com/en-us/windows/win32/api/wincred/ns-wincred-credentiala)
- DPAPI ties data to the user's logon, usually on the same computer, and supports extra entropy — [CryptProtectData](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata)
- Rust: `keyring` 4.2.0, MIT/Apache-2.0 — [crates.io](https://crates.io/crates/keyring). The `windows-dpapi` crate describes itself as **machine-scope**, which is wrong for per-user secrets — [crates.io](https://crates.io/crates/windows-dpapi)
- SSMS 21/22 keep recent connections under `ConnectionMruList` in a private registry hive, `privateregistry.bin`, with DPAPI-protected blobs. Community tools read it, needing admin rights to load the hive — [VladDBA/SSMS-Tools](https://github.com/VladDBA/SSMS-Tools) (MIT; community source, not Microsoft)
- SSMS 22.9 (11 Aug 2026) added connection **import and export** in its dialog — [SSMS 22 notes](https://learn.microsoft.com/en-us/ssms/release-notes-22)
- Registered servers export to `.regsrvr` XML; passwords must be re-entered on import — [docs](https://learn.microsoft.com/en-us/ssms/register-servers/import-registered-server-information-sql-server-management-studio)
- Azure Data Studio retired on 28 Feb 2026 — [docs](https://learn.microsoft.com/en-us/azure-data-studio/settings). Its connections are in `%APPDATA%\azuredatastudio\User\settings.json` — [SMO class docs](https://learn.microsoft.com/en-us/dotnet/api/microsoft.sqlserver.management.registeredservers.azuredatastudioconnectionstore)
- VS Code mssql stores passwords under names starting `Microsoft.SqlTools|...` with `itemtype:` and `profile_id:` parts — [connectionStore.ts](https://github.com/microsoft/vscode-mssql/blob/main/extensions/mssql/src/models/connectionStore.ts)

### Inferences
- Import order by value and risk: SSMS export file, `.regsrvr`, Azure Data Studio and VS Code `settings.json`. Skip the SSMS hive; it is undocumented and needs elevation.
- Do not read other applications' passwords silently; ask the user to re-enter them.
- Entra tokens can exceed 2,560 bytes, so keep those in a user-scope DPAPI file.
- Never write passwords into logs, history or crash reports.

### Gaps
- The SSMS 22.9 export file format was not found documented; export one and inspect it.

---

## Local SQL Server for integration tests without Docker

### Takeaway
Use **SQL Server 2025 LocalDB from CU3 or later**, plus an optional Developer edition run for features LocalDB lacks. The original 2025 LocalDB installer is broken for vector and regular expressions.

### Cited Findings
- From SQL Server 2025, LocalDB comes with the Express download; the MSI is inside the installation media — [LocalDB](https://learn.microsoft.com/en-us/sql/database-engine/configure-windows/sql-server-express-localdb)
- The RTM 2025 MSI lacks `RegExpr.dll` and `vectorffi.dll`, so using REGEXP or VECTOR **crashes the server process**. CU3 (17.0.4025) fixes it. The CU3 package is about 400 MB; the extracted MSI about 65 MB — [ErikEJ](https://erikej.github.io/sqlserver/localdb/2026/03/13/localdb-sqlserver-2025.html)
- Silent install: `msiexec /i SqlLocalDB.msi /quiet /norestart` from an elevated prompt — same post
- A direct `SqlLocalDB.msi` link, which I believe is the 2022 version, still works and is 63,508,480 bytes — [MSI](https://download.microsoft.com/download/3/8/d/38de7036-2433-4207-8eae-06e247e17b25/SqlLocalDB.msi) (version not verified)
- LocalDB runs as the current user, has the same limits as Express, and does not support FILESTREAM, remote management or merge subscription; its instance collation is fixed — LocalDB page
- Express 2025 limits: 50 GB per database, 1 socket or 4 cores, 1,410 MB buffer pool — [editions](https://learn.microsoft.com/en-us/sql/sql-server/editions-and-components-of-sql-server-2025)
- 2025 offers Enterprise Developer and Standard Developer, both free for development and testing only — same page

| Option | Size | Install | Best for |
|---|---|---|---|
| LocalDB 2025 CU3+ | ~65 MB MSI | silent, admin once | default tests |
| Express 2025 | larger; not measured | service, admin | TCP, SQL logins |
| Developer 2025 | several GB (estimate) | service, admin | Agent, full features |

### Inferences
- Create one named instance per test run, then delete it. The first start is slow, so use a long connect timeout.
- LocalDB is reached through a named pipe. `mssql-tds` supports that; Tiberius would need manual pipe handling.
- LocalDB cannot cover TCP, TLS certificates or Strict encryption; use Express or Developer, or `mssql-mock-tds`, for those.
- Snapshot of this development machine: no LocalDB or Visual Studio C++ tools were found; .NET SDKs 10.0.405 and 11.0.101 and both stable Rust toolchains (MSVC and GNU) are installed. MSVC Rust builds need the C++ Build Tools for linking.

### Gaps
- The latest SQL Server 2025 cumulative update number as of December 2026 was not retrieved.

---

## Recommendation for a Rust client and its biggest risks

### Takeaway
**Choose `mssql-tds` (not the `mssql-rs` facade, not Tiberius), pinned to an exact version, behind a small driver trait.** The decision should be confirmed by a short spike, because the crate is young and its live-message behaviour is a known unknown.

### Cited Findings
- The facts behind this choice are cited in the driver sections above. The deciding ones: statement-level results and continue-on-error, native Strict/SSPI/LocalDB, json/vector/UDT metadata, and the `RowWriter` sink — [docs.rs](https://docs.rs/mssql-tds/0.5.0/mssql_tds/); versus Tiberius dropping INFO messages and lacking Strict — [Tiberius](https://github.com/prisma/tiberius)
- The facade documents that a single large row is materialised before delivery — [mssql-rs README](https://github.com/microsoft/mssql-rs/blob/main/mssql-rs/README.md). The lower-level crate avoids that with chunked reads.

### Inferences

| Checklist | mssql-tds 0.5.0 | Tiberius 0.13 | ODBC 18.7 | SqlClient 8.0 |
|---|---|---|---|---|
| Backing | Microsoft, GitHub only | community | Microsoft, supported | Microsoft, supported |
| Extra install | none | none | MSI, admin | .NET 10 (or bundled) |
| Row streaming | yes, zero-copy sink | yes, row objects | yes, block columnar | yes |
| Chunked large cells | yes | not found | yes | yes |
| PRINT/INFO | yes, at boundaries | **no** | yes, at boundaries | yes, event |
| Results after an error | yes (`Continue`) | not tested | yes | yes |
| Cancel | yes | open bug #459 | yes | yes |
| SSPI / Strict / LocalDB | yes / yes / yes | yes / no / manual | yes / yes / yes | yes / yes / yes |
| Entra interactive | opt-in feature | bring a token | yes | extension |
| json / vector native | yes / yes | no / no | partly checked / yes | yes / yes |
| MARS | main branch only | not found | yes | yes |

**Biggest risks, in order**
1. **API churn.** Five minor versions in 11 weeks. *Mitigation:* `=0.5.0`, one adapter module, planned upgrades.
2. **Late PRINT/NOWAIT messages.** *Mitigation:* a small patch exposing INFO tokens; ask upstream.
3. **No external contributions and best-effort support.** *Mitigation:* be ready to carry a fork; keep the trait narrow enough to swap in ODBC.
4. **Young protocol code.** Panics or desyncs on unusual input would kill a tab. *Mitigation:* one task per tab, catch panics, treat a dead connection as normal, fuzz with the mock server.
5. **Unproven speed.** *Mitigation:* benchmark against SqlClient before polishing.
6. **Loss of SMO/DacFx.** *Mitigation:* own scripter with round-trip tests; optional `SqlPackage` sidecar.
7. **Strict-by-default encryption** breaks older servers. *Mitigation:* set the mode explicitly and offer a clear certificate prompt.

**Spike before committing (2–3 days of developer effort, my estimate)**
1. Build on the chosen toolchain; record binary size.
2. Connect with Windows auth to LocalDB and to a TCP server with a self-signed certificate.
3. Run `RAISERROR('x',0,1) WITH NOWAIT; WAITFOR DELAY '00:00:05'` inside a NOCOUNT procedure; measure when the message appears.
4. `SELECT 1; RAISERROR('e',16,1); SELECT 2` — both results, correct order and line.
5. Cancel a long scan and a `WAITFOR`; reuse the connection.
6. Fetch 5 million mixed rows into column pages, and one 500 MB `varbinary(max)`; compare time and peak memory with synchronous SqlClient 8.0.
7. Read hierarchyid, geography, json, vector, sql_variant and decimal(38).

**Go/no-go:** if step 3 cannot be patched simply, or step 5 loses connections, use ODBC Driver 18 for the first release or build the engine on .NET 10 with SqlClient 8.0. If step 6 shows no clear advantage, choose the language on start-up, memory and UI grounds instead.

### Gaps
- All runtime claims in this section depend on the spike; none were measured here.
