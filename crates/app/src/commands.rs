//! Every command of the app in one table. The menus, the command palette, the
//! shortcuts and the settings file all read it.

use gpui_kit::component::GlobalState;
use gpui_kit::*;
use local::Settings;
use std::rc::Rc;

actions!(
    app,
    [
        NewQuery,
        NewConnection,
        ChangeConnection,
        OpenFile,
        OpenRecent,
        Save,
        SaveAs,
        CloseTab,
        OpenSettings,
        Comment,
        Uncomment,
        UpperCase,
        LowerCase,
        ExpandSnippet,
        FoldAll,
        UnfoldAll,
        Suggest,
        ParameterInfo,
        QuickInfo,
        GoToDefinition,
        FormatSql,
        RefreshNames,
        Execute,
        ExecuteStatement,
        Parse,
        EstimatedPlan,
        ActualPlan,
        LivePlan,
        SavePlan,
        ComparePlan,
        ClientStatistics,
        SqlcmdMode,
        RunOnServers,
        TopQueries,
        ShowDiagram,
        CompareSchemas,
        Stop,
        ChooseDatabase,
        LikeApplication,
        ShowHistory,
        ToggleResults,
        SwitchPane,
        ResultsToGrid,
        ResultsToText,
        FindInResults,
        ViewValue,
        SortAscending,
        SortDescending,
        KeepValue,
        DropValue,
        ShowAllRows,
        Copy,
        CopyWithHeaders,
        CopyCsv,
        CopyJson,
        CopyMarkdown,
        CopyInsert,
        CopyInList,
        SelectAll,
        FollowKey,
        CompareResults,
        ExportCsv,
        ExportExcel,
        ExportJson,
        EditCell,
        EditCellWindow,
        SetNull,
        DeleteRows,
        PasteCells,
        UndoChange,
        RedoChange,
        ApplyChanges,
        DiscardChanges,
        EditRows,
        DesignTable,
        NewTable,
        ToggleExplorer,
        FindObject,
        SelectTop,
        ScriptCreate,
        ScriptAlter,
        ScriptDrop,
        ScriptSelect,
        ScriptInsert,
        ScriptUpdate,
        ScriptDelete,
        ScriptExecute,
        GenerateScripts,
        BackUp,
        ImportFile,
        RestoreBackup,
        DatabaseFiles,
        QueryHere,
        CopyName,
        RefreshExplorer,
        Disconnect,
        ShowActivity,
        ShowJobs,
        ShowTrace,
        ShowLogins,
        ShowUsers,
        EndSession,
        ShowPalette,
        NextTab,
        PreviousTab,
        ToggleTheme,
        UserGuide,
        About,
        CheckUpdates,
        CrashReports
    ]
);

/// SQL bound to a key, such as Alt+F1.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = app, no_json)]
pub struct RunShortcut {
    pub sql: String,
}

/// Where a shortcut works.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Anywhere,
    /// Anywhere in a query tab, the editor included.
    Query,
    Grid,
    Explorer,
}

pub struct Command {
    /// Names the command in the settings file.
    pub id: &'static str,
    pub label: &'static str,
    /// The menu it is in. Empty for commands that need no menu.
    pub menu: &'static str,
    /// Starts a new group in its menu.
    pub separate: bool,
    pub scope: Scope,
    pub keys: &'static [&'static str],
    pub action: fn() -> Box<dyn Action>,
}

impl Command {
    /// Belongs to a query and its results, or to the rows of a table.
    pub fn needs_tab(&self) -> bool {
        matches!(self.scope, Scope::Query | Scope::Grid)
    }
}

macro_rules! commands {
    ($($menu:literal $scope:ident { $($id:literal $label:literal $action:ident [$($key:literal)*] $($separate:ident)?;)* })*) => {
        &[$($(Command {
            id: $id,
            label: $label,
            menu: $menu,
            separate: commands!(@separate $($separate)?),
            scope: Scope::$scope,
            keys: &[$($key),*],
            action: || Box::new($action),
        }),*),*]
    };
    (@separate) => { false };
    (@separate separate) => { true };
}

