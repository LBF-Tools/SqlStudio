//! Query results held by column in immutable pages.
//!
//! One writer appends rows while any number of readers format cells. Pages past
//! the memory budget go to a temp file that Windows deletes when it closes.

mod compare;
mod copy;
mod excel;
mod join;
mod page;
mod pretty;
mod spill;
mod store;
mod summary;
mod value;
mod view;

pub use compare::{Comparison, compare, guess_key, pair_columns};
pub use copy::{Area, Format, Job, literal, to_string, write, write_inserts};
pub use excel::{Notes, write_excel};
pub use join::{fits, join};
pub use pretty::pretty;
pub use spill::Storage;
pub use store::{Cell, ResultSet, Writer};
pub use summary::{Numbers, Summary, summarize};
pub use value::{Column, Type};
pub use view::{Filter, Needle, Sort, Test, View, arrange};
