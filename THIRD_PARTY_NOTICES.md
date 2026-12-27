# Third-party code

Libraries that are used unchanged are listed in `Cargo.lock`, each under its own license. `cargo xtask licenses` collects their texts; the installer brings them as `LICENSES.txt`. This file is about code and data that were copied or ported.

## Performance Studio

The rules for an operator's own time (`crates/plan/src/time.rs`) and most limits for findings in plans (`crates/plan/src/findings.rs`) are ported from <https://github.com/erikdarlingdata/PerformanceStudio>. Its test plans are in `crates/plan/tests/plans`, with some from html-query-plan and SQL Tools Service (both MIT; see the README there).

```
MIT License

Copyright (c) 2026 Erik Darling, Darling Data LLC

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Microsoft mssql-tds

`vendor/mssql-tds` is Microsoft's driver with small changes marked `LOCAL PATCH`. Its license is in that folder.

## JPEG

`vendor/zune-jpeg-none` has the name of the library `zune-jpeg` and none of its code. It is ours, and only says that JPEG is not supported.
