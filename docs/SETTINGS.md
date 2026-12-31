# Settings

**File > Settings file** opens `settings.json` in a tab. Changes apply when you save it or come back to the window. A shortcut you remove keeps working until the app restarts. A mistake in the file is reported, and the file is never replaced.

```json
{
  "theme": "dark",
  "editor_font": "Consolas",
  "editor_font_size": 10.5,
  "object_explorer": true,
  "suggest": true,
  "check_syntax": true,
  "warn_unsafe": true,
  "history": { "enabled": true, "entries": 10000, "megabytes": 50 },
  "keys": { "f9": "execute", "ctrl-e": null },
  "query_shortcuts": { "ctrl-3": "SELECT TOP (100) * FROM {selection}" },
  "snippets": { "ssf": "SELECT * FROM $1", "trc": null }
}
```

`theme` is `dark`, `light` or `contrast`. If Windows has a contrast theme when the app starts, `contrast` is used whatever this says.

- **`keys`**: a shortcut and the command it runs. `null` turns a shortcut off. Two steps are written with a space: `ctrl-k ctrl-c`.
- **`query_shortcuts`**: a shortcut and the SQL it runs. `{name}` becomes the name at the caret as quoted text, and `{selection}` the selected text as it is. Built in: `alt-f1` (sp_help), `ctrl-1` (sp_who), `ctrl-2` (sp_lock).
- **`snippets`**: type the word and press Tab. `$1`, `$2` and so on are the places Tab goes to next, in the order they appear. Built in: ssf, st1, scf, ii, upd, dlf, ij, lj, cte, btr, trc, tmp.
- **`suggest`**: suggest names and keywords while typing. When this is off, `ctrl-j` still shows them.
- **`check_syntax`**: underline what the server does not understand, a moment after you stop typing. The server only reads the text for this and runs nothing.
- **`warn_unsafe`**: ask before UPDATE or DELETE without WHERE. Production servers always ask.

The app keeps its files in `%LocalAppData%\MsSqlDevClient`: settings, saved connections, query history, unsaved tabs, and the names of tables, columns and other objects in databases you have opened, so that search works at once. Saved passwords are in Windows Credential Manager, not in these files, and the history replaces passwords inside queries with `***`. An unsaved tab is kept exactly as typed, so a password written in it is on disk until you save or close the tab.

## Commands

