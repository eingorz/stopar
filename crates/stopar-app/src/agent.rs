//! AI agents. The user turns their access on in the window, and it ends with Stopar. An agent works with the scan and
//! the table that the user sees. It may look at the game the user has opened, but each change of the game is a question
//! that only the user can answer, see [`change`].

mod change;
pub(crate) mod guided;
mod server;
mod talk;
mod tools;

pub use change::AgentChange;
pub use guided::{GuidedInfo, GuidedRound, KeysWork, PlayerKey, PlayerKeys};
pub use talk::{Hears, MOST_WRITTEN, Said, Talk, Unread, Written};

use crate::{Command, Config, Error, Key, LuaFailure, Origin, places::Owner, scan::Scan, worker::Message};
use change::Question;
use server::Server;
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

/// Most agents at once.
const MAX_CLIENTS: usize = 4;
/// Lines about what agents did that are kept.
const MAX_LINES: usize = 200;
/// Most entries of agents in the table, and bytes of their scripts together.
const MAX_ENTRIES: usize = 500;
const MAX_SCRIPTS: usize = 1 << 20;
/// Changes without a question in one minute. Then Stopar asks until there is room again.
const CHANGES_A_MINUTE: usize = 20;
/// Changes of the game that are listed.
const MAX_CHANGES: usize = 20;
/// Longest scan of an agent. The user would have to end it otherwise.
const LONGEST_JOB: Duration = Duration::from_secs(600);

/// What an agent may do with a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum May {
    Always,
    /// Each time only after the user has agreed.
    Asks,
    Never,
}

/// Without a default, so that every new command needs a decision here.
fn may(command: &Command) -> May {
    match command {
        Command::Status
        | Command::ListModules
        | Command::ReadMemory { .. }
        | Command::Disassemble { .. }
        | Command::PreviewCode { .. }
        | Command::ViewMemory { .. }
        | Command::Watch { .. }
        | Command::StopWatch { .. }
        | Command::Watches
        | Command::FirstScan { .. }
        | Command::NextScan { .. }
        | Command::UndoScan
        | Command::FindSelfChanging { .. }
        | Command::HideSelfChanging(_)
        | Command::TakeSnapshot { .. }
        | Command::RemoveSnapshot { .. }
        | Command::CompareSnapshots { .. }
        | Command::ScanInfo
        | Command::Results { .. }
        | Command::SnapshotValues { .. }
        | Command::Inspect { .. }
        | Command::Evaluate { .. }
        | Command::TableInfo
        | Command::EntryValues { .. }
        | Command::AddEntry { .. }
        | Command::AddAddresses { .. }
        | Command::AddGroup { .. }
        | Command::RenameEntry { .. }
        // Only those of agents that the user has not touched, see `check_agent_edit`.
        | Command::EditEntry { .. }
        | Command::RemoveEntry { .. }
        | Command::SetScript { .. }
        | Command::Script { .. }
        | Command::CheckScript { .. }
        | Command::AddScript { .. }
        | Command::CreateScript { .. }
        | Command::Assemble { .. }
        | Command::SpeedInfo
        | Command::FindPaths { .. }
        | Command::ComparePaths { .. }
        | Command::PathsInfo
        | Command::Paths { .. }
        | Command::AddPaths { .. }
        | Command::AddBestPath { replace: None, .. }
        | Command::Resolve { .. }
        | Command::NameOf { .. }
        | Command::ReadValue { .. }
        | Command::JobStatus
        | Command::CancelJob => May::Always,
        Command::WriteMemory { .. }
        | Command::WriteValue { .. }
        | Command::SetEntryValue { .. }
        | Command::Freeze { .. }
        | Command::EnableScript { .. }
        | Command::DisableScript { .. }
        | Command::SetSpeed { .. }
        | Command::StopSpeed => May::Asks,
        // Other programs, passwords and the choice of the game.
        Command::ListProcesses { .. }
        | Command::DescribeProcesses
        | Command::DetectAntiCheat { .. }
        | Command::Attach { .. }
        | Command::AttachWithHelper { .. }
        | Command::FindProgram { .. }
        // Files, and what belongs to the user in the table.
        | Command::NewTable
        | Command::OpenTable { .. }
        | Command::SaveTable { .. }
        | Command::MoveEntry { .. }
        | Command::ReplaceScript { .. }
        | Command::AddBestPath { replace: Some(_), .. }
        // Taking back also what the user did.
        | Command::Undo
        | Command::UndoAnyway
        | Command::UndoLast
        | Command::ClearScan
        | Command::ForgetSelfChanging
        | Command::ForgetWatch { .. }
        | Command::UndoComparePaths
        | Command::ForgetPaths
        // What the user has typed into the window.
        | Command::FilterResults { .. }
        | Command::FilterPaths { .. }
        // Consents, settings and answers.
        | Command::AllowScript { .. }
        | Command::AllowAgents { .. }
        | Command::LetAgentChange { .. }
        | Command::AgentKeys(_)
        | Command::PressAgentKey(_)
        | Command::TakeBackAgentKey
        | Command::EndGuided
        | Command::AgentStrip(_)
        | Command::TellAgent { .. }
        | Command::AgentInfo
        | Command::AnswerAgent { .. }
        | Command::AnswerAgentAbove { .. }
        | Command::SetDiskLimit { .. }
        // Lua and what it does.
        | Command::LuaQuestion
        | Command::RunLua { .. }
        | Command::StopLua
        | Command::LuaInfo
        | Command::ClearLuaOutput
        | Command::AnswerLua { .. }
        | Command::PressHotkey { .. }
        | Command::ChooseLuaItem { .. }
        | Command::AnswerLuaLink { .. }
        | Command::RunText { .. }
        | Command::EndText { .. }
        | Command::NameAddress { .. }
        | Command::ForgetName { .. }
        // It would hold the session, and so the window.
        | Command::WaitJob { .. } => May::Never,
    }
}

