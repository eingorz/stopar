//! The thread that talks to the process with Lua. It checks each call against what the user was told, turns it into
//! commands of the session, and puts scripts of Auto Assembler together with what their Lua returns.

use super::{
    Board, Inbox, LineKind, LuaKeys, LuaLink, LuaMenuItem, LuaMessage, Pace, SharedKeyboard, Switch, link, one_line,
    question_id,
};
use crate::{Answer, Command, Error, Live, Origin, Reply, Session, places::Closed, worker::Message};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    os::fd::AsRawFd,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};
use stopar_asm::{Expanded, Piece, Problem};
use stopar_core::Kind;
use stopar_lua::{
    client::Process,
    keys,
    names::Ability,
    protocol::{
        self as lua, Activation, At, Call, Change, EntryInfo, Extent, Failure, FromLua, Opened, Program, ToLua,
    },
};
use stopar_table::{Entry, EntryKind, Fields, Key, ValueKind};

/// How long the user waits for a script that computes before an entry is turned on.
const BUSY: Duration = Duration::from_secs(10);
/// The same before one is turned off, which then goes on without it.
const BUSY_OFF: Duration = Duration::from_secs(2);
/// How long the user has to open the game a script asked for.
const OPEN: Duration = Duration::from_secs(120);
/// Most commands a script may add, and most programs it may ask for.
const MAX_ADDED: usize = 100;
/// Types of entries as Cheat Engine numbers them.
const SCRIPT: u8 = 11;
const GROUP: u8 = 255;

/// Something the host is asked for.
pub(crate) enum Request {
    /// The user turns an entry on or off, and Lua has a part in it.
    Toggle {
        key: Key,
        on: bool,
        answer: Answer,
        since: Instant,
        /// The text of an agent that the user has agreed to just now, for this one time.
        seen: Option<String>,
    },
    /// The user has answered a message; `None` when they have only closed it.
    Answered {
        id: u32,
        button: Option<u8>,
    },
    Hotkey {
        id: u32,
    },
    /// The user has chosen an item of the script's menu.
    MenuItem {
        id: u32,
    },
    Opened(Option<Opened>),
}

impl Request {
    pub fn refuse(self, e: Error) {
        if let Request::Toggle { answer, .. } = self {
            answer(Err(e));
        }
    }
}

pub(crate) struct Setup {
    pub run: u64,
    pub program: PathBuf,
    pub table: Option<String>,
    pub forms: Vec<String>,
    pub opened: Option<Opened>,
    pub inbox: Arc<Inbox>,
    pub switch: Switch,
    pub board: Arc<Mutex<Board>>,
    pub queue: Sender<Message>,
    pub keyboard: SharedKeyboard,
    /// The entry of an agent it runs for.
    pub agent: Option<Key>,
}

pub(crate) fn spawn(setup: Setup, answer: Answer) {
    // The process ends with this thread, so nothing is left behind whatever happens to it.
    let answer = Arc::new(Mutex::new(Some(answer)));
    let given = answer.clone();
    let run = move || {
        let (run, queue, inbox) = (setup.run, setup.queue.clone(), setup.inbox.clone());
        let why = Host::run(setup, |result| {
            if let Some(answer) = given.lock().unwrap().take() {
                answer(result);
            }
        });
        inbox.close();
        let _ = queue.send(Message::LuaEnded(run, why));
    };
    if thread::Builder::new().name("lua".into()).spawn(run).is_err()
        && let Some(answer) = answer.lock().unwrap().take()
    {
        answer(Err(Error::Internal));
    }
}

/// Why the host ends. `None` when the user has stopped it, who knows.
type End = Option<String>;
type Outcome = Result<lua::Value, Failure>;

struct Host {
    run: u64,
    lua: Process,
    inbox: Arc<Inbox>,
    board: Arc<Mutex<Board>>,
    queue: Sender<Message>,
    next: u32,
    /// What waits until nothing runs.
    later: VecDeque<Request>,
    /// Results that came while something else was waited for.
    finished: HashMap<u32, Outcome>,
    /// Scripts that Lua has turned on by `autoAssemble`.
    texts: u32,
    /// A script wants a game: the call that waits, the process, and since when.
    opening: Option<(u32, i32, Instant)>,
    pace: Pace,
    keyboard: SharedKeyboard,
    cancel: Arc<AtomicBool>,
    /// Entries whose Lua runs now, one for each script within another.
    running: Vec<Option<u32>>,
    /// While the user turns an entry off: when to go on without the script.
    give_up: Option<Instant>,
    /// Results nobody waits for any more.
    abandoned: HashSet<u32>,
    /// The entry of an agent that this runs for, and whether that one has turned itself off.
    agent: Option<Key>,
    over: bool,
}

/// For scripts, a failure is a text.
fn failure(e: &Error) -> Failure {
    match e {
        Error::UserOnly => Failure::new(format!("{}, {ONLY_ASSEMBLY}", Closed::Runs.text())),
        e => Failure::new(one_line(e)),
    }
}

const NO_ANSWER: &str = "the script was busy, so this went on without it";
const PROTOCOL: &str = "Lua was ended, because it does not follow the protocol";
const ONLY_ASSEMBLY: &str =
    "and a script may only change that with autoAssemble, or inside of what alloc of a script that is on has given";

