//! Changes rows of a table.
//!
//! There is one way to write: [`Script::new`] turns [`Changes`] into statements,
//! people see them, and [`Script::apply`] sends exactly those, all or none.

mod apply;
mod changes;
mod table;
mod value;

pub use apply::{Change, Conflict, Difference, Failure, Problem, Script};
pub use changes::{Changes, Values};
pub use table::{Field, Rows, Table};
pub use value::check;
