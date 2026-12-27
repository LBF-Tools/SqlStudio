//! What each token is for colouring.

use crate::lexer::{Kind, Token, lex};
use crate::words::{is_keyword, is_type};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Keyword,
    Type,
    Function,
    Variable,
    String,
    Number,
    Comment,
    Operator,
    /// Names and punctuation.
    Plain,
}

/// Tokens worth colouring, in order. Plain ones are left out.
pub fn classify(src: &str) -> Vec<(Token, Class)> {
    classify_tokens(src, &lex(src))
}

/// The same for a text that was cut into tokens before.
pub fn classify_tokens(src: &str, t: &[Token]) -> Vec<(Token, Class)> {
    let mut out = Vec::with_capacity(t.len());
    for (i, k) in t.iter().enumerate() {
        let class = match k.kind {
            Kind::Word => {
                let w = k.text(src);
                let member = i > 0 && t[i - 1].kind == Kind::Dot;
                let called = t.get(i + 1).is_some_and(|n| n.kind == Kind::Open);
                if member {
                    if called { Class::Function } else { Class::Plain }
                } else if is_type(w) {
                    Class::Type
                } else if is_keyword(w) {
                    Class::Keyword
                } else if called {
                    Class::Function
                } else {
                    Class::Plain
                }
            }
            Kind::Go => Class::Keyword,
            Kind::Variable => Class::Variable,
            Kind::String => Class::String,
            Kind::Number => Class::Number,
            Kind::Comment => Class::Comment,
            Kind::Operator => Class::Operator,
            _ => Class::Plain,
        };
        if class != Class::Plain {
            out.push((*k, class));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_by_meaning() {
        let src = "SELECT o.[Date], o.Count(1), GETDATE(), @a, N'x', 1.5 FROM dbo.[Order] o WITH (NOLOCK) -- hi\nDECLARE @i int; BEGIN TRY THROW END TRY\nGO 2";
        let got: Vec<(&str, Class)> = classify(src).into_iter().map(|(t, c)| (t.text(src), c)).collect();
        for want in [
            ("SELECT", Class::Keyword),
            ("Count", Class::Function),
            ("GETDATE", Class::Function),
            ("@a", Class::Variable),
            ("N'x'", Class::String),
            ("1.5", Class::Number),
            ("NOLOCK", Class::Keyword),
            ("-- hi", Class::Comment),
            ("int", Class::Type),
            ("TRY", Class::Keyword),
            ("GO 2", Class::Keyword),
        ] {
            assert!(got.contains(&want), "{want:?} not in {got:?}");
        }
        assert!(!got.iter().any(|g| ["o", "dbo", "[Date]", "[Order]"].contains(&g.0)));
    }
}
