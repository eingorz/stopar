//! Lua itself: runs what Stopar sends, passes the calls of scripts on, and keeps their timers.
//!
//! There is one thread for Lua. While a call waits for its answer, Stopar may ask for more Lua that belongs to the
//! call, for example for the blocks of a script that is being turned on. Everything else waits until nothing runs.
//! A second thread only watches how long a script computes.

use mlua::{
    Function, HookTriggers, Lua, LuaOptions, MultiValue, StdLib, Table, Value as LuaValue, VmState, chunk::ChunkMode,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    fs::File,
    io,
    mem::ManuallyDrop,
    os::fd::FromRawFd,
    process::exit,
    rc::Rc,
    sync::atomic::{AtomicI64, Ordering},
    thread,
    time::Duration,
};
use stopar_lua::{
    keys,
    names::{self, Known},
    protocol::{self, *},
};

use crate::sandbox::CONNECTION;

/// Closed only with the process.
pub type Connection = ManuallyDrop<File>;

pub fn connection() -> Connection {
    // SAFETY: Stopar passes the connection here, and nothing else uses this descriptor.
    ManuallyDrop::new(unsafe { File::from_raw_fd(CONNECTION) })
}

/// Processor time of the thread with Lua at which the running script has used up what it may. Zero while none runs.
static ENDS: AtomicI64 = AtomicI64::new(0);
/// How much longer a script may ignore that it was interrupted, for example inside one long search in a text.
const GRACE: i64 = 2_000_000_000;
const TOO_LONG: &str = "the script computed for too long without a pause and was stopped";

fn clock(id: libc::clockid_t) -> i64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid pointer.
    unsafe { libc::clock_gettime(id, &mut now) };
    now.tv_sec * 1_000_000_000 + now.tv_nsec
}

fn used() -> i64 {
    clock(libc::CLOCK_THREAD_CPUTIME_ID)
}

fn now_ms() -> f64 {
    clock(libc::CLOCK_MONOTONIC) as f64 / 1e6
}

/// Starts the thread that ends the process when a script does not react.
pub fn watch_time() -> Result<(), String> {
    let mut id = 0;
    // SAFETY: the main thread lives as long as the process.
    if unsafe { libc::pthread_getcpuclockid(libc::pthread_self(), &mut id) } != 0 {
        return Err("the processor time cannot be measured".into());
    }
    let (started, start) = std::sync::mpsc::channel();
    let run = move || {
        let _ = started.send(());
        loop {
            thread::sleep(Duration::from_millis(200));
            let ends = ENDS.load(Ordering::Relaxed);
            if ends != 0 && clock(id) > ends + GRACE {
                // SAFETY: ends the process at once, whatever the other thread does.
                unsafe { libc::_exit(EXIT_STUCK) };
            }
        }
    };
    let builder = thread::Builder::new().name("watch".into()).stack_size(64 << 10);
    builder.spawn(run).map_err(|e| format!("a thread cannot be started: {e}"))?;
    // Until it runs, it needs system calls that are about to be forbidden.
    start.recv().map_err(|_| "a thread cannot be started".into())
}

struct Process {
    connection: RefCell<Connection>,
    next: Cell<u32>,
    replies: RefCell<HashMap<u32, Result<Reply, Failure>>>,
    /// Calls that wait, the innermost one last.
    waiting: RefCell<Vec<u32>>,
    later: RefCell<VecDeque<ToLua>>,
    depth: Cell<usize>,
    opened: RefCell<Option<Opened>>,
    /// Functions of the prelude for this process.
    host: RefCell<Option<Table>>,
    /// Names of the scripts, to recognize them in errors.
    places: RefCell<Vec<String>>,
}

type Shared = Rc<Process>;

fn lost(e: &io::Error) -> ! {
    // Without Stopar there is nothing to do.
    exit(if e.kind() == io::ErrorKind::InvalidData { EXIT_PROTOCOL } else { 0 });
}

