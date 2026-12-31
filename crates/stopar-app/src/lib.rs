//! Společné příkazy a stav relace. Volá je okno, Lua a později MCP, takže každá akce má původce,
//! říká, co s hrou dělá, a zápisy jdou vrátit.

use std::{fmt, path::PathBuf};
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
}

#[derive(Debug, Clone)]
pub enum Command {
    /// Procesy pod `root` (launcher), nebo všechny.
    ListProcesses {
        root: Option<i32>,
    },
    /// Známý anti-cheat v procesu. UI se ptá před připojením, aby mohlo varovat.
    DetectAntiCheat {
        pid: i32,
    },
    /// Připojí se přímo. Když to kernel nedovolí, vrátí [`Error::NeedsHelper`].
    Attach {
        pid: i32,
    },
    /// Připojí se přes helper, u `privileged` s dotazem na heslo.
    AttachWithHelper {
        pid: i32,
        helper: PathBuf,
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
    /// Vrátí poslední zápis.
    Undo,
}

impl Command {
    pub fn effect(&self) -> Effect {
        match self {
            Command::WriteMemory { .. } | Command::Undo => Effect::Write,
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
    Done,
}

#[derive(Debug)]
pub enum Error {
    NotAttached,
    NothingToUndo,
    /// Přímý přístup kernel odmítl.
    NeedsHelper,
    /// Paměť se od zápisu změnila, vrácení by přepsalo cizí hodnotu.
    Changed {
        addr: u64,
    },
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

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotAttached => write!(f, "no process is attached"),
            Error::NothingToUndo => write!(f, "nothing to undo"),
            Error::NeedsHelper => write!(f, "direct access denied, the helper is needed"),
            Error::Changed { addr } => write!(f, "memory at {addr:#x} has changed since the write"),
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

#[derive(Default)]
pub struct Session {
    memory: Option<Memory>,
    helper: Option<Client>,
    history: Vec<HistoryEntry>,
}

impl Session {
    pub fn execute(&mut self, origin: Origin, command: Command) -> Result<Reply, Error> {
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
            Command::AttachWithHelper { pid, helper, privileged } => {
                let command =
                    if privileged { stopar_helper::privileged(&helper) } else { stopar_helper::direct(&helper) };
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
        }
    }

    pub fn history(&self) -> &[HistoryEntry] {
        &self.history
    }

    fn attach(&mut self, memory: Memory, helper: Option<Client>) -> Result<Reply, Error> {
        let maps = maps::read(memory.pid())?;
        let bits = modules::target_bits(&memory, &maps)?;
        self.history.clear();
        self.memory = Some(memory);
        self.helper = helper;
        Ok(Reply::Attached { bits })
    }

    fn memory(&self) -> Result<&Memory, Error> {
        self.memory.as_ref().ok_or(Error::NotAttached)
    }
}