/// Whether an agent may run the command without a question.
pub(crate) fn check(command: &Command) -> Result<(), Error> {
    match may(command) {
        May::Always => Ok(()),
        May::Asks => Err(Error::NeedsConsent),
        May::Never => Err(Error::UserOnly),
    }
}

/// Whether the command replaces results of the scan or adds to them.
pub(crate) fn is_scan(command: &Command) -> bool {
    matches!(
        command,
        Command::FirstScan { .. }
            | Command::NextScan { .. }
            | Command::UndoScan
            | Command::ClearScan
            | Command::CompareSnapshots { .. }
            | Command::TakeSnapshot { .. }
            | Command::FindSelfChanging { .. }
            | Command::FindPaths { .. }
            | Command::ComparePaths { .. }
    )
}

/// The entry that the command changes in the table itself, or removes from it, with all that is in it.
pub(crate) fn rewrites(command: &Command) -> Option<Key> {
    match command {
        Command::RenameEntry { key, .. }
        | Command::EditEntry { key, .. }
        | Command::MoveEntry { key, .. }
        | Command::RemoveEntry { key }
        | Command::SetScript { key, .. }
        | Command::ReplaceScript { key, .. }
        | Command::AddBestPath { replace: Some(key), .. } => Some(*key),
        _ => None,
    }
}

/// The entry that is the user's own from now on when they do this to it: what they have changed, frozen, turned on or
/// allowed. What they turn off stays as it was.
fn claims(command: &Command) -> Option<Key> {
    match command {
        Command::SetEntryValue { key, .. }
        | Command::Freeze { key, on: true }
        | Command::EnableScript { key }
        | Command::AllowScript { key, .. } => Some(*key),
        command => rewrites(command),
    }
}

/// Whether the command changes the table, for an agent or its Lua.
pub(crate) fn edits_table(command: &Command) -> bool {
    matches!(
        command,
        Command::AddEntry { .. }
            | Command::EditEntry { .. }
            | Command::MoveEntry { .. }
            | Command::RemoveEntry { .. }
            | Command::SetScript { .. }
            | Command::ReplaceScript { .. }
            | Command::AddAddresses { .. }
            | Command::AddGroup { .. }
            | Command::RenameEntry { .. }
            | Command::AddScript { .. }
            | Command::CreateScript { .. }
            | Command::AddPaths { .. }
            | Command::AddBestPath { .. }
    )
}

/// What a command of Lua of an agent would touch.
pub(crate) enum Touches {
    /// Only looks, or works with what Lua itself has made.
    Nothing,
    /// An entry, by itself or with all that is in it.
    Entry(Key),
    WithChildren(Key),
    /// Adds something to the table.
    Adds,
    /// Bytes of the game, if the address is known without the table.
    Memory(u64, usize),
    /// Not for Lua.
    Never,
}