impl Host {
    fn run(setup: Setup, answer: impl FnOnce(Result<Reply, Error>)) -> End {
        let lua = match Process::start(&setup.program) {
            Ok(lua) => lua,
            Err(e) => {
                for request in setup.inbox.take() {
                    request.refuse(Error::Lua(e.to_string()));
                }
                answer(Err(Error::Lua(e.to_string())));
                return Some(e.to_string());
            }
        };
        if !setup.switch.arm(lua.killer()) {
            answer(Err(Error::LuaStopped));
            return None;
        }
        let mut host = Self {
            run: setup.run,
            lua,
            inbox: setup.inbox,
            board: setup.board,
            queue: setup.queue,
            next: 0,
            later: VecDeque::new(),
            finished: HashMap::new(),
            texts: 0,
            opening: None,
            pace: Pace::default(),
            keyboard: setup.keyboard,
            running: Vec::new(),
            give_up: None,
            abandoned: HashSet::new(),
            agent: setup.agent,
            over: false,
            cancel: setup.switch.cancel.clone(),
        };
        let started = host.lua.send(&ToLua::Start { forms: setup.forms, opened: setup.opened });
        let pid = host.lua.killer().pid();
        {
            let mut board = host.board();
            (board.state, board.pid) = (super::LuaState::Running, Some(pid));
        }
        answer(Ok(Reply::Done));
        let end = started.map_err(|e| Some(e.to_string())).and_then(|()| host.work(setup.table));
        for request in host.later.drain(..) {
            request.refuse(Error::LuaStopped);
        }
        end.err().flatten()
    }