impl Process {
    fn send(&self, message: &FromLua) -> io::Result<()> {
        send(&mut **self.connection.borrow_mut(), message)
    }

    fn tell(&self, message: &FromLua) {
        if let Err(e) = self.send(message) {
            lost(&e);
        }
    }

    /// Whether a message comes in the given time.
    fn wait(&self, ms: Option<f64>) -> bool {
        let mut poll = libc::pollfd { fd: CONNECTION, events: libc::POLLIN, revents: 0 };
        let ms = ms.map_or(-1, |ms| ms.max(0.).ceil().min(1e9) as i32);
        // SAFETY: a valid pointer to one descriptor.
        unsafe { libc::poll(&mut poll, 1, ms) > 0 }
    }

    fn receive(&self) -> ToLua {
        receive(&mut **self.connection.borrow_mut()).unwrap_or_else(|e| lost(&e))
    }

    /// Takes one message: an answer is put aside, Lua for a waiting call runs now, the rest later.
    fn take(self: &Rc<Self>, lua: &Lua) {
        match self.receive() {
            ToLua::Reply { seq, result } => drop(self.replies.borrow_mut().insert(seq, result)),
            ToLua::Run { id, within: Some(call), what } if self.waiting.borrow().contains(&call) => {
                self.activate(lua, id, what);
            }
            ToLua::Run { within: Some(_), .. } => exit(EXIT_PROTOCOL),
            other => self.later.borrow_mut().push_back(other),
        }
    }

