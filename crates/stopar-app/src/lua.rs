//! Lua scripts of the open table: what they would do, whether the user has allowed them, and what they have done.
//!
//! Lua itself runs in another process, see `stopar-lua`. A thread of its own, [`host`], talks to that process and
//! asks the session for everything as [`Origin::Lua`](crate::Origin), so the session never waits for a script.

pub(crate) mod host;
pub(crate) mod link;
pub(crate) mod search;

use crate::{Answer, Config, Error, worker::Message};
use host::Request;
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    fmt::Write as _,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::Sender,
    },
    time::Instant,
};
use stopar_asm::Piece;
use stopar_lua::{
    client::Killer,
    names::Ability,
    protocol::Opened,
    source::{self, Uses},
};
use stopar_table::{EntryKind, Key, Table};

pub(crate) const NOT_TOGGLE: &str = "the question before the scripts did not say that they turn entries on and off";
/// Most entries a script can wait for.
pub(crate) const MAX_WATCHED: usize = 1000;
/// Lines of the output that are kept.
const MAX_LINES: usize = 1000;
/// The same for the agent whose Lua it is.
const MAX_FOR_AGENT: usize = 50;
/// Most Lua in one table.
const MAX_LUA: usize = 4 << 20;
/// Most names of scripts in the question.
const MAX_NAMED: usize = 20;
/// Most errors that an agent gets with one answer. The rest are only counted.
const MAX_ERRORS: usize = 5;
/// So many times new errors end the wait of an agent for the player while one script runs. After that, they come only with
/// other answers, so that a script which fails each time in another way does not keep the agent from hearing the player.
const MAX_ALARMS: u32 = 5;
/// Messages for the user that can wait at once.
const MAX_MESSAGES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LuaState {
    #[default]
    Off,
    /// The process starts and turns its sandbox on.
    Starting,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// From `print`.
    Print,
    Error,
    /// What Stopar says about scripts.
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaLine {
    pub kind: LineKind,
    pub text: String,
    /// How many times in a row.
    pub times: usize,
}

/// The number of a question for the user. Each process with Lua counts its calls from one, so a click meant for the
/// question of one run could otherwise answer that of the next.
pub(crate) fn question_id() -> u32 {
    static LAST: AtomicU32 = AtomicU32::new(0);
    LAST.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
}

/// A script waits for an answer from the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaMessage {
    /// Not used again, not even after Lua has been started again.
    pub id: u32,
    /// The call that waits.
    pub(crate) seq: u32,
    pub title: Option<String>,
    pub text: String,
    /// Buttons as Cheat Engine numbers them, `mbYes` is 0.
    pub buttons: Vec<u8>,
    /// The script wants this process to be opened. Only the user can do that.
    pub open: Option<i32>,
}

/// Tells whether one key is held down.
pub trait Keyboard: Send + Sync {
    /// `None` when that cannot be found out here.
    fn is_down(&self, key: u8) -> Option<bool>;
    /// Whether the user is in the window of Stopar and not writing anything there.
    fn is_free_in_stopar(&self) -> bool;
}

#[derive(Clone, Default)]
pub struct SharedKeyboard(pub Option<Arc<dyn Keyboard>>);

impl std::fmt::Debug for SharedKeyboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "keyboard: {}", self.0.is_some())
    }
}

/// A web page a script wants to open. Only one waits at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaLink {
    /// Not used again, like that of [`LuaMessage`].
    pub id: u32,
    pub address: String,
}

/// An item of the script's own menu. Its text is cleaned, but still what the script wants it to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaMenuItem {
    pub id: u32,
    /// The items inside of it follow and are deeper.
    pub depth: u8,
    /// Empty for a line between others.
    pub caption: String,
    /// They choose it in the window of Stopar, unless Stopar uses them itself.
    pub keys: Vec<u8>,
    pub enabled: bool,
    pub checked: bool,
}

/// Keys a script waits for, as Windows numbers them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaKeys {
    pub id: u32,
    pub keys: Vec<u8>,
}

/// What the window shows about running scripts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LuaInfo {
    pub state: LuaState,
    /// The process with Lua.
    pub pid: Option<i32>,
    pub lines: Arc<Vec<LuaLine>>,
    /// The newest comes last.
    pub messages: Vec<LuaMessage>,
    pub keys: Vec<LuaKeys>,
    /// Programs the table is made for, from `getAutoAttachList`.
    pub wanted: Vec<String>,
    pub menu: Vec<LuaMenuItem>,
    pub link: Option<LuaLink>,
    /// Keys that scripts may ask about, because the user has seen them.
    pub seen_keys: Vec<u8>,
    /// Keys they have asked about besides. The next question shows them.
    pub other_keys: Vec<u8>,
    /// It is from an agent: the name of its entry. Nothing of the user runs beside it.
    pub of_agent: Option<String>,
}

