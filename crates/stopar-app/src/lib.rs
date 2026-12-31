//! Shared commands and session state. The window, Lua and later MCP call them, so every action has
//! an origin, says what it does to the game, and writes can be undone.
//!
//! Scans run in the background: the command returns at once and [`Command::JobStatus`] or
//! [`Command::WaitJob`] tells how far it is. The game is never stopped.

mod scan;
mod selection;

pub use scan::{Config, Group, Hint, JobState, ResultRow, ScanInfo, SnapshotInfo, StepInfo, Summary};
pub use selection::{Rule, Selection};
pub use stopar_core as core;

use scan::Scan;
use std::{fmt, path::PathBuf, sync::Arc, time::Duration};
use stopar_core::{Compare, FloatMatch, InputError, Relation, ValueType};
use stopar_helper::{Client, protocol::FailKind};
use stopar_target::{Bits, Memory, Module, Process, anticheat, maps, modules, process};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    User,
    Lua,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Read,
    Write,
    /// Starts the helper, which can change the code of the game. Only the user may ask for it.
    Elevate,
}

#[derive(Debug, Clone)]
pub enum Command {
    /// Processes below `root` (a launcher), or all of them.
    ListProcesses {
        root: Option<i32>,
    },
    /// Known anti-cheat in a process. The UI asks before attaching, so that it can warn.
    DetectAntiCheat {
        pid: i32,
    },
    /// Attaches directly. Returns [`Error::NeedsHelper`] if the kernel does not allow it.
    Attach {
        pid: i32,
    },
    /// Attaches through the helper; `privileged` asks for a password. Which program is the helper cannot
    /// be chosen here: with a password it is always the installed one, otherwise [`Config::helper`].
    AttachWithHelper {
        pid: i32,
        privileged: bool,
    },
    ListModules,
    ReadMemory {
        addr: u64,
        len: usize,
    },
    WriteMemory {
        addr: u64,
        bytes: Vec<u8>,
    },
    /// Reverts the last write.
    Undo,
    /// Starts a new scan. Earlier results are replaced once it succeeds.
    FirstScan {
        value_type: ValueType,
        compare: Compare,
        float_match: FloatMatch,
        /// Alignment of addresses, a power of two; by default it follows from the type.
        step: Option<usize>,
        selection: Selection,
    },
    /// Narrows the results down.
    NextScan {
        compare: Compare,
        float_match: FloatMatch,
    },
    /// Returns to the results before the last scan or comparison of snapshots.
    UndoScan,
    /// Drops all results. Snapshots stay.
    ClearScan,
    /// Watches the results and marks and hides those that change on their own. The player should
    /// not do anything that changes the wanted value meanwhile.
    FindSelfChanging {
        time: Duration,
    },
    /// Hides marked results or shows them again. A next scan always covers both.
    HideSelfChanging(bool),
    /// Removes the marks.
    ForgetSelfChanging,
    TakeSnapshot {
        group: Group,
        selection: Selection,
    },
    RemoveSnapshot {
        id: u32,
    },
    /// Finds values that are the same within both groups of snapshots and differ between them.
    CompareSnapshots {
        value_type: ValueType,
        step: Option<usize>,
        relation: Relation,
    },
    /// Steps, counts, snapshots and disk space.
    ScanInfo,
    /// Rows sorted by address, without hidden ones.
    Results {
        offset: u64,
        limit: usize,
    },
    JobStatus,
    /// Waits for the running job, at most for `time`.
    WaitJob {
        time: Duration,
    },
    /// Stops the running job; results from before it stay.
    CancelJob,
    /// Most disk space results and snapshots may take.
    SetDiskLimit {
        bytes: u64,
    },
}

impl Command {
    pub fn effect(&self) -> Effect {
        match self {
            Command::WriteMemory { .. } | Command::Undo => Effect::Write,
            Command::AttachWithHelper { .. } => Effect::Elevate,
            _ => Effect::Read,
        }
    }
}

