# User guide

## Connect

Click one of your connections, or type a server name and press Enter. `localhost`, `.\SQLEXPRESS`, `(localdb)\MSSQLLocalDB` and `server,1433` all work. You can also paste a connection string into the server box; it fills in the rest.

- **More options** has the database, a name and a color, encryption, and what a production server is. The wheel beside a saved connection opens them for it.
- **Import** below takes connections from SQL Server Management Studio (`.regsrvr`), Azure Data Studio and Visual Studio Code. Passwords are not taken over.
- A **production server** is shown in red, and statements that change every row ask first.
- Passwords are kept in Windows Credential Manager, not in a file.

## The window

The pictures at the left are the main views: your servers, the queries you ran before, what the server is doing, its queries as they come in, its jobs and its logins. Rest the mouse on one to see its name.

Above a query is what belongs to it: run it, choose server and database, see its plan, format it. The three dots have the rest. **What do you want to do?** at the top finds every command by name, also those that are in no menu.

On a right click, everything in the tree and in the results says what can be done with it.

## Write and run

| Keys | What they do |
|---|---|
| F5 | Run everything, or the selection |
| Ctrl+Enter | Run the statement at the caret |
| Shift+Esc | Stop |
| Ctrl+F5 | Check the syntax without running |
| Ctrl+L, Ctrl+M | Show the estimated plan; include the actual plan in every run |
| Ctrl+J | Suggest names and keywords |
| Tab after `*` | Write out the columns |
| F12 | Go to the definition of a name |
| Ctrl+K, Ctrl+D | Format |
| Ctrl+K, Ctrl+C / Ctrl+U | Comment and uncomment |
| Ctrl+U | Change the database |
| Ctrl+Shift+P | Every command, by name |

Text that you have not saved is there again after a restart, also after a crash.

Help > Reports about failures and every other command are also in the list of Ctrl+Shift+P. Blocks from BEGIN to END, brackets and long comments can be folded at the line numbers, and so can what lies between `--#region` and `--#endregion`.

If a server restarts or the computer slept, the tab says that its connection was lost. The next F5 connects again. Temp tables, settings and open transactions are gone then, and nothing is ever sent a second time by itself.

## Scripts for sqlcmd

Turn on **SQLCMD mode** behind the three dots above the query, for a tab whose script has lines such as `:setvar`. The status bar says that it is on.

| In the script | What it does |
|---|---|
| `:setvar name "value"` | Sets a variable. `$(name)` is replaced everywhere except in comments. Environment variables work as well |
| `:r file.sql` | Puts in another file. A name without a folder is looked for beside the script that asks for it |
| `:connect server` | Goes on with another server until the script ends. `-U user`, `-P password` and `-l seconds` can follow. Encryption is as for the saved connection of that server. There has to be a `GO` after the SQL above it |
| `:on error exit` | Ends the script after the first batch with an error |
| `:quit`, `:exit` | Ends it here, also without the colon. What stands before it without a `GO` does not run, but it does before `:exit()` |

Everything is worked out before anything runs. If a file is missing or a variable has no value, you see the line and nothing was run. The same goes for a variable that gets another value in the middle of a batch: `sqlcmd` would use the last value for all of it, so write a `GO` in between. The question about `UPDATE` and `DELETE` without `WHERE` also looks into the files.

Lines that start with `!!` would start programs on your computer, so they are refused. `:out`, `:error` and the other commands are not supported. While the mode is on, mistakes are not underlined.

## Run on several servers

**Query > Run on several servers...** runs the selection, or everything, on as many saved connections as you choose, eight at a time. Each gets a connection of its own that ends with the script, so an open transaction is undone.

Results with the same columns are put together, with the server in the first column. A server that answers with other columns is shown apart. In the messages, everything that one server said stands together. A connection whose password is not saved cannot be chosen, and F5 always means the connection of the tab.

## Results

Drag over cells to select them; totals appear at the bottom. Ctrl+C copies, and the right-click menu copies as CSV, JSON, INSERT and more. Double-click a column's name to sort, and use the menu to filter. Ctrl+F searches in the results.

**Export** above the results writes Excel, CSV and JSON.

### Rows that belong to a row

Choose a row and press Ctrl+Shift+G, or right-click it and choose **Rows that belong to this one...**. If the row has a foreign key, the row it refers to opens in a new tab. Tables that refer to this row are offered as well, and with more than one way to go you choose.

This also works for columns with other names and for results of joins, views and procedures, because the server says where a column comes from. It does not know that for temporary tables and calculated values.

### Compare two results

Right-click a result and choose **Compare with another result...**. With two results in all tabs, those are compared; otherwise you choose the other one. A new tab lists the rows that differ, with `old → new` where a value changed.

Rows belong together by the first column that never repeats. That is a guess: click the names at the top to choose others. Without any, only whole rows are compared. Values are compared as they are shown, so `1` and `1.0` are different. Both results stay in memory or in the temp file until the tab is closed.