/// One script in the question before Lua runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaText {
    /// `None` for the script of the table itself.
    pub entry: Option<Key>,
    pub name: String,
    pub text: String,
    /// An agent has added it.
    pub by_agent: bool,
}

/// What the user has to know before Lua from a table runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LuaQuestion {
    /// Of the exact content of the table.
    pub mark: String,
    pub scripts: Vec<LuaText>,
    pub uses: Uses,
    /// The user has allowed this content before, for good.
    pub remembered: bool,
    /// The game that is open lets all of its memory run, so its values are not apart from its code.
    pub values_run: bool,
}

/// What both the session and the host work with.
#[derive(Default)]
pub(crate) struct Board {
    pub state: LuaState,
    pub pid: Option<i32>,
    lines: VecDeque<LuaLine>,
    shown: Option<Arc<Vec<LuaLine>>>,
    pub messages: Vec<LuaMessage>,
    pub keys: Vec<LuaKeys>,
    pub wanted: Vec<String>,
    /// Entries whose scripts want to know when they are turned on, and off.
    pub watched: HashMap<Key, (bool, bool)>,
    /// Commands for Auto Assembler that scripts have added.
    pub commands: HashSet<String>,
    /// What the user has seen before the scripts have started.
    pub uses: Uses,
    pub menu: Vec<LuaMenuItem>,
    pub link: Option<LuaLink>,
    /// The user did not want to open a page, so this run does not ask again.
    pub no_links: bool,
    /// Keys that were asked about without being in the question. They stay until another table is opened.
    pub other_keys: BTreeSet<u8>,
    /// The name of the entry, while Lua of an agent runs.
    pub of_agent: Option<String>,
    /// What the last Lua of an agent has said, for agents. They never get what Lua of the user says.
    for_agent: Option<(Key, VecDeque<LuaLine>)>,
    /// What has failed in it, which agents and the player get without asking.
    failures: Failures,
}

/// The last error in Lua of an agent, for the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaFailure {
    /// Grows with each error that is not the same as one before.
    pub number: u64,
    /// Words of the script or about it.
    pub text: String,
    pub times: usize,
    /// An agent has got it.
    pub told: bool,
}

/// Errors for the agent that has written the script.
pub(crate) struct NewErrors {
    pub entry: Key,
    /// With how many times each of them has come.
    pub errors: Vec<(String, usize)>,
    /// How many others there were.
    pub more: usize,
}

/// An error in Lua of an agent. The same one counts up and comes only once.
struct Failed {
    /// Without addresses, which may be others each time.
    kind: String,
    text: String,
    times: usize,
    told: bool,
}

#[derive(Default)]
struct Failures {
    all: VecDeque<Failed>,
    /// Errors of other kinds than those in `all`, since the agent was told last.
    more: usize,
    number: u64,
    alarms: u32,
}