pub const COMMANDS: &[Command] = commands! {
    "File" Anywhere {
        "new-query" "New query" NewQuery ["ctrl-n"];
        "new-connection" "New connection..." NewConnection ["ctrl-shift-n"];
        "change-connection" "Change connection..." ChangeConnection [];
        "open-file" "Open file..." OpenFile ["ctrl-o"] separate;
        "open-recent" "Recent files..." OpenRecent [];
        "save" "Save" Save ["ctrl-s"] separate;
        "save-as" "Save as..." SaveAs [];
        "close-tab" "Close tab" CloseTab ["ctrl-f4" "ctrl-w"];
        "open-settings" "Settings file" OpenSettings [] separate;
    }
    "Edit" Query {
        "comment" "Comment lines" Comment ["ctrl-k ctrl-c"];
        "uncomment" "Uncomment lines" Uncomment ["ctrl-k ctrl-u"];
        "upper-case" "Upper case" UpperCase ["ctrl-shift-u"] separate;
        "lower-case" "Lower case" LowerCase ["ctrl-shift-l"];
        "format" "Format" FormatSql ["ctrl-k ctrl-d"];
        "fold-all" "Fold everything" FoldAll [];
        "unfold-all" "Unfold everything" UnfoldAll [];
        "suggest" "Suggest" Suggest ["ctrl-j" "ctrl-space"] separate;
        "parameter-info" "Parameter help" ParameterInfo ["ctrl-shift-space"];
        "quick-info" "Details of the name at the caret" QuickInfo ["ctrl-k ctrl-i"];
        "go-to-definition" "Go to definition" GoToDefinition ["f12"];
        "refresh-names" "Read names again" RefreshNames ["ctrl-shift-r"];
    }
    "" Query {
        "expand-snippet" "Expand snippet" ExpandSnippet ["tab"];
    }
    "" Query {
        "end-session" "End the chosen session..." EndSession [];
    }
    "Query" Query {
        "execute" "Execute" Execute ["f5" "ctrl-e" "alt-x"];
        "run-statement" "Execute statement at the caret" ExecuteStatement ["ctrl-enter"];
        "parse" "Check syntax without running" Parse ["ctrl-f5"];
        "stop" "Stop" Stop ["shift-escape"];
        "estimated-plan" "Show the estimated plan" EstimatedPlan ["ctrl-l"] separate;
        "actual-plan" "Include the actual plan" ActualPlan ["ctrl-m"];
        "live-plan" "Show the plan while it runs" LivePlan [];
        "save-plan" "Save the plan..." SavePlan [];
        "compare-plan" "Compare the plan with a file..." ComparePlan [];
        "client-statistics" "Include statistics of the run" ClientStatistics ["alt-shift-s"];
        "run-on-servers" "Run on several servers..." RunOnServers [] separate;
        "sqlcmd-mode" "SQLCMD mode" SqlcmdMode [];
        "choose-database" "Change database..." ChooseDatabase ["ctrl-u"] separate;
        "like-application" "Run like my application (ARITHABORT OFF)" LikeApplication [];
    }
    "Query" Anywhere {
        "history" "Query history..." ShowHistory ["ctrl-shift-h"] separate;
    }
    "Results" Query {
        "results-to-grid" "Results to grid" ResultsToGrid ["ctrl-d"];
        "results-to-text" "Results to text" ResultsToText ["ctrl-t"];
        "toggle-results" "Show or hide results" ToggleResults ["ctrl-r"];
        "switch-pane" "Switch between editor and results" SwitchPane ["f6"];
        "follow-key" "Rows that belong to this one..." FollowKey ["ctrl-shift-g"] separate;
        "compare-results" "Compare with another result..." CompareResults [];
        "export-csv" "Export to CSV..." ExportCsv ["ctrl-shift-f"] separate;
        "export-excel" "Export to Excel..." ExportExcel [];
        "export-json" "Export to JSON..." ExportJson [];
    }
    "Results" Grid {
        "find-in-results" "Find in results" FindInResults ["ctrl-f"] separate;
        "view-value" "View value" ViewValue ["enter"];
        "sort-ascending" "Sort ascending" SortAscending [];
        "sort-descending" "Sort descending" SortDescending [];
        "keep-value" "Show only this value" KeepValue [];
        "drop-value" "Hide this value" DropValue [];
        "show-all-rows" "Clear sorting and filters" ShowAllRows [];
        "copy" "Copy" Copy ["ctrl-c" "ctrl-insert"] separate;
        "copy-with-headers" "Copy with headers" CopyWithHeaders ["ctrl-shift-c"];
        "copy-csv" "Copy as CSV" CopyCsv [];
        "copy-json" "Copy as JSON" CopyJson [];
        "copy-markdown" "Copy as Markdown" CopyMarkdown [];
        "copy-insert" "Copy as INSERT" CopyInsert [];
        "copy-in-list" "Copy as IN list" CopyInList [];
        "select-all" "Select all" SelectAll ["ctrl-a"];
    }
    "Rows" Grid {
        "edit-cell" "Edit the cell" EditCell ["f2"];
        "edit-cell-window" "Edit the cell in a window..." EditCellWindow ["shift-f2"];
        "set-null" "Set to NULL" SetNull ["ctrl-0"];
        "delete-rows" "Delete rows" DeleteRows ["ctrl-delete"];
        "paste-cells" "Paste cells" PasteCells ["ctrl-v" "shift-insert"] separate;
        "undo-change" "Undo a change" UndoChange ["ctrl-z"];
        "redo-change" "Redo a change" RedoChange ["ctrl-y"];
    }
    "Rows" Query {
        "apply-changes" "Preview and apply changes..." ApplyChanges [] separate;
        "discard-changes" "Discard changes..." DiscardChanges [];
    }
    "Objects" Anywhere {
        "find-object" "Find an object..." FindObject ["ctrl-shift-o"];
    }
    "Objects" Explorer {
        "select-top" "Select top 1000 rows" SelectTop [] separate;
        "edit-rows" "Edit rows..." EditRows [];
        "design-table" "Design the table..." DesignTable [];
        "new-table" "New table..." NewTable [];
        "query-here" "New query in this database" QueryHere [];
        "script-create" "Script as CREATE" ScriptCreate [] separate;
        "script-alter" "Script as ALTER" ScriptAlter [];
        "script-drop" "Script as DROP" ScriptDrop [];
        "script-select" "Script as SELECT" ScriptSelect [];
        "script-insert" "Script as INSERT" ScriptInsert [];
        "script-update" "Script as UPDATE" ScriptUpdate [];
        "script-delete" "Script as DELETE" ScriptDelete [];
        "script-execute" "Script as EXEC" ScriptExecute [];
        "generate-scripts" "Script many objects..." GenerateScripts [];
        "diagram" "Diagram of tables and foreign keys" ShowDiagram [];
        "users" "Users, roles and permissions" ShowUsers [];
        "compare-databases" "Compare with another database..." CompareSchemas [];
        "top-queries" "Queries that took the most time (Query Store)" TopQueries [];
        "import-file" "Import a text file (CSV)..." ImportFile [];
        "back-up" "Back up a database..." BackUp [] separate;
        "restore" "Restore a database..." RestoreBackup [];
        "database-files" "Database files (DACPAC, BACPAC)..." DatabaseFiles [];
        "copy-name" "Copy name" CopyName ["ctrl-c"] separate;
        "refresh" "Refresh" RefreshExplorer ["f5"];
        "disconnect" "Remove server from the list" Disconnect [];
    }
    "View" Anywhere {
        "object-explorer" "Servers and databases" ToggleExplorer ["f8"];
        "activity" "Activity of the server" ShowActivity ["ctrl-alt-a"];
        "jobs" "Jobs of SQL Server Agent" ShowJobs [];
        "trace" "Watch the queries of the server" ShowTrace [];
        "logins" "Logins and server roles" ShowLogins [];
        "palette" "All commands..." ShowPalette ["ctrl-shift-p"] separate;
        "next-tab" "Next tab" NextTab ["ctrl-tab"] separate;
        "previous-tab" "Previous tab" PreviousTab ["ctrl-shift-tab"];
        "theme" "Dark or light" ToggleTheme [] separate;
    }
    "Help" Anywhere {
        "guide" "User guide" UserGuide ["f1"];
        "check-updates" "Check for updates" CheckUpdates [] separate;
        "crash-reports" "Reports about failures..." CrashReports [];
        "about" "About" About [];
    }
};

