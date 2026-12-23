//! Connects the editor with what is known about the server: suggestions,
//! details on hovering, and the way to a definition.

use crate::query::QueryTab;
use gpui_kit::component::input::{CompletionProvider, DefinitionProvider, HoverProvider, Rope, RopeExt as _};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, CompletionTriggerKind, Hover, HoverContents, LocationLink,
    MarkupContent, MarkupKind, TextEdit,
};
use meta::{Suggestions, What, World, definition, describe, suggest};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::str::FromStr as _;

/// Longer texts are looked at in the background, so that typing never waits.
/// For shorter ones that would only take longer.
const LONG: usize = 100_000;

/// What just happened to the text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Typed {
    One(char),
    Deleted,
    /// Pasted, or put there by a command.
    Much,
}

pub struct Assist {
    world: RefCell<World>,
    typed: Cell<Typed>,
    /// Suggest while typing, or only when asked.
    pub automatic: Cell<bool>,
    /// The name that Ctrl+click would follow.
    link: Cell<usize>,
    tab: WeakEntity<QueryTab>,
}

impl Assist {
    pub fn new(tab: WeakEntity<QueryTab>) -> Rc<Self> {
        Rc::new(Self { world: RefCell::default(), typed: Cell::new(Typed::Much), automatic: Cell::new(true), link: Cell::new(0), tab })
    }

    pub fn world(&self) -> World {
        self.world.borrow().clone()
    }

    /// Returns the old one, because freeing it may take a while.
    pub fn set_world(&self, world: World) -> World {
        self.world.replace(world)
    }

    /// Puts all of it into an editor.
    pub fn attach(self: &Rc<Self>, editor: &mut gpui_kit::component::input::EditorState) {
        let lsp = editor.lsp_mut();
        lsp.completion_provider = Some(self.clone());
        lsp.hover_provider = Some(self.clone());
        lsp.definition_provider = Some(self.clone());

        lsp.set_completion_highlighter(Rc::new(|_: &str, item: &CompletionItem| {
            // Lengths differ only for letters that are not in names.
            let (label, typed) = (item.label.to_lowercase(), item.filter_text.as_deref().unwrap_or("").to_lowercase());
            let found = label.find(&typed).filter(|_| !typed.is_empty() && label.len() == item.label.len());
            found.map(|i| i..i + typed.len()).into_iter().collect()
        }));
        let me = Rc::downgrade(self);
        lsp.show_document = Some(Rc::new(move |_, window, cx| {
            let Some(me) = me.upgrade() else { return true };
            let (tab, at) = (me.tab.clone(), me.link.get());
            // The editor is busy with the click.
            window.defer(cx, move |window, cx| {
                let _ = tab.update(cx, |t, cx| t.follow(at, window, cx));
            });
            true
        }));
    }
}

fn span(text: &Rope, r: &Range<usize>) -> lsp_types::Range {
    lsp_types::Range { start: text.offset_to_position(r.start), end: text.offset_to_position(r.end) }
}

/// Runs at once when that is quick, and in the background otherwise.
fn work<T: Send + 'static>(text: &Rope, cx: &App, f: impl FnOnce(&Rope, &str) -> T + Send + 'static) -> Task<Result<T>> {
    if text.len() < LONG {
        return Task::ready(Ok(f(text, &text.to_string())));
    }
    let text = text.clone();
    cx.background_executor().spawn(async move { Ok(f(&text, &text.to_string())) })
}

/// Whether something typed is a reason to show suggestions. Enter and Tab take
/// a suggestion, so a menu that nobody expects is worse than none.
fn wanted(typed: Typed, s: &Suggestions, before: &str) -> bool {
    let first = s.items.first().map(|i| i.what);
    match typed {
        Typed::One(c) if c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$' | '.' | '[') => true,
        Typed::One(' ') => {
            const AFTER: &[&str] = &["FROM", "JOIN", "INTO", "UPDATE", "EXEC", "EXECUTE", "ON", "APPLY", "TABLE", "USE"];
            let word = before.trim_end().rsplit(|c: char| !c.is_alphanumeric()).next().unwrap_or("");
            AFTER.iter().any(|a| a.eq_ignore_ascii_case(word))
        }
        // The columns of an INSERT, or the parts of a date.
        Typed::One('(') => first == Some(What::AllColumns) || s.items.first().is_some_and(|i| i.what == What::Word && i.label == "year"),
        Typed::Deleted => !s.prefix.is_empty(),
        Typed::One(_) | Typed::Much => false,
    }
}

impl CompletionProvider for Assist {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let asked = trigger.trigger_kind == CompletionTriggerKind::INVOKED;
        let typed = self.typed.replace(Typed::Much);
        if !asked && (typed == Typed::Much || !self.automatic.get()) {
            return Task::ready(Ok(CompletionResponse::Array(vec![])));
        }
        let world = self.world();
        let found = work(text, cx, move |rope, src| {
            let mut s = suggest(src, offset, &world, asked);
            if !asked && !wanted(typed, &s, &src[..offset]) {
                s.items.clear();
            }
            let range = span(rope, &s.replace);
            let prefix = s.prefix;
            let item = |i: meta::Suggestion| CompletionItem {
                label: i.label,
                detail: Some(i.detail).filter(|d| !d.is_empty()),
                filter_text: Some(prefix.clone()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text: i.insert })),
                ..Default::default()
            };
            (s.items.into_iter().map(item).collect(), s.missing)
        });
        let tab = self.tab.clone();
        window.spawn(cx, async move |cx| {
            let (items, missing): (Vec<CompletionItem>, _) = found.await?;
            // The menu is always as wide as it may be, so it may be no wider
            // than what is in it.
            let longest =
                items.iter().map(|i| i.label.chars().count() + i.detail.as_ref().map_or(0, |d| d.chars().count())).max().unwrap_or(0);
            let width = px((longest as f32 * 9.0 + 60.0).clamp(240.0, 760.0));
            let _ = tab.update(cx, |t, cx| t.editor.update(cx, |e, _| e.lsp_mut().completion_menu.max_width = width));
            if let Some(database) = missing {
                let _ = tab.update(cx, |t, cx| t.need_database(database, asked, cx));
            }
            Ok(CompletionResponse::Array(items))
        })
    }

    /// Always, because an answer with nothing in it closes the menu.
    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        let mut c = new_text.chars();
        self.typed.set(match (c.next(), c.next()) {
            (None, _) => Typed::Deleted,
            (Some(one), None) => Typed::One(one),
            // A bracket or quote with its partner.
            (Some(one @ ('(' | '[')), Some(')' | ']')) if c.next().is_none() => Typed::One(one),
            _ => Typed::Much,
        });
        true
    }
}

impl HoverProvider for Assist {
    fn hover(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<Result<Option<Hover>>> {
        let world = self.world();
        work(text, cx, move |rope, src| {
            describe(src, offset, &world).map(|d| Hover {
                contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value: d.text }),
                range: Some(span(rope, &d.range)),
            })
        })
    }
}

impl DefinitionProvider for Assist {
    fn definitions(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<Result<Vec<LocationLink>>> {
        self.link.set(offset);
        let world = self.world();
        work(text, cx, move |_, src| {
            let uri = lsp_types::Uri::from_str("sql:definition").ok();
            // Where it leads is found again on the click.
            let link = |target_uri| LocationLink {
                origin_selection_range: None,
                target_uri,
                target_range: lsp_types::Range::default(),
                target_selection_range: lsp_types::Range::default(),
            };
            definition(src, offset, &world).and(uri).map(link).into_iter().collect()
        })
    }
}
