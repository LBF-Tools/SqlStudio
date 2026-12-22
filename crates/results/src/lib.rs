//! Query results held by column in immutable pages.
//!
//! One writer appends rows while any number of readers format cells. Pages past
//! the memory budget go to a temp file that Windows deletes when it closes.

mod copy;
mod page;
mod spill;
mod store;
mod value;

pub use copy::{Area, tab_separated};
pub use spill::Storage;
pub use store::{Cell, ResultSet, Writer};
pub use value::{Column, Type};