/// The text without long numbers, so that the same error at another address is the same one. Numbers of lines stay.
fn kind_of_error(text: &str) -> String {
    let is_part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let word = &rest[..rest.find(|c| !is_part(c)).unwrap_or(rest.len())];
        let hex = word.strip_prefix("0x").unwrap_or(word);
        let is_address =
            hex.len() > 4 && hex.chars().all(|c| c.is_ascii_hexdigit()) && hex.contains(|c: char| c.is_ascii_digit());
        out.push_str(if is_address { "#" } else { word });
        rest = &rest[word.len()..];
        if let Some(c) = rest.chars().next() {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

impl Failures {
    /// Kinds of errors that are told apart. Of more, only the number is known.
    const MAX: usize = 50;

    fn add(&mut self, text: &str) {
        let kind = kind_of_error(text);
        if let Some(known) = self.all.iter_mut().find(|f| f.kind == kind) {
            known.times += 1;
            return;
        }
        if self.all.len() == Self::MAX {
            self.more += 1;
            return;
        }
        self.number += 1;
        self.all.push_back(Failed { kind, text: text.into(), times: 1, told: false });
    }

    fn is_new(&self) -> bool {
        self.all.iter().any(|f| !f.told)
    }

    /// Everything that is new, which the agent has from now on: the errors with how many times they came, and how many
    /// others there were.
    fn take(&mut self) -> (Vec<(String, usize)>, usize) {
        let mut new = Vec::new();
        for failed in self.all.iter_mut().filter(|f| !f.told) {
            failed.told = true;
            new.push((failed.text.clone(), failed.times));
        }
        if new.is_empty() {
            return (new, 0);
        }
        self.alarms += 1;
        let left = new.len().saturating_sub(MAX_ERRORS) + std::mem::take(&mut self.more);
        new.truncate(MAX_ERRORS);
        (new, left)
    }
}

/// Adds a line, or counts it when it is the same as the last one.
fn add_line(lines: &mut VecDeque<LuaLine>, line: LuaLine, most: usize) {
    if let Some(last) = lines.back_mut().filter(|l| l.kind == line.kind && l.text == line.text) {
        last.times += 1;
        return;
    }
    if lines.len() == most {
        lines.pop_front();
    }
    lines.push_back(line);
}

impl Board {
    pub fn say(&mut self, kind: LineKind, text: impl Into<String>) {
        self.shown = None;
        let line = LuaLine { kind, text: text.into(), times: 1 };
        if let Some((_, lines)) = &mut self.for_agent {
            add_line(lines, line.clone(), MAX_FOR_AGENT);
            if kind == LineKind::Error {
                self.failures.add(&line.text);
            }
        }
        add_line(&mut self.lines, line, MAX_LINES);
    }

    /// What Lua from this entry has said since it was turned on, if it was the last one that ran and is from an agent.
    pub fn said_for_agent(&self, entry: Key) -> Option<Vec<LuaLine>> {
        let (_, lines) = self.for_agent.as_ref().filter(|(key, _)| *key == entry)?;
        Some(lines.iter().cloned().collect())
    }

    /// Whether the agent should hear of an error right away, also when it waits for the player.
    pub fn alarms_agent(&self) -> bool {
        self.failures.is_new() && self.failures.alarms < MAX_ALARMS
    }

    /// The entry with the errors that no agent has got yet, and how many more there were.
    pub fn new_errors(&mut self) -> Option<NewErrors> {
        let entry = self.for_agent.as_ref()?.0;
        let (errors, more) = self.failures.take();
        (!errors.is_empty()).then_some(NewErrors { entry, errors, more })
    }

    /// The agent has just got the output, with all errors in it.
    pub fn told(&mut self) {
        let alarms = self.failures.alarms;
        self.failures.take();
        self.failures.alarms = alarms;
    }

    pub fn last_failure(&self) -> Option<LuaFailure> {
        let last = self.failures.all.back()?;
        let (text, times, told) = (last.text.clone(), last.times, last.told);
        Some(LuaFailure { number: self.failures.number, text, times, told })
    }

    /// Whether there was room for the message.
    pub fn ask(&mut self, message: LuaMessage) -> bool {
        let fits = self.messages.len() < MAX_MESSAGES;
        if fits {
            self.messages.push(message);
        }
        fits
    }

    pub fn clear_lines(&mut self) {
        self.lines.clear();
        self.shown = None;
    }

    fn info(&mut self) -> LuaInfo {
        let lines = &self.lines;
        LuaInfo {
            state: self.state,
            pid: self.pid,
            lines: self.shown.get_or_insert_with(|| Arc::new(lines.iter().cloned().collect())).clone(),
            messages: self.messages.clone(),
            keys: self.keys.clone(),
            wanted: self.wanted.clone(),
            menu: self.menu.clone(),
            link: self.link.clone(),
            seen_keys: self.uses.keys.iter().copied().collect(),
            other_keys: self.other_keys.difference(&self.uses.keys).copied().collect(),
            of_agent: self.of_agent.clone(),
        }
    }

    /// Everything that needs a running script.
    fn stopped(&mut self) {
        self.state = LuaState::Off;
        self.pid = None;
        self.messages.clear();
        self.keys.clear();
        self.wanted.clear();
        self.watched.clear();
        self.commands.clear();
        self.menu.clear();
        self.link = None;
        self.no_links = false;
        self.of_agent = None;
    }
}

/// Requests for the host, which waits for them and for the process at once.
pub(crate) struct Inbox {
    /// `None` once the host has ended.
    queue: Mutex<Option<VecDeque<Request>>>,
    wake: OwnedFd,
}

impl Inbox {
    fn new() -> std::io::Result<Self> {
        // SAFETY: a new descriptor that nobody else has.
        let wake = unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            if fd == -1 {
                return Err(std::io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        Ok(Self { queue: Mutex::new(Some(VecDeque::new())), wake })
    }

    pub fn push(&self, request: Request) {
        match &mut *self.queue.lock().unwrap() {
            Some(queue) => queue.push_back(request),
            None => return request.refuse(Error::LuaStopped),
        }
        self.wake();
    }

    fn wake(&self) {
        let one = 1u64.to_ne_bytes();
        // SAFETY: a valid buffer of 8 bytes.
        unsafe { libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), 8) };
    }

    pub fn take(&self) -> VecDeque<Request> {
        let mut number = [0u8; 8];
        // SAFETY: a valid buffer of 8 bytes.
        unsafe { libc::read(self.wake.as_raw_fd(), number.as_mut_ptr().cast(), 8) };
        self.queue.lock().unwrap().as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Refuses what waits and all that would come.
    pub fn close(&self) {
        let left = self.queue.lock().unwrap().take();
        left.into_iter().flatten().for_each(|request| request.refuse(Error::LuaStopped));
    }
}

#[derive(Default)]
struct Ending {
    killer: Option<Killer>,
    stopped: bool,
}

/// Ends the process whenever it is asked to, also before it has started.
#[derive(Clone, Default)]
pub(crate) struct Switch {
    ending: Arc<Mutex<Ending>>,
    /// Searches for the script end as well.
    pub cancel: Arc<AtomicBool>,
}

impl Switch {
    /// Returns whether the process may go on.
    pub fn arm(&self, killer: Killer) -> bool {
        let mut ending = self.ending.lock().unwrap();
        if ending.stopped {
            killer.kill();
        }
        ending.killer = Some(killer);
        !ending.stopped
    }

    fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        let mut ending = self.ending.lock().unwrap();
        ending.stopped = true;
        if let Some(killer) = &ending.killer {
            killer.kill();
        }
    }
}

struct Run {
    id: u64,
    inbox: Arc<Inbox>,
    switch: Switch,
    /// The one script of an agent that it runs for.
    agent: Option<Key>,
}

/// Lua of an agent: its entry and the name of that.
pub(crate) type OfAgent = Option<(Key, String)>;

/// The part of the session about Lua.
#[derive(Default)]
pub(crate) struct Lua {
    program: PathBuf,
    /// To the session itself, for the host. Without it, nothing can run.
    pub link: Option<Sender<Message>>,
    run: Option<Run>,
    last_run: u64,
    board: Arc<Mutex<Board>>,
    /// The user has allowed the scripts of the table for now.
    pub consented: bool,
    /// Texts with Lua that this covers.
    pub covered: HashSet<String>,
    /// Lua has set the speed last, so it does not stay without it.
    pub speed: bool,
    /// The one from before that, which comes back. `None` when time was the real one.
    pub speed_before: Option<f64>,
    /// The entry of an agent whose Lua has just ended, while what it has turned on goes off. Its `[DISABLE]` may do no more
    /// than its Lua.
    pub ending: Option<Key>,
    /// What the user has allowed: the last question, and what they have changed in the scripts themselves since.
    pub shown: Uses,
    /// Names of functions that the scripts of the table defined then.
    pub defined: HashSet<String>,
    /// Scripts of the table at that time.
    pub around: TableScripts,
    /// Scripts whose text Lua has emptied. What is written there next is not trusted like a new script.
    pub emptied: HashSet<Key>,
    opener: PathBuf,
    keyboard: SharedKeyboard,
}

impl Lua {
    pub fn new(config: &Config) -> Self {
        let mut new = Self::default();
        new.program = config.lua.clone();
        new.opener = config.opener.clone();
        new.keyboard = config.keyboard.clone();
        new
    }

    pub fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap()
    }

    pub fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// The entry of an agent whose Lua runs. It runs alone, for as long as that entry is on.
    pub fn of_agent(&self) -> Option<Key> {
        self.run.as_ref().and_then(|run| run.agent)
    }

    pub fn is(&self, run: u64) -> bool {
        self.run.as_ref().is_some_and(|r| r.id == run)
    }

    pub fn info(&self) -> LuaInfo {
        self.board().info()
    }

    /// Lua that seems to run, for tests of what it may do.
    #[cfg(test)]
    pub fn pretend_agent(&mut self, key: Key, uses: Uses) {
        self.pretend(uses);
        self.run.iter_mut().for_each(|run| run.agent = Some(key));
    }

    #[cfg(test)]
    pub fn pretend(&mut self, uses: Uses) {
        self.run = Some(Run { id: 1, inbox: Arc::new(Inbox::new().unwrap()), switch: Switch::default(), agent: None });
        self.board().uses = uses;
    }

    /// Whether the user was told that the scripts can do this. Nothing is allowed while none runs.
    pub fn may(&self, ability: Ability) -> bool {
        self.is_running() && self.board().uses.may(ability)
    }

    /// Another table: nothing of the last one stays, neither its output nor its permission.
    pub fn forget(&mut self) {
        self.board = Arc::default();
        self.consented = false;
        self.covered.clear();
        self.shown = Uses::default();
        self.around = TableScripts::default();
        self.defined.clear();
        self.emptied.clear();
    }

    pub fn push(&self, request: Request) {
        match &self.run {
            Some(run) => run.inbox.push(request),
            None => request.refuse(Error::LuaStopped),
        }
    }

    /// The user has decided about a page.
    pub fn answer_link(&self, id: u32, open: bool) -> Result<(), Error> {
        let link = {
            let mut board = self.board();
            let Some(link) = board.link.take_if(|l| l.id == id) else { return Ok(()) };
            board.no_links |= !open;
            link
        };
        if !open {
            return Ok(());
        }
        let failed =
            |e| Error::Lua(format!("the page cannot be opened, {} does not start: {e}", self.opener.display()));
        link::open(&self.opener, &link.address).map_err(failed)
    }

    /// Starts the process. `table` is the script of the table, if it is to run.
    pub fn start(
        &mut self,
        table: Option<String>,
        forms: Vec<String>,
        opened: Option<Opened>,
        uses: Uses,
        agent: OfAgent,
        answer: Answer,
    ) {
        let started = Inbox::new().map_err(|e| Error::Lua(format!("Lua cannot be started: {e}")));
        let (Ok(inbox), Some(queue)) = (started, self.link.clone()) else { return answer(Err(Error::Internal)) };
        self.last_run += 1;
        let (id, inbox, switch) = (self.last_run, Arc::new(inbox), Switch::default());
        {
            let mut board = self.board();
            board.stopped();
            board.state = LuaState::Starting;
            board.uses = uses;
            board.for_agent = agent.as_ref().map(|(key, _)| (*key, VecDeque::new()));
            // The numbers go on, so that the strip sees that the first error of this run is a new one.
            board.failures = Failures { number: board.failures.number, ..Failures::default() };
            board.of_agent = agent.as_ref().map(|(_, name)| name.clone());
        }
        let agent = agent.map(|(key, _)| key);
        let setup = host::Setup {
            run: id,
            program: self.program.clone(),
            table,
            forms,
            opened,
            inbox: inbox.clone(),
            switch: switch.clone(),
            board: self.board.clone(),
            queue,
            keyboard: self.keyboard.clone(),
            agent,
        };
        self.run = Some(Run { id, inbox, switch, agent });
        host::spawn(setup, answer);
    }

    /// Ends the process at once, whatever it does. Returns whether there was one.
    pub fn end(&mut self) -> bool {
        let Some(run) = self.run.take() else { return false };
        run.switch.stop();
        run.inbox.close();
        self.board().stopped();
        true
    }
}

impl Drop for Lua {
    fn drop(&mut self) {
        self.end();
    }
}

/// All scripts of the table with Lua in them.
pub(crate) fn scripts(table: &Table) -> Vec<LuaText> {
    let own = table.lua().map(|text| LuaText { entry: None, name: "Table script".into(), text, by_agent: false });
    let entries = table.entries().iter().filter(|e| e.kind == EntryKind::Script { lua: true }).filter_map(|e| {
        let text = table.script_of(e)?;
        Some(LuaText { entry: Some(e.key), name: e.description.clone(), text, by_agent: false })
    });
    own.into_iter().chain(entries).collect()
}

/// Whether there is more Lua than Stopar looks through. The largest known table has less than a tenth of it.
pub(crate) fn too_large(scripts: &[LuaText]) -> bool {
    scripts.iter().map(|s| s.text.len()).sum::<usize>() > MAX_LUA
}

/// Lua in a script of Auto Assembler, with the lines it starts on.
fn parts(script: &str) -> Vec<(usize, String)> {
    let mut out: BTreeSet<(usize, String)> = BTreeSet::new();
    for enable in [true, false] {
        for piece in stopar_asm::pieces(script, enable) {
            if let Piece::Block { line, code } | Piece::Call { line, code } = piece {
                out.insert((line, code));
            }
        }
    }
    out.into_iter().collect()
}

/// Names the scripts define themselves. All of them share one Lua.
pub(crate) fn defined(scripts: &[LuaText]) -> HashSet<String> {
    let one = |script: &LuaText| match script.entry {
        None => source::defined(&script.text),
        Some(_) => parts(&script.text).iter().flat_map(|(_, code)| source::defined(code)).collect(),
    };
    scripts.iter().flat_map(one).collect()
}

/// What one script uses.
pub(crate) fn uses_of(script: &LuaText, defined: &HashSet<String>) -> Uses {
    let mut uses = Uses::default();
    match script.entry {
        None => uses.read(&script.text, 1, defined),
        Some(_) => {
            parts(&script.text).iter().for_each(|(line, code)| uses.read(code, *line as u32, defined));
        }
    }
    uses
}

/// Auto Assembler scripts of a table, as far as they matter for what its Lua can do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TableScripts {
    /// There are some, so Lua can turn them on.
    pub any: bool,
    /// Some have memory of their own, so Lua can write to it once they are on.
    pub memory: bool,
}