| Name in `keys` | What it does | Shortcut |
|---|---|---|
| `new-query` | New query | `ctrl-n` |
| `new-connection` | New connection | `ctrl-shift-n` |
| `change-connection` | Change connection |  |
| `open-file` | Open file | `ctrl-o` |
| `open-recent` | Recent files |  |
| `save` | Save | `ctrl-s` |
| `save-as` | Save as |  |
| `close-tab` | Close tab | `ctrl-f4`, `ctrl-w` |
| `open-settings` | Settings file |  |
| `comment` | Comment lines | `ctrl-k ctrl-c` |
| `uncomment` | Uncomment lines | `ctrl-k ctrl-u` |
| `upper-case` | Upper case | `ctrl-shift-u` |
| `lower-case` | Lower case | `ctrl-shift-l` |
| `format` | Format | `ctrl-k ctrl-d` |
| `fold-all` | Fold everything |  |
| `unfold-all` | Unfold everything |  |
| `suggest` | Suggest | `ctrl-j`, `ctrl-space` |
| `parameter-info` | Parameter help | `ctrl-shift-space` |
| `quick-info` | Details of the name at the caret | `ctrl-k ctrl-i` |
| `go-to-definition` | Go to definition | `f12` |
| `refresh-names` | Read names again | `ctrl-shift-r` |
| `expand-snippet` | Expand snippet | `tab` |
| `end-session` | End the chosen session |  |
| `execute` | Execute | `f5`, `ctrl-e`, `alt-x` |
| `run-statement` | Execute statement at the caret | `ctrl-enter` |
| `parse` | Check syntax without running | `ctrl-f5` |
| `stop` | Stop | `shift-escape` |
| `estimated-plan` | Show the estimated plan | `ctrl-l` |
| `actual-plan` | Include the actual plan | `ctrl-m` |
| `live-plan` | Show the plan while it runs |  |
| `save-plan` | Save the plan |  |
| `compare-plan` | Compare the plan with a file |  |
| `client-statistics` | Include statistics of the run | `alt-shift-s` |
| `run-on-servers` | Run on several servers |  |
| `sqlcmd-mode` | SQLCMD mode |  |
| `choose-database` | Change database | `ctrl-u` |
| `like-application` | Run like my application (ARITHABORT OFF) |  |
| `history` | Query history | `ctrl-shift-h` |
| `results-to-grid` | Results to grid | `ctrl-d` |
| `results-to-text` | Results to text | `ctrl-t` |
| `toggle-results` | Show or hide results | `ctrl-r` |
| `switch-pane` | Switch between editor and results | `f6` |
| `follow-key` | Rows that belong to this one | `ctrl-shift-g` |
| `compare-results` | Compare with another result |  |
| `export-csv` | Export to CSV | `ctrl-shift-f` |
| `export-excel` | Export to Excel |  |
| `export-json` | Export to JSON |  |
| `find-in-results` | Find in results | `ctrl-f` |
| `view-value` | View value | `enter` |
| `sort-ascending` | Sort ascending |  |
| `sort-descending` | Sort descending |  |
| `keep-value` | Show only this value |  |
| `drop-value` | Hide this value |  |
| `show-all-rows` | Clear sorting and filters |  |
| `copy` | Copy | `ctrl-c`, `ctrl-insert` |
| `copy-with-headers` | Copy with headers | `ctrl-shift-c` |
| `copy-csv` | Copy as CSV |  |
| `copy-json` | Copy as JSON |  |
| `copy-markdown` | Copy as Markdown |  |
| `copy-insert` | Copy as INSERT |  |
| `copy-in-list` | Copy as IN list |  |
| `select-all` | Select all | `ctrl-a` |
| `edit-cell` | Edit the cell | `f2` |
| `edit-cell-window` | Edit the cell in a window | `shift-f2` |
| `set-null` | Set to NULL | `ctrl-0` |
| `delete-rows` | Delete rows | `ctrl-delete` |
| `paste-cells` | Paste cells | `ctrl-v`, `shift-insert` |
| `undo-change` | Undo a change | `ctrl-z` |
| `redo-change` | Redo a change | `ctrl-y` |
| `apply-changes` | Preview and apply changes |  |
| `discard-changes` | Discard changes |  |
| `find-object` | Find an object | `ctrl-shift-o` |
| `select-top` | Select top 1000 rows |  |
| `edit-rows` | Edit rows |  |
| `design-table` | Design the table |  |
| `new-table` | New table |  |
| `query-here` | New query in this database |  |
| `script-create` | Script as CREATE |  |
| `script-alter` | Script as ALTER |  |
| `script-drop` | Script as DROP |  |
| `script-select` | Script as SELECT |  |
| `script-insert` | Script as INSERT |  |
| `script-update` | Script as UPDATE |  |
| `script-delete` | Script as DELETE |  |
| `script-execute` | Script as EXEC |  |
| `generate-scripts` | Script many objects |  |
| `users` | Users, roles and permissions |  |
| `diagram` | Diagram of tables and foreign keys |  |
| `compare-databases` | Compare with another database |  |
| `top-queries` | Queries that took the most time (Query Store) |  |
| `import-file` | Import a text file (CSV) |  |
| `back-up` | Back up a database |  |
| `restore` | Restore a database |  |
| `database-files` | Database files (DACPAC, BACPAC) |  |
| `copy-name` | Copy name | `ctrl-c` |
| `refresh` | Refresh | `f5` |
| `disconnect` | Remove server from the list |  |
| `object-explorer` | Object Explorer | `f8` |
| `activity` | Activity of the server | `ctrl-alt-a` |
| `jobs` | Jobs of SQL Server Agent |  |
| `logins` | Logins and server roles |  |
| `trace` | Watch the queries of the server |  |
| `palette` | All commands | `ctrl-shift-p` |
| `next-tab` | Next tab | `ctrl-tab` |
| `previous-tab` | Previous tab | `ctrl-shift-tab` |
| `theme` | Dark or light |  |
| `guide` | User guide | `f1` |
| `check-updates` | Check for updates |  |
| `crash-reports` | Reports about failures |  |
| `about` | About |  |