## Find objects

Ctrl+Shift+O searches tables, columns, procedures and everything else in the databases that are open. Right-click an object for scripts, its first rows, or to edit rows.

## See how tables belong together

Right-click a database or a table and choose **Diagram**. For a database it shows every table with a foreign key, for a table those right beside it. Whatever others refer to stands on the left, and a line ends with a dot at the table it refers to. Names of key columns are bold, foreign keys have a colour.

Drag to move, Ctrl and the wheel to zoom, **Fit** for all of it. Click a table to see its foreign keys in words. A double-click or Enter shows only that table and its neighbours, and once more goes a step further. The arrow keys move between tables, and the field in the corner finds one by name.

**Save as SVG...** makes a picture for a document or a wiki. Nothing is changed in a diagram; that is what the designer is for.

## Compare two databases

Right-click a database, choose **Compare with another database...** and then the other one, from any server in the tree. The list shows every table, view, procedure, function, type, sequence and synonym that only one of them has or that is not the same. Choose one to see both of its scripts beside each other. Names of keys and constraints that a server made up are no difference.

**Script for the second one...** opens a script that makes what is missing there and replaces views, procedures, functions and triggers of the database that have changed. Tables are changed in place. It never deletes a table, a column or a row: whatever would lose data is left alone and named at its end, for you to decide. Read it before you run it. **Swap** turns the direction around.

Not compared are rows, permissions, users, .NET objects, database settings and the inside of XML schema collections.

## Edit rows

Choose **Edit rows...** on a table. Type into a cell, or press F2 to change what is there. Ctrl+0 sets NULL, Ctrl+Delete marks rows for deletion, and the last line makes a new row. If your login may not read a column, it is left out and named above the rows. What it may not change says so when you try.

Columns that Always Encrypted protects are shown as bytes and cannot be changed, filled from a file or converted here. Only a program that has their key can do that. If such a column needs a value, a script with data leaves out the rows of its table and says so.

If your login may read a table but not see how it is defined (it lacks VIEW DEFINITION), a script names what is missing as "not scripted". The designer does not change such a table.

Nothing is sent until you press Ctrl+S, look at the SQL and choose Apply. If somebody else has changed one of the rows, nothing is written and you see the difference.

## Design a table

Right-click a table and choose **Design...**, or a database or its tables and choose **New table...**. Change names, types and defaults, tick what belongs to the key, and add or delete columns. **Indexes**, **Foreign keys** and **Checks** are beside the columns; their columns are written with commas, such as `Name, City DESC`. Tab goes from field to field.

Ctrl+S shows the SQL and what it means: columns that are deleted, how many rows would lose something in another type, what else uses an old name. Only from there you can apply it. All of it happens, or nothing. If somebody else has changed the table meanwhile, nothing does.

The table is never copied behind your back. What would need that is refused: another order of columns, or numbering a column that is there already. Whatever stands in the way of a change is set aside and put back as it was. Triggers and special indexes are kept, and you change them with a script.

## Import a text file

Right-click a database or a table and choose **Import a text file (CSV)...**. The file can be separated by commas, semicolons, tabs or bars, and in UTF-8, UTF-16 or the Windows code page. All of that is recognised, and you can change what was guessed wrong.

The whole file is read before anything is proposed, so the types fit every row and not only the first ones. Numbers such as `007` stay texts. If dates can be read in two ways, such as 03/04/2024, choose whether the day or the month comes first.

If the table does not exist, it is made; you can change the names and types of its columns. If it exists, the rows are added to it, and the columns are found by their names. A column with numbers from the server is left out unless you tick it.

All rows are imported, or none. If a value does not fit, you see its line and column. Nothing is cut or rounded to make it fit. An empty place and the word `NULL` mean that there is no value; in quotes they are texts. Binary columns cannot be filled from a file.

## See what a server is doing

**View > Activity of the server** (Ctrl+Alt+A), or a right click on a server in the tree, lists its sessions. Whoever holds up others is on top, followed by those who wait. **Waiting** shows only them, and **Busy** leaves out connections that do nothing.

Choose a session to see its SQL. The statement that runs now is marked, and "Sent as" shows what the program really sent. **End session...** asks first; an open transaction of that session is rolled back.

The list is read every 5 seconds while you can see it, and waits while several cells are selected, so that you can copy them. Seeing any session but the one that asks needs the permission VIEW SERVER STATE, and ending them ALTER ANY CONNECTION.

**Its plan so far** opens the plan of what a session runs, with the rows counted up to now. That needs SQL Server 2016 SP1 or later. Before 2019 the server counts nothing unless the session asked for its actual plan, and otherwise there may be no plan.

## Watch the queries of a server

