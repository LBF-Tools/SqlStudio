//! A light, fast SQL Server client.
#![windows_subsystem = "windows"]

mod bench;
mod connect;
mod grid;
mod highlight;
mod query;
mod workspace;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;
use session::Engine;
use tds::{Auth, Encryption, Options};
use workspace::Workspace;

/// The only place the product name appears. It will change before release.
pub const APP_NAME: &str = "SqlStudio";

actions!(
    app,
    [
        Execute,
        Stop,
        NewQuery,
        NewConnection,
        CloseTab,
        NextTab,
        PreviousTab,
        ToggleResults,
        SwitchPane,
        ToggleTheme,
        Copy,
        CopyWithHeaders,
        SelectAll
    ]
);

/// What the command line asked for. The switches match SSMS:
/// `-S server -d database -E file.sql`.
#[derive(Default)]
pub struct Start {
    pub options: Option<Options>,
    pub text: Option<String>,
    /// Run the file once connected (`-run`).
    pub run: bool,
    /// Measure the launch, write it here and exit (`-bench`).
    pub bench: Option<std::path::PathBuf>,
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
                file => s.text = std::fs::read_to_string(file).ok().map(|t| t.trim_start_matches('\u{feff}').to_string()),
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

fn keys(cx: &mut App) {
    // SSMS shortcuts. The editor's own bindings are more specific, so the ones
    // it also uses are bound inside it.
    let mut keys = vec![
        KeyBinding::new("ctrl-n", NewQuery, None),
        KeyBinding::new("ctrl-shift-n", NewConnection, None),
        KeyBinding::new("ctrl-f4", CloseTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
        KeyBinding::new("ctrl-c", Copy, Some("Grid")),
        KeyBinding::new("ctrl-shift-c", CopyWithHeaders, Some("Grid")),
        KeyBinding::new("ctrl-a", SelectAll, Some("Grid")),
        KeyBinding::new("ctrl-c", Copy, Some("Messages")),
    ];
    for context in ["Query", "Query > Input"] {
        for key in ["f5", "ctrl-e", "alt-x"] {
            keys.push(KeyBinding::new(key, Execute, Some(context)));
        }
        keys.push(KeyBinding::new("shift-escape", Stop, Some(context)));
        keys.push(KeyBinding::new("ctrl-r", ToggleResults, Some(context)));
        keys.push(KeyBinding::new("f6", SwitchPane, Some(context)));
    }
    cx.bind_keys(keys);
}

fn main() {
    let mut start = Start::read(std::env::args().skip(1));
    let engine = Engine::new().expect("Windows could not start the network threads");
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        keys(cx);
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
