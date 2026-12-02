//! Tape storage primitives for AtticDB.
//!
//! Import storage types from the crate root. Implementation modules aren't public.
//! Deterministic disk and driver access require the `sim` feature outside unit tests.
//!
//! ```compile_fail
//! use atticdb_tape::writer::WriterCore;
//! ```
//!
//! ```compile_fail
//! use atticdb_tape::dir::DataDir;
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub(crate) mod crc32c;
pub(crate) mod dir;
mod error;
pub(crate) mod frame;
#[cfg(any(test, feature = "sim"))]
pub mod hook;
pub(crate) mod io;
mod lsn_index;
pub(crate) mod recovery;
mod rewrite;
pub(crate) mod segment;
#[cfg(any(test, feature = "sim"))]
pub mod sim;
#[cfg(any(test, feature = "sim"))]
pub(crate) mod simdisk;
mod state_machine;
pub(crate) mod writer;

pub use crc32c::{crc32c, Crc32c};
pub use dir::{atomic_install, stored_segment_size, HeldLock, MANIFEST_PURGED};
pub use error::{Error, Result};
pub use frame::{Digest, Frame, Header, Kind};
#[cfg(any(test, feature = "sim"))]
pub use hook::{HookIo, Next, Op};
pub use io::{Clock, FileId, Io, LockGuard, StdIo, SystemClock};
pub use lsn_index::LsnIndexStats;
pub use recovery::RecoveryReport;
pub use rewrite::Rewriter;
#[cfg(any(test, feature = "sim"))]
pub use simdisk::SimDisk;
pub use state_machine::{CommittedRecord, NoopStateMachine, Prepare, StateMachine};
pub use writer::{
    default_free_space_floor, Committed, Durability, DurableReads, Outcome, PreparedBatch, Reader,
    RecordInput, StageTimes, Tape, TapeOptions, WriteError, WriteResult,
};