    /// Asks Stopar. With `pump`, timers and keys go on meanwhile, because the user may take a long time.
    fn call(self: &Rc<Self>, lua: &Lua, call: Call, pump: bool) -> Result<Reply, Failure> {
        call.check().map_err(Failure::new)?;
        let seq = self.next.get().wrapping_add(1);
        self.next.set(seq);
        match self.send(&FromLua::Call { seq, call }) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Err(Failure::new(e.to_string())),
            Err(e) => lost(&e),
        }
        self.waiting.borrow_mut().push(seq);
        let result = loop {
            if let Some(result) = self.replies.borrow_mut().remove(&seq) {
                break result;
            }
            if pump {
                self.turn(lua, None);
            } else {
                self.take(lua);
            }
        };
        self.waiting.borrow_mut().retain(|s| *s != seq);
        result
    }

    /// One round of events: what waits, a timer that is due, or the next message. At most until `until`.
    fn turn(self: &Rc<Self>, lua: &Lua, until: Option<f64>) {
        let event = self.later.borrow_mut().pop_front();
        if let Some(event) = event {
            return self.event(lua, event);
        }
        let due = self.host("due").call::<Option<f64>>(()).ok().flatten();
        let now = now_ms();
        if due.is_some_and(|due| due <= now) && !self.wait(Some(0.)) {
            let fire = self.host("fire");
            self.guarded(lua, |_| fire.call::<MultiValue>(now));
            return;
        }
        let next = due.into_iter().chain(until).reduce(f64::min);
        if self.wait(next.map(|next| next - now)) {
            self.take(lua);
        }
    }

    fn host(&self, name: &str) -> Function {
        let host = self.host.borrow();
        host.as_ref().and_then(|host| host.get(name).ok()).unwrap_or_else(|| exit(EXIT_PROTOCOL))
    }

    fn event(self: &Rc<Self>, lua: &Lua, event: ToLua) {
        match event {
            ToLua::Run { id, what, .. } => self.activate(lua, id, what),
            ToLua::Hotkey { id } => {
                let hotkey = self.host("hotkey");
                self.guarded(lua, |_| hotkey.call::<MultiValue>(id));
            }
            ToLua::MenuItem { id } => {
                let menu = self.host("menu");
                self.guarded(lua, |_| menu.call::<MultiValue>(id));
            }
            ToLua::Opened(opened) => {
                let (name, pid) = (opened.as_ref().map(|o| o.name.clone()), opened.as_ref().map(|o| o.pid));
                *self.opened.borrow_mut() = opened;
                let opened = self.host("opened");
                self.guarded(lua, |_| opened.call::<MultiValue>((name, pid)));
            }
            ToLua::Start { .. } | ToLua::Reply { .. } => exit(EXIT_PROTOCOL),
        }
    }

    /// Runs Lua with a limit of time. The time of whatever it interrupted does not go on meanwhile.
    fn timed<T>(&self, run: impl FnOnce() -> mlua::Result<T>) -> Result<T, Failure> {
        if self.depth.get() >= MAX_DEPTH {
            return Err(Failure::new("scripts start each other too many times"));
        }
        self.depth.set(self.depth.get() + 1);
        let (outer, start) = (ENDS.load(Ordering::Relaxed), used());
        ENDS.store(start + MAX_CPU_MS as i64 * 1_000_000, Ordering::Relaxed);
        let result = run();
        ENDS.store(if outer == 0 { 0 } else { outer + (used() - start) }, Ordering::Relaxed);
        self.depth.set(self.depth.get() - 1);
        result.map_err(|e| self.failure(&e))
    }

    /// An event. Nobody waits for its result, so an error is only reported.
    fn guarded(&self, lua: &Lua, run: impl FnOnce(&Lua) -> mlua::Result<MultiValue>) {
        if let Err(failure) = self.timed(|| run(lua)) {
            self.tell(&FromLua::Problem(failure));
        }
    }

    fn activate(self: &Rc<Self>, lua: &Lua, id: u32, what: Activation) {
        let result = self.timed(|| self.start(lua, what)).and_then(|values| match values.front() {
            None | Some(LuaValue::Nil) => match values.get(1) {
                // How a command of Auto Assembler says what is wrong.
                Some(LuaValue::String(why)) => Err(Failure::new(why.to_string_lossy())),
                _ => Ok(Value::Nothing),
            },
            Some(LuaValue::Boolean(value)) => Ok(Value::Bool(*value)),
            Some(LuaValue::String(text)) => Ok(Value::Text(Bytes(text.as_bytes().to_vec()))),
            // A table script may return anything.
            Some(_) => Ok(Value::Nothing),
        });
        let too_long = |v: &Value| matches!(v, Value::Text(text) if text.0.len() > MAX_TEXT);
        let result = match result {
            Ok(value) if too_long(&value) => Err(Failure::new("the returned text is too long")),
            result => result,
        };
        self.tell(&FromLua::Finished { id, result });
    }

    fn start(&self, lua: &Lua, what: Activation) -> mlua::Result<MultiValue> {
        match what {
            Activation::Chunk { name, line, text, check, entry } => {
                let name: String = name.chars().filter(|c| !c.is_control()).take(100).collect();
                {
                    let mut places = self.places.borrow_mut();
                    if !places.contains(&name) {
                        places.push(name.clone());
                    }
                }
                // Lines of errors are those of the whole script.
                let mut source = "\n".repeat(line.saturating_sub(1).min(MAX_TEXT as u32) as usize);
                if check.is_some() {
                    source.push_str("local syntaxcheck, memrec = ... ");
                }
                source.push_str(&text);
                let chunk = lua.load(source).set_name(format!("={name}")).set_mode(ChunkMode::Text).into_function()?;
                let entry = match entry {
                    Some(key) => self.host("record").call::<LuaValue>(key)?,
                    None => LuaValue::Nil,
                };
                chunk.call((check, entry))
            }
            Activation::Command { name, inside, check } => self.host("command").call((name, inside, check)),
            Activation::Toggle { entry, on, before } => self.host("toggle").call((entry, on, before)),
        }
    }

    /// The text of an error without the trace and wrappers, and its place.
    fn failure(&self, error: &mlua::Error) -> Failure {
        let mut error = error;
        while let mlua::Error::CallbackError { cause, .. } | mlua::Error::WithContext { cause, .. } = error {
            error = cause;
        }
        let text = match error {
            mlua::Error::SyntaxError { message, .. } => message.clone(),
            mlua::Error::RuntimeError(text) => text.clone(),
            mlua::Error::MemoryError(_) => "the script needs too much memory".into(),
            other => other.to_string(),
        };
        let text = text.split("\nstack traceback:").next().unwrap_or_default().trim();
        let text = text.strip_prefix("runtime error: ").unwrap_or(text);
        let mut text = text.replace("not enough memory", "the script needs too much memory");
        let (mut place, mut line) = (None, None);
        for name in self.places.borrow().iter() {
            let number = text.strip_prefix(name.as_str()).and_then(|rest| rest.strip_prefix(':')?.split_once(": "));
            if let Some((number, rest)) = number
                && let Ok(number) = number.parse()
            {
                (place, line, text) = (Some(name.clone()), Some(number), rest.to_owned());
                break;
            }
        }
        if text.len() > MAX_PRINT {
            text = text.chars().take(MAX_PRINT / 4).collect::<String>() + "...";
        }
        Failure { place, line, text }
    }
}

