//! Questions before something that cannot be undone, and short notices.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use std::rc::Rc;

/// Asks a question with one dangerous answer. The keyboard starts on Cancel, so
/// a careless Enter changes nothing.
pub fn ask(
    title: impl Into<SharedString>,
    lines: Vec<String>,
    yes: &'static str,
    window: &mut Window,
    cx: &mut App,
    then: impl Fn(&mut Window, &mut App) + 'static,
) {
    let (title, before, then) = (title.into(), window.focused(cx), Rc::new(then));
    window.open_alert_dialog(cx, move |d, _, _| {
        let (then, yes_focus, no_focus) = (then.clone(), before.clone(), before.clone());
        // The dialog gives the focus back after its animation. Keys pressed in
        // that moment would be lost, so do it at once.
        let back = |f: &Option<FocusHandle>, window: &mut Window, cx: &mut App| {
            if let Some(f) = f {
                window.focus(f, cx);
            }
        };
        d.confirm()
            .title(title.clone())
            .description(div().flex().flex_col().gap_1().children(lines.clone()))
            .ok_text(yes)
            .ok_variant(ButtonVariant::Danger)
            .on_cancel(move |_, window, cx| {
                back(&no_focus, window, cx);
                true
            })
            .on_ok(move |_, window, cx| {
                back(&yes_focus, window, cx);
                then(window, cx);
                true
            })
    });
}

/// Shows a short message in the corner. Problems stay until they are closed.
pub fn notice(text: String, error: bool, window: &mut Window, cx: &mut App) {
    // Later, because the window may not be ready while it is being made.
    window.defer(cx, move |window, cx| {
        let n = if error { Notification::error(text).autohide(false) } else { Notification::info(text) };
        window.push_notification(n, cx);
    });
}