#[derive(Debug)]
pub enum Reply {
    Processes(Vec<Process>),
    AntiCheat(Option<&'static str>),
    Attached { bits: Bits },
    Modules(Vec<Module>),
    Bytes(Vec<u8>),
    Scan(ScanInfo),
    Results(Vec<ResultRow>),
    Job(JobState),
    Done,
}

#[derive(Debug)]
pub enum Error {
    /// A script asked for something only the user may do.
    UserOnly,
    NotAttached,
    NothingToUndo,
    /// The kernel denied direct access.
    NeedsHelper,
    /// Memory has changed since the write; reverting would overwrite a value that is not ours.
    Changed {
        addr: u64,
    },
    /// Another scan or snapshot is running.
    Busy,
    NoResults,
    /// The step before was dropped to save disk space.
    StepDropped,
    NoSnapshot,
    /// The selection contains no memory.
    NothingSelected,
    /// A bug in Stopar.
    Internal,
    Scan(stopar_core::Error),
    Target(stopar_target::Error),
    Helper(stopar_helper::Error),
}

impl From<stopar_target::Error> for Error {
    fn from(e: stopar_target::Error) -> Self {
        match e {
            stopar_target::Error::Permission => Error::NeedsHelper,
            e => Error::Target(e),
        }
    }
}

impl From<stopar_helper::Error> for Error {
    fn from(e: stopar_helper::Error) -> Self {
        if e.is(FailKind::Permission) { Error::NeedsHelper } else { Error::Helper(e) }
    }
}

impl From<stopar_core::Error> for Error {
    fn from(e: stopar_core::Error) -> Self {
        Error::Scan(e)
    }
}

impl From<InputError> for Error {
    fn from(e: InputError) -> Self {
        Error::Scan(e.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UserOnly => write!(f, "only the user may do this, not a script"),
            Error::NotAttached => write!(f, "no process is attached"),
            Error::NothingToUndo => write!(f, "nothing to undo"),
            Error::NeedsHelper => write!(f, "direct access denied, the helper is needed"),
            Error::Changed { addr } => write!(f, "memory at {addr:#x} has changed since the write"),
            Error::Busy => write!(f, "a scan is running, wait for it or cancel it"),
            Error::NoResults => write!(f, "there are no results yet, start with a first scan"),
            Error::StepDropped => write!(f, "the earlier results were deleted to save disk space"),
            Error::NoSnapshot => write!(f, "take at least one snapshot before the action and one after it"),
            Error::NothingSelected => write!(f, "no memory matches the selected options"),
            Error::Internal => write!(f, "the scan failed because of a bug in Stopar"),
            Error::Scan(e) => write!(f, "{e}"),
            Error::Target(e) => write!(f, "{e}"),
            Error::Helper(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub origin: Origin,
    pub addr: u64,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
}

pub struct Session {
    // Dropped first, which stops a running scan.
    scan: Scan,
    helper_path: PathBuf,
    memory: Option<Arc<Memory>>,
    helper: Option<Client>,
    history: Vec<HistoryEntry>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new(Config::default())
    }
}

impl Session {
    pub fn new(config: Config) -> Self {
        Self {
            helper_path: config.helper.clone(),
            scan: Scan::new(config),
            memory: None,
            helper: None,
            history: Vec::new(),
        }
    }

    pub fn execute(&mut self, origin: Origin, command: Command) -> Result<Reply, Error> {
        if command.effect() == Effect::Elevate && origin != Origin::User {
            return Err(Error::UserOnly);
        }
        self.scan.settle();
        match command {
            Command::ListProcesses { root } => {
                let all = process::list();
                Ok(Reply::Processes(root.map(|root| process::tree(&all, root)).unwrap_or(all)))
            }
            Command::DetectAntiCheat { pid } => Ok(Reply::AntiCheat(anticheat::detect(&maps::read(pid)?))),
            Command::Attach { pid } => {
                let memory = Memory::open(pid)?;
                self.attach(memory, None)
            }
            Command::AttachWithHelper { pid, privileged } => {
                let command =
                    if privileged { stopar_helper::privileged()? } else { stopar_helper::direct(&self.helper_path) };
                let mut client = Client::start(command)?;
                let memory = client.open(pid)?;
                self.attach(memory, Some(client))
            }
            Command::ListModules => {
                let memory = self.memory()?;
                Ok(Reply::Modules(modules::list(memory, &maps::read(memory.pid())?)))
            }
            Command::ReadMemory { addr, len } => Ok(Reply::Bytes(self.memory()?.read_vec(addr, len)?)),
            Command::WriteMemory { addr, bytes } => {
                let memory = self.memory()?;
                let before = memory.read_vec(addr, bytes.len())?;
                memory.write(addr, &bytes)?;
                self.history.push(HistoryEntry { origin, addr, before, after: bytes });
                Ok(Reply::Done)
            }
            Command::Undo => {
                let entry = self.history.last().ok_or(Error::NothingToUndo)?;
                let memory = self.memory()?;
                if memory.read_vec(entry.addr, entry.after.len())? != entry.after {
                    return Err(Error::Changed { addr: entry.addr });
                }
                memory.write(entry.addr, &entry.before)?;
                self.history.pop();
                Ok(Reply::Done)
            }
            Command::FirstScan { value_type, compare, float_match, step, selection } => {
                let memory = self.memory()?.clone();
                done(self.scan.first(&memory, value_type, compare, float_match, step, selection))
            }
            Command::NextScan { compare, float_match } => {
                let memory = self.memory()?.clone();
                done(self.scan.next(&memory, compare, float_match))
            }
            Command::UndoScan => done(self.scan.undo()),
            Command::ClearScan => done(self.scan.clear()),
            Command::FindSelfChanging { time } => {
                let memory = self.memory()?.clone();
                done(self.scan.watch(&memory, time))
            }
            Command::HideSelfChanging(hide) => {
                self.scan.hide_self_changing(hide);
                Ok(Reply::Done)
            }
            Command::ForgetSelfChanging => done(self.scan.forget_self_changing()),
            Command::TakeSnapshot { group, selection } => {
                let memory = self.memory()?.clone();
                done(self.scan.take_snapshot(&memory, group, selection))
            }
            Command::RemoveSnapshot { id } => done(self.scan.remove_snapshot(id)),
            Command::CompareSnapshots { value_type, step, relation } => {
                let memory = self.memory()?.clone();
                done(self.scan.compare_snapshots(&memory, value_type, step, relation))
            }
            Command::ScanInfo => Ok(Reply::Scan(self.scan.info())),
            Command::Results { offset, limit } => Ok(Reply::Results(self.scan.rows(self.memory()?, offset, limit))),
            Command::JobStatus => Ok(Reply::Job(self.scan.state())),
            Command::WaitJob { time } => Ok(Reply::Job(self.scan.wait(time))),
            Command::CancelJob => {
                self.scan.cancel();
                Ok(Reply::Done)
            }
            Command::SetDiskLimit { bytes } => {
                self.scan.set_disk_limit(bytes);
                Ok(Reply::Done)
            }
        }
    }

    pub fn history(&self) -> &[HistoryEntry] {
        &self.history
    }

    fn attach(&mut self, memory: Memory, helper: Option<Client>) -> Result<Reply, Error> {
        let maps = maps::read(memory.pid())?;
        let bits = modules::target_bits(&memory, &maps)?;
        self.scan.reset();
        self.history.clear();
        self.memory = Some(Arc::new(memory));
        self.helper = helper;
        Ok(Reply::Attached { bits })
    }

    fn memory(&self) -> Result<&Arc<Memory>, Error> {
        self.memory.as_ref().ok_or(Error::NotAttached)
    }
}

fn done(result: Result<(), Error>) -> Result<Reply, Error> {
    result.map(|()| Reply::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_must_not_start_the_helper() {
        let mut session = Session::default();
        for privileged in [false, true] {
            let command = Command::AttachWithHelper { pid: std::process::id() as i32, privileged };
            assert_eq!(command.effect(), Effect::Elevate);
            assert!(matches!(session.execute(Origin::Lua, command), Err(Error::UserOnly)));
        }
    }
}
