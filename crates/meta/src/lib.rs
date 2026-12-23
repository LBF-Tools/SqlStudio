//! What is in a database: names, details, search and scripts.
//!
//! [`Server`] reads over background connections, so nothing here disturbs a
//! query tab. Older servers get queries without the columns they lack.

mod catalog;
mod details;
mod generate;
mod rows;
mod script;
mod server;
mod snapshot;
mod types;
mod version;

pub use catalog::{Catalog, ColumnInfo, Hit, Kind, Object};
pub use details::{Check, Column, Details, ForeignKey, Index, IndexKind, NamedText, Property, Trigger};
pub use generate::{Generate, Progress};
pub use rows::{quote, text_literal};
pub use script::How;
pub use server::{Database, Server};
pub use version::Columns;