    fn work(&mut self, table: Option<String>) -> Result<(), End> {
        if let Some(text) = table {
            let what = Activation::Chunk { name: "Table script".into(), line: 1, text, check: None, entry: None };
            if let Err(why) = self.activate(None, what)? {
                self.say(LineKind::Error, why.to_string());
            }
        }
        loop {
            match self.later.pop_front() {
                Some(Request::Toggle { key, on, answer, seen, .. }) => {
                    self.give_up = (!on).then(|| Instant::now() + BUSY_OFF);
                    let result = match self.toggle(None, Origin::User, key, on, seen) {
                        Ok(result) => result,
                        Err(end) => {
                            let why = end.clone().map_or(Error::LuaStopped, Error::Lua);
                            answer(Err(why));
                            return Err(end);
                        }
                    };
                    self.give_up = None;
                    // Lua of an agent is there for this one entry, so nothing of it stays without that.
                    let ends = self.agent == Some(key) && (!on || result.is_err());
                    let stopped = if ends { self.with(Session::stop_lua).err() } else { None };
                    answer(result);
                    if ends {
                        return Err(stopped.flatten());
                    }
                }
                Some(_) => {}
                None => self.step()?,
            }
            if self.over {
                self.with(Session::stop_lua)?;
                return Err(None);
            }
        }
    }

    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap()
    }

    fn say(&self, kind: LineKind, text: impl Into<String>) {
        self.board().say(kind, text);
    }

    fn send(&mut self, message: &ToLua) -> Result<(), End> {
        self.lua.send(message).map_err(|e| Some(e.to_string()))
    }

    /// Runs something on the thread of the session, if this script is still the one that runs there.
    fn with<T: Send + 'static>(&mut self, run: impl FnOnce(&mut Session) -> T + Send + 'static) -> Result<T, End> {
        let (sender, receiver) = channel();
        let start = Instant::now();
        let sent = self.queue.send(Message::Lua(self.run, Box::new(move |session| drop(sender.send(run(session))))));
        let result = sent.ok().and_then(|()| receiver.recv().ok()).ok_or(None);
        self.pace.worked(start.elapsed());
        result
    }

    fn command(&mut self, origin: Origin, command: Command) -> Result<Result<Reply, Error>, End> {
        self.with(move |session| session.execute(origin, command))
    }

    /// Runs something long on a thread of its own. Meanwhile the user can turn entries off, and nothing waits for the
    /// search when they do. `cancel` belongs to this work alone.
    fn aside<T: Send + 'static>(
        &mut self,
        cancel: Arc<AtomicBool>,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, End> {
        const LOOK: Duration = Duration::from_millis(20);
        let (sender, receiver) = channel();
        let spawned = thread::Builder::new().name("lua-search".into()).spawn(move || drop(sender.send(work())));
        spawned.map_err(|e| Some(format!("a thread cannot be started: {e}")))?;
        loop {
            match receiver.recv_timeout(LOOK) {
                Ok(result) => return Ok(result),
                Err(RecvTimeoutError::Disconnected) => return Err(Some(Error::Internal.to_string())),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.cancel.load(Ordering::Relaxed) || self.has_given_up() {
                cancel.store(true, Ordering::Relaxed);
                continue;
            }
            for request in self.inbox.take() {
                self.request(request)?;
            }
            self.expire()?;
        }
    }

    /// Runs Lua and waits for its end. Calls that come meanwhile are answered.
    fn activate(&mut self, within: Option<u32>, what: Activation) -> Result<Outcome, End> {
        // The process refuses this itself. One that does not is not what it should be, and it must not fill our stack.
        if self.running.len() > lua::MAX_DEPTH {
            return Err(Some(PROTOCOL.into()));
        }
        if self.has_given_up() {
            return Ok(Err(Failure::new(NO_ANSWER)));
        }
        self.running.push(if let Activation::Chunk { entry, .. } = &what { *entry } else { None });
        self.next += 1;
        let id = self.next;
        self.send(&ToLua::Run { id, within, what })?;
        let result = loop {
            if let Some(result) = self.finished.remove(&id) {
                break result;
            }
            if self.has_given_up() {
                self.abandoned.insert(id);
                break Err(Failure::new(NO_ANSWER));
            }
            self.step()?;
        };
        self.running.pop();
        Ok(result)
    }

    fn has_given_up(&self) -> bool {
        self.give_up.is_some_and(|at| at <= Instant::now())
    }

    /// Handles what comes first: a request of Stopar or a message from Lua.
    fn step(&mut self) -> Result<(), End> {
        let mut poll = [self.lua.fd(), self.inbox.wake.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let waits = !self.later.is_empty() || self.opening.is_some() || self.give_up.is_some();
        // SAFETY: a valid array of two.
        unsafe { libc::poll(poll.as_mut_ptr(), 2, if waits { 100 } else { -1 }) };
        if poll[1].revents != 0 {
            for request in self.inbox.take() {
                self.request(request)?;
            }
        }
        if waits {
            self.expire()?;
        }
        if poll[0].revents != 0 {
            let message = self.lua.receive().map_err(|e| Some(e.to_string()))?;
            self.message(message)?;
        }
        Ok(())
    }

    fn request(&mut self, request: Request) -> Result<(), End> {
        match request {
            request @ Request::Toggle { .. } => self.later.push_back(request),
            Request::Answered { id, button } => {
                let found = {
                    let mut board = self.board();
                    let at = board.messages.iter().position(|m| m.id == id);
                    at.map(|at| board.messages.remove(at))
                };
                let Some(message) = found else { return Ok(()) };
                match message.open {
                    // Now it is up to the window, which opens the game as if the user had chosen it.
                    Some(pid) if button == Some(0) => self.opening = Some((message.seq, pid, Instant::now())),
                    Some(_) => {
                        self.reply(message.seq, Err(Failure::new("you have not allowed to open this game")))?;
                    }
                    None => {
                        let pressed = button.filter(|b| message.buttons.contains(b));
                        self.reply(
                            message.seq,
                            Ok(pressed.map_or(lua::Reply::Nothing, |b| lua::Reply::Number(b.into()))),
                        )?;
                    }
                }
            }
            Request::Hotkey { id } => {
                if self.board().keys.iter().any(|k| k.id == id) {
                    self.send(&ToLua::Hotkey { id })?;
                }
            }
            Request::MenuItem { id } => {
                if self.board().menu.iter().any(|i| i.id == id && i.enabled && !i.caption.is_empty()) {
                    self.send(&ToLua::MenuItem { id })?;
                }
            }
            Request::Opened(opened) => {
                let pid = opened.as_ref().map(|o| o.pid);
                self.send(&ToLua::Opened(opened))?;
                if let Some((seq, ..)) = self.opening.take_if(|(_, wanted, _)| Some(*wanted) == pid) {
                    self.reply(seq, Ok(lua::Reply::Nothing))?;
                }
            }
        }
        Ok(())
    }

    /// Gives up on what has waited for too long.
    fn expire(&mut self) -> Result<(), End> {
        if let Some((seq, ..)) = self.opening.take_if(|(.., since)| since.elapsed() > OPEN) {
            self.reply(seq, Err(Failure::new("the game was not opened")))?;
        }
        // Turning something off does not wait for long, it also works without Lua.
        let limit = |on: bool| if on { BUSY } else { BUSY_OFF };
        while let Some(at) = self
            .later
            .iter()
            .position(|r| matches!(r, Request::Toggle { on, since, .. } if since.elapsed() > limit(*on)))
        {
            match self.later.remove(at) {
                Some(Request::Toggle { key, on: false, answer, .. }) => {
                    let result = self.with(move |session| session.turn_off_without_lua(key))?;
                    self.say(LineKind::Note, "A script was busy, so an entry was turned off without asking it.");
                    answer(result);
                }
                Some(request) => request.refuse(Error::LuaBusy),
                None => {}
            }
        }
        Ok(())
    }

    fn reply(&mut self, seq: u32, result: Result<lua::Reply, Failure>) -> Result<(), End> {
        self.send(&ToLua::Reply { seq, result })
    }

    fn message(&mut self, message: FromLua) -> Result<(), End> {
        self.pace.message();
        match message {
            FromLua::Print { text } => {
                let text: String = text.text().chars().take(lua::MAX_PRINT).collect();
                self.say(LineKind::Print, text);
            }
            FromLua::Problem(why) => self.say(LineKind::Error, cut(why.to_string())),
            FromLua::Finished { id, result } => {
                if id > self.next || self.finished.len() > lua::MAX_DEPTH {
                    return Err(Some(PROTOCOL.into()));
                }
                if self.abandoned.remove(&id) {
                    return Ok(());
                }
                self.finished.insert(id, result.map_err(|e| Failure { text: cut(e.text), ..e }));
            }
            FromLua::Call { seq, call } => {
                if call.check().is_err() {
                    return Err(Some(PROTOCOL.into()));
                }
                if let Some(result) = self.call(seq, call)? {
                    self.reply(seq, result)?;
                }
            }
            FromLua::Ready | FromLua::Refused { .. } => {
                return Err(Some(PROTOCOL.into()));
            }
        }
        Ok(())
    }

    /// Answers a call. `None` when the answer comes later.
    fn call(&mut self, seq: u32, call: Call) -> Result<Option<Result<lua::Reply, Failure>>, End> {
        use lua::Reply as R;
        if let Some(ability) = needed(&call)
            && !self.board().uses.may(ability)
        {
            return Ok(Some(Err(Failure::new(not_shown(ability)))));
        }
        let reply = match call {
            Call::Read { at, extent } => self.read(at, extent)?,
            Call::Write { at, bytes } => match self.address(at)? {
                Ok(addr) => {
                    let len = bytes.0.len();
                    match self.command(Origin::Lua, Command::WriteMemory { addr, bytes: bytes.0 })? {
                        Ok(_) => Ok(R::Bool(true)),
                        Err(Error::UserOnly) => {
                            let why = self.with(move |session| session.closed_to_lua(addr, len))?;
                            let why = why.unwrap_or(Closed::Runs).text();
                            Err(Failure::new(format!("{addr:X}: {why}, {ONLY_ASSEMBLY}")))
                        }
                        Err(_) => Ok(R::Bool(false)),
                    }
                }
                Err(why) => Ok(why),
            },
            Call::Resolve { text } => Ok(self.address(At::Text(text))?.map_or_else(|why| why, R::Number)),
            Call::NameOf { addr } => match self.command(Origin::Lua, Command::NameOf { addr })? {
                Ok(Reply::Name(name)) => Ok(R::Text(name)),
                _ => Ok(R::Text(format!("{addr:X}"))),
            },
            Call::ModuleSize { name } => match self.command(Origin::Lua, Command::ListModules)? {
                Ok(Reply::Modules(all)) => {
                    let found = all.iter().find(|m| m.name.eq_ignore_ascii_case(&name));
                    Ok(found.map_or(R::Nothing, |m| R::Number(m.size)))
                }
                _ => Ok(R::Nothing),
            },
            Call::Scan { pattern, module, protection, align, most } => {
                let most = most as usize;
                let search = self.with(move |s| s.search(pattern, module, protection, align, most))?;
                let found = match search {
                    Ok(search) => self.aside(search.view.cancel.clone(), move || search.run())?,
                    Err(e) => Err(e),
                };
                match found {
                    Ok(found) => Ok(R::Numbers(found)),
                    Err(e) => Err(failure(&e)),
                }
            }
            Call::AddSymbol { name, at } => match self.address(at)? {
                Ok(addr) => self.simple(Command::NameAddress { name, addr })?,
                Err(R::Failed(why)) => Err(Failure::new(why)),
                Err(_) => Err(Failure::new("the address does not exist")),
            },
            Call::RemoveSymbol { name } => self.simple(Command::ForgetName { name })?,
            Call::Games => {
                let games = self.games()?;
                Ok(R::Programs(games.into_iter().map(|g| (g.0, g.1)).collect()))
            }
            Call::OpenGame(program) => return self.open(seq, program),
            Call::WantGame { name } => {
                let mut board = self.board();
                if !name.is_empty() && board.wanted.len() < MAX_ADDED && !board.wanted.contains(&name) {
                    board.wanted.push(name);
                }
                Ok(R::Nothing)
            }
            Call::Count => Ok(R::Number(self.entries()?.len() as u64)),
            Call::EntryAt { index } => Ok(number(self.entries()?.get(index as usize))),
            Call::EntryById { id } => Ok(number(self.entries()?.iter().find(|e| e.id == Some(id)))),
            Call::EntryByName { description } => {
                let entries = self.entries()?;
                let exact = entries.iter().find(|e| e.description == description);
                Ok(number(exact.or_else(|| entries.iter().find(|e| e.description.eq_ignore_ascii_case(&description)))))
            }
            Call::Child { entry, index } => {
                let entries = self.entries()?;
                let parent = entries.iter().position(|e| e.key.number() == entry);
                let mut children = entries.iter().filter(|e| parent.is_some() && e.parent == parent);
                Ok(number(children.nth(index as usize)))
            }
            Call::Entry { entry } => self.entry(Key::from_number(entry))?,
            Call::ScriptOf { entry } => {
                match self.command(Origin::Lua, Command::Script { key: Key::from_number(entry) })? {
                    Ok(Reply::Script(info)) => Ok(R::Text(info.text)),
                    _ => Ok(R::Nothing),
                }
            }
            Call::Set { entry, change } => self.set(seq, Key::from_number(entry), change)?,
            Call::AddEntry => {
                let fields = Fields {
                    description: "No description".into(),
                    address: "0".into(),
                    offsets: Vec::new(),
                    kind: ValueKind::Number(Kind::Bytes4),
                };
                match self.command(Origin::Lua, Command::AddEntry { parent: None, fields })? {
                    Ok(Reply::Added(keys)) => Ok(keys.first().map_or(R::Nothing, |k| R::Number(k.number().into()))),
                    Err(e) => Err(failure(&e)),
                    Ok(_) => Ok(R::Nothing),
                }
            }
            Call::RemoveEntry { entry } => self.simple(Command::RemoveEntry { key: Key::from_number(entry) })?,
            Call::WatchEntry { entry, on, off } => {
                let key = Key::from_number(entry);
                if let Err(e) = self.with(move |session| session.lua_may_touch(key))? {
                    return Ok(Some(Err(failure(&e))));
                }
                if !self.running.contains(&Some(entry)) && !self.board().uses.may(Ability::Table) {
                    return Ok(Some(Err(Failure::new(not_shown(Ability::Table)))));
                }
                if !self.entries()?.iter().any(|e| e.key == key) {
                    return Ok(Some(Err(Failure::new("the entry no longer exists"))));
                }
                let mut board = self.board();
                if (on || off) && board.watched.len() >= super::MAX_WATCHED && !board.watched.contains_key(&key) {
                    return Ok(Some(Err(Failure::new("a script cannot wait for more entries"))));
                }
                if on || off {
                    board.watched.insert(key, (on, off));
                } else {
                    board.watched.remove(&key);
                }
                Ok(R::Nothing)
            }
            Call::Assemble { text } => {
                self.texts += 1;
                let id = self.texts;
                match self.script(Some(seq), Origin::Lua, Command::RunText { id, text }, None)? {
                    Ok(_) => Ok(R::Number(id.into())),
                    Err(e) => Ok(R::Failed(one_line(&e))),
                }
            }
            Call::TakeBack { id, text } => {
                match self.script(Some(seq), Origin::Lua, Command::EndText { id, text }, None)? {
                    Ok(_) => Ok(R::Bool(true)),
                    Err(e) => Ok(R::Failed(one_line(&e))),
                }
            }
            Call::CheckAssembly { text, enable } => {
                match self.expand(Some(seq), &text, enable, true, "autoAssemble", None)? {
                    Ok(_) => Ok(R::Bool(true)),
                    Err(problems) => Ok(R::Failed(one_line(&Error::Script(problems)))),
                }
            }
            Call::AddCommand { name } => {
                let mut board = self.board();
                let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if !valid {
                    Err(Failure::new(format!("\"{name}\" cannot be a command")))
                } else if board.commands.len() >= MAX_ADDED {
                    Err(Failure::new("a script cannot add more commands"))
                } else {
                    board.commands.insert(name.to_ascii_lowercase());
                    Ok(R::Nothing)
                }
            }
            Call::RemoveCommand { name } => {
                self.board().commands.remove(&name.to_ascii_lowercase());
                Ok(R::Nothing)
            }
            Call::SetSpeed { speed } => self.simple(Command::SetSpeed { speed })?,
            Call::AddHotkey { id, keys } => {
                let mut board = self.board();
                board.keys.retain(|k| k.id != id);
                if board.keys.len() >= lua::MAX_HOTKEYS {
                    Err(Failure::new("a script cannot have more hotkeys"))
                } else {
                    board.keys.push(LuaKeys { id, keys });
                    Ok(R::Nothing)
                }
            }
            Call::RemoveHotkey { id } => {
                self.board().keys.retain(|k| k.id != id);
                Ok(R::Nothing)
            }
            Call::Message { title, text, buttons } => {
                let message = LuaMessage { id: question_id(), seq, title, text, buttons, open: None };
                if self.board().ask(message) {
                    return Ok(None);
                }
                Err(Failure::new("too many messages wait for an answer"))
            }
            Call::Menu { items } => {
                self.board().menu = items.into_iter().map(shown_item).collect();
                Ok(R::Nothing)
            }
            Call::KeyState { key } => self.key_state(key),
            Call::OpenLink { address } => self.ask_link(address),
            Call::End => return Err(Some("The script has ended itself.".into())),
        };
        Ok(Some(reply))
    }

    /// Whether one key is held down. Only keys the user was told about, and those of writing only where that tells
    /// nothing about what is written.
    fn key_state(&mut self, key: u8) -> Result<lua::Reply, Failure> {
        let name = keys::text(key);
        {
            let mut board = self.board();
            if !board.uses.keys.contains(&key) && board.of_agent.is_some() {
                return Err(Failure::new(format!(
                    "isKeyPressed: the question before this script did not show the key {name}. Write the key itself into \
                     the call, such as isKeyPressed(VK_F6)"
                )));
            }
            if !board.uses.keys.contains(&key) {
                board.other_keys.insert(key);
                return Err(Failure::new(format!(
                    "isKeyPressed: the question before the scripts did not show the key {name}. Run them again to see it"
                )));
            }
        }
        let unknown =
            || Failure::new(format!("isKeyPressed: the key {name} cannot be seen here, that needs X11 or XWayland"));
        let Some(keyboard) = &self.keyboard.0 else { return Err(unknown()) };
        if keys::is_writing(key) && !keyboard.is_free_in_stopar() {
            // Ctrl, the left Alt and Super make a shortcut of it. The right Alt writes letters on many keyboards.
            let shortcut = [0x11, 0xa4, 0x5b].into_iter().any(|m| keyboard.is_down(m) == Some(true));
            if !shortcut {
                return Ok(lua::Reply::Bool(false));
            }
        }
        keyboard.is_down(key).map(lua::Reply::Bool).ok_or_else(unknown)
    }

    /// Puts a page before the user, one at a time and never again once they have refused one. The script goes on.
    fn ask_link(&mut self, address: String) -> Result<lua::Reply, Failure> {
        link::check(&address).map_err(Failure::new)?;
        let mut board = self.board();
        if board.no_links {
            board.say(
                LineKind::Note,
                "The script wants to open another page. You have refused one, so it cannot ask again.",
            );
        } else if board.link.is_some() {
            board
                .say(LineKind::Note, "The script wants to open more pages at once. Only the first one is asked about.");
        } else {
            board.link = Some(LuaLink { id: question_id(), address });
        }
        Ok(lua::Reply::Nothing)
    }

    /// A command that only succeeds or fails.
    fn simple(&mut self, command: Command) -> Result<Result<lua::Reply, Failure>, End> {
        Ok(self.command(Origin::Lua, command)?.map(|_| lua::Reply::Nothing).map_err(|e| failure(&e)))
    }

    /// The address, or how a lookup that leads nowhere is answered.
    fn address(&mut self, at: At) -> Result<Result<u64, lua::Reply>, End> {
        let text = match at {
            At::Number(addr) => return Ok(Ok(addr)),
            At::Text(text) => text,
        };
        // What a pointer leads to is what is in memory.
        if text.contains('[') && !self.board().uses.may(Ability::Read) {
            return Ok(Err(lua::Reply::Failed(not_shown(Ability::Read).into())));
        }
        Ok(match self.command(Origin::Lua, Command::Resolve { text })? {
            Ok(Reply::Evaluated(addr, _)) => Ok(addr),
            Err(e) => Err(lua::Reply::Failed(one_line(&e))),
            Ok(_) => Err(lua::Reply::Nothing),
        })
    }

    fn read(&mut self, at: At, extent: Extent) -> Result<Result<lua::Reply, Failure>, End> {
        let addr = match self.address(at)? {
            Ok(addr) => addr,
            Err(why) => return Ok(Ok(why)),
        };
        let (len, whole) = match extent {
            Extent::Exact(len) => (len as usize, true),
            Extent::Text { most, .. } => (most as usize, false),
        };
        let reply = self.command(Origin::Lua, Command::ReadValue { addr, len, whole })?;
        let Ok(Reply::Bytes(mut bytes)) = reply else { return Ok(Ok(lua::Reply::Nothing)) };
        match extent {
            Extent::Exact(_) => {}
            Extent::Text { wide: false, .. } => {
                let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
                bytes.truncate(end);
            }
            Extent::Text { wide: true, .. } => {
                let end = bytes.as_chunks::<2>().0.iter().position(|unit| *unit == [0, 0]);
                bytes.truncate(end.unwrap_or(bytes.len() / 2) * 2);
            }
        }
        Ok(Ok(lua::Reply::Bytes(lua::Bytes(bytes))))
    }

    /// Games that run, and the program that is open. Other programs of the user are none of the script's business.
    fn games(&mut self) -> Result<Vec<(i32, String)>, End> {
        let open = match self.command(Origin::Lua, Command::Status)? {
            Ok(Reply::Status(Some(status))) if status.running => Some(status.process.pid),
            _ => None,
        };
        let all = crate::describe_processes();
        Ok(all.into_iter().filter(|d| d.is_game || Some(d.pid) == open).map(|d| (d.pid, d.file)).collect())
    }

    fn open(&mut self, seq: u32, program: Program) -> Result<Option<Result<lua::Reply, Failure>>, End> {
        let status = match self.command(Origin::Lua, Command::Status)? {
            Ok(Reply::Status(status)) => status.filter(|s| s.running),
            _ => None,
        };
        let same = |pid: i32, file: &str| match &program {
            Program::Id(wanted) => *wanted == pid,
            Program::Name(name) => file.eq_ignore_ascii_case(name),
        };
        if let Some(status) = status {
            let file = &status.process.file;
            if same(status.process.pid, file) {
                return Ok(Some(Ok(lua::Reply::Nothing)));
            }
            let wanted = match &program {
                Program::Id(pid) => format!("the process {pid}"),
                Program::Name(name) => name.clone(),
            };
            let text = format!("only you can open another game: the script asks for {wanted}, and {file} is open");
            return Ok(Some(Err(Failure::new(text))));
        }
        let Some((pid, file)) = self.games()?.into_iter().find(|(pid, file)| same(*pid, file)) else {
            if let Program::Name(name) = &program {
                self.say(LineKind::Note, format!("The script wants to open {name}, which does not run."));
            }
            return Ok(Some(Ok(lua::Reply::Nothing)));
        };
        let text = format!("The script wants to open {file} ({pid}).");
        let message = LuaMessage { id: question_id(), seq, title: None, text, buttons: vec![0, 1], open: Some(pid) };
        if self.board().ask(message) {
            return Ok(None);
        }
        Ok(Some(Err(Failure::new("too many messages wait for an answer"))))
    }

    fn entries(&mut self) -> Result<Arc<Vec<Entry>>, End> {
        self.with(|session| session.entries())
    }

    fn entry(&mut self, key: Key) -> Result<Result<lua::Reply, Failure>, End> {
        let entries = self.entries()?;
        let Some(index) = entries.iter().position(|e| e.key == key) else {
            return Ok(Err(Failure::new("the entry no longer exists")));
        };
        let entry = &entries[index];
        let value = match self.command(Origin::Lua, Command::EntryValues { keys: vec![key] })? {
            Ok(Reply::Values(mut all)) => all.pop(),
            _ => None,
        };
        let active = value.as_ref().is_some_and(|v| v.frozen);
        // The value, and an address behind pointers, are from memory of the game.
        let value =
            value.filter(|_| self.board().uses.may(Ability::Read) || !matches!(entry.kind, EntryKind::Value(_)));
        let live = value.as_ref().map(|v| &v.live);
        Ok(Ok(lua::Reply::Entry(Box::new(EntryInfo {
            id: entry.id.unwrap_or(-1),
            index: index as u32,
            description: entry.description.clone(),
            address: entry.address.clone(),
            offsets: entry.offsets.clone(),
            current: value.as_ref().and_then(|v| v.address),
            kind: type_of(&entry.kind),
            value: match live {
                Some(Live::Value { text, .. }) => Some(text.clone()),
                _ => None,
            },
            active,
            parent: entry.parent.map(|p| entries[p].key.number()),
            children: entries.iter().filter(|e| e.parent == Some(index)).count() as u32,
            hex: entry.style.hex,
            signed: entry.style.signed.unwrap_or(false),
        }))))
    }

    fn set(&mut self, seq: u32, key: Key, change: Change) -> Result<Result<lua::Reply, Failure>, End> {
        let command = match change {
            Change::Active(on) => {
                return Ok(match self.toggle(Some(seq), Origin::Lua, key, on, None)? {
                    Ok(_) => Ok(lua::Reply::Nothing),
                    Err(e @ (Error::LuaNotShown(_) | Error::LuaStopped)) => Err(failure(&e)),
                    Err(e) => {
                        // As in Cheat Engine, the entry only stays as it was, and the script can look.
                        let name = self.name(key)?;
                        let what = if on { "on" } else { "off" };
                        self.say(LineKind::Error, format!("“{name}” was not turned {what}: {}", one_line(&e)));
                        Ok(lua::Reply::Nothing)
                    }
                });
            }
            Change::Description(description) => Command::RenameEntry { key, description },
            Change::Value(text) => Command::SetEntryValue { key, text },
            Change::Script(text) => Command::SetScript { key, text },
            Change::Parent(parent) => Command::MoveEntry { key, parent: parent.map(Key::from_number) },
            Change::Address(_) | Change::Offsets(_) | Change::Type(_) => {
                let entries = self.entries()?;
                let Some(entry) = entries.iter().find(|e| e.key == key) else {
                    return Ok(Err(Failure::new("the entry no longer exists")));
                };
                let EntryKind::Value(kind) = entry.kind else {
                    return Ok(Err(Failure::new(format!(
                        "“{}” has no address and no type of value",
                        entry.description
                    ))));
                };
                let mut fields = Fields {
                    description: entry.description.clone(),
                    address: entry.address.clone(),
                    offsets: entry.offsets.clone(),
                    kind,
                };
                match change {
                    Change::Address(address) => fields.address = address,
                    Change::Offsets(offsets) => fields.offsets = offsets,
                    Change::Type(wanted) => match kind_of(wanted) {
                        Some(kind) => fields.kind = kind,
                        None => return Ok(Err(Failure::new("Stopar cannot change an entry to this type"))),
                    },
                    _ => {}
                }
                Command::EditEntry { key, fields }
            }
        };
        self.simple(command)
    }

    fn name(&mut self, key: Key) -> Result<String, End> {
        let entries = self.entries()?;
        Ok(entries.iter().find(|e| e.key == key).map(|e| e.description.clone()).unwrap_or_default())
    }

    /// Turns an entry on or off and asks scripts that want to know, before and after.
    fn toggle(
        &mut self,
        within: Option<u32>,
        origin: Origin,
        key: Key,
        on: bool,
        seen: Option<String>,
    ) -> Result<Result<Reply, Error>, End> {
        let entries = self.entries()?;
        let Some(entry) = entries.iter().find(|e| e.key == key) else {
            return Ok(Err(stopar_table::Error::NoEntry.into()));
        };
        let is_script = matches!(entry.kind, EntryKind::Script { .. });
        if is_script && origin == Origin::Lua && !self.board().uses.may(Ability::Code) {
            return Ok(Err(Error::LuaNotShown(not_shown(Ability::Code))));
        }
        let is_on = match self.command(Origin::Lua, Command::EntryValues { keys: vec![key] })? {
            Ok(Reply::Values(all)) => all.first().is_some_and(|v| v.frozen),
            _ => false,
        };
        if is_on == on && (is_script || !on) {
            return Ok(Ok(Reply::Done));
        }
        let watched = self.board().watched.get(&key).is_some_and(|(up, down)| if on { *up } else { *down });
        if watched {
            let ask = Activation::Toggle { entry: key.number(), on, before: true };
            // Nothing a script says keeps the user from turning something off.
            let may_refuse = on || origin == Origin::Lua;
            match self.activate(within, ask)? {
                Ok(lua::Value::Bool(true)) => {}
                Ok(_) if may_refuse => return Ok(Err(Error::LuaRefused)),
                Ok(_) => {
                    let name = self.name(key)?;
                    self.say(
                        LineKind::Note,
                        format!("A script did not want “{name}” to be turned off. You did it anyway."),
                    );
                }
                Err(why) => {
                    self.say(LineKind::Error, why.to_string());
                    if may_refuse {
                        return Ok(Err(Error::LuaSays(why.to_string())));
                    }
                }
            }
        }
        let result = match (is_script, on) {
            (true, true) => self.script(within, origin, Command::EnableScript { key }, seen)?,
            (true, false) => self.script(within, origin, Command::DisableScript { key }, None)?,
            (false, on) => self.command(origin, Command::Freeze { key, on })?,
        };
        if watched && result.is_ok() {
            let tell = Activation::Toggle { entry: key.number(), on, before: false };
            if let Err(why) = self.activate(within, tell)? {
                self.say(LineKind::Error, why.to_string());
            }
        }
        self.over |= origin == Origin::Lua && self.agent == Some(key) && !on && result.is_ok();
        Ok(result)
    }

    /// Turns a script on or off, with its Lua.
    fn script(
        &mut self,
        within: Option<u32>,
        origin: Origin,
        command: Command,
        seen: Option<String>,
    ) -> Result<Result<Reply, Error>, End> {
        let job = self.with(move |session| session.script_job_seen(origin, &command, seen.as_deref()))?;
        let mut job = match job {
            Ok(Some(job)) => job,
            Ok(None) => return Ok(Ok(Reply::Done)),
            Err(e) => return Ok(Err(e)),
        };
        let entry = if let crate::places::Owner::Entry(key) = job.key { Some(key.number()) } else { None };
        let (source, enable, name) = (job.source.clone(), job.enable, job.name.clone());
        job.expanded = Some(self.expand(within, &source, enable, false, &name, entry)?);
        // Here and not in the session, because looking for patterns takes long.
        let prepared = self.aside(job.view.cancel.clone(), move || job.prepare())?;
        self.with(move |session| session.finish_script(prepared))
    }

    /// Runs the Lua of a script and puts what it returns in its place. As in Cheat Engine, it runs twice: first with
    /// `syntaxcheck`, when nothing should happen yet, and then for real.
    fn expand(
        &mut self,
        within: Option<u32>,
        source: &str,
        enable: bool,
        only_check: bool,
        name: &str,
        entry: Option<u32>,
    ) -> Result<Result<Expanded, Vec<Problem>>, End> {
        let first = match self.pass(within, source, enable, true, name, entry)? {
            Ok(first) => first,
            Err(problems) => return Ok(Err(problems)),
        };
        // A mistake shows up before anything happens.
        if let Err(problems) = stopar_asm::Script::parse(&first.text) {
            return Ok(Err(first.place(problems)));
        }
        if only_check { Ok(Ok(first)) } else { self.pass(within, source, enable, false, name, entry) }
    }

    fn pass(
        &mut self,
        within: Option<u32>,
        source: &str,
        enable: bool,
        check: bool,
        name: &str,
        entry: Option<u32>,
    ) -> Result<Result<Expanded, Vec<Problem>>, End> {
        let problem = |line: usize, why: Failure| {
            let line = why.line.map_or(line, |l| l as usize);
            Ok(Err(vec![Problem { line, text: format!("Lua: {}", why.text) }]))
        };
        let mut out = Expanded::default();
        for piece in stopar_asm::pieces(source, enable) {
            let (line, code) = match piece {
                Piece::Text { line, text } => {
                    out.push(line, &text);
                    continue;
                }
                Piece::Call { .. } if check => continue,
                Piece::Block { line, code } | Piece::Call { line, code } => (line, code),
            };
            let what =
                Activation::Chunk { name: name.into(), line: line as u32, text: code, check: Some(check), entry };
            match self.activate(within, what)? {
                Ok(lua::Value::Text(text)) => out.insert(line, &text.text()),
                Ok(_) => {}
                Err(why) => return problem(line, why),
            }
            if out.text.len() > stopar_asm::MAX_SCRIPT {
                return problem(line, Failure::new("the script gets too long"));
            }
        }
        let known = self.board().commands.clone();
        if known.is_empty() {
            return Ok(Ok(out));
        }
        let commands: Vec<(usize, String, String)> = stopar_asm::commands(&out, |name| known.contains(name))
            .into_iter()
            .map(|(at, name, inside)| (at, name, inside.to_owned()))
            .collect();
        let mut commands = commands.into_iter().peekable();
        let mut done = Expanded::default();
        for (i, (line, text)) in out.lines().enumerate() {
            let Some((_, name, inside)) = commands.next_if(|(at, ..)| *at == i) else {
                done.push(line, text);
                continue;
            };
            match self.activate(within, Activation::Command { name, inside, check })? {
                Ok(lua::Value::Text(text)) => done.insert(line, &text.text()),
                Ok(_) => {}
                Err(why) => return problem(line, Failure { line: None, ..why }),
            }
            if done.text.len() > stopar_asm::MAX_SCRIPT {
                return problem(line, Failure::new("the script gets too long"));
            }
        }
        Ok(Ok(done))
    }
}

fn cut(text: String) -> String {
    if text.len() <= lua::MAX_PRINT { text } else { text.chars().take(lua::MAX_PRINT / 4).collect::<String>() + "..." }
}

/// Text of an item without marks of Windows and without characters that would let it look like something else.
fn shown_item(item: lua::MenuItem) -> LuaMenuItem {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    // `&` underlines the next letter in Windows, and `&&` is one of them.
    let caption = item.caption.replace("&&", "\0").replace('&', "").replace('\0', "&");
    let caption: String = caption.chars().filter(|c| !hidden(*c)).take(lua::MAX_CAPTION).collect();
    let caption = if caption.trim() == "-" { String::new() } else { caption.trim().to_owned() };
    LuaMenuItem {
        caption,
        id: item.id,
        depth: item.depth,
        keys: item.keys,
        enabled: item.enabled,
        checked: item.checked,
    }
}

fn number(entry: Option<&Entry>) -> lua::Reply {
    entry.map_or(lua::Reply::Nothing, |e| lua::Reply::Number(e.key.number().into()))
}

/// What the user has to have seen before a script may do this.
fn needed(call: &Call) -> Option<Ability> {
    Some(match call {
        Call::Read { .. } => Ability::Read,
        Call::Write { .. } | Call::Set { change: Change::Value(_), .. } => Ability::Write,
        Call::Scan { .. } => Ability::Search,
        Call::Resolve { .. }
        | Call::NameOf { .. }
        | Call::ModuleSize { .. }
        | Call::AddSymbol { .. }
        | Call::RemoveSymbol { .. } => Ability::Names,
        Call::Games | Call::OpenGame(_) | Call::WantGame { .. } => Ability::Process,
        Call::Set { change: Change::Active(_), .. } => Ability::Toggle,
        // With `memrec`, a block knows its entry without asking for the table.
        Call::Entry { .. } | Call::Child { .. } | Call::ScriptOf { .. } | Call::WatchEntry { .. } => return None,
        Call::Count | Call::EntryAt { .. } | Call::EntryById { .. } | Call::EntryByName { .. } => Ability::Table,
        Call::AddEntry | Call::RemoveEntry { .. } | Call::Set { .. } => Ability::Table,
        Call::Assemble { .. } | Call::TakeBack { .. } | Call::AddCommand { .. } | Call::RemoveCommand { .. } => {
            Ability::Code
        }
        Call::CheckAssembly { .. } | Call::End => return None,
        Call::SetSpeed { .. } => Ability::Speed,
        Call::AddHotkey { .. } | Call::RemoveHotkey { .. } => Ability::Keys,
        Call::Message { .. } => Ability::Messages,
        Call::Menu { .. } => Ability::Menu,
        Call::KeyState { .. } => Ability::KeyState,
        Call::OpenLink { .. } => Ability::Links,
    })
}

fn not_shown(ability: Ability) -> &'static str {
    match ability {
        Ability::Read => "the question before the scripts did not say that they read memory of the game",
        Ability::Write => "the question before the scripts did not say that they write to memory of the game",
        Ability::Code => "the question before the scripts did not say that they add code to the game",
        Ability::Speed => "the question before the scripts did not say that they change the speed",
        Ability::Toggle => super::NOT_TOGGLE,
        Ability::Table => "the question before the scripts did not say that they work with the table",
        Ability::Search => "the question before the scripts did not say that they search memory of the game",
        Ability::Names => "the question before the scripts did not say that they name addresses",
        Ability::Process => "the question before the scripts did not say that they look for games",
        Ability::Repeat => "the question before the scripts did not say that they run repeatedly",
        Ability::Keys => "the question before the scripts did not say that they react to keys",
        Ability::KeyState => "the question before the scripts did not say that they look at keys",
        Ability::Menu => "the question before the scripts did not say that they have a menu",
        Ability::Links => "the question before the scripts did not say that they open web pages",
        Ability::Messages => "the question before the scripts did not say that they show messages",
    }
}

