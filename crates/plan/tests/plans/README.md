# Real execution plans for tests

From [Performance Studio](https://github.com/erikdarlingdata/PerformanceStudio), `tests/PlanViewer.Core.Tests/Plans`, unchanged. Most of them query the public Stack Overflow database.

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

## Other versions of SQL Server

The files that begin with `sql20` are unchanged except for their names.

| File | Made by | From |
|---|---|---|
| `sql2008r2_broadcast`, `sql2012_window_spool`, `sql2016_bitmaps`, `sql2016_cursor`, `sql2017_insert` | 10.50, 11.0, 13.0, 13.0, 14.0 | [html-query-plan](https://github.com/JustinPealing/html-query-plan), `test_plans`. MIT License, Copyright (c) 2011 Justin |
| `sql2019_missing_indexes` | 15.0 | [SQL Tools Service](https://github.com/microsoft/sqltoolsservice), `TestShowPlanRecommendations.xml`. MIT License, Copyright (c) Microsoft Corporation |
| `sql2016_running` | 13.0 | Made for this project: a query over the server's own views, looked at while it ran. SQL Server 2016 leaves out the number and the kind of the statement then |

The text of the license above is the same for both.
