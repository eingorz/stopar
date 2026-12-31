//! Value scans, the filter for values that change on their own, comparison of snapshots, and pointer scans.
//!
//! Memory comes from a [`Source`], so nothing here knows about processes. The target keeps
//! running during a scan: what cannot be read is left out and counted in [`Stats`].

mod cell;
mod compare;
mod engine;
mod paths;
mod pointers;
mod results;
mod snapshot;
mod store;
mod value;

pub use compare::{Compare, FloatMatch};
pub use engine::{Control, Engine, Query, Region, Stats, merge_regions};
pub use paths::{MAX_DEPTH, Path, PathSet};
pub use pointers::{Base, Limited, PathLimit, PathQuery, PointerMap, PointerSize, Reach, follow};
pub use results::{ResultSet, Row};
pub use snapshot::{Comparison, Relation, Snapshot};
pub use store::Disk;
pub use value::{Encoding, InputError, Kind, MAX_PATTERN, Value, ValueType};

use std::{fmt, io};

/// Memory to scan.
pub trait Source: Sync {
    /// Reads from `addr` up to the first byte that cannot be read; returns the number of bytes.
    fn read(&self, addr: u64, buf: &mut [u8]) -> usize;
}

#[derive(Debug)]
pub enum Error {
    Cancelled,
    /// Results and snapshots would take more space than allowed.
    DiskLimit {
        limit: u64,
    },
    DiskFull,
    Io(io::Error),
    Input(InputError),
}

impl Error {
    fn disk(e: io::Error) -> Self {
        match e.raw_os_error() {
            Some(libc::ENOSPC | libc::EDQUOT) => Error::DiskFull,
            _ => Error::Io(e),
        }
    }
}

impl From<InputError> for Error {
    fn from(e: InputError) -> Self {
        Error::Input(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Cancelled => write!(f, "cancelled"),
            Error::DiskLimit { limit } => write!(
                f,
                "results need more than the {:.1} GB of disk space Stopar may use; search for a known value, \
                 delete snapshots or raise the limit",
                *limit as f64 / 1e9
            ),
            Error::DiskFull => write!(f, "the disk with temporary files is full; free some space and scan again"),
            Error::Io(e) => write!(f, "cannot use a temporary file: {e}"),
            Error::Input(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}
