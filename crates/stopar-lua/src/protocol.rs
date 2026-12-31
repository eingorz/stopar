//! Messages between Stopar and the process with Lua.
//!
//! Each message is its length as four bytes and then JSON. What comes from the process with Lua is never trusted:
//! a message that is too long or makes no sense ends it. The process has no other way to reach anything, so all
//! that a script can do is in [`Call`].

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use std::io::{self, Read, Write};

/// Longest message in both directions.
pub const MAX_MESSAGE: usize = 8 << 20;
/// Most bytes of the game in one call.
pub const MAX_BYTES: usize = 1 << 20;
/// Longest text of an Auto Assembler script or of a pattern.
pub const MAX_TEXT: usize = 1 << 20;
/// Longest names, descriptions, values and addresses.
pub const MAX_NAME: usize = 4096;
/// Longest text of one `print`, of an error and of a message for the user.
pub const MAX_PRINT: usize = 4096;
/// Most places of a pattern a script gets.
pub const MAX_FOUND: usize = 10_000;
pub const MAX_BUTTONS: usize = 6;
pub const MAX_KEYS: usize = 5;
/// Items a script can add to its menu, how deep they can lie in each other, and how long one can be.
pub const MAX_ITEMS: usize = 100;
pub const MAX_MENU_DEPTH: u8 = 4;
pub const MAX_CAPTION: usize = 100;
/// Longest address of a web page. The user has to be able to read all of it.
pub const MAX_LINK: usize = 500;
pub const MAX_HOTKEYS: usize = 100;
pub const MAX_TIMERS: usize = 200;
/// How deep scripts may start each other, for example by turning on an entry with Lua from Lua.
pub const MAX_DEPTH: usize = 8;
/// Processor time of one activation: the script of the table, a block, a timer or a key.
pub const MAX_CPU_MS: u64 = 10_000;
/// Memory of Lua.
pub const MAX_MEMORY: usize = 256 << 20;

/// How the process ends when the script did not react, and when it broke a rule of the protocol.
pub const EXIT_STUCK: i32 = 70;
pub const EXIT_PROTOCOL: i32 = 71;
pub const EXIT_SANDBOX: i32 = 72;

/// Texts in Lua are any bytes. In JSON each is one character, so plain texts stay readable and short.
#[derive(Clone, PartialEq, Eq, Default, Hash)]
pub struct Bytes(pub Vec<u8>);

impl std::fmt::Debug for Bytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", String::from_utf8_lossy(&self.0))
    }
}

impl From<&str> for Bytes {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

impl From<String> for Bytes {
    fn from(text: String) -> Self {
        Self(text.into_bytes())
    }
}

impl Bytes {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.iter().map(|b| char::from(*b)).collect::<String>())
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes: Result<Vec<u8>, _> = text.chars().map(|c| u8::try_from(u32::from(c))).collect();
        bytes.map(Self).map_err(|_| D::Error::custom("not bytes"))
    }
}

/// The game that is open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opened {
    pub pid: i32,
    /// File of the program, for the variable `process`.
    pub name: String,
    pub wide: bool,
}

/// What went wrong, and where in the script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    /// Which script: that of the table, or the name of an entry.
    pub place: Option<String>,
    pub line: Option<u32>,
    pub text: String,
}

impl Failure {
    pub fn new(text: impl Into<String>) -> Self {
        Self { place: None, line: None, text: text.into() }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.place, self.line) {
            (Some(place), Some(line)) => write!(f, "{place}, line {line}: ")?,
            (Some(place), None) => write!(f, "{place}: ")?,
            (None, Some(line)) => write!(f, "line {line}: ")?,
            (None, None) => {}
        }
        write!(f, "{}", self.text)
    }
}