impl TableScripts {
    pub fn of(table: &Table) -> Self {
        let mut out = Self::default();
        for entry in table.entries().iter().filter(|e| matches!(e.kind, EntryKind::Script { .. })) {
            out.any = true;
            // Also in a comment or in a part that Lua makes: rather one warning too many.
            let text = table.script_of(entry).unwrap_or_default().to_ascii_lowercase();
            out.memory |= text.contains("alloc") || stopar_table::contains_lua(&text);
        }
        out
    }
}

/// What all of them can do together.
pub(crate) fn uses(scripts: &[LuaText], table: TableScripts) -> Uses {
    uses_among(scripts, &defined(scripts), table)
}

/// The same when it is known already what all scripts of the table define.
pub(crate) fn uses_among(scripts: &[LuaText], defined: &HashSet<String>, table: TableScripts) -> Uses {
    let mut all = Uses::default();
    let mut unnamed = 0;
    for script in scripts {
        all.merge(uses_of(script, defined));
        // The rest of such an entry is Auto Assembler, and Lua can write any part of it.
        if script.entry.is_some() {
            let code = all.abilities.entry(Ability::Code).or_default();
            if code.len() < MAX_NAMED { code.push(format!("“{}”", script.name)) } else { unnamed += 1 }
        }
    }
    if unnamed > 0 {
        all.abilities.entry(Ability::Code).or_default().push(format!("{unnamed} more scripts"));
    }
    // Turning a script on adds its code, and writing to its memory can change it.
    for (possible, through) in
        [(table.any, Ability::Toggle), (table.memory, Ability::Write), (table.memory, Ability::Toggle)]
    {
        if possible && let Some(names) = all.abilities.get(&through).cloned() {
            let code = all.abilities.entry(Ability::Code).or_default();
            names.into_iter().for_each(|name| {
                if !code.contains(&name) {
                    code.push(name);
                }
            });
        }
    }
    all
}