/// The rows have a menu of their own on a right click.
const MENUS: [&str; 7] = ["File", "Edit", "Query", "Results", "Objects", "View", "Help"];

/// Not in the menus at the top, because they are right where one needs them: on a
/// right click, or behind the three dots above the query. A menu with thirty lines
/// hides everything that is in it. The search for commands finds them all.
const ELSEWHERE: &[&str] = &[
    "upper-case",
    "lower-case",
    "fold-all",
    "unfold-all",
    "parameter-info",
    "quick-info",
    "parse",
    "live-plan",
    "client-statistics",
    "sqlcmd-mode",
    "like-application",
    "sort-ascending",
    "sort-descending",
    "keep-value",
    "drop-value",
    "copy-csv",
    "copy-json",
    "copy-markdown",
    "copy-insert",
    "copy-in-list",
    "select-all",
    "script-create",
    "script-alter",
    "script-drop",
    "script-select",
    "script-insert",
    "script-update",
    "script-delete",
    "script-execute",
    "copy-name",
    "refresh",
    "disconnect",
];

fn contexts(s: Scope) -> &'static [Option<&'static str>] {
    match s {
        Scope::Anywhere => &[None],
        // The editor has shortcuts of its own, so ours are bound inside it too.
        Scope::Query => &[Some("Query"), Some("Query > Input")],
        Scope::Grid => &[Some("Grid")],
        Scope::Explorer => &[Some("Explorer")],
    }
}