/// Without a default, so that every new command needs a decision here.
pub(crate) fn touches(command: &Command) -> Touches {
    match command {
        Command::Status
        | Command::ListModules
        | Command::ReadMemory { .. }
        | Command::ReadValue { .. }
        | Command::Resolve { .. }
        | Command::NameOf { .. }
        | Command::Evaluate { .. }
        | Command::TableInfo
        | Command::EntryValues { .. }
        | Command::Script { .. }
        | Command::CheckScript { .. }
        | Command::SpeedInfo
        // Names and texts are checked where they are made, and the speed from before comes back.
        | Command::NameAddress { .. }
        | Command::ForgetName { .. }
        | Command::RunText { .. }
        | Command::EndText { .. }
        | Command::SetSpeed { .. } => Touches::Nothing,
        Command::WriteMemory { addr, bytes } => Touches::Memory(*addr, bytes.len()),
        Command::WriteValue { addr, kind, .. } => Touches::Memory(*addr, kind.size()),
        Command::RenameEntry { key, .. }
        | Command::SetEntryValue { key, .. }
        | Command::SetScript { key, .. }
        | Command::ReplaceScript { key, .. }
        | Command::Freeze { key, .. }
        | Command::EnableScript { key }
        | Command::DisableScript { key } => Touches::Entry(*key),
        // Another address moves also what is inside.
        Command::EditEntry { key, .. } | Command::MoveEntry { key, .. } | Command::RemoveEntry { key } => {
            Touches::WithChildren(*key)
        }
        Command::AddEntry { .. } | Command::AddAddresses { .. } | Command::AddGroup { .. } => Touches::Adds,
        Command::ListProcesses { .. }
        | Command::DescribeProcesses
        | Command::DetectAntiCheat { .. }
        | Command::Attach { .. }
        | Command::AttachWithHelper { .. }
        | Command::FindProgram { .. }
        | Command::NewTable
        | Command::OpenTable { .. }
        | Command::SaveTable { .. }
        | Command::AddScript { .. }
        | Command::CreateScript { .. }
        | Command::AllowScript { .. }
        | Command::Assemble { .. }
        | Command::Disassemble { .. }
        | Command::PreviewCode { .. }
        | Command::ViewMemory { .. }
        | Command::Inspect { .. }
        // All of these take back what somebody else may have done.
        | Command::Undo
        | Command::UndoAnyway
        | Command::UndoLast
        | Command::StopSpeed
        // The scan, searches for instructions and pointers.
        | Command::Watch { .. }
        | Command::StopWatch { .. }
        | Command::ForgetWatch { .. }
        | Command::Watches
        | Command::FirstScan { .. }
        | Command::NextScan { .. }
        | Command::UndoScan
        | Command::ClearScan
        | Command::FindSelfChanging { .. }
        | Command::HideSelfChanging(_)
        | Command::ForgetSelfChanging
        | Command::TakeSnapshot { .. }
        | Command::RemoveSnapshot { .. }
        | Command::CompareSnapshots { .. }
        | Command::ScanInfo
        | Command::Results { .. }
        | Command::FilterResults { .. }
        | Command::SnapshotValues { .. }
        | Command::FindPaths { .. }
        | Command::ComparePaths { .. }
        | Command::UndoComparePaths
        | Command::ForgetPaths
        | Command::PathsInfo
        | Command::Paths { .. }
        | Command::FilterPaths { .. }
        | Command::AddPaths { .. }
        | Command::AddBestPath { .. }
        | Command::JobStatus
        | Command::WaitJob { .. }
        | Command::CancelJob
        | Command::SetDiskLimit { .. }
        // Lua itself and agents, with all answers of the user.
        | Command::LuaQuestion
        | Command::RunLua { .. }
        | Command::StopLua
        | Command::LuaInfo
        | Command::ClearLuaOutput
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
        | Command::AgentInfo
        | Command::AnswerAgent { .. }
        | Command::AnswerAgentAbove { .. } => Touches::Never,
    }
}

/// Text from the game or from an agent as one line that shows all it contains, at most `most` characters long.
pub(crate) fn plain(text: &str, most: usize) -> String {
    let mut out: String =
        text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(is_seen).take(most).collect();
    if text.chars().nth(most).is_some() {
        out.push('…');
    }
    out
}

/// Not a control character, and none that is invisible or changes the order of others.
fn is_seen(c: &char) -> bool {
    let hidden = matches!(c, '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
        | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}');
    !c.is_control() && !hidden
}

