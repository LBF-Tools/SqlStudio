//! A searchable list in a dialog: commands, databases, files and history.

use gpui_kit::component::command::{Command, CommandItem, CommandState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;

/// One choice. `value` is what the caller gets back.
#[derive(Clone)]
pub struct Item<T> {
    pub label: SharedString,
    /// Shown at the right, and searched as well.
    pub detail: SharedString,
    pub value: T,
}

/// Finds items for what was typed. Without one, the picker filters by itself.
pub type Search<T> = Rc<dyn Fn(String, &mut App) -> Task<Vec<Item<T>>>>;
type Choose<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

struct Picker<T: Clone + 'static> {
    state: Entity<CommandState>,
    items: Vec<Item<T>>,
    hint: SharedString,
    search: Option<Search<T>>,
    /// Dropping it forgets a search that is no longer wanted.
    searching: Option<Task<()>>,
    choose: Choose<T>,
    /// Gets the keyboard back before the choice is carried out.
    before: Option<FocusHandle>,
}

pub fn open<T: Clone + 'static>(
    hint: &'static str,
    items: Vec<Item<T>>,
    search: Option<Search<T>>,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (state, before) = (cx.new(|cx| CommandState::new(window, cx)), window.focused(cx));
    let picker = cx.new(|cx| {
        let mut p = Picker { state: state.clone(), items, hint: hint.into(), search, searching: None, choose: Rc::new(choose), before };
        p.find(String::new(), cx);
        p
    });
    let first = Cell::new(true);
    window.open_dialog(cx, move |d, window, cx| {
        if first.replace(false) {
            state.update(cx, |s, cx| s.focus(window, cx));
        }
        d.w(px(720.0)).close_button(false).p_0().child(picker.clone())
    });
}

impl<T: Clone + 'static> Picker<T> {
    fn find(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(search) = self.search.clone() else { return };
        let found = search(text, cx);
        self.searching = Some(cx.spawn(async move |this, cx| {
            let items = found.await;
            let _ = this.update(cx, |p, cx| {
                p.items = items;
                cx.notify();
            });
        }));
    }
}

impl<T: Clone + 'static> Render for Picker<T> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let items = self.items.iter().map(|i| {
            let (label, detail) = (i.label.clone(), i.detail.clone());
            CommandItem::new().label(i.label.clone()).keywords([i.detail.clone()]).child(move |_, _| {
                div()
                    .flex()
                    .w_full()
                    .gap_4()
                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                    .child(div().flex_none().max_w(px(320.0)).truncate().text_xs().text_color(muted).child(detail.clone()))
            })
        });
        let (query, confirm) = (cx.entity().downgrade(), cx.entity().downgrade());
        Command::new(&self.state)
            .items(items)
            .placeholder(self.hint.clone())
            .bordered(false)
            .filterable(self.search.is_none())
            .max_h(px(420.0))
            .empty(|_, _, _| div().p_4().child("Nothing found"))
            .on_query(move |text, _, cx| {
                let _ = query.update(cx, |p, cx| p.find(text.to_string(), cx));
            })
            .on_confirm(move |at, window, cx| {
                let Some(p) = confirm.upgrade() else { return };
                let (choose, before) = (p.read(cx).choose.clone(), p.read(cx).before.clone());
                let Some(item) = p.read(cx).items.get(at.row).cloned() else { return };
                window.close_dialog(cx);
                if let Some(f) = before {
                    window.focus(&f, cx);
                }
                choose(item.value, window, cx);
            })
    }
}
