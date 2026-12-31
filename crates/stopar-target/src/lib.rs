//! Access to the target process: choosing a process, maps, memory, modules and watchpoints.
//! Nothing here stops the target; `stopar-helper` does the ptrace interventions.

pub mod anticheat;
pub mod describe;
pub mod maps;
pub mod memory;
pub mod modules;
pub mod procdir;
pub mod process;
pub mod watch;

pub use describe::{Access, Details, Runtime};
pub use maps::Mapping;
pub use memory::Memory;
pub use modules::{Bits, Module, ModuleKind};
pub use procdir::ProcDir;
pub use process::Process;

use std::{fmt, io};

#[derive(Debug)]
pub enum Error {
    /// The kernel denied access (Yama, another user). The helper can help.
    Permission,
    /// The process is no longer running.
    Gone,
    Io(io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        match e.raw_os_error() {
            Some(libc::EPERM | libc::EACCES) => Error::Permission,
            Some(libc::ESRCH | libc::ENOENT) => Error::Gone,
            _ => Error::Io(e),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Permission => write!(f, "permission denied by the kernel"),
            Error::Gone => write!(f, "process is gone"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}
