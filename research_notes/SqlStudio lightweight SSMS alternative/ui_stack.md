# UI technology stack for a very fast, very small Windows SQL client (state: 22 December 2026)

Scope note: the brief changed mid-research. Raw performance now decides the stack, .NET has no preference, and Rust or newer options are welcome. The native options are therefore covered in most depth and .NET is the baseline.

How to read the evidence:
- **[LOCAL]** = measured by me on the dev machine (Core Ultra 5 225H, 64 GB, Windows 11 26300), using only the installed SDKs. No URL exists.
- **[snippet]** = seen only in a search-result summary, not read on the page. Lower confidence.
- Everything else was read on the cited page, from a raw file, or from a registry API. Long pages were read through a summarising fetch tool, so re-check any number before quoting it publicly.
- No source measures all candidates on one Windows machine. **Never compare numbers across different bullets as if they came from one test.**

## 1. Which stack should be chosen, ranked by performance, and what does each cost in productivity?

### Takeaway
Build in **Rust on GPUI 0.3 + gpui-kit/gpui-component 1.1, with a custom-drawn results grid**. It had the lowest stated memory in the one Windows test found, the fastest median first frame in a macOS test (no Windows launch figure exists), and it is the only native option here that already ships a dock, a multi-cursor folding code editor and a two-axis virtualised table. Pure Win32/Direct2D has a higher ceiling, but the editor, dock and tree would all have to be written. Avalonia 12 Native AOT is the best .NET fallback.

### Cited Findings
Ranking (the order is my judgement; the evidence is in sections 2-9):

