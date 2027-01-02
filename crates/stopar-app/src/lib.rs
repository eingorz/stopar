//! Shared commands and session state. The window, Lua and AI agents call them, so every action has
//! an origin, says what it does to the game, and writes can be undone.
//!
//! Scans run in the background: the command returns at once and [`Command::JobStatus`] or
//! [`Command::WaitJob`] tells how far it is. The game is never stopped.

mod agent;
mod allowed;
mod freeze;
mod lua;
mod memory;
mod places;
mod pointers;
mod scan;
mod script;
mod selection;
pub mod settings;
mod speed;
mod table;
mod template;
mod watch;
mod worker;

pub use agent::{
    AgentChange, AgentClient, AgentInfo, AgentLine, AgentLineState, AgentQuestion, GuidedInfo, GuidedRound, Hears,
    KeysWork, MOST_WRITTEN, PlayerKey, PlayerKeys, Said, Talk, Unread, Written,
};
pub use freeze::{Held, Holder as FrozenBy, Taken};
pub use lua::{
    Keyboard, LineKind, LuaFailure, LuaInfo, LuaKeys, LuaLine, LuaLink, LuaMenuItem, LuaMessage, LuaQuestion, LuaState,
    LuaText, SharedKeyboard,
};
pub use memory::{BytesView, CodeLine, CodeView, Operand};
pub use places::Place;
pub use pointers::{Narrowing, PathModules, PathOptions, PathRound, PathRow, PathStage, PathsInfo, Suggestion};
pub use scan::{Config, FilterInfo, Group, Hint, JobState, ResultRow, ScanInfo, SnapshotInfo, StepInfo, Summary};
pub use selection::{Rule, Selection};
pub use settings::Settings;
pub use speed::{Heard, SPEEDS, SpeedInfo, SpeedState};
pub use stopar_asm::{Bits as CodeBits, Flow, Paint, Problem as ScriptProblem, Uses as ScriptUses, paint};
pub use stopar_core as core;
pub use stopar_lua::{
    keys as lua_keys,
    names::{Ability, Missing},
    source::{Token as LuaToken, Uses as LuaUses, is_known as is_lua_function, tokens as lua_tokens},
};
pub use stopar_table::{self as cheat_table, Entry, EntryKind, Fields, Key, Style, ValueKind};
pub use stopar_target::watch::Access as Watching;
pub use stopar_target::{Access, Bits, Details, Runtime, process::Role};
pub use table::{EntryValue, Live, TableInfo};
pub use watch::{LastOffset, WatchInfo, WatchRow, WatchState};
pub(crate) use worker::Answer;
pub use worker::{Remote, Worker};

use agent::{Agents, Touches, guided};
use allowed::Allowed;
use freeze::{Freezer, Holder};
use lua::{Lua, host::Request, search::Search};
use memory::{Mapped, Notes, Seen};
use places::{Closed, Now, Owner, Places, REFRESH, Symbol};
use pointers::{Game, Pointers};
use scan::Scan;
use script::{Failed, Job, Prepared, Scripts, View, when_free};
use speed::Speed;
use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use stopar_asm::{Expanded, Piece, Problem, Script};
use stopar_core::{Compare, FloatMatch, InputError, Kind, Relation, ValueType};
use stopar_helper::{Client, protocol::FailKind};
use stopar_table::AddressError;
use stopar_target::{Mapping, Memory, Module, Process, anticheat, maps, modules, process, watch::Refused};
use table::OpenTable;
use watch::Watches;

/// Most bytes of code that the user can change at once by hand.
pub const MAX_CODE: usize = 32;

