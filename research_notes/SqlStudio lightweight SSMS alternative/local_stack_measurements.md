# Local stack measurements (first-party, 2026-12-22)

Measured on the development machine, not taken from published sources.

**Machine:** Intel Core Ultra 5 225H (14 cores), 64 GB RAM, Windows 11 Pro 10.0.26300. .NET SDK 10.0.405 / 11.0.101, runtimes 10.0.16 / 11.0.1. No Visual Studio or MSVC tools.

**Test app:** one 1200x800 window with a 50-node tree, a code editor (AvalonEdit 6.3.1.120 or AvaloniaEdit 12.0.0) holding 500 lines of highlighted T-SQL, and Microsoft.Data.SqlClient 8.0.0 instantiated but not connected. Release, win-x64, ReadyToRun, English satellites only. Avalonia 12.2.2.

## Size

| Variant | On disk | Zipped |
|---|---|---|
| WPF, .NET 10, framework-dependent | 6.8 MB | 2.9 MB |
| WPF, .NET 11, framework-dependent | 6.2 MB | 2.7 MB |
| WPF, .NET 10, self-contained | 160.8 MB | 67.3 MB |
| Avalonia, .NET 10, framework-dependent | 51.0 MB | 20.6 MB |
| Avalonia, .NET 10, self-contained, partial trim | 81.5 MB | 35.0 MB |
| Avalonia, .NET 10, Native AOT | build failed: platform linker not found | - |

Avalonia sizes exclude 100 MB of native `.pdb` files (libSkiaSharp, libHarfBuzzSharp) that a default publish copies to the output. With them the totals are 151.1 MB and 181.6 MB.
Framework-dependent sizes exclude the .NET Desktop Runtime, which must already be installed or be downloaded once.

## Startup and memory

Process start until first render, UI idle and a SqlConnection object created. Nine sequential launches; the median is over the last eight.

| Variant | First | Median | Min-max | Working set | Private |
|---|---|---|---|---|---|
| WPF .NET 10 framework-dependent | 1354 ms | 1042 ms | 744-1179 | 195 MB | 145 MB |
| WPF .NET 11 framework-dependent | 817 ms | 789 ms | 672-875 | 192 MB | 143 MB |
| WPF .NET 10 self-contained | 1053 ms | 1261 ms | 617-1892 | 195 MB | 145 MB |
| Avalonia .NET 10 framework-dependent | 1012 ms | 870 ms | 805-1117 | 179 MB | 112 MB |
| Avalonia .NET 10 self-contained, trimmed | 838 ms | 976 ms | 838-1311 | 172 MB | 110 MB |

## Limits of this data

- Noisy: other work was running on the machine, and ranges overlap. It does not support ranking the stacks on startup.
- One WPF self-contained launch did not exit within 6 s and was killed; cause not investigated.
- "First" is not a true cold start (no reboot, file cache possibly warm from the build).
- Unoptimised apps: no splash, no deferred loading, SqlClient loaded during startup.
- The two apps detect "first render" through different framework events, so small differences between WPF and Avalonia are not meaningful.
- Native AOT was not measured, so nothing here says how fast an AOT build would be.

## Other observation

NuGet restore reports NU1903 (high severity advisory GHSA-jhxf-6qff-p2jg) for `Microsoft.Bcl.Cryptography` 10.0.15, pulled in transitively by Microsoft.Data.SqlClient 8.0.0. The project should pin a patched version.

---

# Rust measurements (first-party, 2026-12-22)

Added after the brief changed to "performance decides the stack". Same machine. rustc 1.100.1, `x86_64-pc-windows-gnu`, release, thin LTO, `panic=abort`, stripped. Process start until the app reports its first frames drawn; first launch discarded, median of the next ten.

| App | Median | Min-max | Working set | Private | Exe |
|---|---|---|---|---|---|
| Raw Win32 + Direct2D/DirectWrite (`windows` 0.101) | 148 ms | 131-396 | 60 MB | 45 MB | 0.3 MB |
| egui/eframe 0.38.1 | 354 ms | 328-387 | 328 MB | 303 MB | 12.9 MB |
| Slint 1.19.1 (default renderer) | 446 ms | 384-1401 | 101 MB | 71 MB | 13.9 MB |

An earlier raw Win32 run of 12 launches gave a median near 130 ms (108-265).

## Limits

- The raw Win32 app only paints text. It has no real tree, editor, input handling or accessibility, so it is a floor, not a comparable app.
- Other compilers were running during these timings. Treat differences under about 100 ms as noise.
- The "first frame" signal differs by framework (third UI pass in egui, second render notification in Slint, first WM_PAINT in Win32).
- Three raw Win32 launches recorded a time but did not exit within 4 s. The test calls `process::exit` from inside a window message; the cause was not investigated.
- No SQL driver is linked into these apps, unlike the .NET ones, which create a SqlConnection object.

## Toolchain findings

- All of these built with the GNU toolchain already installed. No Visual Studio was needed.
- `mssql-tds` 0.5.0 compiles on `x86_64-pc-windows-gnu`. The test does not call it, so linking of its full code, connecting and speed are all unproven.
- `gpui_renderer_d3d11` 0.3.0 needs `fxc.exe` at build time and fails with "Failed to find the Windows SDK" without it. It honours `GPUI_FXC_PATH`. A 40-line stand-in that calls `D3DCompile` in the system `d3dcompiler_47.dll` compiled a GPUI shader successfully.
- The current `Microsoft.Windows.SDK.BuildTools` NuGet package (10.0.28000.3231) no longer contains `fxc.exe`.

---

# Final comparison round (use these numbers)

Supersedes the startup figures above. All six apps launched in interleaved rounds so each saw the same machine load; round one discarded, ten samples each. One unrelated compile was running (about 32% CPU load).

| App | Median | Min-max | Working set | Private | Program size |
|---|---|---|---|---|---|
| Rust, raw Win32/Direct2D | 116 ms | 105-127 | 60 MB | 46 MB | 0.3 MB |
| **Rust, GPUI 0.3 + gpui-kit 1.1** | **299 ms** | 275-321 | 104 MB | 66 MB | 34.5 MB |
| Rust, Slint 1.19.1 | 305 ms | 276-369 | 101 MB | 71 MB | 13.9 MB |
| Rust, egui 0.38.1 | 343 ms | 304-395 | 328 MB | 304 MB | 12.9 MB |
| WPF, .NET 11 (needs runtime) | 595 ms | 575-827 | 192 MB | 142 MB | 6.2 MB |
| Avalonia 12.2, .NET 10 (needs runtime) | 662 ms | 606-838 | 177 MB | 110 MB | 51.0 MB |

What each app contains:
- GPUI: the real gpui-kit code editor (line numbers, tree-sitter SQL highlighting, 500 lines) and tree component.
- WPF and Avalonia: a real highlighting editor, a tree, and a SqlConnection object.
- Slint and egui: a plain text box without SQL highlighting, and a list or collapsible headers.
- Raw Win32: painted text only.

Reading it:
- GPUI is about twice as fast to open as WPF and uses about half the private memory, while hosting a real editor.
- GPUI, Slint and egui overlap on startup. GPUI wins on what it already includes, not on launch time.
- GPUI misses the 250 ms first-frame target proposed in ui_stack.md by about 50 ms, before any tuning.
- The 34.5 MB GPUI executable is the largest of the Rust builds. Its contents were not analysed.
- Not measured: grid scrolling, typing latency, query throughput, true cold start, battery power, Native AOT.

GPUI was built with the GNU toolchain and the `GPUI_FXC_PATH` stand-in described above, so no Visual Studio or Windows SDK is strictly required.