/// `name:line: ` of the script that runs now.
fn place(lua: &Lua) -> String {
    for level in 0..50 {
        let found = lua.inspect_stack(level, |debug| {
            let source = debug.source();
            let name = source.source.as_deref().unwrap_or_default().trim_start_matches('=').to_owned();
            (name, debug.current_line())
        });
        match found {
            None => break,
            Some((name, Some(line))) if name != PRELUDE => return format!("{name}:{line}: "),
            Some(_) => {}
        }
    }
    String::new()
}

const PRELUDE: &str = "[Stopar]";

/// Text for Stopar. Bytes that are no UTF-8, for example from the game, are replaced instead of refused.
struct Text(String);

impl mlua::FromLua for Text {
    fn from_lua(value: LuaValue, lua: &Lua) -> mlua::Result<Self> {
        mlua::LuaString::from_lua(value, lua).map(|text| Self(text.to_string_lossy()))
    }
}

/// What a call returns to Lua. An address that leads nowhere is `nil` and the reason.
fn to_lua(lua: &Lua, reply: Reply) -> mlua::Result<(LuaValue, LuaValue)> {
    let integer = |n: u64| LuaValue::Integer(n as i64);
    let value = match reply {
        Reply::Nothing => LuaValue::Nil,
        Reply::Bool(value) => LuaValue::Boolean(value),
        Reply::Number(value) => integer(value),
        Reply::Text(text) => LuaValue::String(lua.create_string(text)?),
        Reply::Bytes(bytes) => LuaValue::String(lua.create_string(bytes.0)?),
        Reply::Numbers(all) => LuaValue::Table(lua.create_sequence_from(all.into_iter().map(integer))?),
        Reply::Programs(all) => LuaValue::Table(lua.create_table_from(all)?),
        Reply::Failed(why) => return Ok((LuaValue::Nil, LuaValue::String(lua.create_string(why)?))),
        Reply::Entry(entry) => {
            let table = lua.create_table()?;
            table.set("id", entry.id)?;
            table.set("index", entry.index)?;
            table.set("description", entry.description)?;
            table.set("address", entry.address)?;
            table.set("offsets", entry.offsets)?;
            table.set("current", entry.current.map(integer))?;
            table.set("value", entry.value)?;
            table.set("active", entry.active)?;
            table.set("parent", entry.parent)?;
            table.set("children", entry.children)?;
            table.set("hex", entry.hex)?;
            table.set("signed", entry.signed)?;
            let kind = lua.create_table()?;
            kind.set("number", entry.kind.number)?;
            kind.set("len", entry.kind.len)?;
            kind.set("start", entry.kind.start)?;
            table.set("kind", kind)?;
            LuaValue::Table(table)
        }
    };
    Ok((value, LuaValue::Nil))
}

