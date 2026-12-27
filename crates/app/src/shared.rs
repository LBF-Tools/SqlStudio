//! What every part of the window needs: settings, history and the data folder.

use gpui_kit::{App, BorrowAppContext as _, Global};
use local::{Entry, History, Recent, Settings, SettingsFile};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

pub struct Shared {
    /// `%LocalAppData%\MsSqlDevClient`, or a temporary folder in tests.
    pub folder: PathBuf,
    pub file: SettingsFile,
    pub recent: Recent,
    /// Filled in by a background thread, since the file may be large.
    pub history: Arc<Mutex<Option<History>>>,
}

impl Global for Shared {}

impl Shared {
    /// Returns a message for the user if the settings have a mistake.
    pub fn load(folder: PathBuf, cx: &mut App) -> Option<String> {
        let (file, error) = SettingsFile::load(&folder.join("settings.json"));
        let (history, limits, path) = (Arc::new(Mutex::new(None)), file.settings.history, folder.join("history.jsonl"));
        let h = history.clone();
        cx.background_executor()
            .spawn(async move {
                let mut h = h.lock().unwrap_or_else(PoisonError::into_inner);
                *h = History::open(&path, limits.entries, limits.megabytes << 20).ok();
            })
            .detach();
        cx.set_global(Self { recent: Recent::load(&folder.join("recent.json")), folder, file, history });
        error
    }

    pub fn settings(cx: &App) -> &Settings {
        &cx.global::<Self>().file.settings
    }

    /// Changes one setting in the file.
    pub fn set(key: &str, value: impl Into<serde_json::Value>, cx: &mut App) -> Result<(), String> {
        cx.update_global(|s: &mut Self, _| s.file.set(key, value.into()))
    }

    pub fn remember_file(path: &std::path::Path, cx: &mut App) {
        cx.update_global(|s: &mut Self, _| s.recent.add(path));
    }

    /// Adds to the history without making the window wait for the disk.
    pub fn record(e: Entry, cx: &mut App) {
        let s = cx.global::<Self>();
        if !s.file.settings.history.enabled {
            return;
        }
        let h = s.history.clone();
        cx.background_executor()
            .spawn(async move {
                if let Some(h) = h.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
                    let _ = h.add(e);
                }
            })
            .detach();
    }
}

/// Says to a screen reader what is chosen in something that is painted by hand,
/// and where it is. Nothing is seen of it.
pub fn spoken(id: &'static str, role: gpui_kit::Role, text: String, at: gpui_kit::Bounds<gpui_kit::Pixels>) -> impl gpui_kit::IntoElement {
    use gpui_kit::{InteractiveElement as _, StatefulInteractiveElement as _, Styled as _};
    let it = gpui_kit::div().id(id).absolute().left(at.origin.x).top(at.origin.y).w(at.size.width).h(at.size.height);
    it.role(role).aria_label(text).aria_active_descendant()
}

/// A part of the window that is only drawn again when it says that it changed,
/// so that typing beside it costs nothing. It fills its place. Whoever uses this
/// has to `notify` for every change, also for one in a field inside of it: see
/// `with_field`. A screen reader would lose what is kept, so with one of them
/// everything is drawn every time.
pub fn kept<T: gpui_kit::Render>(part: &gpui_kit::Entity<T>, window: &gpui_kit::Window) -> gpui_kit::AnyElement {
    use gpui_kit::Styled as _;
    let whole = gpui_kit::StyleRefinement::default().size_full();
    gpui_kit::base::cached_unless_a11y(part.clone().into(), whole, window)
}

/// Draws a part again when a field in it changes, such as its caret.
pub fn with_field<T: 'static, F: 'static>(field: &gpui_kit::Entity<F>, cx: &mut gpui_kit::Context<T>) -> gpui_kit::Subscription {
    cx.observe(field, |_, _, cx| cx.notify())
}
