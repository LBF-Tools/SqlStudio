#![windows_subsystem = "windows"]
mod report;
use gpui_kit::component::{input::{Editor, EditorState}, list::ListItem, tree::{tree, TreeItem, TreeState}, *};
use gpui_kit::*;
struct Spike { tree: Entity<TreeState>, ed: Entity<EditorState> }
impl Spike {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let items: Vec<TreeItem> = (0..50).map(|i| TreeItem::new(format!("t{i}"), format!("dbo.Table{i}"))).collect();
        let tree = cx.new(|cx| TreeState::new(cx).items(items));
        let ed = cx.new(|cx| EditorState::new(window, cx).language("sql").line_number(true).default_value(report::LINE.repeat(500)));
        window.on_next_frame(|w, _| { w.refresh(); w.on_next_frame(|w, _| { w.refresh(); w.on_next_frame(|_, _| report::done()) }) });
        Self { tree, ed }
    }
}
impl Render for Spike {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().flex().flex_row()
            .child(div().w(px(250.)).h_full().child(tree(&self.tree, |ix, e, sel, _, _| ListItem::new(ix).selected(sel).child(e.item().label.clone()))))
            .child(div().flex_1().h_full().child(Editor::new(&self.ed).h(relative(1.))))
    }
}
fn main() {
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        let b = Bounds::centered(None, size(px(1200.), px(800.)), cx);
        gpui_kit::open_window(WindowOptions { window_bounds: Some(WindowBounds::Windowed(b)), ..Default::default() }, cx, |w, cx| cx.new(|cx| Spike::new(w, cx))).detach_and_log_err(cx);
    });
}