/// The prelude gives all of the fields.
fn menu_item(table: &Table) -> MenuItem {
    MenuItem {
        id: table.get("id").unwrap_or_default(),
        depth: table.get("depth").unwrap_or_default(),
        caption: table.get::<Text>("caption").map(|t| t.0).unwrap_or_default(),
        keys: table.get("keys").unwrap_or_default(),
        enabled: table.get("enabled").unwrap_or_default(),
        checked: table.get("checked").unwrap_or_default(),
    }
}

fn address(value: &LuaValue) -> At {
    match value {
        LuaValue::Integer(n) => At::Number(*n as u64),
        LuaValue::String(text) => At::Text(text.to_string_lossy()),
        _ => At::Text(String::new()),
    }
}

/// The functions the prelude is made of.
fn native(lua: &Lua, process: &Shared) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    macro_rules! call {
        ($name:literal, $pump:expr, |$($arg:ident: $type:ty),*| $call:expr) => {{
            let process = process.clone();
            table.set($name, lua.create_function(move |lua, ($($arg,)*): ($($type,)*)| {
                Ok(match process.call(lua, $call, $pump) {
                    Ok(reply) => {
                        let (value, why) = to_lua(lua, reply)?;
                        (true, value, why)
                    }
                    Err(failure) => (false, LuaValue::String(lua.create_string(failure.text)?), LuaValue::Nil),
                })
            })?)?;
        }};
        ($name:literal, || $call:expr) => {
            call!($name, false, | | $call)
        };
        ($name:literal, |$($arg:ident: $type:ty),*| $call:expr) => {
            call!($name, false, |$($arg: $type),*| $call)
        };
    }
    call!("read", |at: LuaValue, len: i64| Call::Read {
        at: address(&at),
        extent: Extent::Exact(len.clamp(0, u32::MAX.into()) as u32)
    });
    call!("read_text", |at: LuaValue, most: i64, wide: bool| Call::Read {
        at: address(&at),
        extent: Extent::Text { most: most.clamp(0, MAX_BYTES as i64) as u32, wide }
    });
    call!("write", |at: LuaValue, bytes: mlua::LuaString| Call::Write {
        at: address(&at),
        bytes: Bytes(bytes.as_bytes().to_vec())
    });
    call!("resolve", |text: Text| Call::Resolve { text: text.0 });
    call!("name_of", |addr: i64| Call::NameOf { addr: addr as u64 });
    call!("module_size", |name: Text| Call::ModuleSize { name: name.0 });
    call!("add_symbol", |name: Text, at: LuaValue| Call::AddSymbol { name: name.0, at: address(&at) });
    call!("remove_symbol", |name: Text| Call::RemoveSymbol { name: name.0 });
    call!("scan", |pattern: Text,
                   module: Option<Text>,
                   protection: Text,
                   align: Option<u8>,
                   param: Option<Text>,
                   most: u32| Call::Scan {
        pattern: pattern.0,
        module: module.map(|m| m.0),
        protection: protection.0,
        align: align.zip(param.map(|p| p.0)),
        most
    });
    call!("games", || Call::Games);
    call!("open_id", true, |pid: i64| Call::OpenGame(Program::Id(i32::try_from(pid).unwrap_or(-1))));
    call!("open_name", true, |name: Text| Call::OpenGame(Program::Name(name.0)));
    call!("want_game", |name: Text| Call::WantGame { name: name.0 });
    call!("count", || Call::Count);
    call!("entry_at", |index: i64| Call::EntryAt { index: u32::try_from(index).unwrap_or(u32::MAX) });
    call!("entry_by_id", |id: i64| Call::EntryById { id });
    call!("entry_by_name", |description: Text| Call::EntryByName { description: description.0 });
    call!("child", |entry: u32, index: i64| Call::Child { entry, index: u32::try_from(index).unwrap_or(u32::MAX) });
    call!("entry", |entry: u32| Call::Entry { entry });
    call!("script_of", |entry: u32| Call::ScriptOf { entry });
    call!("add_entry", || Call::AddEntry);
    call!("remove_entry", |entry: u32| Call::RemoveEntry { entry });
    call!("watch_entry", |entry: u32, on: bool, off: bool| Call::WatchEntry { entry, on, off });
    call!("set_description", |entry: u32, text: Text| Call::Set { entry, change: Change::Description(text.0) });
    call!("set_address", |entry: u32, text: Text| Call::Set { entry, change: Change::Address(text.0) });
    call!("set_offsets", |entry: u32, all: Vec<Text>| Call::Set {
        entry,
        change: Change::Offsets(all.into_iter().map(|o| o.0).collect())
    });
    call!("set_type", |entry: u32, number: u8, len: u32, start: u8| Call::Set {
        entry,
        change: Change::Type(Type { number, len, start })
    });
    call!("set_value", |entry: u32, text: Text| Call::Set { entry, change: Change::Value(text.0) });
    call!("set_active", |entry: u32, on: bool| Call::Set { entry, change: Change::Active(on) });
    call!("set_script", |entry: u32, text: Text| Call::Set { entry, change: Change::Script(text.0) });
    call!("set_parent", |entry: u32, parent: Option<u32>| Call::Set { entry, change: Change::Parent(parent) });
    call!("assemble", |text: Text| Call::Assemble { text: text.0 });
    call!("take_back", |id: i64, text: Text| Call::TakeBack {
        id: u32::try_from(id).unwrap_or(u32::MAX),
        text: text.0
    });
    call!("check_assembly", |text: Text, enable: bool| Call::CheckAssembly { text: text.0, enable });
    call!("add_command", |name: Text| Call::AddCommand { name: name.0 });
    call!("remove_command", |name: Text| Call::RemoveCommand { name: name.0 });
    call!("set_speed", |speed: f64| Call::SetSpeed { speed });
    call!("add_hotkey", |id: u32, keys: Vec<u8>| Call::AddHotkey { id, keys });
    call!("remove_hotkey", |id: u32| Call::RemoveHotkey { id });
    call!("message", true, |title: Option<Text>, text: Text, buttons: Vec<u8>| Call::Message {
        title: title.map(|t| t.0),
        text: text.0,
        buttons
    });
    call!("menu", |items: Vec<Table>| Call::Menu { items: items.iter().map(menu_item).collect() });
    call!("key_state", |key: u8| Call::KeyState { key });
    call!("open_link", |address: Text| Call::OpenLink { address: address.0 });
    call!("close", || Call::End);

    let own = process.clone();
    table.set(
        "print",
        lua.create_function(move |_, text: mlua::LuaString| {
            let mut bytes = text.as_bytes().to_vec();
            bytes.truncate(MAX_PRINT);
            own.tell(&FromLua::Print { text: Bytes(bytes) });
            Ok(())
        })?,
    )?;
    let own = process.clone();
    table.set("pid", lua.create_function(move |_, ()| Ok(own.opened.borrow().as_ref().map_or(0, |o| o.pid)))?)?;
    let own = process.clone();
    table.set("wide", lua.create_function(move |_, ()| Ok(own.opened.borrow().as_ref().is_none_or(|o| o.wide)))?)?;
    let own = process.clone();
    table.set(
        "pump",
        lua.create_function(move |lua, ()| {
            // What is there now, not what comes meanwhile.
            for _ in 0..own.later.borrow().len() + 1 {
                own.turn(lua, Some(now_ms()));
            }
            Ok(())
        })?,
    )?;
    table.set(
        "sleep",
        lua.create_function(|_, ms: i64| {
            thread::sleep(Duration::from_millis(ms.max(0) as u64));
            Ok(())
        })?,
    )?;
    table.set("now", lua.create_function(|_, ()| Ok(now_ms()))?)?;
    table.set("where", lua.create_function(|lua, ()| Ok(place(lua)))?)?;
    table.set(
        "missing",
        lua.create_function(|_, name: mlua::LuaString| {
            Ok(match names::global(&name.to_string_lossy()) {
                Some(Known::Missing(why)) => Some(why.why()),
                _ => None,
            })
        })?,
    )?;
    table.set(
        "missing_member",
        lua.create_function(|_, name: mlua::LuaString| {
            Ok(names::missing_member(&name.to_string_lossy()).map(|why| why.why()))
        })?,
    )?;
    table.set("keys", lua.create_table_from(keys::all())?)?;
    let in_window = |_: &Lua, name: mlua::LuaString| {
        Ok(names::missing_in_main_window(&name.to_string_lossy()).map(|why| why.why()))
    };
    table.set("missing_in_window", lua.create_function(in_window)?)?;
    let unsupported = |_: &Lua, name: mlua::LuaString| Ok(names::is_unsupported(&name.to_string_lossy()));
    table.set("unsupported", lua.create_function(unsupported)?)?;
    for (name, value) in [
        ("max_timers", MAX_TIMERS),
        ("max_keys", MAX_KEYS),
        ("max_print", MAX_PRINT),
        ("max_buttons", MAX_BUTTONS),
        ("max_items", MAX_ITEMS),
        ("max_menu_depth", MAX_MENU_DEPTH.into()),
        ("max_caption", MAX_CAPTION),
    ] {
        table.set(name, value)?;
    }
    Ok(table)
}