/// Adds what other scripts use.
pub(crate) fn extend(uses: &mut Uses, more: Uses) {
    let missing = std::mem::take(&mut uses.missing);
    uses.merge(more);
    uses.missing = missing;
}

/// Why an entry with Lua cannot be used: the first function that does not exist here.
pub(crate) fn reason(script: &LuaText, defined: &HashSet<String>) -> Option<String> {
    let uses = uses_of(script, defined);
    uses.missing.first().map(|(name, ..)| format!("Needs {name}, not supported"))
}

/// The functions an entry with Lua needs and that do not exist here, where its text names them.
pub(crate) fn missing(text: &str) -> Vec<stopar_asm::Problem> {
    let script = LuaText { entry: Some(Key::from_number(0)), name: String::new(), text: text.into(), by_agent: true };
    let uses = uses_of(&script, &defined(std::slice::from_ref(&script)));
    let problem = |(name, why, line): &(String, stopar_lua::names::Missing, u32)| stopar_asm::Problem {
        line: *line as usize,
        text: format!("{name}: {}", why.why()),
    };
    uses.missing.iter().map(problem).collect()
}

/// A list of problems as one line for scripts, which get only a text.
pub(crate) fn one_line(e: &Error) -> String {
    let mut out = String::new();
    let _ = write!(out, "{e}");
    out
}

