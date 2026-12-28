//! A small dialog that asks for a name or a few other words.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::*;
use std::rc::Rc;

/// A question. What is masked is not shown while it is typed.
pub struct Field {
    pub label: &'static str,
    pub hint: &'static str,
    pub masked: bool,
}

/// Takes the answers, or says what is wrong with them.
type Then = Rc<dyn Fn(Vec<String>, &mut Window, &mut App) -> Result<(), String>>;

struct Prompt {
    title: SharedString,
    fields: Vec<(&'static str, Entity<InputState>)>,
    yes: &'static str,
    note: &'static str,
    error: Option<String>,
    then: Then,
    _events: Vec<Subscription>,
}

pub fn open(
    title: impl Into<SharedString>,
    fields: Vec<Field>,
    note: &'static str,
    yes: &'static str,
    window: &mut Window,
    cx: &mut App,
    then: impl Fn(Vec<String>, &mut Window, &mut App) -> Result<(), String> + 'static,
) {
    let title = title.into();
    let form = cx.new(|cx: &mut Context<Prompt>| {
        let mut events = vec![];
        let fields = fields
            .into_iter()
            .map(|f| {
                let input = cx.new(|cx| {
                    let mut i = InputState::new(window, cx).placeholder(f.hint);
                    i.set_masked(f.masked, window, cx);
                    i
                });
                events.push(cx.subscribe_in(&input, window, |p: &mut Prompt, _, e: &InputEvent, window, cx| {
                    if matches!(e, InputEvent::PressEnter { .. }) {
                        p.go(window, cx);
                    }
                }));
                (f.label, input)
            })
            .collect();
        Prompt { title, fields, yes, note, error: None, then: Rc::new(then), _events: events }
    });
    show(form, window, cx);
}

fn show(form: Entity<Prompt>, window: &mut Window, cx: &mut App) {
    let (title, first) = (form.read(cx).title.clone(), form.read(cx).fields.first().map(|f| f.1.clone()));
    // Enter in a field goes on by itself.
    window.open_dialog(cx, move |d, _, _| d.title(title.clone()).w(px(440.0)).on_ok(|_, _, _| false).child(form.clone()));
    // Opening gives the keyboard to the first button.
    window.defer(cx, move |window, cx| {
        if let Some(f) = first {
            f.update(cx, |f, cx| f.focus(window, cx));
        }
    });
}

impl Prompt {
    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answers = self.fields.iter().map(|f| f.1.read(cx).value().to_string()).collect();
        // What comes next may be another dialog, so this one goes first.
        let then = self.then.clone();
        window.close_dialog(cx);
        let me = cx.entity();
        window.defer(cx, move |window, cx| {
            if let Err(e) = then(answers, window, cx) {
                me.update(cx, |p, _| p.error = Some(e));
                show(me, window, cx);
            }
        });
    }
}

impl Render for Prompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let rows = self.fields.iter().map(|(label, input)| {
            div().flex().flex_col().gap_1().child(div().text_sm().text_color(muted).child(*label)).child(Input::new(input))
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(rows)
            .children((!self.note.is_empty()).then(|| div().text_sm().text_color(muted).child(self.note)))
            .children(self.error.clone().map(|e| div().text_sm().text_color(danger).child(e)))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("prompt-no").label("Cancel").ghost().on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("prompt-yes").label(self.yes).primary().on_click(cx.listener(|p, _, window, cx| p.go(window, cx)))),
            )
    }
}