/// Fails if the key cannot be read. Settings are written by hand, so that must
/// not end the app.
fn binding(key: &str, action: &dyn Action, scope: Scope, cx: &App) -> Option<Vec<KeyBinding>> {
    let one = |context: &Option<&str>| {
        let context = context.and_then(|c| KeyBindingContextPredicate::parse(c).ok()).map(Rc::new);
        KeyBinding::load(key, action.boxed_clone(), context, false, None, cx).ok()
    };
    if key.trim().is_empty() { None } else { contexts(scope).iter().map(one).collect() }
}

/// Binds the SSMS shortcuts with the user's changes. Returns what is wrong in
/// the user's changes.
pub fn bind(settings: &Settings, cx: &mut App) -> Vec<String> {
    let (mut keys, mut wrong) = (vec![], vec![]);
    let mut add = |key: &str, action: &dyn Action, scope, cx: &App| match binding(key, action, scope, cx) {
        Some(k) => keys.extend(k),
        None => wrong.push(format!("\"{key}\" is not a shortcut.")),
    };
    for c in COMMANDS {
        for key in c.keys.iter().filter(|k| !settings.keys.contains_key(**k)) {
            add(key, &*(c.action)(), c.scope, cx);
        }
    }
    let mut unknown = vec![];
    for (key, id) in settings.keys.iter().filter_map(|(k, id)| Some((k, id.as_ref()?))) {
        match COMMANDS.iter().find(|c| c.id == id) {
            Some(c) => add(key, &*(c.action)(), c.scope, cx),
            None => unknown.push(format!("\"{id}\" is not a command.")),
        }
    }
    for (key, sql) in settings.query_shortcuts() {
        add(&key, &RunShortcut { sql }, Scope::Query, cx);
    }
    keys.push(KeyBinding::new("ctrl-c", Copy, Some("Messages")));
    wrong.extend(unknown);
    cx.bind_keys(keys);
    wrong
}

/// A shortcut as people read it: `ctrl-k ctrl-c` is Ctrl+K, Ctrl+C.
pub fn shown_key(key: &str) -> String {
    let word = |w: &str| {
        let mut c = w.chars();
        c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default()
    };
    let one = |k: &str| k.split('-').map(word).collect::<Vec<_>>().join("+");
    key.split_whitespace().map(one).collect::<Vec<_>>().join(", ")
}

pub fn install_menus(cx: &mut App) {
    let menus = MENUS.map(|name| {
        let mut items = vec![];
        for c in COMMANDS.iter().filter(|c| c.menu == name && !ELSEWHERE.contains(&c.id)) {
            if c.separate && !items.is_empty() {
                items.push(MenuItem::separator());
            }
            items.push(MenuItem::Action { name: c.label.into(), action: (c.action)(), os_action: None, checked: false, disabled: false });
        }
        Menu::new(name).items(items).owned()
    });
    GlobalState::global_mut(cx).set_app_menus(menus.into());
}
