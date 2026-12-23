//! T-SQL understanding that keeps working while the SQL is broken.
//!
//! There is no grammar here on purpose. Text is cut into tokens, tokens into
//! statements, and only the statement at the caret is analysed, so an error in
//! one statement never affects another.

pub mod classify;
pub mod lexer;
pub mod scope;
pub mod script;
pub mod split;
mod words;

pub use classify::{Class, classify};
pub use lexer::{Kind, Token, lex};
pub use scope::{Completion, Context, Source, SourceKind, complete};
pub use script::{Risk, RiskKind, changes_objects, name_at, redact, risks, statement_at, whole_statements};
pub use split::{Batch, batches, statements};
