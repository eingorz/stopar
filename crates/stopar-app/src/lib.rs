//! Shared commands and session state. The window, Lua and later MCP call them, so every action has
//! an origin, says what it does to the game, and writes can be undone.
//!
//! Scans run in the background: the command returns at once and [`Command::JobStatus`] or
//! [`Command::WaitJob`] tells how far it is. The game is never stopped.

mod freeze;
mod places;
mod pointers;
mod scan;
mod selection;
pub mod settings;
mod table;
mod worker;

pub use places::Place;
pub use pointers::{PathModules, PathOptions, PathRound, PathRow, PathStage, PathsInfo, Suggestion};
pub use scan::{Config, FilterInfo, Group, Hint, JobState, ResultRow, ScanInfo, SnapshotInfo, StepInfo, Summary};
pub use selection::{Rule, Selection};
pub use settings::Settings;
pub use stopar_core as core;
pub use stopar_table::{self as cheat_table, Entry, EntryKind, Fields, Key, Style, ValueKind};
pub use stopar_target::{Access, Bits, Details, Runtime, process::Role};
pub use table::{EntryValue, Live, TableInfo, unsupported};
pub use worker::Worker;

use freeze::Freezer;
use places::Places;
use pointers::{Game, Pointers};
use scan::Scan;
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use stopar_core::{Compare, FloatMatch, InputError, Kind, Relation, ValueType};
use stopar_helper::{Client, protocol::FailKind};
use stopar_table::AddressError;
use stopar_target::{Mapping, Memory, Module, Process, anticheat, maps, modules, process};
use table::OpenTable;

/// The memory map of a game can have thousands of lines, so visible values share one for a while.
const MAPS_FOR: Duration = Duration::from_millis(250);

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
    /// Opens or writes a file. Only the user may ask for it.
    File,
}