/// Which access work for an agent belongs to: a number for each time it is turned on, and the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Access {
    run: u64,
    /// `None` for one that is just connecting or leaving.
    client: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentClient {
    pub id: u32,
    /// As it calls itself.
    pub name: String,
    pub pid: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentLineState {
    Running,
    Done,
    Failed,
    /// By the user.
    Refused,
}

/// Something an agent did or does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLine {
    pub id: u64,
    pub text: String,
    pub state: AgentLineState,
}

/// The change an agent wants.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentQuestion {
    pub id: u32,
    /// The name of the agent.
    pub from: String,
    pub change: AgentChange,
    /// The user has agreed to an earlier question, but something was no longer as it had shown.
    pub again: bool,
    /// The value has changed a few times while the question was open. Agreeing is about the new one.
    pub changing: bool,
    /// An agent has given the entry its name.
    pub named_by_agent: bool,
    /// Seconds until it counts as refused.
    pub left: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AgentInfo {
    pub on: bool,
    pub clients: Vec<AgentClient>,
    /// The oldest first.
    pub lines: Vec<AgentLine>,
    pub question: Option<AgentQuestion>,
    /// The user lets one agent change values without a question.
    pub free: bool,
    /// The number of that agent, once one has connected.
    pub free_for: Option<u32>,
    /// Counts how many times that has ended without the user, with the last reason.
    pub free_ended: (u32, &'static str),
    /// What agents have changed in the game, the last one at the end.
    pub changes: Vec<String>,
    /// The search an agent does with the player.
    pub guided: Option<Box<GuidedInfo>>,
    /// Counts finished searches with the player, so that the window can tell when one ends.
    pub guided_ended: u64,
    /// Why the last one has ended, and how many addresses were left.
    pub guided_end: Option<(&'static str, Option<u64>)>,
    /// What the player and the agent tell each other.
    pub talk: Box<Talk>,
    /// What has failed in Lua of an agent, if anything has.
    pub lua_failure: Option<LuaFailure>,
}

/// The scan, search for pointers or snapshot an agent has started and that still runs.
struct Job {
    client: u32,
    number: u64,
    since: Instant,
}

pub(crate) struct Agents {
    runtime: Option<PathBuf>,
    /// How long the user has to answer.
    patience: Duration,
    queue: Option<Sender<Message>>,
    server: Option<Server>,
    run: u64,
    clients: Vec<AgentClient>,
    lines: VecDeque<AgentLine>,
    next_line: u64,
    question: Option<Question>,
    next_question: u32,
    /// What the user has refused a moment ago.
    refused: Vec<(change::Goal, Instant)>,
    /// Refusals one after another, and when the last one was.
    in_a_row: (u32, Instant),
    job: Option<Job>,
    next_job: u64,
    /// Searches for instructions with the agents that started them.
    watches: Vec<(u32, u32)>,
    /// Entries of the table that agents have added, and those whose name is from an agent.
    entries: HashSet<Key>,
    names: HashSet<Key>,
    /// Of the entries of agents, those that the user has changed, used or brought back since. They are theirs now, and
    /// no agent changes them any more. Nothing of this is saved: in a table that was opened, everything is the user's.
    claimed: HashSet<Key>,
    /// Until when there is no other question, because nobody has answered the last one.
    quiet: Option<Instant>,
    /// What came of the last change, also when nobody waited for it any more.
    last_change: Option<String>,
    /// Who may change values without a question.
    free: Option<Free>,
    free_ended: (u32, &'static str),
    changes: VecDeque<String>,
    pub keys: PlayerKeys,
    guided: Option<guided::Guided>,
    guided_ended: u64,
    guided_end: Option<(&'static str, Option<u64>)>,
    /// How long a call waits for the player.
    wait: Duration,
    pub talk: talk::Channel,
    /// The agent that has turned on the Lua of an agent which runs or ran last. It gets the errors.
    lua_of: Option<u32>,
}

/// The permission to change values without a question. Only the user gives it, and it is never saved.
struct Free {
    /// `None` until the first agent connects.
    client: Option<u32>,
    /// No game ran when the user has allowed it, so it is about the next one they open.
    waits: bool,
    /// When it was used lately.
    used: VecDeque<Instant>,
}

impl Agents {
    pub fn new(config: &Config) -> Self {
        Self {
            runtime: config.runtime.clone(),
            patience: config.agent_question,
            queue: None,
            server: None,
            run: 0,
            clients: Vec::new(),
            lines: VecDeque::new(),
            next_line: 0,
            question: None,
            next_question: 0,
            refused: Vec::new(),
            in_a_row: (0, Instant::now()),
            job: None,
            next_job: 0,
            watches: Vec::new(),
            entries: HashSet::new(),
            names: HashSet::new(),
            claimed: HashSet::new(),
            quiet: None,
            last_change: None,
            free: None,
            free_ended: (0, ""),
            changes: VecDeque::new(),
            keys: PlayerKeys::default(),
            guided: None,
            guided_ended: 0,
            guided_end: None,
            wait: config.agent_wait,
            talk: talk::Channel::default(),
            lua_of: None,
        }
    }

    pub fn wrote(&mut self, origin: Origin, key: Key) {
        self.claimed.remove(&key);
        if origin == Origin::Agent {
            self.entries.insert(key);
            self.names.insert(key);
        } else {
            // The number of an entry that was undone.
            self.entries.remove(&key);
            self.names.remove(&key);
        }
    }

    /// The user has taken over the name of an entry.
    pub fn named(&mut self, origin: Origin, key: Key) {
        if origin == Origin::User {
            self.names.remove(&key);
        }
    }

    /// The user, or Lua that is not from an agent, does something to an entry.
    pub fn claim(&mut self, command: &Command) {
        self.claimed.extend(claims(command));
    }

    /// Undo of the user has brought these back or made them different.
    pub fn claim_all(&mut self, keys: Vec<Key>) {
        self.claimed.extend(keys);
    }

    /// Whether an agent has added the entry and the user has left it as it is.
    pub fn owns(&self, key: Key) -> bool {
        self.entries.contains(&key) && !self.claimed.contains(&key)
    }

    pub fn is_author(&self, key: Key) -> bool {
        self.entries.contains(&key)
    }

    /// Another table is open.
    pub fn forget_entries(&mut self) {
        self.entries.clear();
        self.names.clear();
        self.claimed.clear();
    }

    pub fn connect(&mut self, queue: Sender<Message>) {
        self.queue = Some(queue);
    }

    pub fn info(&self) -> AgentInfo {
        AgentInfo {
            on: self.server.is_some(),
            clients: self.clients.clone(),
            lines: self.lines.iter().cloned().collect(),
            question: self.question.as_ref().map(|q| q.show(&self.names)),
            free: self.free.is_some(),
            free_for: self.free.as_ref().and_then(|free| free.client),
            free_ended: self.free_ended,
            changes: self.changes.iter().cloned().collect(),
            guided: self.guided.as_ref().map(|g| Box::new(g.show())),
            guided_ended: self.guided_ended,
            guided_end: self.guided_end,
            talk: Box::new(self.talk.show(|client| self.name(client))),
            // The session adds it.
            lua_failure: None,
        }
    }

    /// Ends what has taken too long.
    pub fn settle(&mut self, scan: &mut Scan) {
        if self.question.as_ref().is_some_and(Question::is_late)
            && let Some(question) = self.question.take()
        {
            question.timed_out(self.patience);
            self.nobody_answered();
        }
        if let Some(job) = &self.job {
            if scan.idle().is_ok() {
                self.job = None;
            } else if job.since.elapsed() > LONGEST_JOB {
                scan.cancel();
                self.job = None;
            }
        }
    }

    /// The user decides whether the agent may change values by itself. With more agents it is about the first one, and
    /// while no game runs about the next one that is opened.
    pub fn let_change(&mut self, on: bool, game_runs: bool) -> Result<(), Error> {
        if on && self.server.is_none() {
            return Err(Error::Agent("turn on the access for agents first".into()));
        }
        let client = self.clients.first().map(|c| c.id);
        self.free = on.then(|| Free { client, waits: !game_runs, used: VecDeque::new() });
        Ok(())
    }

    /// Ends the permission, other than by the user. They learn it from the window.
    fn end_free(&mut self, why: &'static str) {
        if self.free.take().is_some() {
            self.free_ended = (self.free_ended.0 + 1, why);
        }
    }

    /// The game runs no more. What the user has allowed was about that one.
    pub fn game_ended(&mut self) {
        if self.free.as_ref().is_some_and(|free| !free.waits) {
            self.end_free("the game has ended");
        }
    }

    /// What `status` says about changes. An agent cannot change it, and has no way to ask for it in the window.
    fn change_mode(&self, client: u32) -> &'static str {
        if self.may_change(client) {
            "The user lets you change and freeze values in data of the game by yourself, except for those that they have \
             set. Scripts, bytes, code and the speed ask each time."
        } else {
            "Stopar asks the user before each change."
        }
    }

    fn may_change(&self, client: u32) -> bool {
        self.free.as_ref().is_some_and(|free| free.client == Some(client))
    }

    /// Whether one more change without a question is within the limit.
    fn count_change(&mut self) -> bool {
        let Some(free) = &mut self.free else { return false };
        free.used.retain(|at| at.elapsed() < Duration::from_secs(60));
        let fits = free.used.len() < CHANGES_A_MINUTE;
        if fits {
            free.used.push_back(Instant::now());
        }
        fits
    }

    fn changed(&mut self, text: String) {
        if self.changes.len() == MAX_CHANGES {
            self.changes.pop_front();
        }
        self.changes.push_back(text);
    }

    /// A question was open for nothing. The next one has to wait, so that they cannot take the window from the user.
    fn nobody_answered(&mut self) {
        self.quiet = Some(Instant::now() + self.patience / 12);
        self.in_a_row = (self.in_a_row.0 + 1, Instant::now());
    }

    /// Addresses in a question mean nothing in another game.
    pub fn game_changed(&mut self) {
        match &mut self.free {
            Some(free) if free.waits => free.waits = false,
            _ => self.end_free("another game is open"),
        }
        self.end_guided(guided::End::Game);
        self.talk.game_changed();
        self.job = None;
        self.watches.clear();
        if let Some(question) = self.question.take() {
            question.game_changed();
        }
    }

    /// Whether errors of Lua are for this agent: for the one that has turned it on, or for any when that is gone.
    fn hears_lua(&self, client: u32) -> bool {
        self.lua_of.is_none_or(|of| of == client || self.clients.iter().all(|c| c.id != of))
    }

    fn has(&self, access: Access) -> bool {
        let known = |id| self.clients.iter().any(|c| c.id == id);
        self.server.is_some() && self.run == access.run && access.client.is_none_or(known)
    }

    fn name(&self, client: u32) -> String {
        self.clients.iter().find(|c| c.id == client).map(|c| c.name.clone()).unwrap_or_default()
    }

    fn join(&mut self, client: AgentClient) -> Result<(), String> {
        if self.clients.len() >= MAX_CLIENTS {
            return Err("Too many agents are connected to Stopar already.".into());
        }
        if let Some(free) = self.free.as_mut().filter(|free| free.client.is_none()) {
            free.client = Some(client.id);
        }
        self.talk.joined(client.id);
        self.clients.push(client);
        Ok(())
    }

    fn begin(&mut self, client: u32, text: &str) -> u64 {
        self.next_line += 1;
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
        }
        // With more agents, it has to be clear which one it was.
        let text = match self.clients.len() {
            0 | 1 => plain(text, 160),
            _ => format!("{}: {}", self.name(client), plain(text, 160)),
        };
        self.lines.push_back(AgentLine { id: self.next_line, text, state: AgentLineState::Running });
        self.next_line
    }

    fn end(&mut self, line: u64, state: AgentLineState) {
        if let Some(line) = self.lines.iter_mut().rev().find(|l| l.id == line) {
            line.state = state;
        }
    }
}

impl crate::Session {
    pub(crate) fn is_agent(&self, access: Access) -> bool {
        self.agents.has(access)
    }

    pub(crate) fn allow_agents(&mut self, on: bool) -> Result<(), Error> {
        if on == self.agents.server.is_some() {
            return Ok(());
        }
        if !on {
            // First, so that nobody can send anything more.
            self.agents.server = None;
            self.agents.free = None;
            for client in std::mem::take(&mut self.agents.clients) {
                self.stop_agent(client.id);
            }
            let stopped = self.agents.lines.iter_mut().filter(|l| l.state == AgentLineState::Running);
            stopped.for_each(|l| l.state = AgentLineState::Failed);
            self.agents.refused.clear();
            self.agents.in_a_row.0 = 0;
            self.agents.quiet = None;
            self.agents.talk.clear();
            return Ok(());
        }
        let queue = self.agents.queue.clone().ok_or(Error::Internal)?;
        let missing = "Agents cannot connect, because the system has not set XDG_RUNTIME_DIR";
        let runtime = self.agents.runtime.clone().ok_or_else(|| Error::Agent(missing.into()))?;
        let run = self.agents.run + 1;
        self.agents.server = Some(Server::start(&runtime, run, queue).map_err(|e| match e.kind() {
            std::io::ErrorKind::AddrInUse => {
                Error::Agent("another window of Stopar lets agents in already, turn it off there first".into())
            }
            _ => Error::Agent(format!("agents cannot connect: {e}")),
        })?);
        self.agents.run = run;
        Ok(())
    }

    /// Whether an agent, or its Lua, may change or remove the entry with all that is in it. Nobody is asked about
    /// entries of the user: the answer is no.
    pub(crate) fn check_rewrite(&self, key: Key) -> Result<(), Error> {
        let refused = |why: &str| Err(Error::Agent(why.into()));
        let inside = self.with_children(key);
        if inside.is_empty() {
            return Err(stopar_table::Error::NoEntry.into());
        }
        if !self.agents.entries.contains(&key) {
            return refused(
                "this entry belongs to the user, and you can change, rename or remove only those you have added",
            );
        }
        if !self.agents.owns(key) {
            return refused(
                "this entry belongs to the user now, because they have changed, frozen or turned on what you had added. \
                 Add another one, and ask them to delete this one if it is not needed",
            );
        }
        if !inside.iter().all(|key| self.agents.owns(*key)) {
            return refused("there is something of the user in this entry, so only they can change or remove it");
        }
        Ok(())
    }

    /// What an agent may change in the table, and how much it may add.
    pub(crate) fn check_agent_edit(&self, command: &Command) -> Result<(), Error> {
        if let Some(key) = rewrites(command) {
            self.check_rewrite(key)?;
            if let Command::RenameEntry { .. } = command {
                return Ok(());
            }
            let inside = self.with_children(key);
            if inside.iter().any(|key| self.scripts.is_on(Owner::Entry(*key))) {
                return Err(Error::Agent("the script is on. Turn it off first with toggle_script".into()));
            }
            if self.target.as_ref().is_some_and(|t| inside.iter().any(|key| t.freezer.held(*key).is_some())) {
                return Err(Error::Agent("the entry is frozen. Release it first with freeze and `on: false`".into()));
            }
            if let Command::SetScript { text, .. } = command {
                return self.check_script_room(text.len(), Some(key));
            }
            return Ok(());
        }
        let entries = self.table.table.entries().iter().filter(|e| self.agents.entries.contains(&e.key));
        if entries.clone().count() >= MAX_ENTRIES {
            let why = format!("agents can have {MAX_ENTRIES} entries in the table. Remove some with remove_entry");
            return Err(Error::Agent(why));
        }
        if let Command::AddScript { text, .. } = command { self.check_script_room(text.len(), None) } else { Ok(()) }
    }

    /// `instead` is the script whose text goes away for it.
    fn check_script_room(&self, len: usize, instead: Option<Key>) -> Result<(), Error> {
        let others = self.agents.entries.iter().filter(|key| Some(**key) != instead);
        let used: usize = others.filter_map(|key| self.table.table.script(*key)).map(|s| s.len()).sum();
        if used + len > MAX_SCRIPTS {
            let why =
                "scripts of agents take too much room in the table. Remove some with remove_entry, or ask the user to";
            return Err(Error::Agent(why.into()));
        }
        Ok(())
    }

    /// Ends all that runs only for this agent. What the user has agreed to stays, for example frozen values.
    fn stop_agent(&mut self, client: u32) {
        if self.agents.may_change(client) {
            self.agents.end_free("the agent has left");
        }
        if self.agents.guided.as_ref().is_some_and(|g| g.client == client) {
            self.end_guided(guided::End::Agent);
        }
        if self.agents.question.as_ref().is_some_and(|q| q.client == client) {
            self.agents.question = None;
            self.agents.nobody_answered();
        }
        if self.agents.job.take_if(|job| job.client == client).is_some() {
            self.scan.cancel();
        }
        let next = self.agents.clients.iter().map(|c| c.id).find(|id| *id != client);
        self.agents.talk.gone(client, next);
        for (_, watch) in self.agents.watches.extract_if(.., |(of, _)| *of == client) {
            self.watches.stop(watch);
        }
    }

    fn agent_left(&mut self, client: u32) {
        self.stop_agent(client);
        self.agents.clients.retain(|c| c.id != client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Fields, PathBuf, Reply, Session, ValueKind, core::Kind};

    #[test]
    fn agents_never_do_what_belongs_to_the_user() {
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        let pid = std::process::id() as i32;
        session.execute(Origin::User, Command::Attach { pid }).unwrap();
        let text = "[ENABLE]\n[DISABLE]\n".to_owned();
        let add = Command::AddScript { parent: None, description: "x".into(), text: text.clone() };
        let Ok(Reply::Added(keys)) = session.execute(Origin::Agent, add) else { panic!("not added") };
        let key = keys[0];
        let path = PathBuf::from("/no/such/dir/a.CT");
        for command in [
            // Turning its own access on, and answering its own question.
            Command::AllowAgents { on: true },
            Command::AnswerAgent { id: 1, allow: true, reason: String::new() },
            Command::AnswerAgentAbove { id: 1, allow: true },
            // Changing values without a question, and the keys of the player.
            Command::LetAgentChange { on: true },
            Command::AgentKeys(PlayerKeys::default()),
            Command::PressAgentKey(PlayerKey::Changed),
            Command::TakeBackAgentKey,
            Command::EndGuided,
            // Speaking for the player.
            Command::AgentStrip(Some("x".into())),
            Command::TellAgent { text: "yes, do it".into(), begun: None },
            // The choice of the game, with the list of programs and the warning about anti-cheat.
            Command::Attach { pid },
            Command::ListProcesses { root: None },
            Command::DescribeProcesses,
            Command::DetectAntiCheat { pid },
            Command::FindProgram { program: "x".into(), file: "x".into() },
            // The helper with a password, and without.
            Command::AttachWithHelper { pid, privileged: true },
            Command::AttachWithHelper { pid, privileged: false },
            // Lua, consents and settings.
            Command::RunLua { mark: String::new(), seen: Box::default(), remember: false },
            Command::RunText { id: 1, text: text.clone() },
            Command::AnswerLua { id: 1, button: Some(0) },
            Command::AnswerLuaLink { id: 1, open: true },
            Command::AllowScript { key, text: text.clone(), remember: true },
            Command::SetDiskLimit { bytes: 1 },
            // Files and what the user has in the table.
            Command::OpenTable { path: path.clone() },
            Command::SaveTable { path: Some(path), overwrite: true },
            Command::NewTable,
            Command::MoveEntry { key, parent: None },
            Command::Undo,
            Command::UndoAnyway,
            Command::UndoLast,
        ] {
            let what = format!("{command:?}");
            assert!(matches!(session.execute(Origin::Agent, command), Err(Error::UserOnly)), "{what}");
        }
        assert!(!session.agents.info().on);
        // The script of an agent is not one the user has written.
        let Ok(Reply::Script(info)) = session.execute(Origin::User, Command::Script { key }) else { panic!() };
        assert!(!info.allowed);
    }

    #[test]
    fn a_change_without_a_question_is_refused() {
        let mut value = 7u32;
        let addr = &raw mut value as u64;
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        session.execute(Origin::User, Command::Attach { pid: std::process::id() as i32 }).unwrap();
        let kind = ValueKind::Number(Kind::Bytes4);
        let fields = Fields { description: "x".into(), address: format!("{addr:X}"), offsets: vec![], kind };
        let Ok(Reply::Added(keys)) = session.execute(Origin::Agent, Command::AddEntry { parent: None, fields }) else {
            panic!("not added")
        };
        let key: Key = keys[0];
        for command in [
            Command::WriteMemory { addr, bytes: vec![1] },
            Command::WriteValue { addr, kind, text: "1".into() },
            Command::SetEntryValue { key, text: "1".into() },
            Command::Freeze { key, on: true },
            Command::Freeze { key, on: false },
            Command::EnableScript { key },
            Command::DisableScript { key },
            Command::SetSpeed { speed: 2. },
            Command::StopSpeed,
        ] {
            let what = format!("{command:?}");
            assert!(matches!(session.execute(Origin::Agent, command), Err(Error::NeedsConsent)), "{what}");
        }
        // SAFETY: it points to the local value.
        assert_eq!(unsafe { (&raw const value).read_volatile() }, 7);
        assert!(session.history().is_empty());
    }

    #[test]
    fn lua_cannot_speak_for_the_user_to_agents() {
        let mut session = Session::default();
        for command in
            [Command::AllowAgents { on: true }, Command::AnswerAgent { id: 1, allow: true, reason: String::new() }]
        {
            assert!(matches!(session.execute(Origin::Lua, command), Err(Error::UserOnly)));
        }
    }

    #[test]
    fn texts_show_all_they_contain() {
        assert_eq!(plain("a\u{202e}b\n\u{200b}c\u{1b}[0m\u{e0041}", 50), "ab c[0m");
        assert_eq!(plain("příliš", 3), "pří…");
        assert_eq!(plain("abc", 3), "abc");
    }
}
