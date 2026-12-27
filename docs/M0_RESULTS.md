# M0 results

Measured on the development machine: Core Ultra 5 225H, 64 GB, Windows 11, 1920x1200 at 60 Hz and 125% scaling. Server: LocalDB 2025, 17.0.5075.4, instance `SqlStudioDev`. Driver: `mssql-tds` 0.5.0, GNU toolchain, release build. Code is in `spikes/`.

## Spike A: driver

| Check | Result |
|---|---|
| Connect to LocalDB with Windows sign-in | Pass, 11 ms |
| Results before and after an error, in order, correct lines | Pass |
| Error inside a procedure reports procedure name and line | Pass |
| `USE` and open transaction are visible to the client | Pass |
| Cancel `WAITFOR`, a CPU-heavy scan, and a streaming result | Pass: 7, 11 and 1 ms; connection still alive each time |
| Reuse the connection after cancel | Pass for `WAITFOR` and the scan; also used after the streaming cancel |
| Data types, including `decimal(38)`, `money`, `datetime2(7)`, `datetimeoffset`, `sql_variant`, `xml`, `hierarchyid`, `geography`, `json`, `vector` | Pass by inspection of one row |
| `RAISERROR ... WITH NOWAIT` in a plain batch | Pass, immediate |
| The same inside a procedure with `NOCOUNT ON` | **Fail unpatched:** arrives 2 s late, when the next message or the end arrives. SqlClient shows it at once. **Pass with our patch:** 0 ms and 2,013 ms, matching SqlClient |

### Reading 5 million rows, 8 mixed columns

| Driver | Total, 5 runs | First row | Peak working set |
|---|---|---|---|
| `mssql-tds` | 1.53-1.73 s | 0.4-1.0 ms | 612 MB |
| SqlClient 8.0.0 on .NET 10 | 2.81-3.18 s | 37-41 ms | about 1,260 MB |

Not an exact like-for-like test. The Rust sink skips assembling decimal and date values and keeps `varchar` as single bytes; the .NET side converts it to UTF-16. SqlClient's first row includes JIT time. Treat it as "clearly not slower".

### One 500 MB value

Read completely in 4.1-5.9 s, which includes the server building it. Peak working set 966 MB, because the simple test sink receives the whole value and then copies it. The product must use the driver's chunked reads for long values. Not compared with SqlClient.

### Cancelling very early (found later, in M1)

The checks above cancelled after 500 ms. Within about the first millisecond, two separate problems lost the connection or left the query running:

1. **Driver:** a cancel during the send made the driver treat a complete query as half sent, ask the server to ignore it, and wait for an answer that never came. Fixed by a second `LOCAL PATCH` in `send_query_batch`: the send is not cancellable.
2. **Server:** SQL Server ignores a cancel that arrives before it has begun the batch. `crates/tds` holds a cancel back until 50 ms after the start.

After both fixes: 2,000 cancels at eight delays from 0 to 45 ms, none lost, slowest 70 ms. Cancelling updates that took up to 1.8 s to undo gave no wrong answers.

**Do not repeat an unanswered cancel.** We tried it: after a slow undo, the second confirmation put every later answer one step out, so queries got the wrong results.

Tools: `cargo run --release -p tds --example cancel` and `--example cancel_rollback`.

### The live-message patch

About 30 lines in `vendor/mssql-tds/src/connection/tds_client.rs`, marked `LOCAL PATCH`. It adds `TdsClient::set_info_listener`, called as each message is read. Existing behaviour is unchanged. Every server message already passes through one function, so the patch should be easy to carry to new versions.

### Traps to remember

- `SqlTime.time_nanoseconds` holds 100-nanosecond units, not nanoseconds.
- `varchar` arrives as raw code page bytes. Decode with the column's collation.
- `money` prints through a float in debug output. Use the two integer parts.

## Spike B: grid

1,000,000 x 200 cells painted as one element, about 400 visible cells, 200 frames per case. Peak private memory 108 MB.

| Text drawing | Motion | Paint CPU p50 | Paint CPU p99 | Frame gap p99 |
|---|---|---|---|---|
| Shape every cell | Smooth scroll | 1.03 ms | 2.13 ms | 18.2 ms |
| Shape every cell | Random jump each frame | 5.39 ms | **18.49 ms** | **47.7 ms** |
| Shape every cell | Sideways | 1.09 ms | 2.20 ms | 36.4 ms |
| Glyph cache | Smooth scroll | 1.45 ms | 2.39 ms | 19.1 ms |
| Glyph cache | Random jump each frame | 1.82 ms | **2.63 ms** | **19.1 ms** |
| Glyph cache | Sideways | 2.13 ms | 2.29 ms | 19.4 ms |
| Glyph cache | Everything selected | 1.46 ms | 2.07 ms | 18.2 ms |