#[derive(Debug, Clone)]
pub enum Command {
    /// Processes below `root` (a launcher), or all of them.
    ListProcesses {
        root: Option<i32>,
    },
    /// All processes with what is needed to choose one.
    DescribeProcesses,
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
    /// The attached process and whether it still runs.
    Status,
    ListModules,
    ReadMemory {
        addr: u64,
        len: usize,
    },
    WriteMemory {
        addr: u64,
        bytes: Vec<u8>,
    },
    /// Writes a value as typed.
    WriteValue {
        addr: u64,
        kind: ValueKind,
        text: String,
    },
    /// Reverts the last write.
    Undo,
    /// Reverts the last write even if the game has changed the value since.
    UndoAnyway,
    /// Reverts the last write or the last edit of the table, whichever came later.
    UndoLast,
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
    /// Shows only results that contain the text in their address, start with it in their value, or lie in
    /// a module of that name; and only those in modules with `static_only`. Runs in the background.
    FilterResults {
        text: String,
        static_only: bool,
    },
    /// Values of the addresses in all snapshots, by the order of the snapshots.
    SnapshotValues {
        addresses: Vec<(u64, Kind)>,
    },
    /// Values around an address, as several types.
    Inspect {
        addr: u64,
        kind: ValueKind,
    },
    /// Address of an expression such as `game.exe+10`, and the value there.
    Evaluate {
        fields: Fields,
        parent: Option<Key>,
    },
    NewTable,
    OpenTable {
        path: PathBuf,
    },
    /// Saves to `path`, or to where the table came from. Fails if another program has changed the file,
    /// unless `overwrite` is set.
    SaveTable {
        path: Option<PathBuf>,
        overwrite: bool,
    },
    TableInfo,
    /// Live values of the given entries, so only the visible ones have to be read.
    EntryValues {
        keys: Vec<Key>,
    },
    AddEntry {
        parent: Option<Key>,
        fields: Fields,
    },
    /// Adds found addresses; one in a module is written as `"game.exe"+offset`.
    AddAddresses {
        parent: Option<Key>,
        addresses: Vec<(u64, ValueKind)>,
    },
    AddGroup {
        parent: Option<Key>,
        description: String,
    },
    EditEntry {
        key: Key,
        fields: Fields,
    },
    RenameEntry {
        key: Key,
        description: String,
    },
    MoveEntry {
        key: Key,
        parent: Option<Key>,
    },
    RemoveEntry {
        key: Key,
    },
    /// Writes a typed value to the address of the entry. If it is frozen, the new value is kept.
    SetEntryValue {
        key: Key,
        text: String,
    },
    /// Keeps the value an entry has now, or lets it change again.
    Freeze {
        key: Key,
        on: bool,
    },
    /// Finds pointer paths to an address, which stay valid after a restart of the game. Without options,
    /// Stopar chooses them. Replaces earlier paths for the same program.
    FindPaths {
        addr: u64,
        kind: ValueKind,
        /// What the value is, for example the name of its entry.
        name: String,
        options: Option<PathOptions>,
        /// The last offset, from [`Hit::offset`] of an instruction that works with the value.
        last: Option<i32>,
    },
    /// After a restart of the game: keeps paths that lead to the new address of the value. If none does,
    /// nothing changes and [`PathsInfo::missed`] is set.
    ComparePaths {
        addr: u64,
    },
    /// Brings back the paths before the last comparison.
    UndoComparePaths,
    /// Deletes the paths of this program, also from the disk.
    ForgetPaths,
    /// State of the search for paths, `None` when there is none for this program.
    PathsInfo,
    /// Paths with where they lead now: first those that survived most restarts, then the shortest.
    Paths {
        offset: u64,
        limit: usize,
    },
    /// Shows only paths with the text in the module and its offset or as one of the offsets, and with at most
    /// `up_to` offsets; `removed` adds those that did not survive a restart.
    FilterPaths {
        text: String,
        up_to: Option<usize>,
        removed: bool,
    },
    /// Adds shown paths to the table.
    AddPaths {
        parent: Option<Key>,
        offset: u64,
        limit: usize,
    },
    /// Adds the first of all paths, whatever is shown. `replace` is an entry with an address from before the
    /// restart, which gets the path instead.
    AddBestPath {
        parent: Option<Key>,
        replace: Option<Key>,
    },
    /// Running processes of a program, to attach to it when it is started again.
    FindProgram {
        program: String,
        file: String,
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
            Command::WriteMemory { .. }
            | Command::WriteValue { .. }
            | Command::Undo
            | Command::UndoAnyway
            | Command::UndoLast
            | Command::SetEntryValue { .. }
            | Command::Freeze { .. } => Effect::Write,
            Command::AttachWithHelper { .. } => Effect::Elevate,
            Command::NewTable | Command::OpenTable { .. } | Command::SaveTable { .. } => Effect::File,
            _ => Effect::Read,
        }
    }
}