**View > Watch the queries of the server** shows every query from the moment you press **Start** (F5), with its time, processor time, reads and rows, and who sent it. Errors come with the SQL that caused them, a deadlock with its XML. **Given up** means that a program did not wait any longer, often because of a timeout. Stop with **Stop** or Shift+Escape; after that the list can be sorted and filtered.

On a busy server, say first what you look for: a part of the name of a database, program or login, or the least time in milliseconds. If events come faster than they can be read, the oldest are lost, and you see how many. The filters do not apply to deadlocks.

It needs the permissions `ALTER ANY EVENT SESSION` and `VIEW SERVER STATE`. While it runs, the server keeps an Extended Events session whose name begins with `MsSqlDevClient trace`. It is removed when you stop, close the tab or close the app. If the app is broken off, the next trace on that server removes it.

## Users, roles and permissions

Right-click a database and choose **Users, roles and permissions**, or a server and choose **Logins and server roles**. Choose somebody in the list to see their roles and what they were given by name. A role that somebody is in is marked; click a role to add them or take them out.

**Grant or deny...** asks first on what, then for the permission. A denial wins over everything that a role allows. **Take back...** removes the chosen line. A user whose login is gone, for example after a restore on another server, can be connected to a login again.

Each change shows the statement that will run and waits for your yes. Passwords are sent once, are never shown, and are kept nowhere.

What somebody may do because of a role is not added up here. Not everything can be changed: permissions on certificates, keys and the like are only shown.

## Look at jobs

**View > Jobs of SQL Server Agent**, or a right-click on a server in the tree, lists its jobs: what each does now, how it went the last time and when it runs next. While one runs, the list is read again every three seconds.

For the chosen job, **History** has every run, the latest first, with its steps below it. Enter shows a whole message. **Steps** has the commands and the schedule. **Start job...** and **Stop job...** ask first. Jobs cannot be changed here.

The role `SQLAgentReaderRole` in `msdb` is enough to see all jobs. Starting one that belongs to somebody else needs `SQLAgentOperatorRole`. Express editions have no Agent, so there no job ever runs.

## Find out why a query is slow

**Show the plan while it runs**, behind the three dots above the query, shows the plan of a long query and counts its rows every second. Each operator says how much of the expected rows have come. More than expected still says 100%, because the expectation was wrong. Looking needs the permission VIEW SERVER STATE. SQL Server 2016 and 2017 only count if the actual plan is turned on as well (Ctrl+M), and older ones cannot do it. Ctrl+M shows the times afterwards.

**Queries that took the most time**, on a right click on a database, lists them from Query Store, with runs, times and reads. It covers the last hour, day or week. Query Store has to be on; if it is off, the view has the statement to switch it on. SqlStudio's own small queries are in the list too, because the server counts them like all others. If a query has several plans, **Its plans** opens them together and says which operators only one of them has.

**Compare the plan with a file...** puts a saved `.sqlplan` file beside the plan you see, for example from before you made an index.

To see what a query costs, turn on **Include statistics of the run** behind the three dots (Alt+Shift+S). After each run there is a tab **Statistics** with the last ten runs beside each other: the time in total, how much of it was spent waiting for the server and the network, rows, bytes and packets. Turning it off and on again starts from nothing.

## Back up and restore

Right-click a database in the tree and choose **Back up...** or **Restore...**. Both show what they would do, and **Open as a query** gives you the SQL instead.

The path of the file is a path on the server, because the server reads and writes it. A backup is added to a file that exists; nothing in it is lost. **Copy only** is for a backup in between, when somebody else makes regular ones.

To restore, enter the file and press Enter. If the backup you choose needs earlier ones from the same file, they are restored first. The database gets a name that is free. To replace one that exists, enter its name and tick the box; you are asked once more.

You can close the dialog while it works. Only **Stop** ends it. A database whose restore was stopped cannot be used: restore it again, or drop it.

## Databases as files

Right-click a database or a server and choose **Database files (DACPAC, BACPAC)...**.

- A **DACPAC** has the structure of a database without rows, a **BACPAC** has the rows as well. Nobody should change rows while a BACPAC is saved, or what is in it may not fit together.
- From either you can make a new database. One that is there is never changed that way.
- From a DACPAC you can also get a script that gives a database the same structure. It opens in a tab with SQLCMD mode on, and you decide whether to run it. It adds and changes, and says what could lose rows.

Microsoft's program `SqlPackage` does the work. If it is not on your computer, the dialog offers to download it from Microsoft, about 50 MB, under Microsoft's licence terms. It takes ten seconds and more to start. A password with a double quote in it cannot be handed to it.

## Settings

File > Settings file opens a text file with every setting. Changes work as soon as you save. Set `"theme"` to `"dark"`, `"light"` or `"contrast"`. Any command can have another shortcut under `"keys"`.

## Privacy

The app talks to the servers you connect to. It asks for a new version only when you choose Help > Check for updates. If it fails, it writes a short report on this computer, without queries, results or passwords, and tells you where. Nothing is sent.