The screen runs at 60 Hz, so a perfect gap is 16.7 ms. The glyph cache never missed a frame.

**Decision:** cache glyphs for plain ASCII and shape everything else.

Paint CPU covers our drawing code only, not GPUI's own work or the GPU. It does not prove 144 Hz.

Only "everything selected" was tested for selection. Dragging with the mouse is written but nobody has tried it.

### Typing in gpui-kit's editor

150 real key events, one per frame, in the middle of the script. The text was checked afterwards: every key arrived.

| Highlighting | Lines | Key handling p50 | p99 | Frame gap p99 | Worst gap |
|---|---|---|---|---|---|
| None | 500 | 0.30 ms | 1.61 ms | 18.5 ms | 37.6 ms |
| None | 50,000 | 0.28 ms | 1.46 ms | 18.4 ms | 36.5 ms |
| Built-in SQL grammar | 500 | 2.57 ms | 4.72 ms | 18.7 ms | 22.5 ms |
| Built-in SQL grammar | 50,000 | 4.62 ms | 7.00 ms | 19.2 ms | 23.4 ms |

Script size does not matter without the grammar. This is handling time inside the app, not key-to-screen latency. The plain runs each had a single frame of about 37 ms.

### Executable size

| Build of the UI spike | Size |
|---|---|
| Baseline | 34.5 MB |
| Without the bundled icons | 34.5 MB, no change |
| Optimised for size, full LTO | 25.6 MB |
| **Without the bundled SQL grammar** | **21.2 MB**, about 8.5 MB gzipped |

**Decision:** leave the bundled grammar out. It adds 13 MB, slows typing, and fails on real T-SQL; `crates/tsql` replaces it.

The size-optimised build takes far longer to compile (about 12 minutes here, with other work running) and its speed was not measured.

## Spike C: T-SQL engine

Written as the real `crates/tsql`, since it has no UI or driver dependency.

| Check | Result |
|---|---|
| Caret cases, first set (written with the engine) | 47 of 47; 45 on the first run |
| Caret cases, second set (written afterwards, harder) | 30 of 30; 25 on the first run |
| Every case inside 30 combinations of broken SQL above and below | 2,310 of 2,310 |
| Every case cut at every position, caret at every position | No panics |
| Token boundaries against ScriptDom, 6 real scripts, about 276,000 tokens | Same except operators, which we keep whole on purpose, and 8 unexamined tokens |
| Statement starts against ScriptDom, about 12,000 statements | No unexplained difference left. It exposed two bugs our own tests had missed, both fixed |

Speed on an 839 KB script: lexing 1.4 ms, splitting 3.2 ms, full completion analysis 5.7 ms median and 7.0 ms worst. Scaled to 1 MB, lexing plus splitting is about 5.6 ms, slightly over the 5 ms goal. One analysis of a 503 KB script took 30.6 ms once and 5.7 ms on the same file later; treat as noise until it repeats.

Known limits: an unclosed quote or comment **above** the caret hides everything after it, as it does for the server. A line ending in `(` above the caret makes a following SELECT look like a subquery.

Deliberate differences from ScriptDom: `END`, `ELSE` and `BEGIN CATCH` start their own piece; the SELECT inside a view or cursor stays with its parent.

## Not done yet

- Any server other than LocalDB 2025
- TCP, certificates, encryption and older server versions
- Remote Desktop, second monitor, 150% scaling

### Update from M2: early cancels under load

The full test run failed now and then because a cancel had no effect. Two causes, both measured:

| Case | Before | Now |
|---|---|---|
| Our process gets no CPU for 60 to 120 ms before it sends | 21 of 24 cancels ignored | none, because the time counts from when the batch has been sent |
| Cancel while a 30-million-character script is being sent | connection lost | cancelled, connection kept |
| Three test suites at once on a busy computer, 120 early cancels per round | failed in 2 of 5 rounds | no failure in 29 rounds |

The hold is a margin, not a guarantee. If a server needs longer than that to begin a batch, Stop works from the second press on: it disconnects.
