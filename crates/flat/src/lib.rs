//! Text files with rows, such as CSV: how they are written, which types their
//! columns have, and their values as SQL Server reads them in any language.

mod read;
mod scan;
mod target;
mod value;

pub use read::{Encoding, Format, Reader, Record, SEPARATORS};
pub use scan::{Column, Scan, Stop};
pub use target::{Target, Why};
pub use value::{DateOrder, Reading};
