# SqlStudio and SSMS 22 side by side

Measured on 2026-12-24 on one computer (Core Ultra 5 225H, 64 GB, Windows 11), with SSMS 22.13.12514.329 and SqlStudio at `e35e28a`. The server was LocalDB 2025 on the same computer.

SqlStudio got a new interface on 2026-12-31. Measured in turns with the one before, it starts about 15 ms later (204 instead of 189) and needs 5 MB more memory. The table was not measured again.

| | SSMS 22 | SqlStudio |
|---|---|---|
| Start until connected, median of 8 | 1.92 s (1.86 to 1.98) | 0.18 s (0.18 to 0.20) |
| Processor time until idle | 6.0 to 6.8 s | 0.5 to 0.6 s |
| Private memory, connected and idle | 535 to 541 MB | 67 to 75 MB |
| Private memory with 1,000,000 rows shown | 779 to 832 MB | 166 to 168 MB |
| F5 to 1,000 rows on screen, first time | 0.27 s | 0.05 s |
| The same, repeated | 0.05 to 0.07 s | 0.05 s |
| 1,000,000 rows, F5 to first rows on screen | 0.27 to 0.30 s | 0.05 s |
| 1,000,000 rows of 8 columns, F5 to the end | 4.4 s | 0.35 s |
| Longest time the window did not answer meanwhile | 132 to 147 ms | 2 to 3 ms |
| Size on disk | 2,009 MB | 26 MB |

## How

Both were measured from outside by the same program, `tools/compare/compare.cs`, in turns, with the same window size and the same scripts. SQL Server says when a session is there and when a query has delivered its last row. What is on the screen is read about 60 times a second. Neither program was ever seen faster than 0.05 s, so that may be the limit of the method. Memory is that of the program and everything it started. 5 rounds with the small query (6 runs in each) and 3 with the large one. Other programs used little of the processor: 5 to 12% in all, with the measured program.

## What this does not say

- SSMS does far more: administration, Agent, backups, designers and so on. Part of its size is what those need.
- SSMS had a new profile without extensions and was only used for a minute at a time. Memory after a day of work was not measured, for either.
- Both had been started before, so Windows had the files at hand. A first start after booting takes longer.
- The server was on the same computer. Over a network, loading many rows depends mostly on the network.
- SqlStudio keeps large results in a temporary file on disk instead of in memory.
- Repeated small queries feel the same in both.