| Rank | Stack | Best evidence for | Main evidence against | Productivity cost |
|---|---|---|---|---|
| 1 (ceiling) | Win32 + Direct2D/D3D11 custom UI (Rust `windows`/`windows-canvas`, or C++) | File Pilot-class: ~1.8 MB exe [snippet] | No controlled benchmark found; no ready editor, dock, tree or accessibility | **Highest.** Every control is yours |
| **2 (recommended)** | **Rust + GPUI 0.3 + gpui-kit 1.1 + custom grid** | 19-25 MB private working set on Windows; ~2.2-4.0 ms CPU per table frame; about ten DB clients already built on it | Pre-1.0 core, weekly kit releases, open Windows bugs, needs MSVC + Windows SDK | **High.** Rust plus one big custom control; the rest is ready-made |
| 3 | Rust + iced 0.14 | Best CPU frame times in two independent benchmarks | 133-152 MB on Windows; no release for 12 months; no virtualised table, no IDE-grade editor | Very high |
| 4 | Rust + egui 0.38 | Fast, simple, accessibility via AccessKit, `egui_table` for millions of rows | 185-189 MB on Windows; cost grows linearly per frame; no IDE-grade editor | High (quick start, slow finish) |
| 5 | Avalonia 12.2 Native AOT | 155 ms start on AC power (1 run), 10.5 MB installer with no runtime needed, 86 MB private | Free grid options are weak; SqlClient is not fully AOT-ready; needs the MSVC linker | **Medium** |
| 6 | Slint 1.19 | Lowest memory and CPU in a macOS bake-off | Text editor is a plain string box; table virtualises rows only; attribution or paid licence | High |
| 7 | WinForms .NET 10/11 + Scintilla + custom grid | 236-290 ms start and 12 MB private [LOCAL]; no MSVC needed | No trimming or AOT; dated look; needs the shared runtime | **Low-medium** |
| 8 | Qt 6 (Quick or Widgets) | Mature, row and column virtualised `TableView` | Slowest and heaviest in the macOS bake-off; C++ and LGPL/commercial licensing | Medium-high |
| 9 | WPF .NET 10/11 | Most mature editor and dock; 0.1 MB app | 422-461 ms on AC, about 1.9 s on battery; no trimming or AOT | **Lowest** |
| 10 | WinUI 3 (C# AOT, or Rust `windows-reactor`) | Native look; ~0.5 s with AOT | No stable grid; heavy runtime; `windows-reactor` is a preview | High |
| 11 | Tauri / WebView2 | 1 MB installer, Monaco/CodeMirror | 142 MB private, 360 MB working set, 7 processes, 561 ms on AC | Low |
| 12 | Electron | Fastest web tooling | 116 MB installer, 357 MB on disk, 143 MB private | Lowest for web developers |

Not ranked for lack of evidence: Xilem 0.5 (experimental), Flutter Windows, Zig, Odin, Rune (pre-release, but fast; see section 3).

### Inferences
- The two things users will feel are the results grid and typing. Both can be custom in GPUI while the dock, tree, menus, dialogs and editor shell come from the kit. That is why rank 2 beats rank 1 in practice.
- GPUI's proven weakness is many live elements (section 4). A grid made of one element per cell walks straight into it. A grid drawn as **one element that paints its own quads and text runs** avoids it. This is the most important design decision.
- Keep the core (TDS client, result store, metadata cache, T-SQL parser) in crates with no UI dependency. That limits the damage if GPUI has to be replaced.
- Suggested go/no-go spike before committing: main window with dock, tree, editor and a 1M x 200 grid, on this machine, release build. Suggested gates (my numbers, not sourced): first frame under 250 ms warm, private memory under 80 MB idle, grid scroll p99 under 7 ms, and no typing lag in a 50k-line script.
- What would change the ranking: if the spike shows GPUI Windows bugs that cannot be worked around, use Avalonia AOT with a custom-drawn grid. If avoiding MSVC Build Tools is a hard rule, use WinForms or WPF (section 8).

### Gaps
- No Windows benchmark covers GPUI, Avalonia, WPF and raw Direct2D together. Only a local spike can settle ranks 1-5.

## 2. .NET baseline: size, startup, memory, AOT and trimming

### Takeaway
Among .NET stacks, Avalonia Native AOT starts fastest and needs no runtime. WPF and WinForms cannot be trimmed or AOT-compiled at all, but WinForms is by far the lightest .NET option in memory.

### Cited Findings
Best single comparison: Dawloom, 10 Dec 2026, same 800x600 one-button app, Core i7-1185G7, 32 GB, Windows 11 26200, .NET SDK 10.0.401, median of 5 runs, start = exe launch to first frame — [Dawloom benchmark](https://dawloom.com/blog/tauri-vs-electron-vs-wpf-benchmark/)

| Build | Installer MB | On disk MB | Private MB | Working set MB | Start on AC, ms | Start on battery, ms |
|---|---|---|---|---|---|---|
| Rune (Rust, pre-release) | 4.82 | 13.75 | 55.4 | 61.9 | n/a | 109 |
| Avalonia 12.2 Native AOT | 10.48 | 35.37 | 86.2 | 105.1 | 155 (1 run) | 552 |
| Avalonia 12.2 framework-dependent | 7.98 | 27.17 | 105.7 | 149.1 | 797 | 3,645 |
| WPF .NET 10 framework-dependent | 0.10 | 0.16 | 61.5 | 106.7 | 461 | 1,908 |
| WPF self-contained folder | 42.69 | 139.55 | 61.3 | 106.3 | 422 | 1,948 |
| WPF self-contained single file | 55.55 | 61.82 | 115.9 | 198.1 | 557 | 2,482 |
| .NET MAUI (WinUI 3) framework-dependent | 12.61 | 65.95 | 116.1 | 192.4 | n/a | 2,701 |
| Tauri 2.12.7 | 1.07 | 3.03 | 141.6 | 359.5 | 561 | 1,203 |
| Electron 45.4.1 | 115.60 | 356.94 | 143.3 | 295.3 | 298 | 993 |

- Caveats on that table: on battery the CPU was held to about a third of its speed; Rune's timestamp is taken at the start of its first frame, which favours it; the author's company sells desktop development — [Dawloom benchmark](https://dawloom.com/blog/tauri-vs-electron-vs-wpf-benchmark/)
- **[LOCAL]** Framework-dependent window with a tree, tab and text box; not ReadyToRun; 10 runs each after a warm-up; process start to first render. The machine was busy, so the ranges are wide:

| Build | Median ms (min-max) | Working set MB | Private MB |
|---|---|---|---|
| WPF .NET 10.0.16 | 988 (681-2372) | 184 | 137 |
| WPF .NET 11.0.1 | 944 (528-1890) | 181 | 135 |
| WinForms .NET 10.0.16 | 290 (212-354) | 45 | 12 |
| WinForms .NET 11.0.1 | 236 (173-601) | 46 | 12 |

- **[LOCAL]** App output is about 0.2 MB. The shared runtimes on disk are 77 MB (NETCore.App 10.0.16) plus 96 MB (WindowsDesktop.App 10.0.16); .NET 11.0.1 is 84 + 96 MB.
- Older line-of-business numbers (April 2026, .NET 9, Windows App SDK 1.8, Ryzen 7): WPF cold ~1.8 s / warm ~0.9 s; WinUI 3 cold ~1.4 s / warm ~0.7 s / AOT ~0.5 s; idle working set ~185 MB vs ~155 MB; WinUI 3 AOT ~30 MB. **Stale versions** — [CTCO WinUI vs WPF](https://www.ctco.blog/posts/winui-vs-wpf-2026-practical-comparison/)
- Avalonia 11.2 on .NET 9: AOT ~25 MB and ~0.6 s, idle working set ~140 MB. **Stale version** — [CTCO Uno vs Avalonia](https://www.ctco.blog/posts/uno-platform-vs-avalonia-2026-cross-platform-dotnet-ui/)
- ReadyToRun on a real Windows Avalonia app cut main-to-first-frame from 2126-2374 ms to 1258-1508 ms, for a 12% larger folder — [GimmeCapture PR 178](https://github.com/HouseAlwaysWin/GimmeCapture/pull/178)
- WPF vs Avalonia 12.1.4 hosting the same Direct2D chart: WPF started ~190 ms sooner; Avalonia published smaller (104 vs 140 MB); author: "Performance does not decide between WPF and Avalonia" — [PR 170](https://github.com/kboss805/tmDataQualityAnalyzer/pull/170)
- Self-contained WPF can take 2-3 s on first launch after boot against 250-300 ms warm; the reporter blamed antivirus scanning and signatures stripped by ReadyToRun. Closed as not planned. **.NET 6 era** — [dotnet/runtime 78379](https://github.com/dotnet/runtime/issues/78379)

AOT and trimming status:
- WPF: "almost no WPF apps are runnable after trimming", so it is disabled in the SDK. WinForms: also disabled, because of built-in COM marshalling — [Known trimming incompatibilities](https://learn.microsoft.com/en-us/dotnet/core/deploying/trimming/incompatibilities)
- WPF lists "trimming and NativeAOT support" only as long-term vision, with no date; the roadmap page itself is stale — [WPF roadmap](https://github.com/dotnet/wpf/blob/main/roadmap.md)
- WinForms AOT is possible only through the community package WinFormsComInterop, last released June 2024 — [NuGet](https://www.nuget.org/packages/WinFormsComInterop)
- Avalonia documents Native AOT and warns that some third-party controls may not be compatible — [Avalonia Native AOT](https://docs.avaloniaui.net/docs/deployment/native-aot)
- Avalonia 12.0 shipped 7 April 2026 with compiled bindings on by default. Its headline startup claim (1,960 to 460 ms) is **Android**, not desktop — [Avalonia 12](https://avaloniaui.net/blog/avalonia-12). Current stable is 12.2.2, 15 Dec 2026 — [NuGet](https://www.nuget.org/packages/Avalonia)
- WinUI 3 has supported Native AOT since Windows App SDK 1.6; Microsoft measured 50% faster start and ~2x smaller self-contained packages on a sample app — [Windows blog, 2024](https://blogs.windows.com/windowsdeveloper/2024/09/04/whats-new-in-windows-app-sdk-1-6/). Current stable is 2.7.2, 8 Dec 2026 — [NuGet](https://www.nuget.org/packages/Microsoft.WindowsAppSDK)
- SqlClient 8.0.0 (26 Nov 2026) reduces AOT warnings but states "this is not full-driver Native AOT support" — [SqlClient 8.0.0 notes](https://github.com/dotnet/SqlClient/blob/main/release-notes/8.0/8.0.0.md)

### Inferences
- Framework-dependent Avalonia starts slowly most likely because its own assemblies are JIT-compiled, while WPF's come precompiled in the shared runtime. Avalonia is only attractive here with AOT or ReadyToRun.
- Memory for the same toolkit varies by machine (WPF 61 MB there, 137 MB here). GPU driver, DPI and window size are likely causes. Treat absolute numbers as machine-specific.

### Gaps
- No desktop Avalonia 12 AOT figure beyond Dawloom's single AC run.
- SMO's AOT status was not established.

## 3. Rust and other native options: status, size, startup and memory

### Takeaway
On Windows, GPUI-based builds used 19-26 MB of private working set where iced used 133-152 MB and egui 185-189 MB in the same test. Real GPUI database clients idle around 100-133 MB and ship as 10-32 MB installers.

### Cited Findings
Versions and licences (crates.io, 22 Dec 2026):

| Crate | Latest stable | Licence | Note |
|---|---|---|---|
| [gpui](https://crates.io/crates/gpui) | 0.3.0, 9 Dec 2026 | Apache-2.0 | Previous release was 0.2.2, Oct 2025 |
| [gpui-component](https://crates.io/crates/gpui-component) / [gpui-kit](https://crates.io/crates/gpui-kit) | 1.1.0, 21 Dec 2026 | Apache-2.0 | 1.0.0 was 14 Dec; weekly releases before that |
| [slint](https://crates.io/crates/slint) | 1.19.1, 24 Nov 2026 | GPL-3.0, royalty-free 2.0, or commercial | |
| [egui](https://crates.io/crates/egui) | 0.38.1, 15 Dec 2026 | MIT/Apache-2.0 | |
| [iced](https://crates.io/crates/iced) | 0.14.0, 7 Dec 2025 | MIT | No release for a year |
| [xilem](https://crates.io/crates/xilem) | 0.5.0, 3 Dec 2026 | Apache-2.0 | ~5,500 downloads in 90 days |
| [windows](https://crates.io/crates/windows) | 0.101.0, 30 Nov 2026 | MIT/Apache-2.0 | |
| [windows-reactor](https://crates.io/crates/windows-reactor) / [windows-canvas](https://crates.io/crates/windows-canvas) | 0.101.0, 30 Nov 2026 | MIT/Apache-2.0 | First real release Sept 2026 |

**Windows memory test** (29-31 Oct 2026, Windows 11, two-window scene, 400 updates, median of 3 rounds; CPU and GPU models not stated) — [rust-ui-benchmark-windows](https://github.com/kkRelation/rust-ui-benchmark-windows)

| Framework | Private working set, hidden / workload MB | Workload CPU % | Warm show ms |
|---|---|---|---|
| gpui-kit 0.8.1 | 19.0 / 24.8 | 0.656 | 284 |
| gpui-fast 0.1.12 | 20.4 / 25.9 (11.0 MB exe) | 0.325 | 319 |
| iced 0.14.0 | 133.3 / 152.0 | 0.327 | 330 |
| egui 0.37.0 (wgpu) | 184.9 / 189.0 (14.2 MB exe) | 0.325 | 254 |
| Slint 1.16.1 (FemtoVG) | not in text | 1.304 | 419 |

- Warm show times include OS transitions and 5 ms polling, so they are not framework startup — same source.

**macOS bake-off** (M4 Max, 100,000 rows, 15 fresh processes, Sept 2026): first frame median GPUI 0.2.2 152.5 ms, AppKit 155.1, egui 158.1, Slint 190.2, Qt 6 Widgets 201.8. Peak RSS: Slint 117.6 MiB, egui 121.7, GPUI 125.5, Qt 214.5. Binary: GPUI 3.8 MiB, Slint 9.1, egui 9.3, Qt 0.1 plus 22+ MiB runtime. GPUI used the most CPU of the Rust three (4.06 s vs 0.94-1.17 s). Single tester, promotional tone, **not Windows** — [Zed discussion 63832](https://github.com/zed-industries/zed/discussions/63832)

- Approximate hello-world binaries, mixed build conditions, published by the GPUI Kit project: egui ~5 MB, iced ~11, GPUI Kit ~12, Qt 6 ~20, Slint ~21 — [GPUI Kit comparison](https://gpui-kit.com/docs/comparison/)

**Shipped apps on GPUI** (Windows x64 release assets read 22 Dec 2026):

| App | Download | Measured behaviour |
|---|---|---|
| [Zed 1.33.0](https://github.com/zed-industries/zed/releases) | 67.9 MB installer | Idle 180-222 MB, platform unstated [snippet] — [tech-insider](https://tech-insider.org/zed-vs-vscode-2026/) |
| [Locus 0.7.0](https://github.com/sao-coding/locus/releases) (Windows-only, supports SQL Server) | 20.2 MB installer, 96.6 MB exe | Idle ~100 MB; ~360 MB with 1M x 12 rows, back to ~107 MB after close; loads 1M rows in 1.5-1.7 s vs DBeaver 2.9 s. i5-14400F, Windows 11, one observation — [README](https://github.com/sao-coding/locus) |
| [DBDelve 0.3.6](https://dbdelve.github.io/) (supports SQL Server) | not stated | Launch to connected window 1.13 s vs DBeaver 5.20 s; idle 133 MB vs 606 MB. Platform not stated |
| [TableX 0.1.24](https://github.com/tablex-org/tablex/releases) | 32.2 MB installer | none |
| [dbento 0.6.0](https://github.com/PhongGuy/dbento/releases) (supports SQL Server) | 32.2 MB installer | Windows package untested by its author — [README](https://github.com/PhongGuy/dbento) |
| [sql-honcho 0.1.0](https://github.com/nonagon-io/sql-honcho/releases) | 9.5 MB installer | none |

- For scale: [HeidiSQL 12.23](https://github.com/HeidiSQL/HeidiSQL/releases) 17.4 MB, [DBeaver CE 26.3.1](https://github.com/dbeaver/dbeaver/releases) 114 MB, [Beekeeper Studio 6.3.6](https://github.com/beekeeper-studio/beekeeper-studio/releases) (Electron) 269 MB, [DBX 0.6.84](https://github.com/t8y2/dbx/releases) (Tauri) 35.4 MB, [Notepad++ 8.9.9.1](https://github.com/notepad-plus-plus/notepad-plus-plus/releases) (Win32 + Scintilla) 6.7 MB.

**Other options**
- `windows-reactor`: declarative WinUI 3 from Rust. "Reactor is a preview; public APIs may change." Apps use an installed Windows App Runtime (2.6.4) by default, or a self-contained build — [readme](https://github.com/microsoft/windows-rs/blob/master/crates/libs/reactor/readme.md)
- `windows-canvas`: safe Direct2D drawing that can host a swap chain in a plain window or inside Reactor — [readme](https://github.com/microsoft/windows-rs/blob/master/crates/libs/canvas/readme.md)
- Rune (anomalyco): own GPU renderer, DirectWrite and UI Automation on Windows, MIT, "pre-release"; overlays, extra windows and native menus reportedly missing [snippet] — [review](https://braindetox.kr/en/posts/rune_rust_native_gpu_ui_framework.html). Fastest start in Dawloom's test (109 ms on battery).
- Slint: free for proprietary desktop apps if attribution is shown (about screen, splash screen or web badge); embedded use is excluded; otherwise commercial [snippet] — [licence text](https://unpkg.com/slint-ui@1.12.0/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md), [pricing](https://slint.dev/pricing)
- Xilem still calls itself experimental [snippet] — [repo](https://github.com/linebender/xilem)
- C/C++ custom UI: File Pilot beta is a ~1.8 MB C executable with its own renderer [snippet] — [Windows Forum review](https://windowsforum.com/threads/file-pilot-review-a-fast-keyboard-first-windows-file-manager.379886/). DearSQL is a C++/Dear ImGui database client rendering through DirectX 11 [snippet] — [listing](https://hnshowcase.com/post/50083547/dearsql-a-native-database-client-in-c-with-dear-imgui)
- Flutter: a desktop windowing API now exists — [Flutter blog](https://flutter.dev/blog/desktop-windowing-apis); Impeller is being enabled on Windows with rendering differences [snippet] — [Juejin](https://juejin.cn/post/7661123972889559046)

### Inferences
- The 19 MB vs 185 MB gap probably reflects GPUI's direct D3D11 renderer against wgpu's Vulkan/D3D12 stack. It fits a Linux report where dropping the GPU path was the main cause of a 135 to 30 MB fall — [Sarrade](https://trystan-sarrade.com/article/rust-gui-135mb-to-30mb-egui-to-slint/)
- Real apps idle at 100+ MB, not 20 MB. Grammars, fonts, caches and drivers dominate, so 60-100 MB idle is a realistic target for SqlStudio.
- A 10-20 MB installer is realistic. Tree-sitter grammars "together add tens of megabytes" ([editor docs](https://gpui-kit.com/component/editor/)), so enable only SQL.

### Gaps
- No Windows cold-start number for GPUI. The bake-off is macOS; the Windows test measures show/hide, not launch.
- No size, startup or memory data for `windows-reactor`, Flutter Windows, Zig or Odin. I found no database client in Zig, Odin or Direct2D.

## 4. Frame time on huge grids and input latency

### Takeaway
GPUI tables cost about 1.4-4.0 ms of CPU per frame on Windows, inside a 144 Hz budget. But stock GPUI degrades badly with thousands of live elements, so the grid must paint cells itself.

### Cited Findings
- **Windows, release, headless draw, gpui-component DataTable, 12 columns, after the merged fix** (30 Nov 2026) — [gpui-kit PR 4204](https://github.com/longbridge/gpui-kit/pull/4204). The reviewer did not reproduce it, and headless timing does not prove on-screen pacing.

| Rows | Scenario | Stock GPUI ms | gpui-fast ms |
|---|---|---|---|
| 20 | vertical scroll | 2.39 | 1.40 |
| 2,000 | vertical scroll | 3.98 | 2.13 |
| 2,000 | horizontal scroll | 3.97 | 2.82 |

- **Linux, i9-13900K + RTX 3080 Ti, Nov 2026** — [zortax benchmark](https://blog.zortax.de/posts/benchmarking-gui-frameworks). The author maintains a competitor (zgui) and says so.

| Framework | Hover at 3.5k elements, ms | Hover at 33k elements, ms | Missed 144 Hz refreshes at 1k rows |
|---|---|---|---|
| iced 0.14 | 1.4 | 3.2 | 0% |
| egui 0.37 | 4.0 | 25.4 | 50% |
| gpui-fast 0.1.19 | 6.4 | 55.5 | 67% |
| GPUI (kit 0.11) | 11.7 | 118.9 | 83% |
| Tauri + Solid | 3.1 | 4.3 | 28% |

- In the same test, **virtualised lists of 1M rows** missed 0% of refreshes on glide for every framework, and memory stayed flat. Tauri stopped at row 645,000 because of an element height cap — same source.
- CPU-only update times on a virtual macOS M4: scroll frame iced 0.10 ms, egui 0.55, GPUI 3.79, Slint 4.23; select row iced 0.37, egui 3.50, Slint 6.62, GPUI 10.68. No repository was published — [HN comment](https://news.ycombinator.com/item?id=50390881)
- macOS bake-off, 100k rows, scroll p99: GPUI 8.29 ms, Qt 10.93, egui 11.68, Slint 13.82 — [Zed discussion 63832](https://github.com/zed-industries/zed/discussions/63832)
- `gpui-fast` tracks official GPUI 0.3.0 and is selectable by a gpui-kit feature flag — [UPSTREAM file](https://github.com/longbridge/gpui-fast/blob/main/UPSTREAM), [gpui-kit](https://github.com/longbridge/gpui-kit). Its published gains are Linux-only [snippet] — [README](https://github.com/longbridge/gpui-fast/blob/main/README.md)
- **Input latency:** published figures conflict too much to use. Zed is quoted at ~2 ms, under 12 ms, ~43 ms and 58 ms by different sources [snippet] — [HN](https://news.ycombinator.com/item?id=39119835), [Kanopy](https://kanopylabs.com/blog/zed-vs-cursor-vs-vscode), [Koi, a competitor](https://koieditor.com/benchmarks/). Notepad++ averaged 4.3 ms on Windows in a roughly 11-year-old test [snippet] — [Fatin](https://pavelfatin.com/typing-with-pleasure/)

### Inferences
- A maximised 4K results grid can show 60 rows x 30 columns, or 1,800 cells, each of several elements. That lands in the 3.5k-element zone where stock GPUI takes ~12 ms per hover. One self-painting grid element removes the problem.
- Scroll position should be stored as a row index plus an offset, not as total pixels. As I understand it GPUI pixel values are 32-bit floats, and at 22 px per row the exact-integer range ends near 760,000 rows. Verify in the spike.

### Gaps
- No Windows keypress-to-pixel measurement exists for any candidate. Measure it in the spike.
- No published test uses thousands of columns.

## 5. Code editor components

### Takeaway
Of the editors checked, only the Scintilla family, Monaco/CodeMirror and GPUI Kit's editor offer multi-cursor, folding and completion together. AvalonEdit and AvaloniaEdit have a single caret. For SqlStudio, start with GPUI Kit's editor plus custom T-SQL language services.

### Cited Findings

| Component | Stack | Version / last activity | Licence | Multi-caret | Folding | AOT |
|---|---|---|---|---|---|---|
| GPUI Kit Editor | GPUI | 1.1.0, Dec 2026 | Apache-2.0 | Yes, plus column selection | Yes | n/a (native) |
| [Scintilla5.NET](https://www.nuget.org/packages/Scintilla5.NET) | WinForms; WPF via host | 7.1.1, Oct 2026 | MIT wrapper | Yes | Yes | WinForms blocks it |
| [AvalonEdit](https://www.nuget.org/packages/AvalonEdit) | WPF | 6.3.1.120, Apr 2025; last commit Dec 2025 | MIT | No | Yes | WPF blocks it |
| [AvaloniaEdit](https://www.nuget.org/packages/Avalonia.AvaloniaEdit) | Avalonia | 12.0.0, Apr 2026; last commit Nov 2026 | MIT | No | Yes, plus TextMate | Not documented |
| [Monaco](https://www.npmjs.com/package/monaco-editor) | WebView | 0.58.0 (80 MB unpacked) | MIT | Yes | Yes | n/a |
| [CodeMirror 6](https://www.npmjs.com/package/@codemirror/view) | WebView | view 6.44.4 (1.3 MB unpacked) | MIT | Yes | Yes | n/a |

- Table note: the folding and multi-caret entries for Scintilla, AvalonEdit folding, Monaco and CodeMirror are from background knowledge, not checked on a page here. Versions, dates and the .NET licences come from the registries.
- GPUI Kit editor: Ctrl+Alt+Up/Down and Alt+click add cursors; Alt+Shift+drag selects a block; folding follows the tree-sitter tree; completion and hover come from providers you supply — [editor docs](https://gpui-kit.com/component/editor/). The project says it is stable at 200K lines — [gpui-kit](https://github.com/longbridge/gpui-kit). A `tree-sitter-sql` feature exists in 1.1.0 — [crates.io](https://crates.io/crates/gpui-component/1.1.0)
- Single caret in AvalonEdit and AvaloniaEdit: `TextArea` exposes one `Caret` property — [AvalonEdit source](https://github.com/icsharpcode/AvalonEdit/blob/master/ICSharpCode.AvalonEdit/Editing/TextArea.cs), [AvaloniaEdit source](https://github.com/AvaloniaUI/AvaloniaEdit/blob/master/src/AvaloniaEdit/Editing/TextArea.cs)
- iced has a `TextEditor` with feature-gated highlighting; Slint's `TextEdit` is a string; egui uses a `TextBuffer` with a custom layouter — [GPUI Kit comparison](https://gpui-kit.com/docs/comparison/) (a competitor's table)
- Replit reported Monaco added 51 MB to its bundle, 5 MB compressed [snippet] — [Replit](https://replit.com/blog/codemirror)

### Inferences
- GPUI Kit's editor is good enough to start. The likely custom work is T-SQL: the generic SQL grammar will probably miss `GO`, `TRY/CATCH`, table hints and similar. Plan a hand-written T-SQL lexer for highlighting and completion, with tree-sitter for folding only.
- The 200K-line figure is a project claim. SSMS users do open large generated scripts, so test 50 MB files early.

### Gaps
- No independent large-file benchmark for any of these editors on Windows in 2026.
- SQL is not mentioned in the editor docs, so the quality of the bundled grammar for T-SQL is unknown.

## 6. Results grid: is a custom-drawn grid the usual answer?

### Takeaway
Yes. No ready-made grid in any candidate stack documents cell-range selection plus row and column virtualisation at this scale without caveats. Plan to write the grid whatever the stack.

### Cited Findings

| Grid | Rows / columns virtualised | Cell-range selection | Status |
|---|---|---|---|
| GPUI Kit DataTable | Yes / yes | **No.** "Columns and cells stay single-selection" | Active — [docs](https://gpui-kit.com/component/data-table/), [comparison](https://gpui-kit.com/docs/comparison/) |
| Avalonia TableView (12.1+) | Yes / **no**, "every column is always realized" | Not documented | Core, read-only — [docs](https://docs.avaloniaui.net/controls/data-display/structured-data/tableview) |
| Avalonia DataGrid | n/a | n/a | "Deprecated and only receives bug fixes" — [readme](https://github.com/AvaloniaUI/Avalonia.Controls.DataGrid) |
| Avalonia TreeDataGrid | Not stated | Cell mode exists | Paid, Avalonia Pro or higher — [docs](https://docs.avaloniaui.net/controls/data-display/structured-data/treedatagrid); an MIT community fork is at [12.0.0](https://www.nuget.org/packages/TreeDataGrid.Avalonia) |
| ProDataGrid 12.2.0.1 | Listed: both | Listed | MIT, one main author; best free Avalonia option — [intro](https://wieslawsoltes.github.io/ProDataGrid/articles/intro.html), [NuGet](https://www.nuget.org/packages/ProDataGrid) |
| WinUI 3 | n/a | n/a | No stable built-in grid; `TableView` is experimental — [CTCO](https://www.ctco.blog/posts/winui-vs-wpf-2026-practical-comparison/). Community [WinUI.TableView 1.5.2](https://www.nuget.org/packages/WinUI.TableView), MIT |
| egui_table 0.12 | Designed for millions of rows but "only hundreds of columns" [snippet] | Not documented | Active — [docs.rs](https://docs.rs/crate/egui_table/latest) |
| Slint StandardTableView | Rows only | Not documented | — [comparison](https://gpui-kit.com/docs/comparison/) |

- DBeaver does it with a custom grid: `LightGrid extends Canvas`, paints its own cells and draws only visible rows and columns. It still materialises the row array up front — [source](https://github.com/dbeaver/dbeaver/blob/devel/plugins/org.jkiss.dbeaver.ui.editors.data/src/org/jkiss/dbeaver/ui/controls/lightgrid/LightGrid.java)
- Storage matters as much as drawing. DBDelve holds 1M rows x 107 columns in 4.9 GB, DBeaver in 17 GB — [DBDelve](https://dbdelve.github.io/)

### Inferences
- Reuse from the kit: scrollbars, theme and menus. Write: the paint element, range selection model, column sizing, sticky header and row numbers, copy (TSV, CSV, INSERT) and keyboard navigation.
- Store results in typed columnar chunks with text in shared buffers, and format only the visible cells. Spill to disk above a memory limit.
- DBDelve's 4.9 GB is about 46 bytes per cell. Compact columnar storage should do much better for numeric data.

### Gaps
- I could not confirm how SSMS, DataGrip or HeidiSQL implement their grids; searches returned nothing usable.

## 7. Docking and tree components

### Takeaway
GPUI Kit's dock covers the need natively. On .NET, AvalonDock (WPF) and Dock (Avalonia) are both active, and only Dock works with Native AOT.

### Cited Findings
- **GPUI Kit dock:** resizable panels, draggable tabs, nested splits, edge docks, serialisable layout — [gpui-kit](https://github.com/longbridge/gpui-kit). 1.1.0 adds multi-selection to Table, List and Tree [snippet] — [1.1.0 notes](https://starstruk.ai/repository/longbridge/gpui-kit/release/v1.1.0)
- Open issue: in the dock example, dragging the splitter lags behind the mouse — [gpui-kit issues](https://github.com/longbridge/gpui-kit/issues)
- **AvalonDock (WPF):** 5.1.0, 26 Nov 2026, targets .NET 8-11, Ms-PL — [NuGet](https://www.nuget.org/packages/Dirkster.AvalonDock), [licence](https://github.com/Dirkster99/AvalonDock/blob/master/LICENSE)
- **Dock (Avalonia):** 12.2.0, 23 Nov 2026, MIT — [NuGet](https://www.nuget.org/packages/Dock.Avalonia). Native AOT publishing broke in 12.1.0.8 and was fixed in 12.1.0.10 (Oct 2026) [snippet] — [issue 1179](https://github.com/wieslawsoltes/Dock/issues/1179), [release](https://github.com/wieslawsoltes/Dock/releases/tag/v12.1.0.10)
- **WinUI 3:** community [WinUI.Dock 2.2.0](https://www.nuget.org/packages/WinUI.Dock), last released Dec 2025
- **egui:** [egui_dock 0.23](https://crates.io/crates/egui_dock), Dec 2026, MIT

### Inferences
- Floating a document into its own OS window is not mentioned for the GPUI Kit dock. If tear-off tabs are required, assume custom work.

### Gaps
- No evidence on tree performance with 100k+ objects in any stack.

## 8. Toolchain: are MSVC Build Tools needed, and can they be avoided?

### Takeaway
**Both leading options need MSVC and the Windows SDK, which this machine does not have.** Only framework-dependent or ReadyToRun .NET avoids them. The user must approve this install before the GPUI or AOT route can start.

### Cited Findings
- **GPUI:** requires the MSVC C++ build tools and a Windows 10/11 SDK. "These steps don't cover the GNU toolchain." Release builds call the SDK's `fxc.exe`; `GPUI_FXC_PATH` can point to it. A Direct3D 11 GPU is required and no software fallback is mentioned — [GPUI on Windows](https://gpui.rs/docs/platforms/windows/)
- GNU cross-builds exist but need shaders compiled separately on Windows [snippet] — [Hata](https://github.com/Latte-Night-Studio/Hata). Cross-compiling with no `fxc.exe` is an open issue — [gpui-kit issues](https://github.com/longbridge/gpui-kit/issues)
- **.NET Native AOT:** Microsoft lists Visual Studio 2022 or later with "Desktop development with C++" — [Native AOT docs](https://learn.microsoft.com/en-us/dotnet/core/deploying/native-aot/)
- The AOT build targets look for `vswhere.exe` and `vcvarsall.bat` and fail if they are missing, unless `IlcUseEnvironmentalTools=true`, which uses the linker and libraries already in the environment — [targets source](https://github.com/dotnet/runtime/blob/main/src/coreclr/nativeaot/BuildIntegration/Microsoft.NETCore.Native.Windows.targets)
- Smaller routes: a community script downloads only the MSVC compiler/linker and Windows SDK, and is used with that same property [snippet] — [gist](https://gist.github.com/mmozeiko/7f3162ec2988e81e56d5c4e22cde9977). `PublishAotCrossXwin` links Windows AOT binaries with `lld-link` and `xwin`, documented for Linux hosts — [repo](https://github.com/Windows10CE/PublishAotCrossXwin)
- Build Tools disk use: Microsoft gives only 2.5-210 GB for all of Visual Studio 2026, not for the C++ workload [snippet] — [requirements](https://learn.microsoft.com/en-us/visualstudio/releases/2026/vs-system-requirements)
- **[LOCAL]** The Rust `x86_64-pc-windows-msvc` toolchain is the default here and bundles `rust-lld`/`lld-link`; a GNU toolchain is also installed. No `link.exe` or `cl.exe` is on PATH.

### Inferences
- `lld-link` alone is not enough. The Windows SDK import libraries and MSVC C runtime libraries are still needed, plus `fxc.exe` for GPUI.
- Installing Build Tools with only the C++ x64 tools and one Windows SDK is the supported path. It is a developer-machine cost only; users never need it.

### Gaps
- AOT with `lld-link` + `xwin` on a **Windows** host is unverified.
- Build Tools licence terms and the exact size of a minimal install were not confirmed.

## 9. Windows maturity and breaking-change risk of GPUI

### Takeaway
GPUI is production-proven through Zed, but it is pre-1.0 and has open Windows bugs. The risk is manageable with exact version pins and a thin wrapper layer.

### Cited Findings
- "GPUI is pre-1.0 and evolves actively alongside Zed and Delta, so releases can include breaking API changes." It also tracks the latest stable Rust with no minimum-version promise — [GPUI README](https://github.com/zed-industries/gpui)
- GPUI moved to its own repository in December 2026. Zed keeps merge rights and has begun talks about sharing stewardship — [Zed blog](https://zed.dev/blog/gpui-own-repository)
- GPUI Kit pins the matching GPUI release and re-exports it, so apps need one dependency — [gpui-kit](https://github.com/longbridge/gpui-kit). 1.1 reported no breaking changes for 1.0 code [snippet] — [1.1.0 notes](https://starstruk.ai/repository/longbridge/gpui-kit/release/v1.1.0)
- Rendering: Zed built a DirectX 11 backend to run on almost all Windows versions, including VMs [snippet] — [Zed Windows report](https://zed.dev/blog/windows-progress-report)
- Accessibility: roles, labels and states are reported through AccessKit to Narrator — [GPUI accessibility](https://gpui.rs/docs/accessibility/). But UI Automation "Invoke" does not reach click handlers on Windows (open) — [GPUI issues](https://github.com/zed-industries/gpui/issues)
- IME: works on Windows in a 2025 survey [snippet] — [Boringcactus](https://www.boringcactus.com/2025/04/13/2025-survey-of-rust-gui-libraries.html), and a 2026 survey ranks GPUI Component among the best [snippet; page blocked] — [wybxc](https://blog.wybxc.cc/blog/rust-gui-survey-2026/). Ending composition on focus loss is an open bug — [gpui-kit issues](https://github.com/longbridge/gpui-kit/issues)
- Other open Windows issues (titles only): custom title-bar buttons start a window move; maximised windows open un-maximised from Explorer; display goes stale after moving monitors; Mica turns black on Windows 10 — [GPUI issues](https://github.com/zed-industries/gpui/issues)
- **gpui-fast has an open Windows bug where typed editor text is not painted until the window moves** — [gpui-kit issues](https://github.com/longbridge/gpui-kit/issues)
- Rivals: iced accessibility is still open work, egui documents AccessKit — [comparison](https://gpui-kit.com/docs/comparison/). `windows-reactor`: IME works, but Narrator misses text labels [snippet] — [wybxc](https://blog.wybxc.cc/blog/rust-gui-survey-2026/)
- Locus reaches SQL Server through a bundled Go helper (go-mssqldb), not a Rust driver; the README gives no reason — [Locus](https://github.com/sao-coding/locus). The Rust driver tiberius released 0.13.0 in Sept 2026 after a gap since July 2024 — [crates.io](https://crates.io/crates/tiberius)

### Inferences
- Start on stock GPUI. Keep `gpui-fast` as a build flag to test later, given the paint bug above.
- The SQL Server driver is as big a risk to the Rust route as the UI. Windows authentication, Entra ID, encryption modes and all T-SQL types need checking before the stack is final.
- SMO is .NET-only, so object scripting in Rust means writing catalog queries and script generation yourself. That is a real productivity cost that the UI comparison does not show.

### Gaps
- High-DPI and per-monitor behaviour is not documented on the Windows page. RDP and VM behaviour without a GPU is unconfirmed; DBAs often work over RDP, so test it.

## 10. .NET 10 LTS versus .NET 11 (only if a .NET stack is chosen)

### Takeaway
Support length no longer favours the LTS: both end on 14 November 2028. .NET 11 offers little for desktop startup, so either works.

### Cited Findings
- .NET 11: released 10 Nov 2026, STS, latest 11.0.1. .NET 10: released 11 Nov 2025, LTS, latest 10.0.16. **Both end support 14 Nov 2028** — [support policy](https://dotnet.microsoft.com/en-us/platform/support/policy/dotnet-core)
- WPF in .NET 11 lists bug fixes only: a self-contained launch fix, DWM crash and Fluent backdrop fixes. No startup or AOT item (page last updated at RC 1) — [WPF .NET 11](https://learn.microsoft.com/en-us/dotnet/desktop/wpf/whats-new/net110)
- Runtime: x64 now requires x86-64-v2, ReadyToRun code targets v3 (AVX2), default comparers are precompiled in ReadyToRun, and Native AOT interface dispatch is faster and smaller — [.NET 11 runtime](https://learn.microsoft.com/en-us/dotnet/core/whats-new/dotnet-11/runtime)
- 120 cold starts of a small web API in Linux containers: no measurable startup difference between 10 and 11; AOT was ~2.1x faster to ready and used ~3.3x less memory than JIT — [DEV benchmark](https://dev.to/mohammad_arbabazmi_c389b/does-native-aot-pay-off-on-net-11-i-measured-120-cold-starts-4620)
- **[LOCAL]** WPF 988 vs 944 ms and WinForms 290 vs 236 ms (10 vs 11) are within noise.

### Inferences
- Choose .NET 11 for a new app, unless a dependency lags or CPUs without AVX2 matter.

### Gaps
- No desktop-specific .NET 10 vs 11 startup benchmark was found.

## 11. Installers and updaters

### Takeaway
Use **Velopack**: per-user install without elevation, built-in delta updates and an optional MSI. Inno Setup is fine for a first release but always downloads in full.

### Cited Findings

| Tool | Delta updates | Install model | Evidence |
|---|---|---|---|
| Velopack 1.2.x (MIT) | Yes, per release | `%LocalAppData%`, no elevation; optional MSI per user or per machine | [Installer docs](https://docs.velopack.io/packaging/installer), [NuGet](https://www.nuget.org/packages/Velopack) |
| MSIX | Yes, by 64 KB blocks, between any two versions | Package identity; the new version must be higher | [MSIX updates](https://learn.microsoft.com/en-us/windows/msix/app-package-updates) |
| Inno Setup | No built-in delta [snippet] | Classic installer | [Costas PR 108](https://github.com/somedudenamedtony/costas/pull/108) |

- Real Velopack deltas: 2.2 MB against a 67 MB full package [snippet] — [Costas PR 108](https://github.com/somedudenamedtony/costas/pull/108); about 171 KB for a typical update of a 76 MB installer [snippet] — [GenHub PR 547](https://github.com/community-outpost/GenHub/pull/547)
- Velopack's delta engine cannot handle a single file over 2 GB [snippet] — [Velopack deltas](https://docs.velopack.io/packaging/deltas)

### Inferences
- With a 10-20 MB native installer, deltas are a convenience rather than a need.
- One large native exe produces bigger deltas than many small assemblies, since relinking shifts code.
- Code signing matters more than installer choice. DBDelve notes that its unsigned installer triggers SmartScreen — [DBDelve](https://dbdelve.github.io/)

### Gaps
- No same-app size comparison of the three formats was found.
- Velopack's Rust support is from my background knowledge and was not checked here.
