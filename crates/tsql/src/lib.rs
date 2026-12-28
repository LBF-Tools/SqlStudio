//! T-SQL understanding that keeps working while the SQL is broken.
//!
//! There is no grammar here on purpose. Text is cut into tokens, tokens into
//! statements, and only the statement at the caret is analysed, so an error in
//! one statement never affects another.

pub mod classify;
pub mod fold;
pub mod format;
pub mod lexer;
pub mod scope;
pub mod script;
pub mod split;
pub mod sqlcmd;
mod words;

pub use classify::{Class, classify, classify_tokens};
pub use fold::{folds, folds_of};
pub use format::{Refused, format};
pub use lexer::{Kind, Token, lex};
pub use scope::{Call, Completion, Context, Source, SourceKind, Star, call_at, complete, declared_at, star_at, written};
pub use script::{Risk, RiskKind, changes_objects, name_at, redact, risks, statement_at, whole_statements};
pub use split::{Batch, batches, statements};
