//! What is in a database: names, details, search and scripts.
//!
//! [`Server`] reads over background connections, so nothing here disturbs a
//! query tab. Older servers get queries without the columns they lack.

pub mod access;
mod activity;
mod backup;
mod builtin;
mod catalog;
mod check;
mod complete;
pub mod dac;
mod describe;
mod design;
mod details;
pub mod diagram;
mod follow;
mod generate;
mod import;
mod jobs;
mod nearer;
mod rows;
pub mod schemas;
mod script;
mod server;
mod snapshot;
mod store;
mod trace;
mod types;
mod version;
#[doc(hidden)]
pub use version::ADDED;

pub use activity::{Activity, Session, SessionText, Show, session_rows};
pub use backup::{Backup, BackupFacts, BackupFile, BackupKind, BackupSet, Restore, Work, chain};
pub use catalog::{Catalog, ColumnInfo, Hit, Kind, Object, Relation};
pub use check::Mistake;
pub use complete::{Suggestion, Suggestions, What, World, expand_star, suggest};
pub use describe::{Definition, Description, Signature, definition, describe, signature};
pub use design::{CheckPart, Design, Field, ForeignPart, IndexPart, Note, Steps};
pub use details::{Check, Column, Details, ForeignKey, Index, IndexKind, NamedText, Property, Trigger};
pub use follow::Jump;
pub use generate::{Generate, Progress};
pub use import::{Import, ImportColumn, ImportError, Problem, TableColumn};
pub use jobs::{Agent, Job, JobDetails, JobOutcome, JobRun, JobStep, JobTarget, history_rows, job_rows, step_rows};
pub use rows::{quote, text_literal};
pub use script::How;
pub use server::{Database, Server};
pub use store::{StoreState, StoredPlan, TopQuery, query_rows};
pub use trace::{TRACE_SQL, Trace, TraceEvent, TraceFilter, trace_rows, write_events};
pub use version::Columns;