/// Lua with the prelude. Windows of the table exist as names that say why they do not work.
fn lua(process: &Shared, forms: Vec<String>) -> mlua::Result<Lua> {
    let libs = StdLib::TABLE | StdLib::STRING | StdLib::UTF8 | StdLib::MATH | StdLib::COROUTINE | StdLib::OS;
    let lua = Lua::new_with(libs, LuaOptions::default())?;
    lua.set_memory_limit(protocol::MAX_MEMORY)?;
    let native = native(&lua, process)?;
    let prelude = lua.load(include_str!("prelude.lua")).set_name(format!("={PRELUDE}")).set_mode(ChunkMode::Text);
    let host: Table = prelude.call(native)?;
    let why = names::Missing::Windows.why();
    for form in forms {
        let meta = lua.create_table()?;
        let text = format!("{form}: {why}");
        let refuse = lua.create_function(move |lua, _: MultiValue| -> mlua::Result<()> {
            Err(mlua::Error::runtime(format!("{}{text}", place(lua))))
        })?;
        for event in ["__index", "__newindex", "__call"] {
            meta.set(event, refuse.clone())?;
        }
        let window = lua.create_table()?;
        window.set_metatable(Some(meta))?;
        lua.globals().raw_set(form, window)?;
    }
    let name = process.opened.borrow().as_ref().map(|o| o.name.clone());
    host.get::<Function>("set_process")?.call::<()>(name)?;
    *process.host.borrow_mut() = Some(host);
    lua.set_global_hook(HookTriggers::new().every_nth_instruction(10_000), |_, _| {
        let ends = ENDS.load(Ordering::Relaxed);
        if ends != 0 && used() > ends { Err(mlua::Error::runtime(TOO_LONG)) } else { Ok(VmState::Continue) }
    })?;
    Ok(lua)
}

pub fn run(connection: Connection) -> i32 {
    let process = Rc::new(Process {
        connection: RefCell::new(connection),
        next: Cell::new(0),
        replies: RefCell::default(),
        waiting: RefCell::default(),
        later: RefCell::default(),
        depth: Cell::new(0),
        opened: RefCell::default(),
        host: RefCell::default(),
        places: RefCell::default(),
    });
    process.tell(&FromLua::Ready);
    let ToLua::Start { forms, opened } = process.receive() else { return EXIT_PROTOCOL };
    *process.opened.borrow_mut() = opened;
    let lua = match lua(&process, forms) {
        Ok(lua) => lua,
        Err(e) => {
            process.tell(&FromLua::Problem(process.failure(&e)));
            return EXIT_PROTOCOL;
        }
    };
    loop {
        process.turn(&lua, None);
    }
}
