//! Colours the editor with our own T-SQL lexer.

use gpui_kit::base::input::{EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter, InputHighlighterFactory};
use gpui_kit::component::Rope;
use gpui_kit::{Context, HighlightStyle, SharedString, Window};
use std::ops::Range;
use std::rc::Rc;
use tsql::{Class, Token, classify_tokens, folds_of, lex};

pub fn factory() -> InputHighlighterFactory {
    Rc::new(|_| Some(Box::new(Sql::default())))
}

#[derive(Default)]
struct Sql {
    tokens: Vec<(Token, Class)>,
    folds: Vec<FoldRange>,
}

impl InputHighlighter for Sql {
    fn language(&self) -> SharedString {
        "sql".into()
    }

    // The whole script is read again, once: about 3 ms per megabyte.
    fn update(&mut self, _: Option<InputEdit>, text: &Rope, folding: bool, _: &mut Window, _: &mut Context<EditorState>) {
        let text = text.to_string();
        let tokens = lex(&text);
        self.tokens = classify_tokens(&text, &tokens);
        self.folds = if folding { folds_of(&text, &tokens).into_iter().map(|(a, b)| FoldRange::new(a, b)).collect() } else { vec![] };
    }

    fn update_batch(&mut self, edits: &[(InputEdit, Rope)], folding: bool, window: &mut Window, cx: &mut Context<EditorState>) {
        if let Some((edit, text)) = edits.last() {
            self.update(Some(*edit), text, folding, window, cx);
        }
    }

    fn styles(&self, range: &Range<usize>, theme: &dyn HighlightStyleResolver) -> Vec<(Range<usize>, HighlightStyle)> {
        let mut out = vec![];
        let mut at = range.start;
        let first = self.tokens.partition_point(|t| t.0.end as usize <= range.start);
        for (t, class) in &self.tokens[first..] {
            let (s, e) = ((t.start as usize).max(at), (t.end as usize).min(range.end));
            if s >= range.end {
                break;
            }
            if s > at {
                out.push((at..s, HighlightStyle::default()));
            }
            if e > s {
                out.push((s..e, theme.style(name(*class)).unwrap_or_default()));
                at = e;
            }
        }
        if at < range.end {
            out.push((at..range.end, HighlightStyle::default()));
        }
        out
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        self.folds.clone()
    }
}

fn name(c: Class) -> &'static str {
    match c {
        Class::Keyword => "keyword",
        Class::Type => "type",
        Class::Function => "function",
        Class::Variable => "variable.special",
        Class::String => "string",
        Class::Number => "number",
        Class::Comment => "comment",
        Class::Operator => "operator",
        Class::Plain => "variable",
    }
}