/// Lua that Stopar wants to run now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Activation {
    /// Text of the table's script, of a block, or of `luacall`.
    Chunk {
        /// For messages, for example the name of the entry.
        name: String,
        /// The line of the script it starts on, counted from one.
        line: u32,
        text: String,
        /// `None` for the script of the table, otherwise whether the script is only being checked.
        check: Option<bool>,
        /// The entry the script belongs to.
        entry: Option<u32>,
    },
    /// A command of Auto Assembler that a script has added.
    Command { name: String, inside: String, check: bool },
    /// An entry is being turned on or off, or has just been. The result says whether it may go on.
    Toggle { entry: u32, on: bool, before: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ToLua {
    /// The first message, once.
    Start {
        /// Names of windows that are stored in the table.
        forms: Vec<String>,
        opened: Option<Opened>,
    },
    /// Answered by [`FromLua::Finished`]. `within` is the call that waits meanwhile; without it, the process gets to
    /// it when nothing else runs.
    Run {
        id: u32,
        within: Option<u32>,
        what: Activation,
    },
    /// Another game was opened, or the game has ended.
    Opened(Option<Opened>),
    Hotkey {
        id: u32,
    },
    /// The user has chosen an item of the script's menu.
    MenuItem {
        id: u32,
    },
    Reply {
        seq: u32,
        result: Result<Reply, Failure>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum FromLua {
    /// The sandbox is on. Nothing from a table is sent before this.
    Ready,
    /// The sandbox cannot be turned on, so nothing will run.
    Refused {
        why: String,
    },
    Call {
        seq: u32,
        call: Call,
    },
    Print {
        text: Bytes,
    },
    /// Something the user should know: an error in a timer or a key.
    Problem(Failure),
    Finished {
        id: u32,
        result: Result<Value, Failure>,
    },
}

/// What an activation has returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Value {
    Nothing,
    Bool(bool),
    Text(Bytes),
}

/// An address as a number or as text such as `game.exe+10`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum At {
    Number(u64),
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Extent {
    /// All of the bytes, or nothing.
    Exact(u32),
    /// Up to a zero, at most so many bytes.
    Text { most: u32, wide: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Program {
    Id(i32),
    Name(String),
}

/// Type of an entry as Cheat Engine numbers it, with the length of texts and arrays, and the first bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Type {
    pub number: u8,
    pub len: u32,
    pub start: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Change {
    Description(String),
    Address(String),
    /// The last one is applied first, as in the file.
    Offsets(Vec<String>),
    Type(Type),
    Value(String),
    Active(bool),
    Script(String),
    Parent(Option<u32>),
}

/// An item in the menu of a script. Its children follow it with a greater depth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuItem {
    pub id: u32,
    pub depth: u8,
    pub caption: String,
    /// Keys that choose it in the window of Stopar.
    pub keys: Vec<u8>,
    pub enabled: bool,
    pub checked: bool,
}

/// All that a script can ask for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Call {
    Read {
        at: At,
        extent: Extent,
    },
    Write {
        at: At,
        bytes: Bytes,
    },
    Resolve {
        text: String,
    },
    NameOf {
        addr: u64,
    },
    ModuleSize {
        name: String,
    },
    Scan {
        pattern: String,
        module: Option<String>,
        protection: String,
        align: Option<(u8, String)>,
        most: u32,
    },
    AddSymbol {
        name: String,
        at: At,
    },
    RemoveSymbol {
        name: String,
    },
    Games,
    OpenGame(Program),
    /// The game to offer when none is open.
    WantGame {
        name: String,
    },
    Count,
    EntryAt {
        index: u32,
    },
    EntryById {
        id: i64,
    },
    EntryByName {
        description: String,
    },
    Child {
        entry: u32,
        index: u32,
    },
    Entry {
        entry: u32,
    },
    ScriptOf {
        entry: u32,
    },
    Set {
        entry: u32,
        change: Change,
    },
    AddEntry,
    RemoveEntry {
        entry: u32,
    },
    /// Whether the script wants to know when the entry is turned on or off.
    WatchEntry {
        entry: u32,
        on: bool,
        off: bool,
    },
    Assemble {
        text: String,
    },
    /// Runs `[DISABLE]` of a script from [`Assemble`](Call::Assemble).
    TakeBack {
        id: u32,
        text: String,
    },
    CheckAssembly {
        text: String,
        enable: bool,
    },
    AddCommand {
        name: String,
    },
    RemoveCommand {
        name: String,
    },
    SetSpeed {
        speed: f64,
    },
    AddHotkey {
        id: u32,
        keys: Vec<u8>,
    },
    RemoveHotkey {
        id: u32,
    },
    Message {
        title: Option<String>,
        text: String,
        buttons: Vec<u8>,
    },
    /// All items of the script's menu, instead of the earlier ones.
    Menu {
        items: Vec<MenuItem>,
    },
    /// Whether the key is held down now.
    KeyState {
        key: u8,
    },
    /// The user is to decide whether this page opens. The script does not wait for it.
    OpenLink {
        address: String,
    },
    /// `closeCE`: the script ends itself.
    End,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryInfo {
    pub id: i64,
    pub index: u32,
    pub description: String,
    pub address: String,
    pub offsets: Vec<String>,
    pub current: Option<u64>,
    pub kind: Type,
    pub value: Option<String>,
    pub active: bool,
    pub parent: Option<u32>,
    pub children: u32,
    pub hex: bool,
    pub signed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Reply {
    /// Done, or for a question: there is nothing.
    Nothing,
    Bool(bool),
    Number(u64),
    Text(String),
    Bytes(Bytes),
    Numbers(Vec<u64>),
    Programs(Vec<(i32, String)>),
    Entry(Box<EntryInfo>),
    /// `false` and the reason, as `autoAssemble` returns it.
    Failed(String),
}

fn bad(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

pub fn send(to: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, message)?;
    let len = frame.len() - 4;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the message is too long"));
    }
    frame[..4].copy_from_slice(&(len as u32).to_le_bytes());
    to.write_all(&frame)
}

/// The next message. An error of the kind `InvalidData` means that the other side does not follow the protocol.
pub fn receive<T: for<'de> Deserialize<'de>>(from: &mut impl Read) -> io::Result<T> {
    let mut len = [0; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(bad("a message is too long"));
    }
    // What was announced takes memory only once it comes.
    let mut body = Vec::new();
    if from.take(len as u64).read_to_end(&mut body)? != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    serde_json::from_slice(&body).map_err(|_| bad("a message makes no sense"))
}

impl Call {
    /// Refuses what is longer than it may be.
    pub fn check(&self) -> Result<(), &'static str> {
        let name = |text: &str| text.len() <= MAX_NAME;
        let at = |at: &At| matches!(at, At::Text(text) if text.len() > MAX_NAME);
        let fits = match self {
            Call::Read { at: a, extent: Extent::Exact(len) | Extent::Text { most: len, .. } } => {
                !at(a) && *len as usize <= MAX_BYTES
            }
            Call::Write { at: a, bytes } => !at(a) && bytes.0.len() <= MAX_BYTES,
            Call::Resolve { text } | Call::ModuleSize { name: text } | Call::RemoveSymbol { name: text } => name(text),
            Call::AddSymbol { name: text, at: a } => name(text) && !at(a),
            Call::Scan { pattern, module, protection, align, most } => {
                pattern.len() <= MAX_TEXT
                    && module.as_deref().is_none_or(name)
                    && name(protection)
                    && align.as_ref().is_none_or(|(_, param)| name(param))
                    && *most as usize <= MAX_FOUND
            }
            Call::OpenGame(Program::Name(text)) | Call::WantGame { name: text } => name(text),
            Call::EntryByName { description } => name(description),
            Call::Set { change, .. } => match change {
                Change::Description(text) | Change::Address(text) => name(text),
                Change::Value(text) => text.len() <= MAX_NAME * 4,
                Change::Offsets(all) => all.len() <= 64 && all.iter().all(|o| name(o)),
                Change::Script(text) => text.len() <= MAX_TEXT,
                Change::Type(_) | Change::Active(_) | Change::Parent(_) => true,
            },
            Call::Assemble { text } | Call::CheckAssembly { text, .. } | Call::TakeBack { text, .. } => {
                text.len() <= MAX_TEXT
            }
            Call::AddCommand { name: text } | Call::RemoveCommand { name: text } => name(text),
            Call::AddHotkey { keys, .. } => (1..=MAX_KEYS).contains(&keys.len()),
            Call::Message { title, text, buttons } => {
                title.as_deref().is_none_or(name) && text.len() <= MAX_PRINT && buttons.len() <= MAX_BUTTONS
            }
            Call::Menu { items } => {
                let one = |i: &MenuItem| {
                    // A character has at most 4 bytes.
                    i.caption.len() <= MAX_CAPTION * 4 && i.depth <= MAX_MENU_DEPTH && i.keys.len() <= MAX_KEYS
                };
                items.len() <= MAX_ITEMS && items.iter().all(one)
            }
            Call::OpenLink { address } => address.len() <= MAX_NAME,
            _ => true,
        };
        if fits { Ok(()) } else { Err("this is longer than Stopar allows") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_survive() {
        let all = Bytes((0..=255).collect());
        let mut wire = Vec::new();
        let message = FromLua::Print { text: all };
        send(&mut wire, &message).unwrap();
        assert_eq!(receive::<FromLua>(&mut wire.as_slice()).unwrap(), message);
        assert!(serde_json::from_str::<Bytes>("\"\u{100}\"").is_err());
    }

    #[test]
    fn a_length_alone_takes_no_memory() {
        let too_long = u32::MAX.to_le_bytes();
        let e = receive::<FromLua>(&mut too_long.as_slice()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        let cut = (MAX_MESSAGE as u32).to_le_bytes();
        let e = receive::<FromLua>(&mut cut.as_slice()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn nonsense_is_an_error_and_never_a_panic() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let calls = [
            FromLua::Call { seq: 7, call: Call::Read { at: At::Text("game.exe+10".into()), extent: Extent::Exact(4) } },
            FromLua::Finished { id: 1, result: Err(Failure { place: None, line: Some(3), text: "x".into() }) },
            FromLua::Call { seq: 8, call: Call::Set { entry: 3, change: Change::Offsets(vec!["10".into()]) } },
        ];
        for call in calls {
            let mut wire = Vec::new();
            send(&mut wire, &call).unwrap();
            for _ in 0..20_000 {
                let mut damaged = wire.clone();
                for _ in 0..1 + next() % 3 {
                    let at = 4 + next() as usize % (damaged.len() - 4);
                    match next() % 3 {
                        0 => damaged[at] = next() as u8,
                        1 => drop(damaged.remove(at)),
                        _ => damaged.insert(at, next() as u8),
                    }
                }
                let len = damaged.len() as u32 - 4;
                damaged[..4].copy_from_slice(&len.to_le_bytes());
                if let Ok(FromLua::Call { call, .. }) = receive::<FromLua>(&mut damaged.as_slice()) {
                    let _ = call.check();
                }
            }
        }
        let deep = "[".repeat(100_000);
        let mut wire = (deep.len() as u32).to_le_bytes().to_vec();
        wire.extend(deep.bytes());
        assert!(receive::<FromLua>(&mut wire.as_slice()).is_err());
    }
}