#[derive(Debug)]
pub enum Reply {
    Processes(Vec<Process>),
    AntiCheat(Option<&'static str>),
    Attached {
        bits: Bits,
    },
    Modules(Vec<Module>),
    Bytes(Vec<u8>),
    Scan(ScanInfo),
    Results(Vec<ResultRow>),
    Job(JobState),
    Descriptions(Vec<Details>),
    Status(Option<Status>),
    /// For each address the values in all snapshots.
    SnapshotValues(Vec<Vec<Option<String>>>),
    Inspected(Inspected),
    /// Address and the value there, or `None` if it cannot be read.
    Evaluated(u64, Option<String>),
    Paths(Option<Box<PathsInfo>>),
    PathRows(Vec<PathRow>),
    Table(TableInfo),
    Values(Vec<EntryValue>),
    Added(Vec<Key>),
    Undone(Undone),
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub process: Arc<Details>,
    pub bits: Bits,
    pub running: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Undone {
    Write { addr: u64 },
    Edit,
}

/// One address in detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspected {
    pub addr: u64,
    pub place: Place,
    /// The same bytes as different types.
    pub values: Vec<(String, String)>,
    /// Neighbours of the same type: distance, value, and the entry of the table with that address.
    pub nearby: Vec<(i64, Option<String>, Option<String>)>,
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
    /// Nothing can be read at the address of the value.
    Unreadable {
        addr: u64,
    },
    /// The table has no file yet.
    NoFile,
    /// The address is in a module already, so it needs no pointers.
    Static {
        module: String,
        offset: u64,
    },
    BadPathOptions,
    /// The module paths should start in is not loaded.
    NoModule,
    NoPaths,
    /// The paths were already checked in this run of the game.
    NotRestarted,
    OtherProgram,
    Address(AddressError),
    Table(stopar_table::Error),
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

impl From<AddressError> for Error {
    fn from(e: AddressError) -> Self {
        Error::Address(e)
    }
}

impl From<stopar_table::Error> for Error {
    fn from(e: stopar_table::Error) -> Self {
        Error::Table(e)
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
            Error::Unreadable { addr } => write!(f, "nothing can be read at {addr:X}"),
            Error::NoFile => write!(f, "choose a file for the table"),
            Error::Static { module, offset } => write!(
                f,
                "this address is in {module} (+{offset:X}) and stays the same after a restart, it needs no pointer"
            ),
            Error::BadPathOptions => write!(f, "a path can have 1 to {} offsets", core::MAX_DEPTH),
            Error::NoModule => write!(f, "the chosen module is not loaded"),
            Error::NoPaths => write!(f, "there are no pointer paths yet"),
            Error::NotRestarted => write!(f, "restart the game first, only then does it show which paths last"),
            Error::OtherProgram => write!(f, "the paths belong to another program"),
            Error::Address(e) => write!(f, "{e}"),
            Error::Table(e) => write!(f, "{e}"),
            Error::Internal => write!(f, "this failed because of a bug in Stopar"),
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
    pointers: Pointers,
    helper_path: PathBuf,
    target: Option<Target>,
    helper: Option<Client>,
    history: Vec<HistoryEntry>,
    /// When each write of the history happened, to order them among edits of the table.
    written: Vec<u64>,
    clock: u64,
    table: OpenTable,
    freeze_interval: Duration,
}

struct Target {
    /// Dropped first, so that nothing is written once the session lets go.
    freezer: Freezer,
    memory: Arc<Memory>,
    places: Arc<Places>,
    details: Arc<Details>,
    bits: Bits,
    maps: (Instant, Arc<Vec<Mapping>>),
}

impl Target {
    fn game(&self) -> Game<'_> {
        Game { memory: &self.memory, places: &self.places, details: &self.details, bits: self.bits }
    }

    fn maps(&mut self) -> Arc<Vec<Mapping>> {
        if self.maps.0.elapsed() > MAPS_FOR {
            self.maps = (Instant::now(), Arc::new(maps::read(self.memory.pid()).unwrap_or_default()));
        }
        self.maps.1.clone()
    }

    /// Reads all the bytes, or for texts what there is.
    fn read(&self, maps: &[Mapping], addr: u64, len: usize) -> Option<Vec<u8>> {
        read(&self.memory, maps, addr, len)
    }
}

fn read(memory: &Memory, maps: &[Mapping], addr: u64, len: usize) -> Option<Vec<u8>> {
    // The kernel reads memory without any rights as zeros, but it holds no value.
    let mut at = addr;
    let end = addr.checked_add(len as u64)?;
    for m in &maps[maps.partition_point(|m| m.end <= addr)..] {
        if at >= end {
            break;
        }
        if !m.contains(at) || !m.read {
            return None;
        }
        at = m.end;
    }
    if at < end { None } else { memory.read_vec(addr, len).ok() }
}

fn describe_processes() -> Vec<Details> {
    process::list().iter().filter_map(Details::of).collect()
}

fn open_with_helper(helper: &Path, pid: i32, privileged: bool) -> Result<(Memory, Client), Error> {
    let command = if privileged { stopar_helper::privileged()? } else { stopar_helper::direct(helper) };
    let mut client = Client::start(command)?;
    let memory = client.open(pid)?;
    Ok((memory, client))
}

/// Whether the helper can be started with a password, or what is missing.
pub fn password_available() -> Result<(), Error> {
    stopar_helper::privileged()?;
    Ok(())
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
            freeze_interval: config.freeze_interval,
            pointers: Pointers::new(config.paths.clone(), config.max_paths, config.path_memory),
            scan: Scan::new(config),
            target: None,
            helper: None,
            history: Vec::new(),
            written: Vec::new(),
            clock: 0,
            table: OpenTable::default(),
        }
    }

