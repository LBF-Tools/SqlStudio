# Checklist by hand

The tests press simulated keys, and give the app its files without Windows dialogs. This list covers the rest: real dialogs, a real keyboard and mouse, and Excel. Parts 1 to 4 take about 15 minutes.

On 2027-01-01, `tools/hand` went through numbers 2 to 18, 20 and 22 to 26 with real windows and real file dialogs, and all of them were right. What only a person can do is number 19 (the Break key), 21, 27 and 28, and parts 4 and 5. The rest is worth repeating before a release.

Write down the numbers that go wrong and what you saw instead. If something is missing on your computer, such as a Break key, skip it.

## Before you start

1. Start SqlStudio, press Ctrl+Shift+N and connect to `(localdb)\SqlStudioDev` with Windows sign-in. That is the test server on this computer. Nothing here touches another one.

The files are in `docs\checklist`. They make a database `SqlStudioCheck`, and part 6 removes it.

## 1. Files

| | Do this | You should see |
|---|---|---|
| 2 | Ctrl+O, then **Cancel** | Nothing changes |
| 3 | Ctrl+O, open `start.sql`, press F5 | The messages end with "Ready: the database SqlStudioCheck has 2 customers and 4 orders." |
| 4 | Ctrl+O, open `try.sql`, press F5 | 4 rows. `Müller & Söhne`, `Łukasz <Test>` and `日本語 😀` are readable |
| 5 | **File > Save as...**, go to Documents, enter `check` without an ending | The tab is called `check.sql` |
| 6 | **File > Save as...** again, choose the same file | Windows asks before it is replaced |
| 7 | **Results > Export to Excel...**, save in Documents | "Saved 4 rows to ...", and that 1 number was kept as text. Keep the file for part 4 |
| 8 | Ctrl+L, then **Query > Save the plan...** | The plan is shown, then "Saved the plan to ..." |
| 9 | **Query > Compare the plan with a file...**, choose that file | Both plans in one view |
| 10 | In the tree on the left (F8), right-click `SqlStudioCheck`, **Import a text file (CSV)...**, choose `cities.csv` | 4 columns. `Code` is text and keeps `007`, `Opened` is `date`, `Area` is `decimal(18, 2)` |
| 11 | Click **Import** | "3 rows were imported into dbo.cities.", and the table appears in the tree |
| 12 | Right-click `SqlStudioCheck`, **Diagram**, then **Save as SVG...** | A picture that your browser can open, with a line from `Orders` to `Customers` |
| 13 | Right-click `SqlStudioCheck`, **Script many objects...**, then **Save to file...** | "The script was saved to ..." |

## 2. Keyboard

Go back to the tab `check.sql` and click into the text.

| | Press | You should see |
|---|---|---|
| 14 | Ctrl+A, then Ctrl+K, Ctrl+C | Every line starts with `--` |
| 15 | Ctrl+K, Ctrl+U | The dashes are gone |
| 16 | Ctrl+K, Ctrl+D | Neatly formatted; `JOIN` and `ORDER BY` have lines of their own |
| 17 | Put the caret into `Orders`, press Alt+F1 | Details of the table, such as its columns |
| 18 | Change `SELECT` to `SELEC`, press Ctrl+F5 | An error with its line, and no rows. Ctrl+Z takes the change back |
| 19 | Ctrl+N, type `WAITFOR DELAY '00:01:00'`, F5, then Alt+Break | "Query was cancelled." at once. Without a Break key: Shift+Esc |
| 20 | Ctrl+Tab several times | The tabs change |
| 21 | Type a German umlaut, `€`, `@` and `[` in your keyboard layout | Exactly these characters |

## 3. Mouse

Back to `check.sql`. Press F5 first, so that there are rows.

| | Do this | You should see |
|---|---|---|
| 22 | Rest the mouse on `Orders` | A small window with details of the table |
| 23 | Hold Ctrl and click `Orders` | Its script opens in a new tab |
| 24 | Drag over some cells of `Price` | The cells are selected, with totals at the bottom |
| 25 | Double-click the column name `Price` | The rows are sorted by it |
| 26 | Drag the edge of a column name | The column gets wider or narrower |
| 27 | Select cells, press Ctrl+C, paste into another program | The same values |
| 28 | In the diagram, drag, and turn the wheel with Ctrl held | It moves, and gets larger and smaller |

## 4. Excel

On a computer with Excel, open the file from number 7.

| | Look at | You should see |
|---|---|---|
| 29 | Opening it | No question whether the file should be repaired |
| 30 | `Code` | `007`, not `7` |
| 31 | `Number`, first row | `1234567890123456789`, not rounded |
| 32 | `Since` and `Made` | Dates that can be sorted, not texts |
| 33 | `Note`, first row | The text `=1+1`, not `2` |
| 34 | `Note`, second and third row | Two lines in one cell; an empty cell |

## 5. When there is an occasion

These need a certain situation, so do them when it comes up.

| | Do this | You should see |
|---|---|---|
| 35 | Let the computer sleep for some minutes with a tab connected, then press F5 | It works, or the tab says that the connection was lost and the next F5 connects again |
| 36 | Move the window to a monitor with another scaling | Text stays sharp and has the right size |
| 37 | Use the app over Remote Desktop | Scrolling through rows is fluent enough to work with |
| 38 | Ctrl+Win+Enter starts Narrator. Go through the connection screen, the tree and some rows. The same keys end it | It says what is selected |

## 6. Clean up

39. In the tab `start.sql`, select the last two lines. Press Ctrl+K, Ctrl+U, then F5. After that, `SqlStudioCheck` is gone from the tree. Other tabs that used it may say that their connection was lost; that is right.
40. Delete the files you saved in Documents. Close `start.sql` without saving it.