/// The memory map of a game can have thousands of lines, so visible values share one for a while.
const MAPS_FOR: Duration = Duration::from_millis(250);
/// Names of the address table for the disassembly. Finding them follows pointers, so not each time.
const LABELS_FOR: Duration = Duration::from_secs(1);
/// Most entries of the table whose addresses are looked up as names.
const MAX_NAMES: usize = 2000;
/// Most writes of Lua that are remembered, each address once.
const MAX_LUA_WRITES: usize = 10_000;
/// Most names that scripts can give to addresses, and most scripts of `autoAssemble` that can be on.
const MAX_SYMBOLS: usize = 20_000;
const MAX_TEXTS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Origin {
    #[default]
    User,
    Lua,
    /// An AI agent. It may look; what changes the game needs the consent of the user each time.
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Read,
    Write,
    /// Adds code to the game, which can do anything the user can. Only the user may ask for it.
    Inject,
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
    /// Writes bytes. Where the game has code, the helper does it while the game stands still, at most
    /// [`MAX_CODE`] bytes at once; they are taken back when Stopar ends.
    WriteMemory {
        addr: u64,
        bytes: Vec<u8>,
    },
    /// Instructions around an address: so many before the one that starts there, and after it.
    Disassemble {
        addr: u64,
        before: usize,
        after: usize,
    },
    /// Instructions that bytes would be at an address, without writing them.
    PreviewCode {
        addr: u64,
        bytes: Vec<u8>,
    },
    /// Bytes for display; what cannot be read is marked.
    ViewMemory {
        addr: u64,
        len: usize,
    },
    /// Finds instructions that write to the address, or that work with it at all. Of a long value, the first
    /// 8 bytes are watched. The processor can watch four aligned places at once.
    Watch {
        addr: u64,
        len: usize,
        access: Watching,
        /// What the value is, for example the name of its entry.
        name: String,
    },
    /// Stops counting. What was found stays.
    StopWatch {
        id: u32,
    },
    /// Stops and throws away what was found.
    ForgetWatch {
        id: u32,
    },
    /// All searches with the instructions they have found.
    Watches,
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
    /// Text of a script with what it does and what is wrong with it.
    Script {
        key: Key,
    },
    /// The same for a text that is just being written. It is not run, and no game is needed.
    CheckScript {
        text: String,
    },
    AddScript {
        parent: Option<Key>,
        description: String,
        text: String,
    },
    /// Changes the text of a script. If the script is on, it stays as it was turned on.
    SetScript {
        key: Key,
        text: String,
    },
    /// The same, but only if the text is still the one that was edited. Lua may change it meanwhile.
    ReplaceScript {
        key: Key,
        old: String,
        text: String,
    },
    /// Adds a script that replaces the instruction at the address by a jump to new code and back.
    CreateScript {
        addr: u64,
        description: String,
    },
    /// Allows a script from somebody else to run, if its text is still this one. `remember` keeps that also for
    /// the next run of Stopar.
    AllowScript {
        key: Key,
        text: String,
        remember: bool,
    },
    /// Turns a script on: all of its changes at once, or none. Returns [`Error::NotAllowed`] for a script from
    /// somebody else that the user has not seen yet.
    EnableScript {
        key: Key,
    },
    /// Runs `[DISABLE]` and checks that the original bytes are back.
    DisableScript {
        key: Key,
    },
    /// Bytes of instructions at an address, without writing them.
    Assemble {
        addr: u64,
        text: String,
    },
    /// Lets time in the game run at a speed from [`SPEEDS`]. The first one adds code to the game. 1.0 is the real
    /// pace, but the time stays as far from the real one as it is.
    SetSpeed {
        speed: f64,
    },
    /// Lets the time of the game return to the real one, slowly and never back, and then puts the original code
    /// back. [`Command::SpeedInfo`] tells how far it is.
    StopSpeed,
    SpeedInfo,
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
    /// Address of an expression such as `game.exe+10` or a name, without its value.
    Resolve {
        text: String,
    },
    /// The address as a name of a script, as a module with an offset, or as a number.
    NameOf {
        addr: u64,
    },
    /// Bytes of a value, only where the game may read them. Without `whole`, as many as there are.
    ReadValue {
        addr: u64,
        len: usize,
        whole: bool,
    },
    /// Gives a name to an address, for other scripts and for entries of the table.
    NameAddress {
        name: String,
        addr: u64,
    },
    ForgetName {
        name: String,
    },
    /// Turns on a script that is not in the table. Only Lua does that, under a number of its own.
    RunText {
        id: u32,
        text: String,
    },
    /// Runs `[DISABLE]` of the text and puts back what the script with the number has changed.
    EndText {
        id: u32,
        text: String,
    },
    /// Lua of the open table and what it could do, for the question before it runs.
    LuaQuestion,
    /// The user allows Lua of the table, if its content is still what the question was about, and starts it.
    /// `seen` is all that the question has shown; the scripts get nothing else, whatever has changed since.
    /// `remember` keeps that also for the next run of Stopar.
    RunLua {
        mark: String,
        seen: Box<LuaUses>,
        remember: bool,
    },
    /// Ends Lua at once, with its timers, keys and frozen values, and turns off what it has turned on.
    StopLua,
    /// Output of Lua, and what it waits for.
    LuaInfo,
    ClearLuaOutput,
    /// The answer to [`LuaMessage`]: one of its buttons, or `None` when it was closed.
    AnswerLua {
        id: u32,
        button: Option<u8>,
    },
    /// The user has pressed keys that Lua waits for.
    PressHotkey {
        id: u32,
    },
    /// The user has chosen an item of the script's menu.
    ChooseLuaItem {
        id: u32,
    },
    /// Whether the page from [`LuaLink`] is to be opened. After a refusal, scripts do not ask again in this run.
    AnswerLuaLink {
        id: u32,
        open: bool,
    },
    /// Lets AI agents connect until Stopar ends, or ends that at once with all they are doing.
    AllowAgents {
        on: bool,
    },
    /// Whether the agent that is connected, or the next one, may change values without a question. It ends with the
    /// access, with the agent and with the game.
    LetAgentChange {
        on: bool,
    },
    /// The keys of the player for a search by an agent, and where they work. Only the user chooses them.
    AgentKeys(PlayerKeys),
    /// The player has pressed one of them, or its button in the window.
    PressAgentKey(PlayerKey),
    /// The last of these keys was pressed by mistake.
    TakeBackAgentKey,
    /// Ends the search that an agent does with the player. What was found stays.
    EndGuided,
    /// The key with which the player writes to agents from the game, or `None` when they cannot.
    AgentStrip(Option<String>),
    /// A message that the player has written there.
    TellAgent {
        text: String,
        /// When they have begun to write it. A number in it was true then.
        begun: Option<Instant>,
    },
    /// Who is connected, what agents do, and the change they want.
    AgentInfo,
    /// The user has decided about [`AgentQuestion`]. If something is no longer as it was shown, nothing happens and
    /// there is a new question. The reason is for the agent.
    AnswerAgent {
        id: u32,
        allow: bool,
        reason: String,
    },
    /// The same from the strip above the game. Only what [`AgentChange::fits_above`] can be allowed there.
    AnswerAgentAbove {
        id: u32,
        allow: bool,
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
            Command::EnableScript { .. }
            | Command::DisableScript { .. }
            | Command::AllowScript { .. }
            | Command::SetSpeed { .. }
            | Command::StopSpeed
            | Command::RunText { .. }
            | Command::EndText { .. }
            | Command::RunLua { .. }
            | Command::StopLua
            | Command::AnswerLua { .. }
            | Command::PressHotkey { .. }
            | Command::ChooseLuaItem { .. }
            | Command::AnswerLuaLink { .. }
            | Command::AllowAgents { .. }
            | Command::LetAgentChange { .. }
            | Command::AgentKeys(_)
            | Command::PressAgentKey(_)
            | Command::TakeBackAgentKey
            | Command::EndGuided
            | Command::AgentStrip(_)
            | Command::TellAgent { .. }
            | Command::AnswerAgent { .. }
            | Command::AnswerAgentAbove { .. } => Effect::Inject,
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
    Code(CodeView),
    Memory(BytesView),
    Watching(u32),
    Watches(Vec<WatchInfo>),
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
    Script(Box<ScriptInfo>),
    /// What is wrong in a script.
    Problems(Vec<Problem>),
    /// What the user should know about turning a script off.
    Disabled(Vec<String>),
    Undone(Undone),
    Speed(SpeedInfo),
    Name(String),
    Question(Box<LuaQuestion>),
    Lua(LuaInfo),
    Agents(AgentInfo),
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
    Write {
        addr: u64,
    },
    /// What an agent has done with the frozen entry.
    Freeze {
        key: Key,
    },
    /// The same, but the value from before is not in the game, for example because the entry leads elsewhere now.
    /// `frozen` tells whether it is kept again, and so written as soon as that is possible.
    NotWritten {
        key: Key,
        frozen: bool,
    },
    /// Nothing, because the entry is no longer held as the agent has left it. What came later stays.
    Nothing {
        key: Key,
    },
    Edit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptInfo {
    pub text: String,
    pub uses: ScriptUses,
    pub problems: Vec<Problem>,
    /// The user wrote it or has allowed it.
    pub allowed: bool,
    pub on: bool,
    /// It has been changed since it was turned on.
    pub changed: bool,
    /// Code of the game it has replaced.
    pub places: Vec<u64>,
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
    /// A script or an agent asked for something only the user may do.
    UserOnly,
    /// An agent may do it only after the user has agreed.
    NeedsConsent,
    /// Why agents cannot connect or what is wrong with an answer.
    Agent(String),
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
    /// Bytes there are changed already; that has to be undone first.
    AlreadyPatched {
        addr: u64,
    },
    /// More code than can be changed at once.
    TooMuchCode,
    /// A script from somebody else that the user has not allowed.
    NotAllowed,
    /// What is wrong in a script. Nothing in the game has changed.
    Script(Vec<Problem>),
    /// Another script or a change by hand has replaced the same code.
    ScriptOverlaps,
    /// Threads of the game stay in the code that is to be replaced.
    CodeInUse,
    /// The text of the script is another one than what the user has seen.
    ScriptChanged,
    NoTemplate(String),
    /// A speed outside of [`SPEEDS`].
    BadSpeed,
    /// Why the speed of this game cannot be changed.
    NoSpeed(String),
    /// Somebody else has replaced this function, which the speed needs.
    SpeedTaken(String),
    /// A function that the speed control has replaced was to be changed.
    SpeedInTheWay,
    /// Why Lua cannot do something.
    Lua(String),
    /// The user has not allowed Lua of this table yet.
    LuaNotAllowed,
    /// A text from a script, not from Stopar.
    LuaSays(String),
    /// Lua does not run, or was stopped in the middle.
    LuaStopped,
    /// Another script computes for too long.
    LuaBusy,
    /// A script does not want the entry to be turned on or off.
    LuaRefused,
    /// Something that was not in the question before Lua has started.
    LuaNotShown(&'static str),
    /// A value in code cannot be kept by writing it again and again.
    FrozenCode,
    /// The program that changes code is missing.
    NoHelper(PathBuf),
    /// Stopar itself uses the watchpoints of the processor.
    NoWatchpoint {
        used: usize,
        wanted: usize,
    },
    Watch(Refused),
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

impl From<Failed> for Error {
    fn from(e: Failed) -> Self {
        match e {
            Failed::Problems(problems) => Error::Script(problems),
            Failed::Taken => Error::ScriptOverlaps,
            Failed::Speed => Error::SpeedInTheWay,
            Failed::Busy => Error::CodeInUse,
            Failed::Helper(e) => e.into(),
            Failed::Target(e) => e.into(),
        }
    }
}

impl From<Refused> for Error {
    fn from(e: Refused) -> Self {
        Error::Watch(e)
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
            Error::UserOnly => write!(f, "only the user may do this, not a script or an agent"),
            Error::NeedsConsent => write!(f, "the user has to agree to this first"),
            Error::Agent(why) => write!(f, "{why}"),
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
            Error::AlreadyPatched { addr } => {
                write!(f, "code at {addr:X} is already changed, take that back with Ctrl Z first")
            }
            Error::TooMuchCode => write!(f, "at most {MAX_CODE} bytes of code can be changed at once"),
            Error::NotAllowed => write!(f, "this script comes from the table and has not been allowed yet"),
            Error::Script(problems) => match problems.first() {
                Some(Problem { line, text }) => write!(f, "line {line}: {text}"),
                None => write!(f, "the script cannot be used"),
            },
            Error::ScriptOverlaps => write!(
                f,
                "the script changes code that another script or a change by hand has already replaced, take that back \
                 first"
            ),
            Error::CodeInUse => {
                write!(f, "the game is just running the code that is to be changed, try it again in a moment")
            }
            Error::ScriptChanged => write!(f, "the script has changed meanwhile, look at it again"),
            Error::NoTemplate(why) => write!(f, "{why}"),
            Error::BadSpeed => write!(f, "the speed can be from {} to {}", SPEEDS.start(), SPEEDS.end()),
            Error::NoSpeed(why) => write!(f, "the speed of this game cannot be changed: {why}"),
            Error::SpeedTaken(name) => write!(
                f,
                "a script or a change by hand has already replaced {name}, which the speed needs, take that back first"
            ),
            Error::SpeedInTheWay => {
                write!(f, "the speed control uses this code of the game, turn the speed off first")
            }
            Error::Lua(why) => write!(f, "{why}"),
            Error::LuaSays(text) => {
                let line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect();
                write!(f, "a Lua script of the table has failed: \u{201c}{line}\u{201d}")
            }
            Error::LuaNotAllowed => write!(f, "this needs Lua from the table, which has not been allowed yet"),
            Error::LuaStopped => write!(f, "Lua does not run"),
            Error::LuaBusy => write!(f, "another Lua script is still computing, wait for it or stop Lua"),
            Error::LuaRefused => write!(f, "a Lua script of the table does not allow it now"),
            Error::LuaNotShown(what) => write!(f, "{what}, so Stopar does not allow it"),
            Error::FrozenCode => {
                write!(f, "this address is in the code of the game, so it can be changed but not frozen")
            }
            Error::NoHelper(path) => write!(
                f,
                "changing code needs the program stopar-helper, which is not at {}. Build it with \
                 cargo build --release",
                path.display()
            ),
            Error::NoWatchpoint { used: 0, wanted } => write!(
                f,
                "a value at this address needs {wanted} watchpoints because it is not aligned, and the processor \
                 has only 4"
            ),
            Error::NoWatchpoint { used, .. } => write!(
                f,
                "the processor has 4 watchpoints and {used} of them are used by other searches, stop one of them first"
            ),
            Error::Watch(e) => write!(f, "{e}"),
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
    /// Code changed by the helper, under this number.
    pub patch: Option<u32>,
    /// An agent has frozen or released a value, instead of writing it once.
    pub freeze: Option<Frozen>,
    /// Frozen values of agents that have changed hands with the write.
    pub taken: Vec<Taken>,
}

/// An entry that an agent has frozen or released: how it was held before, and how the agent has left it. Undo goes back
/// only from there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frozen {
    pub key: Key,
    pub before: Option<Held>,
    pub after: Option<Held>,
}

pub struct Session {
    // Dropped first, which stops a running scan.
    scan: Scan,
    watches: Watches,
    pointers: Pointers,
    helper_path: PathBuf,
    /// Before the target, so that the game gets the real pace while it can still be reached.
    speed: Option<Speed>,
    target: Option<Target>,
    helper: Option<Client>,
    history: Vec<HistoryEntry>,
    /// When each write of the history happened, to order them among edits of the table.
    written: Vec<u64>,
    clock: u64,
    table: OpenTable,
    freeze_interval: Duration,
    seen: Seen,
    labels: Option<(Instant, u64, HashMap<u64, String>)>,
    scripts: Scripts,
    allowed: Allowed,
    threads: usize,
    lua: Lua,
    agents: Agents,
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

/// The target as a view of its memory needs it.
struct Opened {
    memory: Arc<Memory>,
    places: Arc<Places>,
    maps: Arc<Vec<Mapping>>,
    bits: Bits,
}

impl Opened {
    fn view(&self) -> Mapped<'_> {
        Mapped { memory: &self.memory, maps: &self.maps, places: &self.places, bits: self.bits }
    }
}

impl Target {
    fn game(&self) -> Game<'_> {
        Game { memory: &self.memory, places: &self.places, details: &self.details, bits: self.bits }
    }

    fn maps(&mut self) -> Arc<Vec<Mapping>> {
        if self.maps.0.elapsed() > MAPS_FOR {
            self.maps = (Instant::now(), Arc::new(maps::read(self.memory.pid()).unwrap_or_default()));
            // What is drawn gets new names for its addresses as well, not only what asks for a name.
            self.places.look_again(Some(&self.maps.1), REFRESH);
        }
        self.maps.1.clone()
    }

    /// Reads all the bytes, or for texts what there is.
    fn read(&self, maps: &[Mapping], addr: u64, len: usize) -> Option<Vec<u8>> {
        read(&self.memory, maps, addr, len)
    }
}

/// Whether some of the bytes can run. `all` counts also memory that can be written.
pub(crate) fn holds_code(maps: &[Mapping], addr: u64, len: usize, all: bool) -> bool {
    let end = addr.saturating_add(len as u64);
    maps.iter().any(|m| m.start < end && addr < m.end && m.exec && (all || !m.write))
}

/// Whether all of the bytes lie in memory that can be written and cannot run.
pub(crate) fn holds_only_data(maps: &[Mapping], addr: u64, len: usize) -> bool {
    let Some(end) = addr.checked_add(len as u64).filter(|_| len > 0) else { return false };
    let mut at = addr;
    for m in &maps[maps.partition_point(|m| m.end <= addr)..] {
        if at >= end {
            break;
        }
        if !m.contains(at) || !m.write || m.exec {
            return false;
        }
        at = m.end;
    }
    at >= end
}

/// How many bytes from the address on can be read without a gap.
fn readable(maps: &[Mapping], addr: u64) -> usize {
    let mut at = addr;
    for m in &maps[maps.partition_point(|m| m.end <= addr)..] {
        if !m.contains(at) || !m.read {
            break;
        }
        at = m.end;
    }
    (at - addr) as usize
}

pub(crate) fn read(memory: &Memory, maps: &[Mapping], addr: u64, len: usize) -> Option<Vec<u8>> {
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
            scripts: Scripts::default(),
            allowed: Allowed::load(config.allowed_scripts.clone()),
            threads: config.threads,
            lua: Lua::new(&config),
            agents: Agents::new(&config),
            pointers: Pointers::new(config.paths.clone(), config.max_paths, config.path_memory),
            scan: Scan::new(config),
            speed: None,
            target: None,
            helper: None,
            history: Vec::new(),
            written: Vec::new(),
            clock: 0,
            table: OpenTable::default(),
            watches: Watches::default(),
            seen: Seen::default(),
            labels: None,
        }
    }

    /// The same before a command. Lua may end with it, for example because the game has ended, and then the command that
    /// it is waiting for is not carried out any more.
    fn settle_for(&mut self, origin: Origin) -> Result<(), Error> {
        let ran = self.lua.is_running();
        self.settle();
        if origin == Origin::Lua && ran && !self.lua.is_running() { Err(Error::LuaStopped) } else { Ok(()) }
    }

    /// Takes over what finished in the background.
    fn settle(&mut self) {
        self.scan.settle();
        if let Some((found, by_agent)) = self.scan.take_paths() {
            self.pointers.accept(found, by_agent);
        }
        self.pointers.settle(self.target.as_ref().map(Target::game).as_ref(), &self.scan);
        self.agents.settle(&mut self.scan);
        if self.target.as_ref().is_some_and(|t| !t.memory.is_alive()) {
            self.agents.game_ended();
            self.end_lua_of_agent("the game has ended");
        }
        // Its timers and keys must not go on when its code is gone. For everything else it is enough to learn that with
        // the next change.
        if self.lua.of_agent().is_some()
            && let Some(e) = self.helper.as_mut().and_then(Client::crash)
        {
            self.helper_failed(e);
        }
        if self.speed.as_ref().is_some_and(Speed::has_returned)
            && let Err(e) = self.restore_time()
            && let Some(speed) = &mut self.speed
        {
            speed.restore_failed(e.to_string());
        }
    }

    /// Puts the functions that tell the time back.
    fn restore_time(&mut self) -> Result<(), Error> {
        if !self.target()?.memory.is_alive() {
            self.speed = None;
            return Ok(());
        }
        self.start_helper()?;
        let (Some(speed), Some(client)) = (&mut self.speed, &mut self.helper) else { return Err(Error::Internal) };
        let result = speed.restore(client);
        result.map_err(|e| self.speed_failed(e))
    }

    /// What the speed control has put into the game is not for Lua.
    fn close_speed(&self) {
        let (Some(speed), Some(target)) = (&self.speed, &self.target) else { return };
        speed.memory(&target.memory, target.bits).into_iter().for_each(|range| target.places.add_own(range));
    }

    fn speed_failed(&mut self, e: Error) -> Error {
        match e {
            Error::Helper(e) => self.helper_failed(e),
            e => e,
        }
    }

    fn set_speed(&mut self, speed: f64) -> Result<(), Error> {
        if !SPEEDS.contains(&speed) {
            return Err(Error::BadSpeed);
        }
        let target = self.target()?;
        let (memory, bits, runtime) = (target.memory.clone(), target.bits, target.details.runtime);
        if !memory.is_alive() {
            return Err(stopar_target::Error::Gone.into());
        }
        if speed == 1. && !self.speed.as_ref().is_some_and(Speed::is_on) {
            return Ok(());
        }
        if self.speed.is_none() {
            // The helper may have crashed in the middle of an earlier attempt.
            self.speed = Speed::left(&memory, &maps::read(memory.pid())?, bits, runtime)?;
        }
        let needs_helper = self.speed.as_ref().is_none_or(Speed::needs_helper);
        if needs_helper {
            self.start_helper()?;
        }
        if self.speed.is_none() {
            let taken = self.patched();
            let client = self.helper.as_mut().ok_or(Error::Internal)?;
            let result = Speed::install(&memory, bits, runtime, client, &taken);
            self.speed = Some(result.map_err(|e| self.speed_failed(e))?);
            self.close_speed();
        }
        let client = self.helper.as_mut().filter(|_| needs_helper);
        let result = self.speed.as_mut().ok_or(Error::Internal)?.set(speed, client);
        result.map_err(|e| self.speed_failed(e))
    }

    pub fn execute(&mut self, origin: Origin, command: Command) -> Result<Reply, Error> {
        self.settle_for(origin)?;
        if origin == Origin::Agent {
            agent::check(&command)?;
            if agent::edits_table(&command) {
                self.before_agent_edits(&command)?;
            }
        }
        if origin == Origin::Lua {
            self.check_lua_of_agent(&command)?;
            if self.lua.of_agent().is_some() && agent::edits_table(&command) {
                self.forget_lua_consent();
            }
            match self.effect_for(origin, &command) {
                Effect::Elevate | Effect::File => return Err(Error::UserOnly),
                Effect::Inject if !self.lua_may(&command) => return Err(Error::UserOnly),
                _ => {}
            }
        }
        (self.table.from, self.table.apart) = (origin, self.last_written() > self.table.last_edit());
        // Each change of an agent can be undone alone. What it adds or names is one step as long as nothing else happens.
        self.table.single = origin == Origin::Agent
            && !matches!(command, Command::RenameEntry { .. })
            && agent::rewrites(&command).is_some();
        if origin == Origin::User || origin == Origin::Lua && self.lua.of_agent().is_none() {
            self.agents.claim(&command);
        }
        self.scan.by_agent = origin == Origin::Agent;
        if let (
            Origin::Lua,
            Command::EditEntry { key, .. } | Command::MoveEntry { key, .. } | Command::RemoveEntry { key },
        ) = (origin, &command)
            && self.lets_go_of_the_user(*key)
            && !self.lua.may(Ability::Toggle)
        {
            return Err(Error::LuaNotShown(lua::NOT_TOGGLE));
        }
        if origin == Origin::User && agent::is_scan(&command) {
            // The user works with the results themselves, so there is nothing to compare the next key with.
            self.end_guided(guided::End::User);
        }
        if origin != Origin::Lua
            && let Command::RenameEntry { key, .. } | Command::EditEntry { key, .. } = &command
        {
            self.agents.named(origin, *key);
        }
        // What Lua of an agent adds belongs to agents as well.
        let author = if origin == Origin::Lua && self.lua.of_agent().is_some() { Origin::Agent } else { origin };
        let result = self.run(origin, command);
        if let Ok(Reply::Added(keys)) = &result {
            keys.iter().for_each(|key| self.agents.wrote(author, *key));
        }
        result
    }

    /// Takes modules into account that the game has loaded or unloaded since the list was read.
    pub(crate) fn look_at_modules(&mut self) {
        if let Some(target) = &mut self.target
            && let Ok(maps) = maps::read(target.memory.pid())
        {
            target.maps = (Instant::now(), Arc::new(maps));
            target.places.look_again(Some(&target.maps.1), Duration::ZERO);
        }
    }

    /// The command itself, once it is clear that it may run.
    fn run(&mut self, origin: Origin, command: Command) -> Result<Reply, Error> {
        // What works with the memory of modules, or keeps addresses by their names. Nothing of that is drawn again and
        // again.
        if matches!(
            command,
            Command::AddAddresses { .. }
                | Command::FirstScan { .. }
                | Command::NextScan { .. }
                | Command::CompareSnapshots { .. }
                | Command::FilterResults { .. }
                | Command::FindPaths { .. }
                | Command::ComparePaths { .. }
        ) {
            self.look_at_modules();
        }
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
            Command::WriteMemory { addr, bytes } => {
                if self.is_closed(origin, addr, bytes.len()) {
                    return match origin {
                        Origin::User | Origin::Agent => self.write_code(origin, addr, bytes),
                        Origin::Lua => self.write_to_script(addr, bytes),
                    };
                }
                self.write(origin, addr, bytes)
            }
            Command::WriteValue { addr, kind, text } => {
                let now = self.read_value(addr, kind)?;
                self.write_value(origin, addr, kind.parse(&text, Style::default(), &now)?)
            }
            Command::Disassemble { addr, before, after } => {
                let notes = self.notes();
                Ok(Reply::Code(self.mapped()?.view().code(addr, before, after, &notes)))
            }
            Command::PreviewCode { addr, bytes } => {
                let lines = self.mapped()?.view().preview(addr, &bytes);
                Ok(Reply::Code(CodeView { lines, at: 0 }))
            }
            Command::ViewMemory { addr, len } => {
                let mapped = self.mapped()?;
                let view = self.seen.view(&mapped.view(), addr, len);
                Ok(Reply::Memory(view))
            }
            Command::Watch { addr, len, access, name } => {
                let memory = self.memory()?.clone();
                self.watches.start(&memory, addr, len, access, name).map(Reply::Watching)
            }
            Command::StopWatch { id } => {
                self.watches.stop(id);
                Ok(Reply::Done)
            }
            Command::ForgetWatch { id } => {
                self.watches.forget(id);
                Ok(Reply::Done)
            }
            Command::Watches if self.watches.is_empty() => Ok(Reply::Watches(Vec::new())),
            Command::Watches => {
                let notes = Notes { labels: self.labels(), ..Notes::default() };
                let mapped = self.mapped()?;
                Ok(Reply::Watches(self.watches.info(&mapped.view(), &notes)))
            }
            Command::Undo => self.undo(false).map(|_| Reply::Done),
            Command::UndoAnyway => self.undo(true).map(Reply::Undone),
            Command::UndoLast => {
                if self.table.last_edit() > self.last_written() {
                    let (left, rewritten) = (self.table.keys_after_undo(), self.table.rewritten_by_agent());
                    self.disable_all(|key| !left.contains(&key) || rewritten.contains(&key))?;
                    self.agents.claim_all(self.table.changed_by_undo());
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
                let addr = freeze::follow(&path, &Now(&target.places))?;
                let maps = target.maps();
                let bytes = target.read(&maps, addr, fields.kind.size());
                Ok(Reply::Evaluated(addr, bytes.map(|b| fields.kind.show(&b, Style::default()))))
            }
            Command::NewTable => {
                self.stop_lua();
                self.disable_all(|_| true)?;
                self.release_all();
                self.forget_lua();
                self.table.reset();
                Ok(Reply::Done)
            }
            Command::OpenTable { path } => {
                // First, so that a file that cannot be read leaves everything as it was.
                stopar_table::Table::parse(stopar_table::read(&path)?.0)?;
                self.stop_lua();
                self.disable_all(|_| true)?;
                self.table.open(&path)?;
                self.release_all();
                self.forget_lua();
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
                let inside = self.with_children(key);
                self.disable_all(|key| inside.contains(&key))?;
                self.edit(|t| t.remove(key))?;
                self.release_missing();
                Ok(Reply::Done)
            }
            Command::SetEntryValue { key, text } => {
                let (kind, entry) = self.table.kind_of(key).ok_or(stopar_table::Error::NoEntry)?;
                let style = entry.style;
                let addr = self.entry_address(key)?;
                let now = self.read_value(addr, kind)?;
                self.write_value(origin, addr, kind.parse(&text, style, &now)?)
            }
            Command::Freeze { key, on: false } => {
                if let Some(target) = &self.target {
                    target.freezer.release(key);
                }
                Ok(Reply::Done)
            }
            Command::Freeze { key, on: true } => {
                let (kind, _) = self.table.kind_of(key).ok_or(stopar_table::Error::NoEntry)?;
                let addr = self.entry_address(key)?;
                let in_scripts = origin == Origin::Lua && self.lua.may(Ability::Code);
                if self.is_code(origin, addr, kind.size())? && !(in_scripts && self.in_script(addr, kind.size())) {
                    return Err(Error::FrozenCode);
                }
                let bytes = self.read_value(addr, kind)?;
                let path = self.table.path_of(key).ok_or(stopar_table::Error::NoEntry)?;
                let target = self.target.as_mut().ok_or(Error::NotAttached)?;
                let of_agent = self.lua.of_agent().is_some();
                let holder = if origin == Origin::Lua { Holder::Lua { in_scripts, of_agent } } else { Holder::User };
                target.freezer.freeze(key, path, kind, bytes, holder);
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
            Command::Script { key } => {
                let text = self.table.table.script(key).ok_or(stopar_table::Error::NoEntry)?;
                let on = self.scripts.enabled.iter().find(|e| e.key == Owner::Entry(key));
                let info = ScriptInfo {
                    problems: self.script_problems(&text),
                    uses: Script::parse(&text).map(|s| s.uses()).unwrap_or_default(),
                    allowed: self.is_allowed(&text),
                    on: on.is_some(),
                    changed: on.is_some_and(|e| e.source != text),
                    places: on.iter().flat_map(|e| &e.replaced).filter(|r| r.code).map(|r| r.addr).collect(),
                    text,
                };
                Ok(Reply::Script(Box::new(info)))
            }
            Command::CheckScript { text } => Ok(Reply::Problems(self.script_problems(&text))),
            Command::AddScript { parent, description, text } => {
                let key = self.edit(|t| t.add_script(parent, &description, &text))?;
                self.trust(origin, key);
                Ok(Reply::Added(vec![key]))
            }
            Command::ReplaceScript { key, old, text } => {
                if self.table.table.script(key).as_ref() != Some(&old) {
                    return Err(Error::ScriptChanged);
                }
                self.execute(origin, Command::SetScript { key, text })
            }
            Command::SetScript { key, text } => {
                let old = self.table.table.script(key).ok_or(stopar_table::Error::NoEntry)?;
                // What Lua has emptied was the text of somebody else.
                let is_new = old.trim().is_empty() && !self.lua.emptied.contains(&key);
                if origin == Origin::Lua && text.trim().is_empty() && !is_new {
                    self.lua.emptied.insert(key);
                }
                // A script from somebody else stays one, whatever the user changes in it.
                let allowed = is_new || !old.trim().is_empty() && self.allowed.has(&old);
                let lasts = is_new || !old.trim().is_empty() && self.allowed.lasts(&old);
                let covered = self.lua.covered.contains(&old);
                let (now, last) = (self.tick(), self.last_written());
                self.table.edit_script(now, last, key, &text)?;
                self.scripts.failed.remove(&key);
                if lasts {
                    self.trust(origin, key);
                } else if allowed && origin == Origin::User {
                    // Allowed only for this run, and so is what the user makes of it.
                    self.allowed.add(&text, false);
                }
                if covered && origin == Origin::User {
                    self.cover(key);
                }
                Ok(Reply::Done)
            }
            Command::CreateScript { addr, description } => {
                let notes = Notes { patched: self.changed(), ..Notes::default() };
                let around = self.mapped()?.view().code(addr, 60, 120, &notes);
                let (before, lines) = around.lines.split_at(around.at);
                let text = template::template(&self.view()?, &template::Around { lines, before });
                let text = text.map_err(Error::NoTemplate)?;
                let key = self.edit(|t| t.add_script(None, &description, &text))?;
                self.trust(origin, key);
                Ok(Reply::Added(vec![key]))
            }
            Command::AllowScript { key, text, remember } => {
                if self.table.table.script(key).as_deref() != Some(&text) {
                    return Err(Error::ScriptChanged);
                }
                self.allowed.add(&text, remember);
                Ok(Reply::Done)
            }
            Command::EnableScript { .. }
            | Command::DisableScript { .. }
            | Command::RunText { .. }
            | Command::EndText { .. } => match self.script_job(origin, &command)? {
                Some(job) => self.finish_script(job.prepare()),
                None => Ok(Reply::Done),
            },
            Command::Assemble { addr, text } => {
                let view = self.view()?;
                Ok(Reply::Bytes(stopar_asm::assemble(&text, addr, &view).map_err(Error::Script)?))
            }
            Command::SetSpeed { speed } => {
                let now = self.speed.as_ref().map(Speed::info).filter(|info| info.state == SpeedState::On);
                self.set_speed(speed)?;
                if origin == Origin::Lua && !self.lua.speed {
                    self.lua.speed_before = now.map(|info| info.speed);
                }
                self.lua.speed = origin == Origin::Lua;
                Ok(Reply::Done)
            }
            Command::StopSpeed => {
                self.lua.speed = false;
                if let Some(speed) = &mut self.speed {
                    speed.stop();
                }
                Ok(Reply::Done)
            }
            Command::SpeedInfo => {
                let running = self.target.as_ref().is_some_and(|t| t.memory.is_alive());
                let speed = self.speed.as_ref().filter(|_| running);
                Ok(Reply::Speed(speed.map_or_else(SpeedInfo::off, Speed::info)))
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
            Command::Resolve { text } => {
                let places = &self.target()?.places;
                Ok(Reply::Evaluated(stopar_table::resolve(&text, &[], None, &Now(places))?, None))
            }
            Command::NameOf { addr } => {
                let places = &self.target()?.places;
                if places.module(addr).is_none() {
                    // Lua may ask for thousands of them.
                    places.look_again(None, Duration::from_millis(100));
                }
                let in_module = || places.module(addr).map(|(name, offset)| format!("{name}+{offset:X}"));
                let name = places.symbol_at(addr).or_else(in_module);
                Ok(Reply::Name(name.unwrap_or_else(|| format!("{addr:X}"))))
            }
            Command::ReadValue { addr, len, whole } => {
                let target = self.target.as_mut().ok_or(Error::NotAttached)?;
                let maps = target.maps();
                if let Some(bytes) = target.read(&maps, addr, len) {
                    return Ok(Reply::Bytes(bytes));
                }
                // Perhaps it has just been allocated.
                let maps = maps::read(target.memory.pid())?;
                let len = if whole { len } else { len.min(readable(&maps, addr)) };
                if len == 0 {
                    return Err(Error::Unreadable { addr });
                }
                target.read(&maps, addr, len).map(Reply::Bytes).ok_or(Error::Unreadable { addr })
            }
            Command::NameAddress { name, addr } => {
                let name = name.trim().to_owned();
                if name.is_empty() {
                    return Err(Error::Lua("a name cannot be empty".into()));
                }
                let places = &self.target()?.places;
                if places.count_symbols() >= MAX_SYMBOLS {
                    return Err(Error::Lua("there are too many names".into()));
                }
                let agent = self.lua.of_agent().is_some();
                if places.check_lua_name(&name, addr, None, agent).map_err(Error::Lua)? {
                    places.keep_symbols(|s| !s.name.eq_ignore_ascii_case(&name));
                    places.add_symbol(Symbol { owner: Some(Owner::Lua(0)), name, addr, by_lua: true, by_agent: agent });
                }
                Ok(Reply::Done)
            }
            Command::ForgetName { name } => {
                if let Some(target) = &self.target {
                    target.places.forget_lua_name(name.trim(), self.lua.of_agent().is_some()).map_err(Error::Lua)?;
                }
                Ok(Reply::Done)
            }
            Command::LuaQuestion => Ok(Reply::Question(Box::new(self.lua_question()))),
            // The worker starts it, because Lua needs a session that others can reach.
            Command::RunLua { .. } => Err(Error::Internal),
            Command::StopLua => {
                if self.stop_lua() {
                    self.lua.board().say(LineKind::Note, "Lua was stopped.");
                }
                Ok(Reply::Done)
            }
            Command::LuaInfo => Ok(Reply::Lua(self.lua.info())),
            Command::ClearLuaOutput => {
                self.lua.board().clear_lines();
                Ok(Reply::Done)
            }
            Command::AnswerLua { id, button } => {
                self.lua.push(Request::Answered { id, button });
                Ok(Reply::Done)
            }
            Command::ChooseLuaItem { id } => {
                self.lua.push(Request::MenuItem { id });
                Ok(Reply::Done)
            }
            Command::AnswerLuaLink { id, open } => done(self.lua.answer_link(id, open)),
            Command::PressHotkey { id } => {
                self.lua.push(Request::Hotkey { id });
                Ok(Reply::Done)
            }
            Command::AllowAgents { on } => done(self.allow_agents(on)),
            Command::LetAgentChange { on } => {
                let runs = self.target.as_ref().is_some_and(|t| t.memory.is_alive());
                done(self.agents.let_change(on, runs))
            }
            Command::AgentKeys(keys) => {
                self.agents.set_keys(keys);
                Ok(Reply::Done)
            }
            Command::TakeBackAgentKey => done(self.take_back_key()),
            Command::PressAgentKey(key) => {
                self.player_pressed(key);
                Ok(Reply::Done)
            }
            Command::EndGuided => {
                self.end_guided(guided::End::User);
                Ok(Reply::Done)
            }
            Command::AgentStrip(key) => {
                self.agents.talk.key = key;
                Ok(Reply::Done)
            }
            Command::TellAgent { text, begun } => done(self.agents.talk.write(&text, begun)),
            Command::AgentInfo => {
                self.guide();
                self.refresh_question();
                let failure = self.lua.board().last_failure();
                Ok(Reply::Agents(AgentInfo { lua_failure: failure, ..self.agents.info() }))
            }
            Command::AnswerAgent { id, allow, reason } => done(self.answer_agent(id, allow, &reason, false)),
            Command::AnswerAgentAbove { id, allow } => done(self.answer_agent(id, allow, "", true)),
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

    /// What the command would do now. Some of them also change code of the game, depending on what is there and on
    /// what is on; [`Command::effect`] knows only the command.
    pub fn effect(&self, command: &Command) -> Effect {
        self.effect_for(Origin::User, command)
    }

    /// The same for somebody else. For Lua, whatever changes memory that is closed to it adds code, also a value there.
    fn effect_for(&self, origin: Origin, command: &Command) -> Effect {
        let all = origin == Origin::Lua;
        let scripts = |which: &dyn Fn(Key) -> bool| self.scripts.entries().any(which);
        let last_is_code = || self.last_write().is_some_and(|at| self.history[at].patch.is_some());
        let injects = match command {
            Command::RemoveEntry { key } => {
                let inside = self.with_children(*key);
                scripts(&|key| inside.contains(&key))
            }
            Command::UndoLast if self.table.last_edit() > self.last_written() => {
                let (left, rewritten) = (self.table.keys_after_undo(), self.table.rewritten_by_agent());
                scripts(&|key| !left.contains(&key) || rewritten.contains(&key))
            }
            Command::Undo | Command::UndoAnyway | Command::UndoLast => last_is_code(),
            // Everything that was changed in the game before goes back.
            Command::Attach { .. } => {
                !self.scripts.enabled.is_empty()
                    || self.history.iter().any(|h| h.patch.is_some())
                    || self.speed.as_ref().is_some_and(Speed::is_on)
            }
            Command::WriteMemory { addr, bytes } => self.is_closed(origin, *addr, bytes.len()),
            Command::WriteValue { addr, kind, .. } if all => self.is_closed(origin, *addr, kind.size()),
            Command::WriteValue { addr, kind, .. } => self.has_code(*addr, kind.size(), false),
            Command::Freeze { key, on: true } if all => {
                self.entry_place(*key).is_some_and(|(addr, len)| self.is_closed(origin, addr, len))
            }
            Command::SetEntryValue { key, .. } => {
                let place = self.table.kind_of(*key).zip(self.entry_address(*key).ok());
                place.is_some_and(|((kind, _), addr)| match all {
                    true => self.is_closed(origin, addr, kind.size()),
                    false => self.has_code(addr, kind.size(), false),
                })
            }
            _ => false,
        };
        if injects { Effect::Inject } else { command.effect() }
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
        self.end_lua_of_agent("another game is opened");
        self.agents.game_changed();
        self.watches.clear();
        self.history.clear();
        self.written.clear();
        (self.seen, self.labels) = (Seen::default(), None);
        self.table.forget_values();
        // The game before goes on at its real pace.
        self.speed = None;
        let memory = Arc::new(memory);
        let program = match details.runtime {
            Runtime::Native => details.program.rsplit('/').next().unwrap_or_default(),
            _ => &details.file,
        };
        let places = Arc::new(Places::new(memory.clone(), bits, &maps, program));
        // The helper of the program before puts its code back when it ends.
        self.scripts = Scripts::default();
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
        if let Some(t) = &mut self.target {
            let (memory, bits, runtime) = (t.memory.clone(), t.bits, t.details.runtime);
            // Something that cannot be used is reported when a speed is to be set.
            self.speed = Speed::left(&memory, &t.maps(), bits, runtime).unwrap_or_default();
        }
        self.close_speed();
        if let Some(target) = &self.target {
            self.pointers.attached(&target.game(), &self.scan);
        }
        self.lua.speed = false;
        if self.lua.is_running() {
            self.lua.push(Request::Opened(self.lua_opened()));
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
        self.write_as(origin, (origin == Origin::User).then_some(Holder::User), addr, bytes)
    }

    /// `by` is who frozen values of agents belong to then, if that changes.
    fn write_as(&mut self, origin: Origin, by: Option<Holder>, addr: u64, bytes: Vec<u8>) -> Result<Reply, Error> {
        let target = self.target()?;
        let (before, taken) = target.freezer.change(addr, &bytes, by, || -> Result<_, Error> {
            let before = target.memory.read_vec(addr, bytes.len())?;
            target.memory.write(addr, &bytes)?;
            Ok(before)
        })?;
        self.remember(HistoryEntry { origin, addr, before, after: bytes, patch: None, freeze: None, taken });
        Ok(Reply::Done)
    }

    /// The last write that undo is about. While Lua runs, what it writes is not what the user wants back.
    fn last_write(&self) -> Option<usize> {
        self.history.iter().rposition(|h| h.origin != Origin::Lua || !self.lua.is_running())
    }

    fn last_written(&self) -> Option<u64> {
        self.last_write().map(|at| self.written[at])
    }

    fn remember(&mut self, entry: HistoryEntry) {
        if entry.origin == Origin::Lua {
            // A script may write the same value ten times a second. The first original bytes are what counts.
            let same = |h: &&mut HistoryEntry| {
                h.origin == Origin::Lua && h.addr == entry.addr && h.after.len() == entry.after.len()
            };
            if let Some(known) = self.history.iter_mut().rev().find(same) {
                known.after = entry.after;
                return;
            }
            if self.history.iter().filter(|h| h.origin == Origin::Lua).count() >= MAX_LUA_WRITES
                && let Some(at) = self.history.iter().position(|h| h.origin == Origin::Lua)
            {
                self.history.remove(at);
                self.written.remove(at);
            }
        }
        self.history.push(entry);
        let now = self.tick();
        self.written.push(now);
        self.tell_freezer();
    }

    /// Takes an entry out of the history.
    fn forget(&mut self, at: usize) -> HistoryEntry {
        self.written.remove(at);
        let entry = self.history.remove(at);
        self.tell_freezer();
        entry
    }

    /// What an agent freezes without a question must not get onto values the user has written.
    fn tell_freezer(&self) {
        let of_user = self.history.iter().filter(|h| h.origin == Origin::User);
        let ranges = of_user.map(|h| h.addr..h.addr.saturating_add(h.after.len() as u64)).collect();
        if let Some(target) = &self.target {
            target.freezer.set_of_user(ranges);
        }
    }

    /// Whether the bytes are code. For the user, also when they have agreed to a change of an agent, a value may lie in
    /// memory that is both code and data, which some games use for everything, and where scripts keep values for the
    /// table. Lua may write only to what is surely not code.
    fn is_code(&self, origin: Origin, addr: u64, len: usize) -> Result<bool, Error> {
        self.target()?;
        Ok(if origin == Origin::Lua { self.is_closed(origin, addr, len) } else { self.has_code(addr, len, false) })
    }

    /// Whether the bytes are not only for values: for Lua as [`Places::closed_to_lua`] tells, for others when they can
    /// run.
    fn is_closed(&self, origin: Origin, addr: u64, len: usize) -> bool {
        if origin == Origin::Lua { self.closed_to_lua(addr, len).is_some() } else { self.has_code(addr, len, true) }
    }

    /// Why Lua may not write there. The map is a new one, as in [`Self::has_code`].
    pub(crate) fn closed_to_lua(&self, addr: u64, len: usize) -> Option<Closed> {
        let target = self.target.as_ref()?;
        match maps::read(target.memory.pid()) {
            Ok(maps) => target.places.closed_to_lua(&maps, addr, len),
            Err(_) => Some(Closed::Runs),
        }
    }

    /// Whether the rights of memory in this game say nothing about code, so that a script that writes values could make
    /// code of them.
    pub(crate) fn all_memory_runs(&self) -> bool {
        let Some(target) = &self.target else { return false };
        maps::read(target.memory.pid()).is_ok_and(|maps| target.places.all_memory_runs(&maps))
    }

    /// `all` includes memory that is both code and data. The map is a new one, because an old one would not know
    /// memory that a script or the game has just made.
    fn has_code(&self, addr: u64, len: usize, all: bool) -> bool {
        let Some(target) = &self.target else { return false };
        // Without the map, the careful answer.
        maps::read(target.memory.pid()).map_or(true, |maps| holds_code(&maps, addr, len, all))
    }

    /// Whether the bytes lie in one allocation of a script that is on.
    fn in_script(&self, addr: u64, len: usize) -> bool {
        self.target
            .as_ref()
            .is_some_and(|t| t.places.in_script_memory(addr, len, self.lua.of_agent().is_some(), || ()).is_some())
    }

    /// Where the value of an entry is, and how long it is.
    fn entry_place(&self, key: Key) -> Option<(u64, usize)> {
        let (kind, _) = self.table.kind_of(key)?;
        Some((self.entry_address(key).ok()?, kind.size()))
    }

    /// Lua changes a value that a script keeps in its own memory. It could do the same with `autoAssemble`, and the
    /// user was told so; all other memory that can run stays closed to it.
    fn write_to_script(&mut self, addr: u64, bytes: Vec<u8>) -> Result<Reply, Error> {
        if !self.lua.may(Ability::Code) {
            return Err(Error::UserOnly);
        }
        let places = self.target()?.places.clone();
        let len = bytes.len();
        let agent = self.lua.of_agent().is_some();
        let write = || self.write(Origin::Lua, addr, bytes);
        places.in_script_memory(addr, len, agent, write).unwrap_or(Err(Error::UserOnly))
    }

    fn write_value(&mut self, origin: Origin, addr: u64, bytes: Vec<u8>) -> Result<Reply, Error> {
        if self.is_code(origin, addr, bytes.len())? {
            return match origin {
                Origin::User | Origin::Agent => self.write_code(origin, addr, bytes),
                Origin::Lua => self.write_to_script(addr, bytes),
            };
        }
        self.write(origin, addr, bytes)
    }

    /// Whether the user can change these bytes of code by hand now.
    fn check_code(&self, addr: u64, len: usize) -> Result<(), Error> {
        if len > MAX_CODE {
            return Err(Error::TooMuchCode);
        }
        let range = addr..addr.saturating_add(len as u64);
        let overlaps = |all: Vec<std::ops::Range<u64>>| all.iter().any(|p| p.start < range.end && range.start < p.end);
        if overlaps(self.speed_ranges()) {
            return Err(Error::SpeedInTheWay);
        }
        if overlaps(self.patched()) { Err(Error::AlreadyPatched { addr }) } else { Ok(()) }
    }

    /// The helper stops all threads, checks that none stands in the middle and that the bytes are the expected
    /// ones, and takes the change back when Stopar ends, even after a crash.
    fn write_code(&mut self, origin: Origin, addr: u64, bytes: Vec<u8>) -> Result<Reply, Error> {
        if origin == Origin::Lua {
            return Err(Error::UserOnly);
        }
        if bytes.is_empty() {
            return Ok(Reply::Done);
        }
        self.check_code(addr, bytes.len())?;
        let before = self.memory()?.read_vec(addr, bytes.len())?;
        if before == bytes {
            return Ok(Reply::Done);
        }
        self.start_helper()?;
        let client = self.helper.as_mut().ok_or(Error::Internal)?;
        let result = when_free(|| client.patch(addr, &before, &bytes, &[]));
        let patch = Some(result.map_err(|e| self.helper_failed(e))?);
        let range = addr..addr.saturating_add(bytes.len() as u64);
        self.target()?.places.add_changed(None, range, false);
        self.remember(HistoryEntry { origin, addr, before, after: bytes, patch, freeze: None, taken: Vec::new() });
        Ok(Reply::Done)
    }

    /// The helper for changes of code. For a game that can be opened without it, it is started only now.
    fn start_helper(&mut self) -> Result<(), Error> {
        let pid = self.memory()?.pid();
        if self.helper.is_none() {
            if !self.helper_path.is_file() {
                return Err(Error::NoHelper(self.helper_path.clone()));
            }
            self.helper = Some(open_with_helper(&self.helper_path, pid, false)?.1);
        }
        Ok(())
    }

    /// The game as scripts see it.
    fn view(&self) -> Result<View, Error> {
        let target = self.target()?;
        let maps = Arc::new(maps::read(target.memory.pid())?);
        target.places.look_again(Some(&maps), Duration::ZERO);
        Ok(View {
            memory: target.memory.clone(),
            places: target.places.clone(),
            maps,
            bits: target.bits,
            threads: self.threads,
            hidden: self.scripts.memory(),
            speed: self.speed_ranges(),
            of_user: Vec::new(),
            cancel: Arc::default(),
        })
    }

    /// What is wrong in the script itself, whatever the game.
    fn script_problems(&self, text: &str) -> Vec<Problem> {
        if stopar_table::contains_lua(text) {
            // What Lua adds is not known, so only the rest is checked, and only whether it can be read.
            let mut out = Expanded::default();
            for enable in [true, false] {
                for piece in stopar_asm::pieces(text, enable) {
                    if let Piece::Text { line, text } = piece {
                        out.push(line, &text);
                    }
                }
            }
            let problems = Script::parse(&out.text).err().unwrap_or_default();
            let mut problems = out.place(problems);
            problems.dedup();
            return problems;
        }
        let bits = self.target.as_ref().map(|t| memory::asm_bits(t.bits));
        let check = |script: Script| match bits {
            Some(bits) => script.check(bits),
            None => script.check(CodeBits::B64).or_else(|wide| script.check(CodeBits::B32).map_err(|_| wide)),
        };
        Script::parse(text).and_then(check).err().unwrap_or_default()
    }

    /// The same for a script of an agent with Lua, with the functions in it that do not exist here.
    fn lua_problems(&self, text: &str) -> Vec<Problem> {
        let mut problems = self.script_problems(text);
        problems.extend(lua::missing(text));
        problems.sort_by_key(|p| p.line);
        problems
    }

    /// Scripts the user writes need no permission.
    fn trust(&mut self, origin: Origin, key: Key) {
        if origin == Origin::User
            && let Some(text) = self.table.table.script(key)
        {
            self.allowed.own(&text);
        }
    }

    /// What turning a script on or off needs, for [`Job::prepare`] on any thread. `None` if it is done already.
    pub(crate) fn script_job(&mut self, origin: Origin, command: &Command) -> Result<Option<Job>, Error> {
        self.script_job_seen(origin, command, None)
    }

    /// `seen` is a text the user has agreed to just now, for this one time.
    fn script_job_seen(&mut self, origin: Origin, command: &Command, seen: Option<&str>) -> Result<Option<Job>, Error> {
        self.settle_for(origin)?;
        let by_lua = origin == Origin::Lua;
        if by_lua {
            if self.lua.of_agent().is_none() {
                self.agents.claim(command);
            }
            self.check_lua_of_agent(command)?;
            if !self.lua_may(command) {
                return Err(Error::UserOnly);
            }
        }
        let (key, enable) = match command {
            Command::EnableScript { key } => (Owner::Entry(*key), true),
            Command::DisableScript { key } => (Owner::Entry(*key), false),
            Command::RunText { id, .. } => (Owner::Lua(*id), true),
            Command::EndText { id, .. } => (Owner::Lua(*id), false),
            _ => return Err(Error::Internal),
        };
        // Until the host runs it, its Lua is something that has failed.
        let expanded = |source: &str| {
            let is_lua = |p: &Piece| !matches!(p, Piece::Text { .. });
            let first = stopar_asm::pieces(source, enable).into_iter().find(is_lua)?;
            let (Piece::Text { line, .. } | Piece::Block { line, .. } | Piece::Call { line, .. }) = first;
            Some(Err(vec![Problem { line, text: "Lua does not run".into() }]))
        };
        if self.scripts.is_on(key) == enable {
            return Ok(None);
        }
        let from_lua = by_lua || self.scripts.enabled.iter().any(|e| e.key == key && e.by_lua);
        let of_agent = self.lua.of_agent().or(self.lua.ending).is_some_and(|own| from_lua || key == Owner::Entry(own));
        let view = self.view()?;
        if let Some(on) = self.scripts.enabled.iter().find(|e| e.key == key) {
            // What was turned on is what has to be turned off, even if the text has changed since.
            let (name, mut source, known) = (on.name.clone(), on.source.clone(), on.known.clone());
            // Lua gives the text for the end again, and it may be another one.
            if let Command::EndText { text, .. } = command {
                source = text.clone();
            }
            // Patterns in this part may be in the memory of the script.
            let view = View { hidden: Vec::new(), ..view };
            let (expanded, is_seen) = (expanded(&source), false);
            return Ok(Some(Job { key, name, expanded, source, enable, by_lua, of_agent, is_seen, known, view }));
        }
        let (name, source) = match (key, command) {
            (Owner::Entry(key), _) => {
                let source = self.table.table.script(key).ok_or(stopar_table::Error::NoEntry)?;
                // The permission for Lua covers what it turns on, but the user has not seen what an agent has added.
                if by_lua && self.agents.is_author(key) && !self.is_allowed(&source) {
                    return Err(Error::NotAllowed);
                }
                if !by_lua && seen != Some(source.as_str()) && !self.is_allowed(&source) {
                    let lua = stopar_table::contains_lua(&source);
                    return Err(if lua { Error::LuaNotAllowed } else { Error::NotAllowed });
                }
                (self.table.table.entry(key).map(|e| e.description.clone()).unwrap_or_default(), source)
            }
            (_, Command::RunText { text, .. }) => {
                if self.scripts.enabled.iter().filter(|e| matches!(e.key, Owner::Lua(_))).count() >= MAX_TEXTS {
                    return Err(Error::Lua("too many scripts from autoAssemble are on".into()));
                }
                ("autoAssemble".into(), text.clone())
            }
            _ => return Err(Error::Internal),
        };
        let expanded = expanded(&source);
        let is_seen = matches!(key, Owner::Entry(_)) && self.is_allowed(&source);
        Ok(Some(Job {
            key,
            name,
            source,
            expanded,
            enable,
            by_lua,
            of_agent,
            is_seen,
            known: Default::default(),
            view,
        }))
    }

    /// The second half of turning a script on or off.
    pub(crate) fn finish_script(&mut self, mut prepared: Prepared) -> Result<Reply, Error> {
        let (key, enable) = (prepared.job.key, prepared.job.enable);
        // The game, the table or the script may be another one since the script was prepared.
        let same_game = self.target.as_ref().is_some_and(|t| Arc::ptr_eq(&t.memory, &prepared.job.view.memory));
        let same_text = match key {
            Owner::Entry(key) if enable => self.table.table.script(key).as_ref() == Some(&prepared.job.source),
            _ => true,
        };
        if !same_game || !same_text || self.scripts.is_on(key) == enable {
            return Err(Error::ScriptChanged);
        }
        if prepared.job.of_agent {
            let Some(own) = self.lua.of_agent().or(self.lua.ending) else { return Err(Error::LuaStopped) };
            // As it is now, because the user may have frozen something or turned it on since.
            if let Owner::Entry(key) = key
                && prepared.job.by_lua
            {
                self.lua_may_touch(key)?;
            }
            let mut of_user = self.target()?.freezer.of_user();
            of_user.extend(self.scripts.memory_of_user(own));
            prepared.job.view.of_user = of_user;
        }
        let (source, pid) = (prepared.job.source.clone(), prepared.job.view.memory.pid());
        let result = if enable { self.enable(prepared) } else { self.disable(prepared) };
        // Memory of the script has just appeared or disappeared.
        if let (Some(target), Ok(maps)) = (&mut self.target, maps::read(pid)) {
            target.maps = (Instant::now(), Arc::new(maps));
        }
        if let Owner::Entry(key) = key {
            match &result {
                Ok(_) => {
                    self.scripts.failed.remove(&key);
                    if enable {
                        self.allowed.used(&source);
                    }
                }
                Err(e) => drop(self.scripts.failed.insert(key, e.to_string())),
            }
        }
        result
    }

    fn enable(&mut self, prepared: Prepared) -> Result<Reply, Error> {
        if let Err(problems) = &prepared.resolved {
            return Err(Error::Script(problems.clone()));
        }
        self.start_helper()?;
        let client = self.helper.as_mut().ok_or(Error::Internal)?;
        let result = self.scripts.enable(prepared, client);
        result.map_err(|e| self.script_failed(e))?;
        Ok(Reply::Done)
    }

    fn disable(&mut self, prepared: Prepared) -> Result<Reply, Error> {
        let result = self.scripts.disable(prepared, self.helper.as_mut());
        result.map(Reply::Disabled).map_err(|e| self.script_failed(e))
    }

    fn script_failed(&mut self, e: Failed) -> Error {
        match e {
            Failed::Helper(e) => self.helper_failed(e),
            e => e.into(),
        }
    }

    /// Turns off scripts, for example because their entries are to disappear.
    fn disable_all(&mut self, which: impl Fn(Key) -> bool) -> Result<(), Error> {
        if self.lua.of_agent().is_some_and(&which) {
            self.stop_lua();
        }
        let keys: Vec<Key> = self.scripts.entries().filter(|key| which(*key)).collect();
        for key in keys {
            self.disable_now(Owner::Entry(key))?;
        }
        Ok(())
    }

    /// Turns a script off here and now, without Lua. Returns what the user should know about it.
    fn disable_now(&mut self, owner: Owner) -> Result<Vec<String>, Error> {
        if !self.target()?.memory.is_alive() {
            self.scripts.enabled.retain(|e| e.key != owner);
            self.target()?.places.forget_memory(|o| o == owner);
            return Ok(Vec::new());
        }
        let command = match owner {
            Owner::Entry(key) => Command::DisableScript { key },
            // Its own text, which may have `[DISABLE]`.
            Owner::Lua(id) => {
                let text = self.scripts.enabled.iter().find(|e| e.key == owner).map(|e| e.source.clone());
                Command::EndText { id, text: text.unwrap_or_default() }
            }
        };
        let Some(job) = self.script_job(Origin::User, &command)? else { return Ok(Vec::new()) };
        match self.finish_script(job.prepare())? {
            Reply::Disabled(notes) => Ok(notes),
            _ => Ok(Vec::new()),
        }
    }

    // Lua

    /// The user turns an entry off while Lua does not answer.
    pub(crate) fn turn_off_without_lua(&mut self, key: Key) -> Result<Reply, Error> {
        if self.lua.of_agent() == Some(key) {
            // It turns the entry off as well.
            self.stop_lua();
            return Ok(Reply::Disabled(Vec::new()));
        }
        if self.scripts.is_on(Owner::Entry(key)) {
            return self.disable_now(Owner::Entry(key)).map(Reply::Disabled);
        }
        self.execute(Origin::User, Command::Freeze { key, on: false })
    }

    /// Whether the user was told that scripts can do this. It is asked only for what adds code to the game.
    fn lua_may(&self, command: &Command) -> bool {
        match command {
            Command::SetSpeed { .. } => self.lua.may(Ability::Speed),
            Command::EnableScript { .. }
            | Command::DisableScript { .. }
            | Command::RunText { .. }
            | Command::EndText { .. }
            | Command::RemoveEntry { .. } => self.lua.may(Ability::Code),
            // Values in memory of a script that is on. It is checked once more when they are written.
            Command::WriteMemory { addr, bytes } => self.lua.may(Ability::Code) && self.in_script(*addr, bytes.len()),
            Command::WriteValue { addr, kind, .. } => self.lua.may(Ability::Code) && self.in_script(*addr, kind.size()),
            Command::SetEntryValue { key, .. } => {
                self.lua.may(Ability::Code)
                    && self.entry_place(*key).is_some_and(|(addr, len)| self.in_script(addr, len))
            }
            // Refused there, because freezing has a reason of its own.
            Command::Freeze { .. } => true,
            _ => false,
        }
    }

    /// Lua of an agent may use the whole table, but it may change only what agents have added, and not even that while the
    /// user holds it: a value that they have frozen or a script that is on without this Lua. Whoever has agreed to it has
    /// not given their own scripts and values away.
    pub(crate) fn lua_may_touch(&self, key: Key) -> Result<(), Error> {
        let Some(own) = self.lua.of_agent() else { return Ok(()) };
        let why = if !self.agents.is_author(key) {
            "this entry belongs to the user, and Lua of an agent can change or turn on only those of agents"
        } else if self.target.as_ref().and_then(|t| t.freezer.held(key)).is_some_and(|h| h.holder == Holder::User) {
            "the user has frozen this entry, so Lua of an agent cannot change or release it"
        } else if key != own && self.scripts.enabled.iter().any(|e| e.key == Owner::Entry(key) && !e.by_lua) {
            "this script was turned on without this Lua, so it cannot change it or turn it off"
        } else {
            return Ok(());
        };
        Err(Error::Lua(why.into()))
    }

    fn check_lua_of_agent(&self, command: &Command) -> Result<(), Error> {
        if self.lua.of_agent().is_none() {
            return Ok(());
        }
        let free = |addr: u64, len: usize| {
            let end = addr.saturating_add(len as u64);
            let held = self.target.as_ref().map(|t| t.freezer.of_user()).unwrap_or_default();
            if held.iter().any(|r| r.start < end && addr < r.end) {
                let why = "the user has frozen a value there, so Lua of an agent cannot change it";
                return Err(Error::Lua(why.into()));
            }
            Ok(())
        };
        // Also of its own script, the user may have changed the text since.
        if let Some(key) = agent::rewrites(command) {
            let alone = matches!(agent::touches(command), Touches::Entry(_));
            let keys = if alone { vec![key] } else { self.with_children(key) };
            if keys.iter().any(|key| self.agents.is_author(*key) && !self.agents.owns(*key)) {
                let why = "this entry belongs to the user now, because they have changed, frozen or turned it on";
                return Err(Error::Lua(why.into()));
            }
        }
        match agent::touches(command) {
            Touches::Nothing => Ok(()),
            Touches::Entry(key) => {
                self.lua_may_touch(key)?;
                match (command, self.entry_place(key)) {
                    // Another entry of the user may lead to the same place.
                    (Command::SetEntryValue { .. } | Command::Freeze { on: true, .. }, Some((addr, len))) => {
                        free(addr, len)
                    }
                    _ => Ok(()),
                }
            }
            Touches::WithChildren(key) => {
                self.with_children(key).into_iter().try_for_each(|key| self.lua_may_touch(key))
            }
            Touches::Adds => self.check_agent_edit(command),
            Touches::Memory(addr, len) => free(addr, len),
            Touches::Never => Err(Error::UserOnly),
        }
    }

    /// What was agreed to for one game does not go on in the next.
    fn end_lua_of_agent(&mut self, why: &str) {
        if self.lua.of_agent().is_some() && self.stop_lua() {
            self.lua.board().say(LineKind::Note, format!("Lua of the agent was stopped, because {why}."));
        }
    }

    /// Whether changing the entry could release a value that the user has frozen, in it or in those inside.
    fn lets_go_of_the_user(&self, key: Key) -> bool {
        let Some(target) = &self.target else { return false };
        let held = target.freezer.keys_but_of_lua();
        !held.is_empty() && self.with_children(key).iter().any(|k| held.contains(k))
    }

    /// Whether a script may run without another question.
    fn is_allowed(&self, text: &str) -> bool {
        self.allowed.has(text) || self.lua.covered.contains(text)
    }

    /// Scripts of the table that Lua could turn on or write to.
    fn table_scripts(&self) -> lua::TableScripts {
        lua::TableScripts::of(&self.table.table)
    }

    fn lua_question(&self) -> LuaQuestion {
        let mut scripts = lua::scripts(&self.table.table);
        for script in &mut scripts {
            script.by_agent = script.entry.is_some_and(|key| self.agents.is_author(key));
        }
        let mark = allowed::mark_of_table(self.table.table.source());
        // More than that never runs, so it does not have to be read.
        let mut uses =
            if lua::too_large(&scripts) { LuaUses::default() } else { lua::uses(&scripts, self.table_scripts()) };
        // Keys that only a running script has named. A permission from before does not cover them.
        let more = self.lua.board().other_keys.clone();
        let is_new = !more.iter().all(|key| uses.keys.contains(key) || self.lua.shown.keys.contains(key));
        uses.keys.extend(more);
        let remembered = self.allowed.has_mark(&mark) && !is_new;
        LuaQuestion { remembered, uses, scripts, mark, values_run: self.all_memory_runs() }
    }

    fn lua_opened(&self) -> Option<stopar_lua::protocol::Opened> {
        let target = self.target.as_ref()?;
        let (pid, name) = (target.details.pid, target.places.program().map(|m| m.name));
        let name = name.unwrap_or_else(|| target.details.file.clone());
        Some(stopar_lua::protocol::Opened { pid, name, wide: target.bits == Bits::B64 })
    }

    /// The script of an entry has changed under a permission that covers it, by the hand of the user.
    fn cover(&mut self, key: Key) {
        let Some(text) = self.table.table.script(key) else { return };
        // Before it counts as one that the question has shown.
        let more = self.uses_of_entry(key);
        self.lua.covered.insert(text);
        lua::extend(&mut self.lua.shown, more.clone());
        if self.lua.of_agent().is_none() {
            lua::extend(&mut self.lua.board().uses, more);
        }
    }

    /// What the script of one entry uses. Whether the table has other scripts to turn on or to write to is as it was
    /// in the question.
    fn uses_of_entry(&self, key: Key) -> LuaUses {
        let mut scripts = lua::scripts(&self.table.table);
        scripts.retain(|s| s.entry == Some(key));
        if !self.lua.consented {
            return lua::uses(&scripts, lua::TableScripts::default());
        }
        // The question has counted this text already, with what the other scripts define. Alone it would seem to use
        // more, which nobody has seen.
        scripts.retain(|s| !self.lua.covered.contains(&s.text));
        lua::uses_among(&scripts, &self.lua.defined, self.lua.around)
    }

    /// The user has answered the question. Nothing runs if the table is another one than what they saw.
    pub(crate) fn run_lua(&mut self, mark: &str, seen: &LuaUses, remember: bool, answer: Answer) {
        let question = self.lua_question();
        if lua::too_large(&question.scripts) {
            return answer(Err(Error::Lua("the Lua scripts of this table are larger than Stopar can check".into())));
        }
        if question.mark != mark {
            return answer(Err(Error::ScriptChanged));
        }
        // Something may have been added while the question was open, for example keys. That needs another question.
        let uses = question.uses.shared_with(seen);
        self.stop_lua();
        self.allowed.add_mark(question.mark, remember);
        self.lua.consented = true;
        self.lua.shown = uses.clone();
        self.lua.defined = lua::defined(&question.scripts);
        self.lua.around = self.table_scripts();
        self.lua.covered = question.scripts.iter().map(|s| s.text.clone()).collect();
        self.start_lua(uses, answer);
    }

    fn start_lua(&mut self, uses: LuaUses, answer: Answer) {
        let table = self.table.table.lua().filter(|_| self.lua.consented);
        self.lua.start(table, self.table.table.form_names(), self.lua_opened(), uses, None, answer);
    }

    /// What one script of an agent would use. It runs alone, so nothing that other scripts define counts.
    pub(crate) fn uses_of_agent(&self, key: Key, name: &str, text: &str) -> LuaUses {
        let script = LuaText { entry: Some(key), name: name.into(), text: text.into(), by_agent: true };
        lua::uses(&[script], self.table_scripts())
    }

    /// Turns a script of an agent with Lua on, which the user has just agreed to, or off. It gets a process of its own,
    /// without the Lua of the table, and what the user has seen is all it may do. No consent stays.
    pub(crate) fn toggle_lua_of_agent(&mut self, key: Key, agreed: Option<(String, LuaUses)>, answer: Answer) {
        let on = agreed.is_some();
        let seen = agreed.map(|(text, uses)| {
            let name = self.table.table.entry(key).map(|e| e.description.clone()).unwrap_or_default();
            let opened = self.lua_opened();
            self.lua.start(None, Vec::new(), opened, uses, Some((key, name)), Box::new(|_| {}));
            text
        });
        self.lua.push(Request::Toggle { key, on, answer, since: Instant::now(), seen });
    }

    /// Whether turning the entry on or off needs Lua, because it is in the script or because it waits for that.
    pub(crate) fn needs_lua(&self, command: &Command) -> bool {
        let (key, on) = match command {
            Command::EnableScript { key } | Command::Freeze { key, on: true } => (*key, true),
            Command::DisableScript { key } | Command::Freeze { key, on: false } => (*key, false),
            _ => return false,
        };
        let is_script = !matches!(command, Command::Freeze { .. });
        let board = self.lua.board();
        if board.watched.get(&key).is_some_and(|(up, down)| if on { *up } else { *down })
            || is_script && !board.commands.is_empty()
        {
            return true;
        }
        drop(board);
        self.needs_lua_itself(command)
    }

    /// The same without what running scripts wait for.
    fn needs_lua_itself(&self, command: &Command) -> bool {
        let (key, on, is_script) = match command {
            Command::EnableScript { key } => (*key, true, true),
            Command::DisableScript { key } => (*key, false, true),
            _ => return false,
        };
        let enabled = self.scripts.enabled.iter().find(|e| e.key == Owner::Entry(key)).map(|e| e.source.clone());
        let text = if is_script { enabled.or_else(|| self.table.table.script(key)) } else { None };
        text.is_some_and(|text| stopar_asm::pieces(&text, on).iter().any(|p| !matches!(p, Piece::Text { .. })))
    }

    /// Passes the wish of the user on to Lua, which is started for it. Returns the answer if Lua has no part in it.
    pub(crate) fn toggle_with_lua(&mut self, command: &Command, answer: Answer) -> Option<Answer> {
        self.agents.claim(command);
        if let Some(own) = self.lua.of_agent()
            && let Command::EnableScript { key } | Command::DisableScript { key } | Command::Freeze { key, .. } =
                command
        {
            let turns_on = matches!(command, Command::EnableScript { .. });
            if *key == own && matches!(command, Command::DisableScript { .. }) {
                // Its Lua ends with it, also when nothing of that is in `[DISABLE]`.
                self.toggle_lua_of_agent(own, None, answer);
                return None;
            }
            if *key != own && self.needs_lua_itself(command) {
                // Two scripts that were agreed to apart never share a process.
                if !turns_on {
                    return Some(answer);
                }
                if self.table.table.script(*key).is_some_and(|text| self.is_allowed(&text)) {
                    self.end_lua_of_agent("you have turned on other Lua");
                }
            } else if !self.agents.is_author(*key) {
                // It has no part in what the user has in the table.
                return Some(answer);
            }
        }
        if !self.needs_lua(command) {
            return Some(answer);
        }
        let (key, on) = match command {
            Command::EnableScript { key } | Command::Freeze { key, on: true } => (*key, true),
            Command::DisableScript { key } | Command::Freeze { key, on: false } => (*key, false),
            _ => return Some(answer),
        };
        if on && let Some(text) = self.table.table.script(key) {
            if !self.is_allowed(&text) {
                let lua = stopar_table::contains_lua(&text);
                answer(Err(if lua { Error::LuaNotAllowed } else { Error::NotAllowed }));
                return None;
            }
            // Lua may have changed the other scripts since the question, so they must not count.
            let more = self.uses_of_entry(key);
            if self.lua.is_running() {
                // What one script was allowed to do is not what another one may.
                if self.lua.of_agent().is_none() {
                    lua::extend(&mut self.lua.board().uses, more);
                }
            } else {
                let mut uses = if self.lua.consented { self.lua.shown.clone() } else { LuaUses::default() };
                lua::extend(&mut uses, more);
                self.start_lua(uses, Box::new(|_| {}));
            }
        }
        if !self.lua.is_running() {
            return Some(answer);
        }
        self.lua.push(Request::Toggle { key, on, answer, since: Instant::now(), seen: None });
        None
    }

    pub(crate) fn entries(&self) -> Arc<Vec<Entry>> {
        self.table.table.shared_entries()
    }

    pub(crate) fn is_lua(&self, run: u64) -> bool {
        self.lua.is(run)
    }

    pub(crate) fn connect(&mut self, queue: std::sync::mpsc::Sender<worker::Message>) {
        self.agents.connect(queue.clone());
        self.lua.link = Some(queue);
    }

    /// What is needed to look for a pattern, for any thread.
    pub(crate) fn search(
        &self,
        pattern: String,
        module: Option<String>,
        protection: String,
        align: Option<(u8, String)>,
        most: usize,
    ) -> Result<Search, Error> {
        let view = View { hidden: Vec::new(), ..self.view()? };
        Ok(Search { view, pattern, module, protection, align, most })
    }

    /// The process with Lua has ended by itself.
    pub(crate) fn lua_ended(&mut self, run: u64, why: Option<String>) {
        if !self.lua.is(run) {
            return;
        }
        self.stop_lua();
        if let Some(why) = why {
            let kind = if why.ends_with("ended itself.") { LineKind::Note } else { LineKind::Error };
            self.lua.board().say(kind, table::capitalized(&why));
        }
    }

    /// Lua finds entries by their names, so what an agent puts into the table could lead it elsewhere. The user has
    /// agreed to Lua of the table as it was.
    fn before_agent_edits(&mut self, command: &Command) -> Result<(), Error> {
        if self.lua.is_running() {
            let why = if self.lua.of_agent().is_some() {
                "your Lua is running and could use what you add. Turn it off first with toggle_script"
            } else {
                "Lua of the table is running and could use what you add. Ask the user to stop Lua first"
            };
            return Err(Error::Agent(why.into()));
        }
        self.check_agent_edit(command)?;
        self.forget_lua_consent();
        Ok(())
    }

    /// The table is no longer the one for which the user has allowed its Lua.
    fn forget_lua_consent(&mut self) {
        self.lua.consented = false;
        self.lua.covered.clear();
    }

    /// Ends Lua and all that it holds in the game. Returns whether it ran.
    pub(crate) fn stop_lua(&mut self) -> bool {
        let own = self.lua.of_agent();
        let agent = own.map(Owner::Entry);
        if !self.lua.end() {
            return false;
        }
        self.lua.ending = own;
        if let Some(target) = &self.target {
            target.freezer.release_lua();
        }
        // The last one first, because it may build on those before it.
        let owned: Vec<(Owner, String)> = self
            .scripts
            .enabled
            .iter()
            .rev()
            .filter(|e| e.by_lua || Some(e.key) == agent)
            .map(|e| (e.key, e.name.clone()))
            .collect();
        for (owner, name) in owned {
            match self.disable_now(owner) {
                Ok(notes) => notes.iter().for_each(|note| {
                    self.lua.board().say(LineKind::Note, format!("“{name}” is off. {note}"));
                }),
                Err(e) => self.lua.board().say(LineKind::Error, format!("“{name}” is still on: {e}")),
            }
        }
        self.lua.ending = None;
        if agent.is_some() {
            // Also those whose `[DISABLE]` was not carried out. Entries of the user may use the same names.
            if let Some(target) = &self.target {
                target.places.keep_symbols(|s| !s.by_agent);
            }
        }
        let before = self.lua.speed_before.take();
        if std::mem::take(&mut self.lua.speed) && self.speed.as_ref().is_some_and(Speed::is_on) {
            // The one that the user had set before.
            let is_back = before.is_some_and(|speed| self.set_speed(speed).is_ok());
            if !is_back {
                self.speed.iter_mut().for_each(Speed::stop);
            }
        }
        true
    }

    fn forget_lua(&mut self) {
        self.lua.forget();
        self.agents.forget_entries();
        if let Some(target) = &self.target {
            // All names are from scripts of the table before, and would lead entries of the new one elsewhere.
            target.places.keep_symbols(|_| false);
        }
    }

    /// After its crash everything the helper changed is as before, so there is nothing to undo.
    fn helper_failed(&mut self, e: stopar_helper::Error) -> Error {
        if !matches!(e, stopar_helper::Error::Failed { .. }) {
            self.helper = None;
            if let Some(target) = &self.target {
                target.places.all_taken_back();
            }
            let mut keep = self.history.iter().map(|h| h.patch.is_none());
            self.written.retain(|_| keep.next().unwrap_or(true));
            self.history.retain(|h| h.patch.is_none());
            let of_agent = self.lua.of_agent().is_some_and(|own| self.scripts.is_on(Owner::Entry(own)));
            for script in std::mem::take(&mut self.scripts.enabled) {
                if let Owner::Entry(key) = script.key {
                    self.scripts.failed.insert(key, "turned off, because the helper has ended".into());
                }
                if let Some(target) = &self.target {
                    target.places.keep_symbols(|s| s.owner != Some(script.key));
                    target.places.forget_memory(|owner| owner == script.key);
                }
            }
            if of_agent {
                // Its entry is off now, and nothing of it stays without that.
                self.end_lua_of_agent(&format!("its script is off: {e}"));
            }
        }
        e.into()
    }

    fn patched(&self) -> Vec<std::ops::Range<u64>> {
        let changed = self.history.iter().filter(|h| h.patch.is_some());
        let by_hand = changed.map(|h| h.addr..h.addr.saturating_add(h.after.len() as u64));
        let scripts = self.scripts.enabled.iter().flat_map(|e| &e.replaced);
        by_hand.chain(scripts.map(|r| r.addr..r.addr.saturating_add(r.original.len() as u64))).collect()
    }

    /// All code of the game that is not the original one.
    fn changed(&self) -> Vec<std::ops::Range<u64>> {
        self.patched().into_iter().chain(self.speed_ranges()).collect()
    }

    /// Code that the speed control has replaced.
    fn speed_ranges(&self) -> Vec<std::ops::Range<u64>> {
        self.speed.iter().flat_map(Speed::ranges).collect()
    }

    fn mapped(&mut self) -> Result<Opened, Error> {
        let target = self.target.as_mut().ok_or(Error::NotAttached)?;
        let maps = target.maps();
        Ok(Opened { memory: target.memory.clone(), places: target.places.clone(), maps, bits: target.bits })
    }

    /// Names of the address table by address.
    fn labels(&mut self) -> HashMap<u64, String> {
        let version = self.table.info().version;
        if let Some((read, of, labels)) = &self.labels
            && *of == version
            && read.elapsed() < LABELS_FOR
        {
            return labels.clone();
        }
        let labels: HashMap<u64, String> = self.names().into_iter().rev().collect();
        self.labels = Some((Instant::now(), version, labels.clone()));
        labels
    }

    fn names(&self) -> Vec<(u64, String)> {
        let Some(target) = &self.target else { return Vec::new() };
        let entries = self.table.table.entries().iter().filter(|e| matches!(e.kind, EntryKind::Value(_)));
        let named = |e: &Entry| {
            let addr = freeze::follow(&self.table.path_of(e.key)?, &*target.places).ok()?;
            Some((addr, e.description.clone()))
        };
        entries.take(MAX_NAMES).filter_map(named).collect()
    }

    fn notes(&mut self) -> Notes {
        Notes { labels: self.labels(), hits: self.watches.notes(), patched: self.changed() }
    }

    fn undo(&mut self, anyway: bool) -> Result<Undone, Error> {
        let at = self.last_write().ok_or(Error::NothingToUndo)?;
        let entry = &self.history[at];
        let addr = entry.addr;
        if let Some(patch) = entry.patch {
            let client = self.helper.as_mut().ok_or(Error::Internal)?;
            client.revert(patch).map_err(|e| self.helper_failed(e))?;
            self.target()?.places.take_back(addr);
            self.forget(at);
            return Ok(Undone::Write { addr });
        }
        if let Some(freeze) = entry.freeze.clone() {
            return self.undo_freeze(at, freeze);
        }
        let target = self.target()?;
        target.freezer.change(addr, &entry.before, None, || {
            if !anyway && target.memory.read_vec(addr, entry.after.len())? != entry.after {
                return Err(Error::Changed { addr });
            }
            Ok(target.memory.write(addr, &entry.before)?)
        })?;
        target.freezer.give_back(&entry.taken);
        self.forget(at);
        Ok(Undone::Write { addr })
    }

    /// Undoes what an agent has done with a frozen value, if it is still so.
    fn undo_freeze(&mut self, at: usize, freeze: Frozen) -> Result<Undone, Error> {
        let entry = self.forget(at);
        let Frozen { key, before, after } = freeze;
        let path = self.table.path_of(key);
        let is_code = before.is_none() && self.has_code(entry.addr, entry.before.len(), false);
        let target = self.target.as_mut().ok_or(Error::NotAttached)?;
        if target.freezer.held(key) != after {
            return Ok(Undone::Nothing { key });
        }
        let frozen = before.is_some();
        let written = match before {
            // The entry may be gone or lead elsewhere.
            Some(held) if path.as_ref() != Some(&held.path) => return Ok(Undone::Nothing { key }),
            Some(held) => target.freezer.put_back(key, held),
            None if is_code => {
                target.freezer.release(key);
                false
            }
            // A pointer may have moved since. The value from before belongs only to where it was.
            None => target.freezer.take_back(key, entry.addr, &entry.before),
        };
        Ok(if written { Undone::Freeze { key } } else { Undone::NotWritten { key, frozen } })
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

    fn with_children(&self, key: Key) -> Vec<Key> {
        let entries = self.table.table.entries();
        let mut inside = vec![false; entries.len()];
        for (i, entry) in entries.iter().enumerate() {
            inside[i] = entry.key == key || entry.parent.is_some_and(|p| inside[p]);
        }
        entries.iter().zip(inside).filter(|(_, inside)| *inside).map(|(e, _)| e.key).collect()
    }

    fn release_with_children(&mut self, key: Key) {
        let Some(target) = &self.target else { return };
        self.with_children(key).into_iter().for_each(|key| {
            target.freezer.release(key);
        });
    }

    fn entry_address(&self, key: Key) -> Result<u64, Error> {
        let path = self.table.path_of(key).ok_or(AddressError::Empty)?;
        Ok(freeze::follow(&path, &Now(&self.target()?.places))?)
    }

    fn read_value(&self, addr: u64, kind: ValueKind) -> Result<Vec<u8>, Error> {
        let target = self.target()?;
        let maps = maps::read(target.memory.pid())?;
        target.read(&maps, addr, kind.size()).ok_or(Error::Unreadable { addr })
    }

    fn entry_values(&mut self, keys: &[Key]) -> Vec<EntryValue> {
        let Some(target) = &mut self.target else {
            let nothing =
                |key: &Key| EntryValue { key: *key, address: None, live: Live::Nothing, frozen: false, paused: None };
            return keys.iter().map(nothing).collect();
        };
        let maps = target.maps();
        let frozen = target.freezer.states();
        let mut values =
            self.table.values(keys, &target.places, |addr, len| read(&target.memory, &maps, addr, len), &frozen);
        for value in &mut values {
            if self.scripts.is_on(Owner::Entry(value.key)) && target.memory.is_alive() {
                (value.live, value.frozen) = (Live::Enabled, true);
            } else if let Some(why) = self.scripts.failed.get(&value.key) {
                value.live = Live::Problem(table::capitalized(why));
            }
        }
        values
    }

    fn inspect(&mut self, addr: u64, kind: ValueKind) -> Result<Inspected, Error> {
        const AROUND: i64 = 4;
        let names = self.names();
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
        let near = |i: i64| {
            let distance = i * step.size() as i64;
            let at = addr.checked_add_signed(distance)?;
            let value = target.read(&maps, at, step.size()).map(|b| step.show(&b, Style::default()));
            let name = names.iter().find(|(a, _)| *a == at).map(|(_, name)| name.clone());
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

    /// Everything that Lua of an agent asks for while the game ends comes after the end of that Lua.
    #[test]
    fn nothing_is_done_for_lua_that_has_just_ended() {
        let mut game = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        session.execute(Origin::User, Command::Attach { pid: game.id() as i32 }).unwrap();
        let mut add = |origin| {
            let group = Command::AddGroup { parent: None, description: "before".into() };
            let Ok(Reply::Added(keys)) = session.execute(origin, group) else { panic!("not added") };
            keys[0]
        };
        let (mine, own) = (add(Origin::User), add(Origin::Agent));
        session.lua.pretend_agent(own, LuaUses::default());
        let rename = |key| Command::RenameEntry { key, description: "after".into() };
        session.execute(Origin::Lua, rename(own)).unwrap();
        assert!(matches!(session.execute(Origin::Lua, rename(mine)), Err(Error::Lua(_))));
        game.kill().unwrap();
        game.wait().unwrap();
        let late = session.execute(Origin::Lua, rename(mine));
        assert!(matches!(late, Err(Error::LuaStopped)), "{late:?}");
        assert_eq!(session.table.table.entry(mine).unwrap().description, "before");
    }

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
    fn scripts_must_not_allow_scripts() {
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        let text = "[ENABLE]\n[DISABLE]\n".to_owned();
        let add = Command::AddScript { parent: None, description: "x".into(), text: text.clone() };
        let Ok(Reply::Added(keys)) = session.execute(Origin::Lua, add) else { panic!("not added") };
        let key = keys[0];
        for command in [
            Command::AllowScript { key, text, remember: false },
            Command::EnableScript { key },
            Command::DisableScript { key },
        ] {
            assert_eq!(command.effect(), Effect::Inject);
            assert!(matches!(session.execute(Origin::Lua, command), Err(Error::UserOnly)));
        }
        let Ok(Reply::Script(info)) = session.execute(Origin::User, Command::Script { key }) else { panic!() };
        assert!(!info.allowed);
    }

    /// Memory of this process that can be written and run, as scripts and some games have it.
    fn runnable_memory() -> u64 {
        // SAFETY: a new mapping that nothing else uses.
        let start = unsafe {
            let all = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
            libc::mmap(std::ptr::null_mut(), 4096, all, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
        };
        assert_ne!(start, libc::MAP_FAILED);
        start as u64
    }

    #[test]
    fn scripts_must_not_write_where_code_can_run() {
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        session.execute(Origin::User, Command::Attach { pid: std::process::id() as i32 }).unwrap();
        let (code, value) = (runnable_memory(), Box::new(7u32));
        let kind = ValueKind::Number(Kind::Bytes4);
        let own = &raw const *value as u64;
        let fields =
            |addr: u64| Fields { description: "x".into(), address: format!("{addr:X}"), offsets: vec![], kind };
        let mut add =
            |addr| match session.execute(Origin::User, Command::AddEntry { parent: None, fields: fields(addr) }) {
                Ok(Reply::Added(keys)) => keys[0],
                other => panic!("{other:?}"),
            };
        let (in_code, in_data) = (add(code), add(own));
        for command in [
            Command::WriteMemory { addr: code, bytes: vec![1] },
            Command::WriteValue { addr: code, kind, text: "1".into() },
            Command::SetEntryValue { key: in_code, text: "1".into() },
        ] {
            let refused = session.execute(Origin::Lua, command.clone());
            assert!(matches!(refused, Err(Error::UserOnly)), "{command:?}: {refused:?}");
        }
        let refused = session.execute(Origin::Lua, Command::Freeze { key: in_code, on: true });
        assert!(matches!(refused, Err(Error::FrozenCode)));
        // A value elsewhere is theirs, and the user may also change one that a script keeps for the table.
        session.execute(Origin::Lua, Command::SetEntryValue { key: in_data, text: "8".into() }).unwrap();
        session.execute(Origin::User, Command::SetEntryValue { key: in_code, text: "9".into() }).unwrap();
        // SAFETY: both are valid and nobody writes there any more.
        unsafe { assert_eq!(((own as *const u32).read_volatile(), (code as *const u32).read_volatile()), (8, 9)) };
    }

    #[test]
    fn lua_writes_to_scripts_only_inside_of_one_allocation() {
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        session.execute(Origin::User, Command::Attach { pid: std::process::id() as i32 }).unwrap();
        let (code, other) = (runnable_memory(), runnable_memory());
        let kind = ValueKind::Number(Kind::Bytes4);
        let add = |session: &mut Session, addr: u64| {
            let fields = Fields { description: "x".into(), address: format!("{addr:X}"), offsets: vec![], kind };
            match session.execute(Origin::User, Command::AddEntry { parent: None, fields }) {
                Ok(Reply::Added(keys)) => keys[0],
                other => panic!("{other:?}"),
            }
        };
        let (inside, across, outside) = (code + 8, code + 14, other);
        let keys = [inside, across, outside].map(|addr| add(&mut session, addr));
        let uses = |ability: &[Ability]| {
            let mut uses = LuaUses::default();
            ability.iter().for_each(|a| drop(uses.abilities.insert(*a, vec!["x".into()])));
            uses
        };
        let (first, second) = (Owner::Entry(keys[0]), Owner::Lua(3));
        // Two allocations next to each other are still two.
        let places = session.target().unwrap().places.clone();
        places.add_memory(first, &[code..code + 16, code + 16..code + 32], false);
        places.add_memory(second, std::slice::from_ref(&(code + 0x100..code + 0x104)), false);
        let write = |addr| Command::WriteMemory { addr, bytes: vec![1, 0, 0, 0] };
        let all_ways = |addr, key| {
            [
                write(addr),
                Command::WriteValue { addr, kind, text: "1".into() },
                Command::SetEntryValue { key, text: "1".into() },
            ]
        };
        let refuses = |session: &mut Session, addr, key| {
            for command in all_ways(addr, key) {
                let refused = session.execute(Origin::Lua, command.clone());
                assert!(matches!(refused, Err(Error::UserOnly)), "{command:?}: {refused:?}");
            }
            let refused = session.execute(Origin::Lua, Command::Freeze { key, on: true });
            assert!(matches!(refused, Err(Error::FrozenCode)), "{refused:?}");
        };
        // The user was only told that scripts write values.
        session.lua.pretend(uses(&[Ability::Write, Ability::Toggle]));
        refuses(&mut session, inside, keys[0]);
        assert!(session.history().is_empty());

        session.lua.pretend(uses(&[Ability::Write, Ability::Toggle, Ability::Code]));
        refuses(&mut session, across, keys[1]);
        refuses(&mut session, outside, keys[2]);
        for addr in [code + 13, code + 0xfe, code + 0x101, code + 0x200, u64::MAX - 1] {
            assert!(session.execute(Origin::Lua, write(addr)).is_err(), "{addr:x}");
        }
        assert!(session.history().is_empty(), "something was written");
        for command in all_ways(inside, keys[0]) {
            assert_eq!(session.effect_for(Origin::Lua, &command), Effect::Inject, "{command:?}");
            session.execute(Origin::Lua, command).unwrap();
        }
        session.execute(Origin::Lua, write(code + 0x100)).unwrap();
        let by_lua = |h: &HistoryEntry| h.origin == Origin::Lua && h.patch.is_none();
        assert!(session.history().len() == 2 && session.history().iter().all(by_lua), "{:?}", session.history());
        session.execute(Origin::Lua, Command::Freeze { key: keys[0], on: true }).unwrap();

        // The script is off, and its memory stays.
        places.forget_memory(|owner| owner == first);
        // SAFETY: valid memory of this test, which only the thread that freezes would write to.
        unsafe { (inside as *mut u32).write_volatile(77) };
        std::thread::sleep(Duration::from_millis(200));
        // SAFETY: as above.
        assert_eq!(unsafe { (inside as *const u32).read_volatile() }, 77, "the value is still held");
        refuses(&mut session, inside, keys[0]);
        session.execute(Origin::Lua, write(code + 0x100)).unwrap();
    }

    /// A session of its own process, with values of 4 bytes in the table.
    fn session_with(values: &[u64]) -> (Session, Vec<Key>) {
        let config = Config { allowed_scripts: None, freeze_interval: Duration::from_millis(5), ..Config::default() };
        let mut session = Session::new(config);
        session.execute(Origin::User, Command::Attach { pid: std::process::id() as i32 }).unwrap();
        let mut keys = Vec::new();
        for addr in values {
            let kind = ValueKind::Number(Kind::Bytes4);
            let fields = Fields { description: "x".into(), address: format!("{addr:X}"), offsets: vec![], kind };
            match session.execute(Origin::User, Command::AddEntry { parent: None, fields }) {
                Ok(Reply::Added(added)) => keys.extend(added),
                other => panic!("{other:?}"),
            }
        }
        (session, keys)
    }

    fn uses_with(abilities: &[Ability]) -> LuaUses {
        let mut uses = LuaUses::default();
        abilities.iter().for_each(|a| drop(uses.abilities.insert(*a, vec!["x".into()])));
        uses
    }

    #[test]
    fn memory_that_becomes_code_is_not_written_any_more() {
        let page = runnable_memory();
        let protect = |how| {
            // SAFETY: the mapping of this test, which nothing runs.
            assert_eq!(unsafe { libc::mprotect(page as *mut libc::c_void, 4096, how) }, 0);
        };
        protect(libc::PROT_READ | libc::PROT_WRITE);
        let (mut session, keys) = session_with(&[page]);
        session.lua.pretend(uses_with(&[Ability::Toggle]));
        session.execute(Origin::Lua, Command::Freeze { key: keys[0], on: true }).unwrap();
        let value = page as *mut u32;
        // SAFETY: valid memory of this test, here and below.
        unsafe { value.write_volatile(1) };
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(unsafe { value.read_volatile() }, 0, "it is not frozen");
        protect(libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC);
        // A round may just be running.
        std::thread::sleep(Duration::from_millis(100));
        unsafe { value.write_volatile(1) };
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(unsafe { value.read_volatile() }, 1, "memory that can run was written");
    }

    #[test]
    fn lua_only_changes_its_own_names() {
        use stopar_table::Lookup;
        let (mut session, _) = session_with(&[]);
        let places = session.target().unwrap().places.clone();
        let program = places.program().unwrap();
        let of_user = Symbol {
            owner: Some(Owner::Entry(Key::from_number(7))),
            name: "health".into(),
            addr: 0x100,
            by_lua: false,
            by_agent: false,
        };
        places.add_symbol(of_user);
        places.add_symbol(Symbol { owner: None, name: "shared".into(), addr: 0x200, by_lua: false, by_agent: false });
        let name = |name: &str, addr| Command::NameAddress { name: name.into(), addr };
        for taken in ["Health", "shared", &program.name, "$process"] {
            assert!(matches!(session.execute(Origin::Lua, name(taken, 5)), Err(Error::Lua(_))), "{taken}");
            let forget = Command::ForgetName { name: taken.into() };
            assert!(matches!(session.execute(Origin::Lua, forget), Err(Error::Lua(_))), "{taken}");
        }
        assert_eq!((places.name("health"), places.name(&program.name)), (Some(0x100), Some(program.base)));
        session.execute(Origin::Lua, name("mine", 1)).unwrap();
        session.execute(Origin::Lua, name("mine", 2)).unwrap();
        assert_eq!(places.name("mine"), Some(2));
        session.execute(Origin::Lua, Command::ForgetName { name: "mine".into() }).unwrap();
        assert_eq!(places.name("mine"), None);
        // Another table starts without any of them.
        session.execute(Origin::User, Command::NewTable).unwrap();
        assert_eq!((places.name("health"), places.name("shared")), (None, None));
    }

    #[test]
    fn a_name_of_somebody_else_stays_theirs_at_the_same_address() {
        use stopar_table::Lookup;
        let (mut session, _) = session_with(&[]);
        let places = session.target().unwrap().places.clone();
        let owner = Some(Owner::Entry(Key::from_number(7)));
        places.add_symbol(Symbol { owner, name: "health".into(), addr: 0x100, by_lua: false, by_agent: false });
        let name = |addr| Command::NameAddress { name: "Health".into(), addr };
        // It changes nothing, so it is no error, but the name does not become one of Lua either.
        session.execute(Origin::Lua, name(0x100)).unwrap();
        assert!(matches!(session.execute(Origin::Lua, name(0x200)), Err(Error::Lua(_))));
        let forget = Command::ForgetName { name: "health".into() };
        assert!(matches!(session.execute(Origin::Lua, forget), Err(Error::Lua(_))));
        assert_eq!(places.name("health"), Some(0x100));
        // The same for the program, which tables like to name.
        let program = places.program().unwrap();
        let again = Command::NameAddress { name: program.name.clone(), addr: program.base };
        session.execute(Origin::Lua, again).unwrap();
        assert_eq!(places.symbol_at(program.base), None);
    }

    #[test]
    fn names_of_lua_do_not_change_what_addresses_mean() {
        let (mut session, _) = session_with(&[]);
        let program = session.target().unwrap().places.program().unwrap();
        // Its file has a name such as `stopar_app-0123`.
        let beginning = program.name.split('-').next().unwrap().to_owned();
        assert_ne!(beginning, program.name);
        let expressions = ["10", "add+8", "FACE", &format!("{}+10", program.name), &format!("{}-10", program.name)];
        let resolve = |session: &mut Session, text: &str| match session
            .execute(Origin::User, Command::Resolve { text: text.into() })
        {
            Ok(Reply::Evaluated(addr, _)) => addr,
            other => panic!("{text}: {other:?}"),
        };
        let before = expressions.map(|text| resolve(&mut session, text));
        let longer = format!("{}+10", program.name);
        for bad in [
            "10",
            "0x10",
            "$10",
            "#10",
            "add",
            "FACE",
            "beef",
            "a+b",
            "a-b",
            "a b",
            "[10]",
            "\"x\"",
            "1x",
            "",
            ".x",
            "*",
            "$process",
            "later.dll",
            "Game.EXE",
            "libx.so",
            "libx.so.6",
            &longer,
            &beginning,
        ] {
            let refused = session.execute(Origin::Lua, Command::NameAddress { name: bad.into(), addr: 5 });
            assert!(matches!(refused, Err(Error::Lua(_))), "{bad:?}: {refused:?}");
        }
        assert_eq!(expressions.map(|text| resolve(&mut session, text)), before);
        // As tables have them.
        for good in ["health", "_base", "pPlayer2", "giveitem.main.data", "UObject::ProcessEvent", "addr", "INJECT_1"] {
            session.execute(Origin::Lua, Command::NameAddress { name: good.into(), addr: 5 }).unwrap();
            assert_eq!(resolve(&mut session, &format!("{good}+10")), 0x15, "{good}");
        }
    }

    /// A session with a table that has Lua of its own and one entry with Lua, and what the question shows.
    fn session_with_lua(own: &str, entry: &str) -> (Session, Key, LuaQuestion) {
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        let file = stopar_testprogs::run::dir().join(format!("question-{:x}.CT", own.len() * 1000 + entry.len()));
        let text = format!(
            "<CheatTable><CheatEntries><CheatEntry><ID>1</ID><Description>\"A\"</Description>\
             <VariableType>Auto Assembler Script</VariableType><AssemblerScript>[ENABLE]\n{{$lua}}\n{entry}\n{{$asm}}\n\
             [DISABLE]\n</AssemblerScript></CheatEntry></CheatEntries><LuaScript>{own}</LuaScript></CheatTable>"
        );
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        session.execute(Origin::User, Command::OpenTable { path: file }).unwrap();
        let key = session.table.table.entries()[0].key;
        let question = session.lua_question();
        (session, key, question)
    }

    /// The user agrees to exactly this. The process with Lua is not there, only what it would be allowed.
    fn agree(session: &mut Session, question: &LuaQuestion) {
        session.run_lua(&question.mark, &question.uses, false, Box::new(|_| {}));
        assert!(session.lua.consented);
        session.lua.pretend(session.lua.shown.clone());
    }

    #[test]
    fn agents_gain_nothing_through_lua() {
        let (mut session, key, question) = session_with_lua("getAddressList()[0].Active = true", "readInteger(1)");
        agree(&mut session, &question);
        let text = "[ENABLE]\nnop\n[DISABLE]\n".to_owned();
        let add = || Command::AddScript { parent: None, description: "A".into(), text: text.clone() };
        let rename = || Command::RenameEntry { key, description: "B".into() };
        // While Lua runs, an agent cannot touch the table.
        for command in [add(), rename(), Command::AddGroup { parent: None, description: "A".into() }] {
            assert!(matches!(session.execute(Origin::Agent, command), Err(Error::Agent(_))));
        }
        assert_eq!(session.table.table.entries().len(), 1);
        // Later it can, but then the user is asked about Lua once more.
        session.stop_lua();
        let Ok(Reply::Added(keys)) = session.execute(Origin::Agent, add()) else { panic!() };
        assert!(!session.lua.consented && session.lua.covered.is_empty());
        // Even after that, Lua cannot turn on what the user has not seen.
        let question = session.lua_question();
        agree(&mut session, &question);
        session.execute(Origin::User, Command::Attach { pid: std::process::id() as i32 }).unwrap();
        let mut uses = session.lua.shown.clone();
        uses.abilities.insert(Ability::Code, vec!["x".into()]);
        session.lua.pretend(uses);
        let on = Command::EnableScript { key: keys[0] };
        assert!(matches!(session.script_job(Origin::Lua, &on), Err(Error::NotAllowed)));
        session.execute(Origin::User, Command::AllowScript { key: keys[0], text, remember: false }).unwrap();
        assert!(session.script_job(Origin::Lua, &on).is_ok());
    }

    /// Once the table is saved and opened, a script of an agent is one of somebody else like any other. The question about
    /// Lua says that it can add code.
    #[test]
    fn the_question_counts_scripts_of_agents_after_opening_again() {
        let own = "function go() getAddressList()[1].Active = true end";
        let (mut session, key, _) = session_with_lua(own, "readInteger(2)");
        session.execute(Origin::User, Command::RemoveEntry { key }).unwrap();
        let code = |session: &Session| session.lua_question().uses.abilities.contains_key(&Ability::Code);
        assert!(!code(&session), "there is nothing to turn on");
        let text = "[ENABLE]\nnop\n[DISABLE]\n".to_owned();
        let add = Command::AddScript { parent: None, description: "A".into(), text };
        let Ok(Reply::Added(keys)) = session.execute(Origin::Agent, add) else { panic!() };
        assert!(session.agents.is_author(keys[0]) && code(&session));
        // Not in the folder of this run, which another test deletes at its end.
        let dir = stopar_testprogs::run::dir().parent().unwrap().to_owned();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("of-an-agent-{}.CT", std::process::id()));
        session.execute(Origin::User, Command::SaveTable { path: Some(path.clone()), overwrite: true }).unwrap();
        session.execute(Origin::User, Command::OpenTable { path: path.clone() }).unwrap();
        std::fs::remove_file(path).unwrap();
        let key = session.table.table.entries()[0].key;
        assert!(!session.agents.is_author(key) && code(&session));
        let Ok(Reply::Script(info)) = session.execute(Origin::User, Command::Script { key }) else { panic!() };
        assert!(!info.allowed, "turning it on by hand asks as well");
    }

    #[test]
    fn turning_an_entry_on_adds_nothing_to_the_question() {
        let own = "local writeInteger = 5 function isKeyPressed() end";
        let (mut session, key, question) = session_with_lua(own, "writeInteger(1, 2) isKeyPressed(VK_F5)");
        let shown = |session: &Session| {
            let uses = &session.lua.board().uses;
            (uses.may(Ability::Write), uses.may(Ability::KeyState), uses.may(Ability::Speed), uses.keys.len())
        };
        assert!(!question.uses.may(Ability::Write) && question.uses.keys.is_empty(), "{:?}", question.uses);
        agree(&mut session, &question);
        assert!(session.toggle_with_lua(&Command::EnableScript { key }, Box::new(|_| {})).is_none());
        assert_eq!(shown(&session), (false, false, false, 0));
        // What the user writes themselves counts, with the same meaning of names as in the question.
        let text = "[ENABLE]\n{$lua}\nwriteInteger(1, 2) speedhack_setSpeed(2)\n{$asm}\n[DISABLE]\n".to_owned();
        session.execute(Origin::User, Command::SetScript { key, text }).unwrap();
        assert!(session.toggle_with_lua(&Command::EnableScript { key }, Box::new(|_| {})).is_none());
        assert_eq!(shown(&session), (false, false, true, 0));
    }

    #[test]
    fn only_what_the_question_has_shown_is_allowed() {
        let (mut session, _, question) = session_with_lua("local f = _G['isKey' .. 'Pressed']", "readInteger(1)");
        assert!(question.uses.keys.is_empty() && question.uses.may(Ability::KeyState));
        // A script that still runs asks for a key while the question is open.
        session.lua.board().other_keys.insert(0x74);
        agree(&mut session, &question);
        assert!(session.lua.shown.keys.is_empty(), "{:?}", session.lua.shown.keys);
        // The next question has it, and then it is allowed.
        let next = session.lua_question();
        assert!(next.uses.keys.contains(&0x74) && !next.remembered);
        agree(&mut session, &next);
        assert!(session.lua.shown.keys.contains(&0x74));

        // The same for abilities, if the two lists ever differ.
        let (mut session, key, mut question) =
            session_with_lua("showMessage('x')", "writeInteger(1, 2) readInteger(1)");
        question.uses.abilities.remove(&Ability::Write);
        agree(&mut session, &question);
        let shown = &session.lua.shown;
        assert!(!shown.may(Ability::Write) && shown.may(Ability::Messages) && shown.may(Ability::Read));
        // Turning on what the question was about does not bring it back.
        assert!(session.toggle_with_lua(&Command::EnableScript { key }, Box::new(|_| {})).is_none());
        assert!(!session.lua.board().uses.may(Ability::Write));
    }

    #[test]
    fn lua_lets_go_of_frozen_values_of_the_user_only_as_shown() {
        let values = Box::new([7u32, 8]);
        let at = &raw const values[0] as u64;
        let (mut session, keys) = session_with(&[at, at + 4]);
        session.execute(Origin::User, Command::Freeze { key: keys[0], on: true }).unwrap();
        let held = |session: &Session| session.target().unwrap().freezer.keys();
        let fields = |address: u64| {
            let kind = ValueKind::Number(Kind::Bytes4);
            Fields { description: "y".into(), address: format!("{address:X}"), offsets: vec![], kind }
        };
        let changes = |key| {
            [
                Command::EditEntry { key, fields: fields(at + 4) },
                Command::MoveEntry { key, parent: None },
                Command::RemoveEntry { key },
            ]
        };
        session.lua.pretend(uses_with(&[Ability::Table]));
        for command in changes(keys[0]) {
            let refused = session.execute(Origin::Lua, command.clone());
            assert!(matches!(refused, Err(Error::LuaNotShown(_))), "{command:?}: {refused:?}");
        }
        assert_eq!(held(&session), [keys[0]]);
        // What the user does not hold is only a part of the table.
        session.execute(Origin::Lua, changes(keys[1])[0].clone()).unwrap();
        session.lua.pretend(uses_with(&[Ability::Table, Ability::Toggle]));
        session.execute(Origin::Lua, changes(keys[0])[2].clone()).unwrap();
        assert!(held(&session).is_empty());
    }

    #[test]
    fn a_text_that_lua_has_emptied_stays_foreign() {
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        let foreign = "[ENABLE]\nnop\n".to_owned();
        let add = Command::AddScript { parent: None, description: "x".into(), text: foreign.clone() };
        let Ok(Reply::Added(keys)) = session.execute(Origin::Lua, add) else { panic!("not added") };
        let key = keys[0];
        session.execute(Origin::Lua, Command::SetScript { key, text: String::new() }).unwrap();
        // The editor still had the text from before.
        let edited = "[ENABLE]\nnop\nnop\n".to_owned();
        let late = Command::ReplaceScript { key, old: foreign, text: edited.clone() };
        assert!(matches!(session.execute(Origin::User, late), Err(Error::ScriptChanged)));
        let again = Command::ReplaceScript { key, old: String::new(), text: edited.clone() };
        session.execute(Origin::User, again).unwrap();
        assert!(!session.allowed.has(&edited), "it is taken for a script of the user");
        // A new script is theirs.
        let add = Command::AddScript { parent: None, description: "y".into(), text: String::new() };
        let Ok(Reply::Added(keys)) = session.execute(Origin::User, add) else { panic!("not added") };
        let own = Command::ReplaceScript { key: keys[0], old: String::new(), text: "[ENABLE]\nret\n".into() };
        session.execute(Origin::User, own).unwrap();
        assert!(session.allowed.lasts("[ENABLE]\nret\n"));
    }

    #[test]
    fn texts_of_scripts_are_marked_and_short() {
        let text = Error::LuaSays(format!("Stopar needs your password\n{}", "x".repeat(5000))).to_string();
        assert!(text.starts_with("a Lua script of the table has failed: ") && text.len() < 300 && !text.contains('\n'));
    }

    #[test]
    fn a_frozen_pointer_that_leads_to_code_writes_nothing() {
        let config = Config { allowed_scripts: None, freeze_interval: Duration::from_millis(5), ..Config::default() };
        let mut session = Session::new(config);
        session.execute(Origin::User, Command::Attach { pid: std::process::id() as i32 }).unwrap();
        let (code, value) = (runnable_memory(), Box::new(std::sync::atomic::AtomicU32::new(7)));
        let value_at = &raw const *value as u64;
        let pointer = Box::new(std::sync::atomic::AtomicU64::new(value_at));
        let address = format!("{:X}", &raw const *pointer as u64);
        let kind = ValueKind::Number(Kind::Bytes4);
        let fields = Fields { description: "x".into(), address, offsets: vec!["0".into()], kind };
        let added = session.execute(Origin::User, Command::AddEntry { parent: None, fields });
        let Ok(Reply::Added(keys)) = added else { panic!("{added:?}") };
        session.execute(Origin::Lua, Command::Freeze { key: keys[0], on: true }).unwrap();
        let order = std::sync::atomic::Ordering::SeqCst;
        let frozen = |held: &dyn Fn() -> bool| {
            (0..400).any(|_| {
                held() || {
                    std::thread::sleep(Duration::from_millis(5));
                    false
                }
            })
        };
        value.store(1, order);
        assert!(frozen(&|| value.load(order) == 7), "it is not frozen");
        pointer.store(code, order);
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: valid memory of this test.
        assert_eq!(unsafe { (code as *const u32).read_volatile() }, 0, "code was overwritten");
        pointer.store(value_at, order);
        value.store(1, order);
        assert!(frozen(&|| value.load(order) == 7), "it has stopped for good");
    }

    #[test]
    fn a_script_allowed_once_asks_again() {
        let file = stopar_testprogs::run::dir().join("once/scripts");
        let config = || Config { allowed_scripts: Some(file.clone()), ..Config::default() };
        let mut session = Session::new(config());
        let add = |text: &str| Command::AddScript { parent: None, description: "x".into(), text: text.into() };
        let Ok(Reply::Added(keys)) = session.execute(Origin::Lua, add("[ENABLE]\n")) else { panic!("not added") };
        let key = keys[0];
        let allow = Command::AllowScript { key, text: "[ENABLE]\n".into(), remember: false };
        session.execute(Origin::User, allow).unwrap();
        // What the user changes in it is also allowed only for now.
        session.execute(Origin::User, Command::SetScript { key, text: "[ENABLE]\nnop\n".into() }).unwrap();
        for text in ["[ENABLE]\n", "[ENABLE]\nnop\n"] {
            assert!(session.allowed.has(text) && !session.allowed.lasts(text));
        }
        session.execute(Origin::User, add("[ENABLE]\nret\n")).unwrap();
        assert!(session.allowed.lasts("[ENABLE]\nret\n"));
    }

    #[test]
    fn only_the_user_sets_the_speed() {
        let mut session = Session::default();
        for command in [Command::SetSpeed { speed: 2. }, Command::StopSpeed] {
            assert_eq!(command.effect(), Effect::Inject);
            assert!(matches!(session.execute(Origin::Lua, command), Err(Error::UserOnly)));
        }
        let refused = session.execute(Origin::User, Command::SetSpeed { speed: 2. });
        assert!(matches!(refused, Err(Error::NotAttached)));
        let Ok(Reply::Speed(info)) = session.execute(Origin::Lua, Command::SpeedInfo) else { panic!("no answer") };
        assert_eq!((info.speed, info.state), (1., SpeedState::Off));
    }

    #[test]
    fn writing_a_script_is_one_edit() {
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        let mut run = |command| session.execute(Origin::User, command).unwrap();
        let add = |text: &str| Command::AddScript { parent: None, description: "x".into(), text: text.into() };
        let Reply::Added(keys) = run(add("a")) else { panic!() };
        let key = keys[0];
        let set = |text: &str| Command::SetScript { key, text: text.into() };
        for text in ["a", "ab", "abc", "abc"] {
            run(set(text));
        }
        run(Command::AddGroup { parent: None, description: "g".into() });
        run(set("abcd"));
        run(set("abcde"));
        let text = |run: &mut dyn FnMut(Command) -> Reply| {
            run(Command::UndoLast);
            match run(Command::TableInfo) {
                Reply::Table(info) if info.entries.is_empty() => String::new(),
                Reply::Table(info) => match run(Command::Script { key }) {
                    Reply::Script(script) => format!("{} {}", info.entries.len(), script.text),
                    _ => panic!(),
                },
                _ => panic!(),
            }
        };
        assert_eq!([(); 4].map(|()| text(&mut run)), ["2 abc", "1 abc", "1 a", ""]);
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
