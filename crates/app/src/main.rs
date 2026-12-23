//! A light, fast SQL Server client.
#![windows_subsystem = "windows"]

mod ask;
mod assist;
mod bench;
mod commands;
mod connect;
mod edit;
mod explorer;
mod generate;
mod grid;
mod highlight;
mod picker;
mod plan_view;
mod query;
mod row_editor;
mod shared;
mod viewer;
mod workspace;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;
use session::Engine;
use shared::Shared;
use std::path::PathBuf;
use tds::{Auth, Encryption, Options};
use workspace::Workspace;

/// The only place the product name appears. It will change before release.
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
    let mode = match Shared::settings(cx).theme {
        local::Theme::Dark => ThemeMode::Dark,
        local::Theme::Light => ThemeMode::Light,
    };
    Theme::change(mode, window, cx);
}

// Pictures the UI kit draws in its own buttons and menus.
gpui_kit::assets::icon_assets!(
    Icons,
    [
        CaseSensitive,
        Check,
        ChevronDown,
        ChevronLeft,
        ChevronRight,
        ChevronUp,
        CircleCheck,
        CircleX,
        Close,
        Eye,
        EyeOff,
        Info,
        Loader,
        LoaderCircle,
        Replace,
        Search,
        TriangleAlert,
        WholeWord
    ]
);

fn main() {
    let mut start = Start::read(std::env::args().skip(1));
    let engine = Engine::new().expect("Windows could not start the network threads");
    gpui_kit::application().with_assets(Icons).run(move |cx| {
        gpui_kit::init(cx);
        let problem = Shared::load(profiles::data_folder().unwrap_or_else(|_| std::env::temp_dir()), cx);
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
            titlebar: Some(TitlebarOptions { title: Some(APP_NAME.into()), ..Default::default() }),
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