/// Keeps Lua from taking all of the time of the session and of the processor.
pub(crate) struct Pace {
    debt: std::time::Duration,
    since: Instant,
    messages: u32,
}

impl Default for Pace {
    fn default() -> Self {
        Self { debt: Default::default(), since: Instant::now(), messages: 0 }
    }
}

impl Pace {
    const STEP: std::time::Duration = std::time::Duration::from_millis(4);
    /// Messages in a tenth of a second.
    const MANY: u32 = 2000;

    /// The session has worked for Lua this long, so it is free for the window for as long.
    pub fn worked(&mut self, time: std::time::Duration) {
        self.owes(time, |pause| {
            let begin = Instant::now();
            std::thread::sleep(pause);
            begin.elapsed()
        });
    }

    /// `sleep` returns how long it really was.
    fn owes(&mut self, time: std::time::Duration, sleep: impl FnOnce(std::time::Duration) -> std::time::Duration) {
        self.debt += time;
        if self.debt >= Self::STEP {
            // A long command is paid for in parts, so that a request of the user does not wait for all of it.
            let slept = sleep(self.debt.min(Self::STEP * 10));
            self.debt = self.debt.saturating_sub(slept);
        }
    }

    pub fn message(&mut self) {
        const SPAN: std::time::Duration = std::time::Duration::from_millis(100);
        self.messages += 1;
        if self.messages >= Self::MANY {
            std::thread::sleep(SPAN.saturating_sub(self.since.elapsed()));
        }
        if self.since.elapsed() >= SPAN {
            (self.since, self.messages) = (Instant::now(), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: TableScripts = TableScripts { any: false, memory: false };

    fn script(entry: bool, text: &str) -> LuaText {
        let key = entry.then(|| Key::from_number(1));
        LuaText { entry: key, name: "Menu".into(), text: text.into(), by_agent: false }
    }

    #[test]
    fn the_question_shows_all_that_can_happen() {
        let own = script(false, "list = getAddressList() function go() list[0].Active = true end");
        let plain = uses(std::slice::from_ref(&own), NONE);
        assert!(plain.may(Ability::Toggle) && !plain.may(Ability::Code));
        // With scripts in the table, turning an entry on can add code.
        let any = TableScripts { any: true, memory: false };
        assert_eq!(uses(std::slice::from_ref(&own), any).abilities[&Ability::Code], ["Active"]);
        let entry = script(true, "[ENABLE]\n{$lua}\ngo() writeFloat(1, 2)\n{$asm}\n// speedhack_setSpeed\n[DISABLE]\n");
        let all = uses(&[own, entry], NONE);
        assert_eq!(all.abilities[&Ability::Code], ["“Menu”"]);
        assert!(all.may(Ability::Write) && !all.may(Ability::Speed) && all.missing.is_empty());
    }

    #[test]
    fn writing_to_memory_of_a_script_is_shown_as_code() {
        let own = script(false, "writeInteger('flags', 1)");
        let table = |text: &str| {
            let mut table = Table::default();
            table.add_script(None, "Flag", text).unwrap();
            TableScripts::of(&table)
        };
        let with_memory = table("[ENABLE]\nAlloc(flags,64)\nregistersymbol(flags)\n[DISABLE]\n");
        let all = uses(std::slice::from_ref(&own), with_memory);
        assert_eq!(all.abilities[&Ability::Code], ["writeInteger"]);
        // Without such a script in the table, it can only change values.
        assert!(!uses(std::slice::from_ref(&own), table("[ENABLE]\n[DISABLE]\n")).may(Ability::Code));
        assert!(!uses(&[own], TableScripts::of(&Table::default())).may(Ability::Code));
    }

    #[test]
    fn an_entry_says_what_it_needs() {
        let entry = script(true, "[ENABLE]\n{$lua}\nlocal m = createForm(x)\n{$asm}\n[DISABLE]\n");
        assert_eq!(reason(&entry, &HashSet::new()).as_deref(), Some("Needs createForm, not supported"));
        let own = script(false, "function createForm() end");
        assert_eq!(reason(&entry, &defined(&[own])), None);
    }

    #[test]
    fn long_commands_are_paid_for() {
        let ms = std::time::Duration::from_millis;
        let mut pace = Pace::default();
        let mut pauses = Vec::new();
        // Each of the next, short commands pays a part of the long one.
        for time in [120, 0, 0, 0, 1, 1] {
            pace.owes(ms(time), |pause| {
                pauses.push(pause);
                pause
            });
        }
        assert_eq!((pauses, pace.debt), (vec![ms(40); 3], ms(2)));
        // One that has lasted longer than it should pays more.
        pace.owes(ms(100), |_| ms(500));
        assert_eq!(pace.debt, ms(0));
    }

    /// The shortest of three attempts, because other programs can only make it longer.
    fn shortest(run: impl Fn()) -> f64 {
        let one = |_| {
            let begin = Instant::now();
            run();
            begin.elapsed().as_secs_f64()
        };
        (0..3).map(one).fold(f64::MAX, f64::min)
    }

    #[test]
    fn work_before_the_question_grows_with_the_table() {
        let time = |entries: usize| {
            // Different names of functions that do not exist, and different blocks.
            let text = |i: usize| {
                format!(
                    "[ENABLE]\n{{$lua}}\nmono_{i}() x.vAlUe = isKeyPressed({i}) local a{i} = 1\n{{$asm}}\n[DISABLE]\n"
                )
            };
            let entry = |i| {
                let script = text(i);
                format!(
                    "<CheatEntry><ID>{i}</ID><Description>\"{i}\"</Description><VariableType>Auto Assembler Script</VariableType><AssemblerScript>{script}</AssemblerScript></CheatEntry>"
                )
            };
            let all: String = (0..entries).map(entry).collect();
            let table =
                Table::parse(format!("<CheatTable><CheatEntries>{all}</CheatEntries></CheatTable>").into_bytes())
                    .unwrap();
            shortest(|| {
                let scripts = scripts(&table);
                let found = uses(&scripts, TableScripts::of(&table));
                assert!(
                    scripts.len() == entries
                        && found.missing.len() <= 200
                        && found.abilities[&Ability::Code].len() <= 30
                );
            })
        };
        time(500);
        let (small, large) = (time(1_500), time(12_000));
        assert!(large < small * 24. + 0.05, "{small} s and {large} s for eight times more");
    }

    #[test]
    fn one_long_line_is_read_in_one_pass() {
        let time = |part: &str, size: usize| {
            let own = script(false, &part.repeat(size / part.len()));
            shortest(|| drop(uses(std::slice::from_ref(&own), NONE)))
        };
        for part in ["local a ", "local readInteger = 1 ", "local a, b, c = ", "f(x) "] {
            let (small, large) = (time(part, MAX_LUA / 16), time(part, MAX_LUA));
            assert!(large < small * 48. + 0.5, "{part}: {small} s and {large} s for sixteen times more");
        }
    }

    #[test]
    fn too_much_lua_is_refused() {
        let one = script(false, &"x = 1 ".repeat(1 << 20));
        assert!(too_large(std::slice::from_ref(&one)));
        assert!(!too_large(&[script(false, "x = 1")]));
    }

    #[test]
    fn errors_come_to_the_agent_once() {
        let mut board = Board { for_agent: Some((Key::from_number(3), VecDeque::new())), ..Board::default() };
        assert!(!board.alarms_agent() && board.new_errors().is_none() && board.last_failure().is_none());
        board.say(LineKind::Print, "fine");
        assert!(!board.alarms_agent());
        // A timer fails each second, each time at another address.
        for i in 0..14 {
            board.say(LineKind::Error, format!("Key:5: 1EB46F{i:02X}: there is code"));
        }
        assert!(board.alarms_agent());
        assert_eq!(board.last_failure().unwrap().times, 14);
        let new = board.new_errors().unwrap();
        assert_eq!((new.entry.number(), new.errors.len(), new.errors[0].1, new.more), (3, 1, 14, 0));
        board.say(LineKind::Error, "Key:5: 1EB47000: there is code");
        assert!(!board.alarms_agent() && board.new_errors().is_none(), "the same once more");
        let last = board.last_failure().unwrap();
        assert!(last.told && last.times == 15 && last.number == 1);
        // Another line is another error, and so is the same text in another run.
        board.say(LineKind::Error, "Key:6: 1EB47000: there is code");
        assert!(board.alarms_agent() && !board.last_failure().unwrap().told);
        // The output itself has them too.
        board.told();
        assert!(!board.alarms_agent() && board.last_failure().unwrap().told);
        // One that is always another: the agent is left alone after a while, and never gets all of it.
        let mut alarms = 0;
        for i in 0..1000 {
            board.say(LineKind::Error, format!("attempt {i}"));
            if board.alarms_agent() {
                alarms += 1;
                assert!(board.new_errors().unwrap().errors.len() <= MAX_ERRORS);
            }
        }
        assert!(alarms <= MAX_ALARMS, "{alarms}");
        let new = board.new_errors().unwrap();
        assert!(new.errors.len() == MAX_ERRORS && new.more > 900, "{}", new.more);
        // Lua of the user says nothing to agents.
        let mut of_user = Board::default();
        of_user.say(LineKind::Error, "mine");
        assert!(!of_user.alarms_agent() && of_user.new_errors().is_none() && of_user.last_failure().is_none());
    }

    #[test]
    fn output_has_a_limit() {
        let mut board = Board::default();
        (0..5000).for_each(|i| board.say(LineKind::Print, i.to_string()));
        (0..5000).for_each(|_| board.say(LineKind::Print, "again"));
        let lines = board.info().lines;
        assert_eq!((lines.len(), lines.last().unwrap().times), (MAX_LINES, 5000));
        let message = LuaMessage { id: 0, seq: 0, title: None, text: String::new(), buttons: vec![], open: None };
        assert_eq!((0..20).filter(|_| board.ask(message.clone())).count(), MAX_MESSAGES);
    }
}
