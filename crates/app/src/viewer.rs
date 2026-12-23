//! Shows one whole value, with JSON and XML laid out for reading.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Text shown at once. Copying still gives all of it.
const MOST: usize = 5 << 20;

struct Viewer {
    raw: String,
    pretty: Option<(String, &'static str)>,
    formatted: bool,
    editor: Entity<EditorState>,
}

pub fn open(title: String, text: String, window: &mut Window, cx: &mut App) {
    let pretty = if text.len() <= MOST { results::pretty(&text) } else { None };
    let shown = pretty.as_ref().map_or(&text, |p| &p.0);
    let end = shown.floor_char_boundary(MOST);
    let shown = shown[..end].to_string();
    let editor = cx.new(|cx| EditorState::new(window, cx).line_number(true).soft_wrap(true).default_value(shown));
    let viewer = cx.new(|_| Viewer { raw: text, formatted: pretty.is_some(), pretty, editor });
    window.open_dialog(cx, move |d, window, _| {
        let height = window.viewport_size().height * 0.7;
        d.title(title.clone()).w(px(900.0)).child(div().h(height).child(viewer.clone()))
    });
}

/// Shows a text of our own to read.
pub fn read(title: impl Into<SharedString>, text: &str, window: &mut Window, cx: &mut App) {
    let (title, text) = (title.into(), SharedString::from(text.to_string()));
    window.open_dialog(cx, move |d, window, _| {
        let height = window.viewport_size().height * 0.7;
        d.title(title.clone())
            .w(px(820.0))
            .child(div().id("read").h(height).overflow_y_scroll().child(TextView::markdown("text", text.clone()).selectable(true)))
    });
}

impl Viewer {
    fn text(&self) -> &str {
        match &self.pretty {
            Some((p, _)) if self.formatted => p,
            _ => &self.raw,
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let long = self.text().len() > MOST;
        let size = format!("{} characters", crate::grid::grouped(self.raw.chars().count() as u64));
        let note = if long { format!("{size}. Only the first part is shown; Copy gives all of it.") } else { size };
        let button = |id: &'static str| Button::new(id).label(id).small().ghost();
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .pb_2()
            .child(div().flex_1().text_xs().text_color(cx.theme().muted_foreground).child(note))
            .when_some(self.pretty.as_ref().map(|p| p.1), |d, language| {
                let label = if self.formatted { "Show as stored".to_string() } else { format!("Lay out {language}") };
                d.child(Button::new("layout").label(label).small().ghost().on_click(cx.listener(|v, _, window, cx| {
                    v.formatted = !v.formatted;
                    let text = v.text().to_string();
                    v.editor.update(cx, |e, cx| e.set_value(text, window, cx));
                    cx.notify();
                })))
            })
            .child(button("Copy").on_click(cx.listener(|v, _, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(v.text().into())))));
        let editor = Editor::new(&self.editor).readonly(true).h(relative(1.0)).font_family("Consolas").text_size(px(13.0));
        div().size_full().flex().flex_col().child(bar).child(div().flex_1().min_h_0().child(editor))
    }
}
