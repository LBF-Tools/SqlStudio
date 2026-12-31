//! A light, fast SQL Server client.
#![windows_subsystem = "windows"]

mod access_view;
mod activity;
mod ask;
mod assist;
mod backup;
mod bench;
mod commands;
mod compare_view;
mod connect;
mod contrast;
mod crash;
mod dac_view;
mod designer;
mod diagram_view;
mod edit;
mod explorer;
mod generate;
mod grid;
mod highlight;
mod import;
mod jobs_view;
mod look;
mod picker;
mod picture;
mod plan_view;
mod prompt;
mod query;
mod row_editor;
mod schemas_view;
mod servers;
mod shared;
mod sqlcmd;
mod stall;
mod statistics;
mod store_view;
mod trace_view;
mod update;
mod viewer;
mod workspace;

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::*;
use session::Engine;
use shared::Shared;
use std::path::PathBuf;
use tds::{Auth, Encryption, Options};
use workspace::Workspace;

/// The only place in the program with its name.
pub const APP_NAME: &str = "SqlStudio";

/// What the command line asked for. The switches match SSMS:
/// `-S server -d database -E file.sql`.
#[derive(Default)]
pub struct Start {
    pub options: Option<Options>,
    /// Files to open.
    pub files: Vec<PathBuf>,
    /// Run the file once connected (`-run`).
    pub run: bool,
    /// What is wrong in the settings file.
    pub problems: Vec<String>,
    /// Measure the launch, write it here and exit (`-bench`).
    pub bench: Option<PathBuf>,
    /// Measure everything else in the same way (`-measure`).
    pub measure: Option<PathBuf>,
}

impl Start {
    fn read(mut args: impl Iterator<Item = String>) -> Self {
        let mut s = Self::default();
        let (mut server, mut database, mut trust) = (None, String::new(), false);
        while let Some(a) = args.next() {
            match a.as_str() {
                "-S" => server = args.next(),
                "-d" => database = args.next().unwrap_or_default(),
                "-E" => {}
                "-C" => trust = true,
                "-run" => s.run = true,
                // To see that reports work, also in a finished build.
                "-fail" => panic!("asked to fail with \"a secret\""),
                "-measure" => s.measure = args.next().map(Into::into),
                "-bench" => s.bench = args.next().map(Into::into),
                file => s.files.push(file.into()),
            }
        }
        s.options = server.map(|server| {
            let mut o = Options::new(server);
            (o.database, o.auth, o.trust_certificate) = (database, Auth::Windows, trust);
            o.encryption = Encryption::Optional;
            o.application = APP_NAME.into();
            o
        });
        s
    }
}

/// Dark or light, as the settings say.
pub fn apply_theme(window: Option<&mut Window>, cx: &mut App) {
    let theme = Shared::settings(cx).theme;
    let mode = if theme == local::Theme::Light { ThemeMode::Light } else { ThemeMode::Dark };
    Theme::change(mode, window, cx);
    look::apply(mode, cx);
    if theme == local::Theme::Contrast || contrast::windows_wants_it() {
        contrast::apply(cx);
    }
}

// Pictures in our own buttons and in those of the UI kit. Only these are in the program.
gpui_kit::assets::icon_assets!(
    Icons,
    [
        Activity,
        Archive,
        ArchiveRestore,
        ArrowLeftRight,
        Binary,
        CalendarClock,
        CaseSensitive,
        Check,
        ChevronDown,
        ChevronLeft,
        ChevronRight,
        ChevronUp,
        CircleAlert,
        CircleCheck,
        CircleX,
        Clock,
        Close,
        Columns3,
        Database,
        Download,
        Ellipsis,
        Eye,
        EyeOff,
        FileCode,
        Folder,
        Info,
        KeyRound,
        Link,
        ListOrdered,
        Loader,
        LoaderCircle,
        Lock,
        MessageSquareText,
        Moon,
        Plug,
        Plus,
        Radio,
        RefreshCw,
        Replace,
        Route,
        Rows3,
        ScrollText,
        Search,
        Server,
        Settings,
        Shapes,
        ShieldCheck,
        Square,
        SquareFunction,
        Play,
        Sun,
        Table2,
        Timer,
        TriangleAlert,
        Undo2,
        Upload,
        Users,
        WandSparkles,
        WholeWord,
        WindowClose,
        WindowMaximize,
        WindowMinimize,
        WindowRestore,
        Workflow,
        Zap
    ]
);

/// People who write SQL often have a build running beside it. This thread has
/// little to do, so it may go first; the ones that read results stay as usual.
fn stay_responsive() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> isize;
        fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    }
    const ABOVE_NORMAL: i32 = 1;
    // SAFETY: takes no pointers. If it fails, nothing changes.
    unsafe { SetThreadPriority(GetCurrentThread(), ABOVE_NORMAL) };
}

fn main() {
    let data = profiles::data_folder().unwrap_or_else(|_| std::env::temp_dir());
    crash::watch(data.clone());
    update::finish_install();
    let mut start = Start::read(std::env::args().skip(1));
    stay_responsive();
    let engine = Engine::new().expect("Windows could not start the network threads");
    gpui_kit::application().with_assets(Icons).run(move |cx| {
        gpui_kit::init(cx);
        let problem = Shared::load(data, cx);
        apply_theme(None, cx);
        let settings = Shared::settings(cx).clone();
        start.problems.extend(problem);
        start.problems.extend(commands::bind(&settings, cx));
        commands::install_menus(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1280.0), px(820.0)), cx))),
            // The app draws it, with the menu and the search in it.
            titlebar: Some(TitlebarOptions { title: Some(APP_NAME.into()), ..TitleBar::title_bar_options() }),
            window_min_size: Some(size(px(640.0), px(400.0))),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            if let Some(file) = start.bench.take() {
                bench::after_first_frames(file, window);
            }
            cx.new(|cx| Workspace::new(engine, start, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