fn type_of(kind: &EntryKind) -> lua::Type {
    let plain = |number| lua::Type { number, len: 0, start: 0 };
    match *kind {
        EntryKind::Value(ValueKind::Number(kind)) => plain(match kind {
            Kind::Byte => 0,
            Kind::Bytes2 => 1,
            Kind::Bytes4 => 2,
            Kind::Bytes8 => 3,
            Kind::Float => 4,
            Kind::Double => 5,
        }),
        EntryKind::Value(ValueKind::Text { len, wide }) => {
            lua::Type { number: if wide { 7 } else { 6 }, len: len as u32, start: 0 }
        }
        EntryKind::Value(ValueKind::Bytes(len)) => lua::Type { number: 8, len: len as u32, start: 0 },
        EntryKind::Value(ValueKind::Bits { start, len }) => lua::Type { number: 9, len: len.into(), start },
        EntryKind::Script { .. } => plain(SCRIPT),
        EntryKind::Group => plain(GROUP),
        EntryKind::Unknown(_) => plain(13),
    }
}

fn kind_of(wanted: lua::Type) -> Option<ValueKind> {
    let len = (wanted.len as usize).clamp(1, stopar_table::MAX_LEN);
    Some(match wanted.number {
        0 => ValueKind::Number(Kind::Byte),
        1 => ValueKind::Number(Kind::Bytes2),
        2 => ValueKind::Number(Kind::Bytes4),
        3 => ValueKind::Number(Kind::Bytes8),
        4 => ValueKind::Number(Kind::Float),
        5 => ValueKind::Number(Kind::Double),
        6 => ValueKind::Text { len, wide: false },
        7 => ValueKind::Text { len, wide: true },
        8 => ValueKind::Bytes(len),
        9 => {
            let start = wanted.start.min(63);
            ValueKind::Bits { start, len: (len.min(64) as u8).min(64 - start) }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_cannot_look_like_something_else() {
        let shown = |caption: &str| {
            let caption = caption.to_owned();
            shown_item(lua::MenuItem { id: 1, depth: 0, caption, keys: vec![], enabled: true, checked: false }).caption
        };
        assert_eq!((shown("&File"), shown("A && B"), shown(" x\ty\n ")), ("File".into(), "A & B".into(), "xy".into()));
        assert_eq!((shown("-"), shown("\u{202e}gro\u{200b}")), (String::new(), "gro".into()));
        assert_eq!(shown(&"é".repeat(500)).chars().count(), lua::MAX_CAPTION);
    }
}