    /// Takes over what finished in the background.
    fn settle(&mut self) {
        self.scan.settle();
        if let Some(found) = self.scan.take_paths() {
            self.pointers.accept(found);
        }
        self.pointers.settle(self.target.as_ref().map(Target::game).as_ref(), &self.scan);
    }

    pub fn execute(&mut self, origin: Origin, command: Command) -> Result<Reply, Error> {
        if matches!(command.effect(), Effect::Elevate | Effect::File) && origin != Origin::User {
            return Err(Error::UserOnly);
        }
        self.settle();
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
                self.attach_opened(open_with_helper(&self.helper_path, pid, privileged)?)
            }
            Command::DescribeProcesses => Ok(Reply::Descriptions(describe_processes())),
            Command::Status => Ok(Reply::Status(self.target.as_ref().map(|t| Status {
                process: t.details.clone(),
                bits: t.bits,
                running: t.memory.is_alive(),
            }))),
            Command::ListModules => {
                let memory = self.memory()?;
                Ok(Reply::Modules(modules::list(memory, &maps::read(memory.pid())?)))
            }
            Command::ReadMemory { addr, len } => Ok(Reply::Bytes(self.memory()?.read_vec(addr, len)?)),
            Command::WriteMemory { addr, bytes } => self.write(origin, addr, bytes),
            Command::WriteValue { addr, kind, text } => {
                let now = self.read_value(addr, kind)?;
                self.write(origin, addr, kind.parse(&text, Style::default(), &now)?)
            }
            Command::Undo => self.undo(false).map(|_| Reply::Done),
            Command::UndoAnyway => self.undo(true).map(Reply::Undone),
            Command::UndoLast => {
                if self.table.last_edit() > self.written.last().copied() {
                    self.table.undo();
                    self.release_missing();
                    return Ok(Reply::Undone(Undone::Edit));
                }
                self.undo(false).map(Reply::Undone)
            }
            Command::FilterResults { text, static_only } => {
                self.scan.filter(&text, static_only);
                Ok(Reply::Done)
            }
            Command::SnapshotValues { addresses } => Ok(Reply::SnapshotValues(self.scan.snapshot_values(&addresses))),
            Command::Inspect { addr, kind } => self.inspect(addr, kind).map(Reply::Inspected),
            Command::Evaluate { fields, parent } => {
                table::check(&fields)?;
                let mut path = parent.and_then(|p| self.table.path_of(p)).unwrap_or_default();
                path.push((fields.address, fields.offsets));
                let target = self.target.as_mut().ok_or(Error::NotAttached)?;
                let addr = freeze::follow(&path, &target.places)?;
                let maps = target.maps();
                let bytes = target.read(&maps, addr, fields.kind.size());
                Ok(Reply::Evaluated(addr, bytes.map(|b| fields.kind.show(&b, Style::default()))))
            }
            Command::NewTable => {
                self.release_all();
                self.table.reset();
                Ok(Reply::Done)
            }
            Command::OpenTable { path } => {
                self.table.open(&path)?;
                self.release_all();
                Ok(Reply::Table(self.table.info()))
            }
            Command::SaveTable { path, overwrite } => {
                self.table.save(path.as_deref(), overwrite)?;
                Ok(Reply::Table(self.table.info()))
            }
            Command::TableInfo => Ok(Reply::Table(self.table.info())),
            Command::EntryValues { keys } => Ok(Reply::Values(self.entry_values(&keys))),
            Command::AddEntry { parent, fields } => {
                table::check(&fields)?;
                self.edit(|t| t.add(parent, &fields)).map(|key| Reply::Added(vec![key]))
            }
            Command::AddAddresses { parent, addresses } => {
                let places = self.target()?.places.clone();
                let fields = |(addr, kind): &(u64, ValueKind)| Fields {
                    description: "No description".into(),
                    address: match places.module(*addr) {
                        Some((name, offset)) => format!("\"{name}\"+{offset:X}"),
                        None => format!("{addr:X}"),
                    },
                    offsets: Vec::new(),
                    kind: *kind,
                };
                let fields: Vec<Fields> = addresses.iter().map(fields).collect();
                self.edit(|t| fields.iter().map(|f| t.add(parent, f)).collect()).map(Reply::Added)
            }
            Command::AddGroup { parent, description } => {
                self.edit(|t| t.add_group(parent, &description)).map(|key| Reply::Added(vec![key]))
            }
            Command::EditEntry { key, fields } => {
                table::check(&fields)?;
                let before =
                    self.table.table.entry(key).map(|e| (e.address.clone(), e.offsets.clone(), e.kind.clone()));
                self.edit(|t| t.edit(key, &fields))?;
                let after = self.table.table.entry(key).map(|e| (e.address.clone(), e.offsets.clone(), e.kind.clone()));
                if before != after {
                    // The old value must not be written to the new address, nor to those of its children.
                    self.release_missing();
                    self.release_with_children(key);
                }
                Ok(Reply::Done)
            }
            Command::RenameEntry { key, description } => done(self.edit(|t| t.rename(key, &description))),
            Command::MoveEntry { key, parent } => {
                self.edit(|t| t.move_to(key, parent))?;
                self.release_with_children(key);
                Ok(Reply::Done)
            }
            Command::RemoveEntry { key } => {
                self.edit(|t| t.remove(key))?;
                self.release_missing();
                Ok(Reply::Done)
            }
            Command::SetEntryValue { key, text } => {
                let (kind, entry) = self.table.kind_of(key).ok_or(stopar_table::Error::NoEntry)?;
                let style = entry.style;
                let addr = self.entry_address(key)?;
                let now = self.read_value(addr, kind)?;
                self.write(origin, addr, kind.parse(&text, style, &now)?)
            }
            Command::Freeze { key, on: false } => {
                if let Some(target) = &self.target {
                    target.freezer.release(key);
                }
                Ok(Reply::Done)
            }
            Command::Freeze { key, on: true } => {
                let (kind, _) = self.table.kind_of(key).ok_or(stopar_table::Error::NoEntry)?;
                let bytes = self.read_value(self.entry_address(key)?, kind)?;
                let path = self.table.path_of(key).ok_or(stopar_table::Error::NoEntry)?;
                let target = self.target.as_mut().ok_or(Error::NotAttached)?;
                target.freezer.freeze(key, path, kind, bytes);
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
            Command::Results { offset, limit } => {
                let target = self.target.as_mut().ok_or(Error::NotAttached)?;
                let maps = target.maps();
                let mut rows = self.scan.rows(&target.memory, &target.places, &maps, offset, limit);
                rows.iter_mut().for_each(|row| row.paths = self.pointers.leading_to(row.addr));
                Ok(Reply::Results(rows))
            }
            Command::FindPaths { addr, kind, name, options, last } => {
                self.scan.idle()?;
                let target = self.target.as_ref().ok_or(Error::NotAttached)?;
                done(self.pointers.find(&target.game(), &mut self.scan, addr, kind, name, options, last))
            }
            Command::ComparePaths { addr } => {
                self.scan.idle()?;
                let target = self.target.as_ref().ok_or(Error::NotAttached)?;
                done(self.pointers.compare(&target.game(), &mut self.scan, addr))
            }
            Command::UndoComparePaths => {
                self.scan.idle()?;
                done(self.pointers.undo(self.target.as_ref().map(Target::game).as_ref(), &self.scan))
            }
            Command::ForgetPaths => {
                self.scan.idle()?;
                done(self.pointers.forget())
            }
            Command::PathsInfo => {
                let running = self.target.as_ref().is_some_and(|t| t.memory.is_alive());
                Ok(Reply::Paths(self.pointers.info(running, &self.scan).map(Box::new)))
            }
            Command::Paths { offset, limit } => {
                let game = self.target.as_ref().map(Target::game);
                self.pointers.rows(game.as_ref(), offset, limit).map(Reply::PathRows)
            }
            Command::FilterPaths { text, up_to, removed } => {
                self.pointers.filter(&text, up_to, removed);
                Ok(Reply::Done)
            }
            Command::AddPaths { parent, offset, limit } => {
                let fields = self.pointers.fields(offset, limit)?;
                self.edit(|t| fields.iter().map(|f| t.add(parent, f)).collect()).map(Reply::Added)
            }
            Command::AddBestPath { replace: Some(key), .. } => {
                let mut fields = self.pointers.best()?;
                let entry = self.table.table.entry(key).ok_or(stopar_table::Error::NoEntry)?;
                fields.description = entry.description.clone();
                self.edit(|t| t.edit(key, &fields))?;
                self.release_missing();
                Ok(Reply::Added(vec![key]))
            }
            Command::AddBestPath { parent, replace: None } => {
                let best = self.pointers.best()?;
                self.edit(|t| t.add(parent, &best)).map(|key| Reply::Added(vec![key]))
            }
            Command::FindProgram { program, file } => Ok(Reply::Descriptions(pointers::find_program(&program, &file))),
            Command::JobStatus => Ok(Reply::Job(self.scan.state())),
            Command::WaitJob { time } => {
                let state = self.scan.wait(time);
                self.settle();
                Ok(Reply::Job(state))
            }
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

    fn attach_opened(&mut self, (memory, client): (Memory, Client)) -> Result<Reply, Error> {
        self.attach(memory, Some(client))
    }

    fn attach(&mut self, memory: Memory, helper: Option<Client>) -> Result<Reply, Error> {
        let maps = maps::read(memory.pid())?;
        let bits = modules::target_bits(&memory, &maps)?;
        let details = Process::read(memory.pid()).as_ref().and_then(Details::of);
        let details = Arc::new(details.ok_or(stopar_target::Error::Gone)?);
        self.history.clear();
        self.written.clear();
        self.table.forget_values();
        let memory = Arc::new(memory);
        let places = Arc::new(Places::new(memory.clone(), bits, &maps));
        self.scan.reset(Some(places.clone()));
        self.target = Some(Target {
            freezer: Freezer::new(memory.clone(), places.clone(), self.freeze_interval),
            memory,
            places,
            details,
            bits,
            maps: (Instant::now(), Arc::new(maps)),
        });
        self.helper = helper;
        if let Some(target) = &self.target {
            self.pointers.attached(&target.game(), &self.scan);
        }
        Ok(Reply::Attached { bits })
    }

    fn target(&self) -> Result<&Target, Error> {
        self.target.as_ref().ok_or(Error::NotAttached)
    }

    fn memory(&self) -> Result<&Arc<Memory>, Error> {
        Ok(&self.target()?.memory)
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn write(&mut self, origin: Origin, addr: u64, bytes: Vec<u8>) -> Result<Reply, Error> {
        let target = self.target()?;
        let before = target.freezer.change(addr, &bytes, || -> Result<_, Error> {
            let before = target.memory.read_vec(addr, bytes.len())?;
            target.memory.write(addr, &bytes)?;
            Ok(before)
        })?;
        self.history.push(HistoryEntry { origin, addr, before, after: bytes });
        let now = self.tick();
        self.written.push(now);
        Ok(Reply::Done)
    }

    fn undo(&mut self, anyway: bool) -> Result<Undone, Error> {
        let entry = self.history.last().ok_or(Error::NothingToUndo)?;
        let addr = entry.addr;
        let target = self.target()?;
        target.freezer.change(addr, &entry.before, || {
            if !anyway && target.memory.read_vec(addr, entry.after.len())? != entry.after {
                return Err(Error::Changed { addr });
            }
            Ok(target.memory.write(addr, &entry.before)?)
        })?;
        self.history.pop();
        self.written.pop();
        Ok(Undone::Write { addr })
    }

    fn edit<T>(
        &mut self,
        edit: impl FnOnce(&mut stopar_table::Table) -> Result<T, stopar_table::Error>,
    ) -> Result<T, Error> {
        let now = self.tick();
        self.table.edit(now, edit)
    }

    fn release_all(&mut self) {
        if let Some(target) = &self.target {
            for key in target.freezer.keys() {
                target.freezer.release(key);
            }
        }
    }

    /// Lets go of entries that are no longer in the table or lead elsewhere after an undo.
    fn release_missing(&mut self) {
        let Some(target) = &self.target else { return };
        for key in target.freezer.keys() {
            if self.table.path_of(key).is_none_or(|path| !target.freezer.has_path(key, &path)) {
                target.freezer.release(key);
            }
        }
    }

    fn release_with_children(&mut self, key: Key) {
        let Some(target) = &self.target else { return };
        let entries = self.table.table.entries();
        let mut inside = vec![false; entries.len()];
        for (i, entry) in entries.iter().enumerate() {
            inside[i] = entry.key == key || entry.parent.is_some_and(|p| inside[p]);
            if inside[i] {
                target.freezer.release(entry.key);
            }
        }
    }

    fn entry_address(&self, key: Key) -> Result<u64, Error> {
        let path = self.table.path_of(key).ok_or(AddressError::Empty)?;
        Ok(freeze::follow(&path, &self.target()?.places)?)
    }

    fn read_value(&self, addr: u64, kind: ValueKind) -> Result<Vec<u8>, Error> {
        let target = self.target()?;
        let maps = maps::read(target.memory.pid())?;
        target.read(&maps, addr, kind.size()).ok_or(Error::Unreadable { addr })
    }

    fn entry_values(&mut self, keys: &[Key]) -> Vec<EntryValue> {
        let Some(target) = &mut self.target else {
            let nothing = |key: &Key| EntryValue { key: *key, address: None, live: Live::Nothing, frozen: false };
            return keys.iter().map(nothing).collect();
        };
        let maps = target.maps();
        let frozen = target.freezer.keys();
        self.table.values(keys, &target.places, |addr, len| read(&target.memory, &maps, addr, len), &frozen)
    }

    fn inspect(&mut self, addr: u64, kind: ValueKind) -> Result<Inspected, Error> {
        const AROUND: i64 = 4;
        let target = self.target.as_mut().ok_or(Error::NotAttached)?;
        let maps = target.maps();
        let mut values = Vec::new();
        let shown = [Kind::Float, Kind::Bytes4, Kind::Double, Kind::Bytes8].map(ValueKind::Number);
        let first = (!shown.contains(&kind)).then_some(kind);
        for kind in first.into_iter().chain(shown) {
            if let Some(bytes) = target.read(&maps, addr, kind.size()) {
                values.push((kind.to_string(), kind.show(&bytes, Style::default())));
            }
        }
        let bytes = [8, 4, 2, 1].iter().find_map(|len| target.read(&maps, addr, *len));
        let bytes = bytes.ok_or(Error::Unreadable { addr })?;
        values.push(("Hex".into(), core::Value::Bytes(bytes).to_string()));
        let step = match kind {
            ValueKind::Number(kind) => ValueKind::Number(kind),
            _ => ValueKind::Number(Kind::Bytes4),
        };
        let names = self.table.table.entries().iter().filter(|e| matches!(e.kind, EntryKind::Value(_)));
        let names: Vec<(u64, &str)> = names
            .take(2000)
            .filter_map(|e| Some((freeze::follow(&self.table.path_of(e.key)?, &target.places).ok()?, &*e.description)))
            .collect();
        let near = |i: i64| {
            let distance = i * step.size() as i64;
            let at = addr.checked_add_signed(distance)?;
            let value = target.read(&maps, at, step.size()).map(|b| step.show(&b, Style::default()));
            let name = names.iter().find(|(a, _)| *a == at).map(|(_, name)| (*name).to_owned());
            Some((distance, value, name))
        };
        let nearby = (-AROUND..=AROUND).filter_map(near).collect();
        Ok(Inspected { addr, place: target.places.place(addr, &maps), values, nearby })
    }
}

fn done(result: Result<(), Error>) -> Result<Reply, Error> {
    result.map(|()| Reply::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_must_not_touch_files() {
        let mut session = Session::default();
        let path = PathBuf::from("/no/such/dir/a.CT");
        for command in [
            Command::NewTable,
            Command::OpenTable { path: path.clone() },
            Command::SaveTable { path: Some(path), overwrite: true },
        ] {
            assert!(matches!(session.execute(Origin::Lua, command), Err(Error::UserOnly)));
        }
    }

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
