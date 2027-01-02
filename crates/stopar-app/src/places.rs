//! Modules of the attached process: names for addresses, and addresses for names.

use crate::holds_code;
use std::{
    ops::Range,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};
use stopar_core::Region;
use stopar_table::{Key, Lookup};
use stopar_target::{
    Bits, Mapping, Memory, Module, ModuleKind, maps, modules,
    modules::{Section, fingerprint},
};

/// What is drawn again and again makes the list of modules be read again at most this often. Whoever asks for one address
/// gets the list as it is now.
pub(crate) const REFRESH: Duration = Duration::from_secs(2);
/// Bytes at the start of a module that tell it from another one at the same address.
const MARK: usize = 1024;

/// Where an address lies.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Place {
    /// Module and offset; such an address is the same after a restart of the game.
    pub module: Option<(Arc<str>, u64)>,
    /// For example `game.exe .data` or `heap 1F49C100000`.
    pub region: String,
}

struct Known {
    module: Module,
    name: Arc<str>,
    sections: Vec<Section>,
    mark: Mark,
}

impl Known {
    /// The section that holds all of it, by offsets from the start of the module.
    fn section(&self, range: Range<u64>) -> Option<&Section> {
        self.sections.iter().find(|s| s.offset <= range.start && range.end <= s.offset.saturating_add(s.size))
    }
}

/// Bytes of the game that a script or a change by hand has replaced.
struct Changed {
    /// `None` for a change by hand.
    owner: Option<Owner>,
    range: Range<u64>,
    /// They were replaced by numbers, not by something that could be code.
    values: bool,
    on: bool,
}

/// Why Lua may not write somewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Closed {
    /// It can run, and in this game only code can.
    Runs,
    /// The game lets all of its memory run, so the rest are reasons why this is no value: a part of a module,
    Module(String),
    /// memory of Stopar or of a script,
    Script,
    /// something that a script or the user has replaced,
    Changed,
    /// memory outside of modules while this module makes code there,
    MakesCode(String),
    /// and what looks unusual in another way.
    Unusual,
}

impl Closed {
    pub fn text(&self) -> String {
        match self {
            Self::Runs => "there is code or other memory that can run".into(),
            Self::Module(part) => format!("there is {part}, which is not for values"),
            Self::Script => "there is memory of Stopar or of a script".into(),
            Self::Changed => "a script or a change by hand has replaced code there".into(),
            Self::MakesCode(name) => format!(
                "this game lets all of its memory run and has {name}, which makes code while it runs, so values outside of \
                 modules cannot be told from code"
            ),
            Self::Unusual => "there is memory that Stopar cannot tell from code in this game".into(),
        }
    }
}

/// Whether the module makes code of the game while that runs. A browser inside of a game does the same for its pages, but
/// nothing of the game is in there, so it does not count.
fn makes_code(name: &str) -> bool {
    const RUNTIMES: [&str; 16] = [
        "mono",
        "libmono",
        "clr.dll",
        "clrjit",
        "coreclr",
        "mscoree",
        "mscorwks",
        "mscorsvr",
        "mscorjit",
        "jvm.dll",
        "lua51",
        "luajit",
        "libluajit",
        "libcoreclr",
        "libjvm",
        "mozjs",
    ];
    let name = name.to_ascii_lowercase();
    RUNTIMES.iter().any(|runtime| name.starts_with(runtime))
}

/// How a module begins. A game can unload it at any time and load another one there.
#[derive(Clone, PartialEq, Eq)]
struct Mark {
    base: u64,
    start: Vec<u8>,
}

impl Mark {
    fn of(memory: &Memory, base: u64) -> Self {
        let mut start = vec![0; MARK];
        let got = memory.read_partial(base, &mut start);
        start.truncate(got);
        Self { base, start }
    }

    fn is_there(&self, memory: &Memory) -> bool {
        let mut now = [0; MARK];
        let got = memory.read_partial(self.base, &mut now);
        got > 0 && now[..got] == self.start[..]
    }
}

/// When the list of modules was read, and of what.
struct LastRead {
    at: Instant,
    /// `None` when it has to be read again in any case.
    of: Option<u64>,
    /// How many times a module in it had no name yet.
    unnamed: (u64, u8),
}

/// A module that is just being loaded gets its name a moment later, and nothing in the maps tells when. So it is looked
/// for so many times more; some modules never get one.
const WAIT_FOR_NAME: u8 = 5;

impl LastRead {
    fn of(of: u64, known: &[Known], before: (u64, u8)) -> Self {
        let has_names = known.iter().all(|k| !k.name.starts_with("unknown_"));
        let times = if has_names {
            0
        } else if before.0 == of {
            before.1.saturating_add(1)
        } else {
            1
        };
        let is_done = has_names || times > WAIT_FOR_NAME;
        Self { at: Instant::now(), of: is_done.then_some(of), unnamed: (of, times) }
    }
}

/// Shared with the thread that freezes values.
pub(crate) struct Places {
    game: Arc<Memory>,
    bits: Bits,
    /// Sorted by address.
    known: RwLock<Vec<Known>>,
    read: Mutex<LastRead>,
    #[cfg(test)]
    reads: std::sync::atomic::AtomicUsize,
    /// Names from scripts with the script they belong to; of two that are the same, the later one counts.
    symbols: RwLock<Vec<Named>>,
    /// The program itself, for `$process`.
    program: String,
    /// What `alloc` of scripts that are on has given them, each allocation on its own. Only there may Lua write to
    /// memory that can run, and Lua of an agent only where the last one says so.
    memory: RwLock<Vec<(Owner, Range<u64>, bool)>>,
    /// All that the helper has allocated in the game, for scripts that are on or were, and for the speed.
    own: RwLock<Vec<Range<u64>>>,
    changed: RwLock<Vec<Changed>>,
    /// What was found in a game that lets all of its memory run.
    open: RwLock<Open>,
}

#[derive(Default)]
struct Open {
    /// Images of programs in memory outside of modules.
    images: Vec<Range<u64>>,
    /// A module that makes code. What it has made stays when it is unloaded.
    runtime: Option<String>,
}

/// Whose a script or a name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Owner {
    /// An entry of the table.
    Entry(Key),
    /// A text that Lua has turned on. Zero is for names that Lua has registered itself.
    Lua(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Symbol {
    /// `None` for memory that all scripts share.
    pub owner: Option<Owner>,
    pub name: String,
    pub addr: u64,
    /// Lua has given it, or a script that Lua has turned on. Only those can Lua change.
    pub by_lua: bool,
    /// Lua of an agent, or its script. It can change only those, and they go with it.
    pub by_agent: bool,
}

/// A name with the module it leads into. Without that module, it leads nowhere.
struct Named {
    symbol: Symbol,
    inside: Option<Mark>,
}

/// Names and addresses for somebody who asks for just this one: a missing module is looked for at once.
pub(crate) struct Now<'a>(pub &'a Places);

/// A name that cannot be taken for a number, a part of an expression or a file. Dots and colons are common in names
/// such as `giveitem.main`.
fn is_plain_name(name: &str) -> bool {
    let first = name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_');
    let all = name.chars().all(|c| c.is_alphanumeric() || "_.:".contains(c));
    let number = name.chars().all(|c| c.is_ascii_hexdigit());
    // A module that is not loaded yet.
    let lower = name.to_ascii_lowercase();
    let file = [".exe", ".dll", ".so"].iter().any(|end| lower.ends_with(end)) || lower.contains(".so.");
    first && all && !number && !file
}

impl Places {
    /// `program` is the file name of the program.
    pub fn new(memory: Arc<Memory>, bits: Bits, maps: &[Mapping], program: &str) -> Self {
        let known = read(&memory, maps);
        let open = RwLock::new(Open::default());
        find_open(&memory, maps, &known, &open);
        let read = Mutex::new(LastRead::of(fingerprint(maps), &known, (0, 0)));
        Self {
            game: memory,
            bits,
            known: RwLock::new(known),
            read,
            #[cfg(test)]
            reads: 1.into(),
            symbols: RwLock::default(),
            program: program.to_owned(),
            memory: RwLock::default(),
            own: RwLock::default(),
            changed: RwLock::default(),
            open,
        }
    }

    /// The helper has allocated this, and from now on it is never taken for values of the game.
    pub fn add_own(&self, range: Range<u64>) {
        self.own.write().unwrap().push(range);
    }

    /// The helper has freed it, so the game may use the addresses again.
    pub fn forget_own(&self, start: u64) {
        self.own.write().unwrap().retain(|range| range.start != start);
    }

    /// These bytes of the game are being replaced. `values` tells that there are only numbers now.
    pub fn add_changed(&self, owner: Option<Owner>, range: Range<u64>, values: bool) {
        let mut changed = self.changed.write().unwrap();
        // The same script turned on and off again and again.
        changed.retain(|c| c.owner != owner || c.range != range);
        changed.push(Changed { owner, range, values, on: true });
    }

    /// The change by hand was taken back.
    pub fn take_back(&self, addr: u64) {
        let mut changed = self.changed.write().unwrap();
        changed.iter_mut().filter(|c| c.owner.is_none() && c.range.start == addr).for_each(|c| c.on = false);
    }

    /// The same for all of them, because the helper has ended.
    pub fn all_taken_back(&self) {
        self.changed.write().unwrap().iter_mut().filter(|c| c.owner.is_none()).for_each(|c| c.on = false);
    }

    /// Whether this game lets all of its memory run, so that the rights say nothing about code.
    pub fn all_memory_runs(&self, maps: &[Mapping]) -> bool {
        all_memory_runs(maps, &self.known.read().unwrap())
    }

    /// Why Lua may not write there, or `None` for values. `maps` are as new as possible.
    ///
    /// In most games it is the rights that tell. A 32-bit game in Wine that does not know data that cannot run has none
    /// of them, and there only what is known to be no code is for values.
    pub fn closed_to_lua(&self, maps: &[Mapping], addr: u64, len: usize) -> Option<Closed> {
        if !holds_code(maps, addr, len, true) {
            return None;
        }
        // A module may have been loaded there a moment ago.
        self.look_again(Some(maps), Duration::ZERO);
        let known = self.known.read().unwrap();
        if !all_memory_runs(maps, &known) {
            return Some(Closed::Runs);
        }
        let here = addr..addr.saturating_add(len as u64);
        let overlaps = |r: &Range<u64>| r.start < here.end && here.start < r.end;
        if self.own.read().unwrap().iter().any(overlaps) {
            return Some(Closed::Script);
        }
        // Only what the game itself can write, without a gap, and where its 32-bit code can reach it.
        let unusual = || {
            let mut at = here.start;
            for m in &maps[maps.partition_point(|m| m.end <= here.start)..] {
                if at >= here.end || !m.contains(at) || !m.read || !m.write {
                    break;
                }
                at = m.end;
            }
            (at < here.end || here.end > 1 << 32).then_some(Closed::Unusual)
        };
        let changed = self.changed.read().unwrap();
        if changed.iter().any(|c| c.on && overlaps(&c.range)) {
            return Some(Closed::Changed);
        }
        // Windows does not give the rest of the last block to anybody else, but Stopar puts code there.
        let whole = |k: &Known| k.module.base..k.module.base.saturating_add(k.module.size).next_multiple_of(0x1_0000);
        if let Some(k) = known.iter().find(|k| overlaps(&whole(k))) {
            let inside = here.start.checked_sub(k.module.base).map(|from| from..from + len as u64);
            let section = inside.and_then(|range| k.section(range));
            return match section {
                // Only what the loader knows is surely laid out as its header says.
                Some(section) if section.is_data && k.module.in_loader => unusual(),
                Some(section) => Some(Closed::Module(format!("{} {}", k.name, section.name))),
                None => Some(Closed::Module(k.name.to_string())),
            };
        }
        // Around code that was replaced in such memory, there is more of it, also once it is back.
        let pages = |r: &Range<u64>| r.start & !0xfff..r.end.next_multiple_of(0x1000);
        if changed.iter().any(|c| !c.values && overlaps(&pages(&c.range))) {
            return Some(Closed::Changed);
        }
        let open = self.open.read().unwrap();
        let file = maps.get(maps.partition_point(|m| m.end <= addr)).is_some_and(Mapping::is_file);
        if unusual().is_some() || file || open.images.iter().any(overlaps) {
            return Some(Closed::Unusual);
        }
        open.runtime.clone().map(Closed::MakesCode)
    }

    /// A script has been turned on. `by_agent` if it belongs to Lua of an agent that runs.
    pub fn add_memory(&self, owner: Owner, allocations: &[Range<u64>], by_agent: bool) {
        self.memory.write().unwrap().extend(allocations.iter().map(|range| (owner, range.clone(), by_agent)));
        self.turn_changed(true, |o| o == owner);
    }

    /// The script is being turned off. Once this returns, nothing is being written there and nothing will be, also
    /// when the memory itself stays in the game.
    pub fn forget_memory(&self, which: impl Fn(Owner) -> bool) {
        self.memory.write().unwrap().retain(|(owner, ..)| !which(*owner));
        self.turn_changed(false, which);
    }

    fn turn_changed(&self, on: bool, which: impl Fn(Owner) -> bool) {
        let mut changed = self.changed.write().unwrap();
        changed.iter_mut().filter(|c| c.owner.is_some_and(&which)).for_each(|c| c.on = on);
    }

    /// Runs `write` only if all of the bytes lie in one allocation of a script that is on, and stays so meanwhile. With
    /// `for_agent` only one that belongs to Lua of the agent.
    pub fn in_script_memory<T>(&self, addr: u64, len: usize, for_agent: bool, write: impl FnOnce() -> T) -> Option<T> {
        let memory = self.memory.read().unwrap();
        let end = addr.checked_add(len as u64)?;
        let inside = len > 0
            && memory
                .iter()
                .any(|(_, range, by_agent)| range.start <= addr && end <= range.end && (*by_agent || !for_agent));
        inside.then(write)
    }

    pub fn add_symbol(&self, symbol: Symbol) {
        let inside = find(&self.known.read().unwrap(), symbol.addr).map(|k| k.mark.clone());
        let mut symbols = self.symbols.write().unwrap();
        symbols.retain(|n| n.symbol.owner != symbol.owner || !n.symbol.name.eq_ignore_ascii_case(&symbol.name));
        symbols.push(Named { symbol, inside });
    }

    pub fn count_symbols(&self) -> usize {
        self.symbols.read().unwrap().len()
    }

    pub fn keep_symbols(&self, keep: impl Fn(&Symbol) -> bool) {
        self.symbols.write().unwrap().retain(|n| keep(&n.symbol));
    }

    fn symbol(&self, name: &str) -> Option<u64> {
        let symbols = self.symbols.read().unwrap();
        let found = symbols.iter().rev().find(|n| n.symbol.name.eq_ignore_ascii_case(name))?;
        self.leads_somewhere(found).then_some(found.symbol.addr)
    }

    /// Whether the module that the name leads into is still the same one.
    fn leads_somewhere(&self, named: &Named) -> bool {
        named.inside.as_ref().is_none_or(|mark| mark.is_there(&self.game))
    }

    /// Whether Lua may give the name to the address: `true` if it has to be added, `false` if somebody else has given
    /// it to the same address already, which stays theirs. Otherwise why not. `own` is the script that names it.
    /// Entries of the table, frozen values and scripts of the user count on what names and addresses mean now. For Lua of
    /// an agent, also names from Lua of the user are of somebody else.
    pub fn check_lua_name(&self, name: &str, addr: u64, own: Option<Owner>, agent: bool) -> Result<bool, String> {
        let modules: Vec<(String, u64)> =
            self.known.read().unwrap().iter().map(|k| (k.module.name.clone(), k.module.base)).collect();
        let same = |n: &str| n.eq_ignore_ascii_case(name);
        if let Some((_, base)) = modules.iter().find(|(n, _)| same(n)) {
            // `registerSymbol('game.exe', getAddress('game.exe'))` is common and changes nothing.
            return if *base == addr { Ok(false) } else { Err(format!("{name} is a module, Lua cannot change it")) };
        }
        if !is_plain_name(name) {
            return Err(format!("{name} cannot be a name for an address, because it has another meaning in addresses"));
        }
        // `My` would turn `My-Game.exe+10` into a difference as soon as the module is not loaded.
        let begins = |n: &String| {
            let rest = n.get(..name.len()).filter(|head| same(head)).map(|_| &n[name.len()..]);
            rest.is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
        };
        if let Some((module, _)) = modules.iter().find(|(n, _)| begins(n)) {
            return Err(format!("{name} is the beginning of the module {module}, Lua cannot give it to an address"));
        }
        let symbols = self.symbols.read().unwrap();
        let foreign = |s: &&Symbol| {
            let theirs = if agent { s.by_agent } else { s.by_lua };
            same(&s.name) && !theirs && (own.is_none() || s.owner != own)
        };
        match symbols.iter().rev().map(|n| &n.symbol).find(foreign) {
            Some(s) if s.addr == addr => Ok(false),
            Some(_) => Err(format!("{name} is a name of a script in the table, Lua cannot change it")),
            None => Ok(true),
        }
    }

    /// Removes a name that Lua has given. One of somebody else is an error, one that does not exist is not.
    pub fn forget_lua_name(&self, name: &str, agent: bool) -> Result<(), String> {
        let module = |k: &Known| k.module.name.eq_ignore_ascii_case(name);
        if name.eq_ignore_ascii_case("$process") || self.known.read().unwrap().iter().any(module) {
            return Err(format!("{name} is a module, Lua cannot change it"));
        }
        let mut symbols = self.symbols.write().unwrap();
        let same = |s: &Symbol| s.name.eq_ignore_ascii_case(name);
        if symbols.iter().map(|n| &n.symbol).any(|s| same(s) && !(if agent { s.by_agent } else { s.by_lua })) {
            return Err(format!("{name} is a name of a script in the table, Lua cannot change it"));
        }
        symbols.retain(|n| !same(&n.symbol));
        Ok(())
    }

    /// The name a script gave to the address.
    pub fn symbol_at(&self, addr: u64) -> Option<String> {
        let symbols = self.symbols.read().unwrap();
        symbols.iter().rev().find(|n| n.symbol.addr == addr).map(|n| n.symbol.name.clone())
    }

    /// The module of the program itself.
    pub fn program(&self) -> Option<Module> {
        let known = self.known.read().unwrap();
        let named = known.iter().map(|k| &k.module).filter(|m| m.name.eq_ignore_ascii_case(&self.program));
        named.min_by_key(|m| !m.in_loader).cloned()
    }

    pub fn module_named(&self, name: &str) -> Option<Module> {
        if name.eq_ignore_ascii_case("$process") {
            return self.program();
        }
        let base = self.name(name)?;
        self.known.read().unwrap().iter().map(|k| &k.module).find(|m| m.base == base).cloned()
    }

    /// Reads the list of modules again if one may have been loaded or unloaded and it was not read for `patience`.
    /// Returns whether it was read.
    pub fn look_again(&self, maps: Option<&[Mapping]>, patience: Duration) -> bool {
        // Only one thread at a time. One that can wait goes on with what is known.
        let mut last = match self.read.try_lock() {
            Ok(last) => last,
            Err(_) if !patience.is_zero() => return false,
            Err(_) => self.read.lock().unwrap(),
        };
        if last.at.elapsed() < patience {
            return false;
        }
        let new;
        let maps = match maps {
            Some(maps) => maps,
            None => {
                new = maps::read(self.game.pid()).unwrap_or_default();
                &new
            }
        };
        let of = fingerprint(maps);
        last.at = Instant::now();
        if last.of == Some(of) {
            return false;
        }
        #[cfg(test)]
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let found = read(&self.game, maps);
        if found.is_empty() {
            return false;
        }
        *last = LastRead::of(of, &found, last.unnamed);
        find_open(&self.game, maps, &found, &self.open);
        *self.known.write().unwrap() = found;
        true
    }

    /// Something that was known is no longer in the game, so the next look reads the list in any case.
    fn is_gone(&self) {
        if let Ok(mut last) = self.read.try_lock() {
            last.of = None;
        }
    }

    /// Whether the module is still the one that was found.
    fn is_there(&self, known: &Known) -> bool {
        let there = known.mark.is_there(&self.game);
        if !there {
            self.is_gone();
        }
        there
    }

    /// The module at the address, if it is still there.
    fn at<'a>(&self, known: &'a [Known], addr: u64) -> Option<&'a Known> {
        find(known, addr).filter(|k| self.is_there(k))
    }

    /// Modules that their name leads to, sorted by address.
    pub fn modules(&self) -> Vec<Module> {
        let all: Vec<Module> = self.known.read().unwrap().iter().map(|k| k.module.clone()).collect();
        all.into_iter().filter(|m| self.name(&m.name) == Some(m.base)).collect()
    }

    /// Memory of all modules.
    pub fn static_regions(&self) -> Vec<Region> {
        let known = self.known.read().unwrap();
        stopar_core::merge_regions(known.iter().map(|k| region(&k.module)).collect())
    }

    /// Modules whose name contains the text.
    pub fn regions_named(&self, text: &str) -> Vec<Region> {
        let text = text.to_ascii_lowercase();
        let known = self.known.read().unwrap();
        let named = known.iter().filter(|k| k.name.to_ascii_lowercase().contains(&text));
        stopar_core::merge_regions(named.map(|k| region(&k.module)).collect())
    }

    pub fn module(&self, addr: u64) -> Option<(Arc<str>, u64)> {
        let known = self.known.read().unwrap();
        self.at(&known, addr).map(|k| (k.name.clone(), addr - k.module.base))
    }

    /// Bitness of the module at the address.
    pub fn bits_of(&self, addr: u64) -> Option<Bits> {
        find(&self.known.read().unwrap(), addr).map(|k| k.module.bits)
    }

    /// `maps` are passed in, so that many places need them only once.
    pub fn place(&self, addr: u64, maps: &[Mapping]) -> Place {
        let known = self.known.read().unwrap();
        if let Some(k) = self.at(&known, addr) {
            let offset = addr - k.module.base;
            let section = k.section(offset..offset + 1);
            let region = match section {
                Some(section) => format!("{} {}", k.name, section.name),
                None => k.name.to_string(),
            };
            return Place { module: Some((k.name.clone(), offset)), region };
        }
        let mapping = maps.get(maps.partition_point(|m| m.end <= addr)).filter(|m| m.contains(addr));
        let region = match mapping {
            None => String::new(),
            Some(m) if m.path.starts_with("[stack") => "stack".into(),
            Some(m) => match m.file_name() {
                Some(name) => name.to_owned(),
                None => format!("heap {:X}", m.start),
            },
        };
        Place { module: None, region }
    }
}

fn region(module: &Module) -> Region {
    Region { start: module.base, end: module.base.saturating_add(module.size) }
}

fn read(memory: &Memory, maps: &[Mapping]) -> Vec<Known> {
    let mut known: Vec<Known> = modules::list(memory, maps)
        .into_iter()
        .map(|module| Known {
            name: module.name.as_str().into(),
            sections: if module.kind == ModuleKind::Pe { modules::sections(memory, &module) } else { Vec::new() },
            mark: Mark::of(memory, module.base),
            module,
        })
        .collect();
    known.sort_by_key(|k| k.module.base);
    known
}

fn all_memory_runs(maps: &[Mapping], known: &[Known]) -> bool {
    let modules: Vec<_> = known.iter().map(|k| (&k.module, &k.sections[..])).collect();
    modules::all_memory_runs(maps, &modules)
}

/// Looks for what matters only in a game that lets all of its memory run.
fn find_open(memory: &Memory, maps: &[Mapping], known: &[Known], open: &RwLock<Open>) {
    let images = if all_memory_runs(maps, known) { modules::images_in(memory, maps) } else { Vec::new() };
    let runtime = known.iter().find(|k| makes_code(&k.name)).map(|k| k.name.to_string());
    let mut open = open.write().unwrap();
    open.images = images;
    open.runtime = runtime.or(open.runtime.take());
}

fn find(known: &[Known], addr: u64) -> Option<&Known> {
    let before = known.partition_point(|k| k.module.base <= addr);
    known[..before].last().filter(|k| addr - k.module.base < k.module.size)
}

impl Lookup for Places {
    fn name(&self, name: &str) -> Option<u64> {
        if name.eq_ignore_ascii_case("$process") {
            return self.program().map(|m| m.base);
        }
        self.symbol(name).or_else(|| {
            let known = self.known.read().unwrap();
            let hits = known.iter().filter(|k| k.module.name.eq_ignore_ascii_case(name) && self.is_there(k));
            // One known to the loader takes precedence, as in `modules::find`.
            hits.map(|k| &k.module).min_by_key(|m| !m.in_loader).map(|m| m.base)
        })
    }

    fn renew(&self) -> bool {
        self.look_again(None, REFRESH)
    }

    fn prefix(&self, text: &str) -> Option<(usize, u64)> {
        const PROGRAM: &str = "$process";
        if text.get(..PROGRAM.len()).is_some_and(|head| head.eq_ignore_ascii_case(PROGRAM)) {
            return self.program().map(|m| (PROGRAM.len(), m.base));
        }
        let known = self.known.read().unwrap();
        let starts = |m: &&Module| text.get(..m.name.len()).is_some_and(|head| head.eq_ignore_ascii_case(&m.name));
        let named = known.iter().filter(|k| !k.name.is_empty() && starts(&&k.module) && self.is_there(k));
        let longest = named.map(|k| &k.module);
        let module = longest.max_by_key(|m| (m.name.len(), m.in_loader)).map(|m| (m.name.len(), m.base));
        let symbols = self.symbols.read().unwrap();
        let starts = |n: &&Named| {
            let name = &n.symbol.name;
            text.get(..name.len()).is_some_and(|head| head.eq_ignore_ascii_case(name)) && self.leads_somewhere(n)
        };
        let symbol = symbols
            .iter()
            .filter(starts)
            .map(|n| &n.symbol)
            .max_by_key(|s| s.name.len())
            .map(|s| (s.name.len(), s.addr));
        symbol.max(module)
    }

    fn pointer(&self, addr: u64) -> Option<u64> {
        match self.bits {
            Bits::B64 => self.game.read_u64(addr).ok(),
            Bits::B32 => self.game.read_u32(addr).ok().map(u64::from),
        }
    }
}

impl Lookup for Now<'_> {
    fn name(&self, name: &str) -> Option<u64> {
        self.0.name(name)
    }

    fn prefix(&self, text: &str) -> Option<(usize, u64)> {
        self.0.prefix(text)
    }

    fn renew(&self) -> bool {
        self.0.look_again(None, Duration::ZERO)
    }

    fn pointer(&self, addr: u64) -> Option<u64> {
        self.0.pointer(addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Config, Error, Fields, Live, Origin, Reply, Selection, Session, ValueKind, core};
    use std::ffi::{CStr, CString, c_void};

    /// The library of the test program, loaded into this process like a map into a game.
    struct Library(*mut c_void);

    impl Library {
        fn load() -> Self {
            let file = CString::new(stopar_testprogs::late_linux64().unwrap()).unwrap();
            // SAFETY: the library only has data and a function.
            let library = unsafe { libc::dlopen(file.as_ptr(), libc::RTLD_NOW) };
            assert!(!library.is_null());
            Self(library)
        }

        fn at(&self, name: &CStr) -> u64 {
            // SAFETY: the library is loaded.
            unsafe { libc::dlsym(self.0, name.as_ptr()) as u64 }
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: nothing uses it any more.
            assert_eq!(unsafe { libc::dlclose(self.0) }, 0);
        }
    }

    fn resolve(session: &mut Session, origin: Origin, text: &str) -> Option<u64> {
        match session.execute(origin, Command::Resolve { text: text.into() }) {
            Ok(Reply::Evaluated(addr, _)) => Some(addr),
            Err(Error::Address(_)) => None,
            other => panic!("{text}: {other:?}"),
        }
    }

    /// Everything that turns a name into an address or back, with a library that comes and goes. In one test, because all
    /// of them share this process.
    #[test]
    fn a_library_that_comes_later_is_found_everywhere() {
        const INT: ValueKind = ValueKind::Number(core::Kind::Bytes4);
        let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
        session.execute(Origin::User, Command::Attach { pid: std::process::id() as i32 }).unwrap();
        let places = session.target().unwrap().places.clone();
        let reads = || places.reads.load(std::sync::atomic::Ordering::Relaxed);
        let name = "late64.so";
        let add = |session: &mut Session, address: String| {
            let fields = Fields { description: "x".into(), address, offsets: vec![], kind: INT };
            match session.execute(Origin::User, Command::AddEntry { parent: None, fields }) {
                Ok(Reply::Added(keys)) => keys[0],
                other => panic!("{other:?}"),
            }
        };
        let keys: Vec<Key> = (0..200).map(|i| add(&mut session, format!("{name}+{i:X}"))).collect();
        let draw =
            |session: &mut Session| match session.execute(Origin::User, Command::EntryValues { keys: keys.clone() }) {
                Ok(Reply::Values(all)) => all,
                other => panic!("{other:?}"),
            };
        // A table full of addresses in a library that is not there does not read the list each time it is drawn.
        let (begin, before) = (Instant::now(), reads());
        for _ in 0..200 {
            assert!(
                draw(&mut session).iter().all(|v| matches!(&v.live, Live::Problem(why) if why.contains("not loaded")))
            );
        }
        let most = 1 + begin.elapsed().as_secs() as usize / REFRESH.as_secs() as usize;
        assert!(reads() - before <= most, "{} times in {:?}", reads() - before, begin.elapsed());

        // The program itself, in both ways to write it.
        let program = places.program().unwrap().base;
        for text in ["$process+10", "\"$process\"+10"] {
            assert_eq!(resolve(&mut session, Origin::Agent, text), Some(program + 0x10), "{text}");
        }

        let mut last = 0;
        for _ in 0..3 {
            for origin in [Origin::User, Origin::Agent, Origin::Lua] {
                assert_eq!(resolve(&mut session, origin, &format!("{name}+10")), None, "{origin:?}");
            }
            let library = Library::load();
            let value = library.at(c"late_value");
            // Without a wait, however it is written and whoever asks.
            let Ok(Reply::Modules(all)) = session.execute(Origin::User, Command::ListModules) else { panic!() };
            let base = all.iter().find(|m| m.name == name).unwrap().base;
            let offset = value - base;
            for origin in [Origin::User, Origin::Agent, Origin::Lua] {
                for text in [format!("{name}+{offset:X}"), format!("\"{name}\"+{offset:X}")] {
                    assert_eq!(resolve(&mut session, origin, &text), Some(value), "{origin:?} {text}");
                }
                let Ok(Reply::Name(known)) = session.execute(origin, Command::NameOf { addr: value }) else { panic!() };
                assert_eq!(known, format!("{name}+{offset:X}"));
            }
            let jump = Command::Assemble { addr: base, text: format!("jmp {name}+40") };
            let Ok(Reply::Bytes(jump)) = session.execute(Origin::User, jump) else { panic!() };
            assert_eq!(jump, [0xeb, 0x3e], "a script knows the name");
            let exact = Command::FirstScan {
                value_type: core::ValueType::Number(core::Kind::Bytes4),
                compare: core::Compare::Exact("1000".into()),
                float_match: core::FloatMatch::Rounded,
                step: None,
                selection: Selection { from: value, to: value + 4, ..Selection::default() },
            };
            session.execute(Origin::User, exact).unwrap();
            session.execute(Origin::User, Command::WaitJob { time: Duration::from_secs(30) }).unwrap();
            let Ok(Reply::Results(rows)) = session.execute(Origin::User, Command::Results { offset: 0, limit: 5 })
            else {
                panic!()
            };
            assert_eq!(rows[0].place.module, Some((name.into(), offset)));
            // An address in it needs no pointer, and the table keeps it by its name.
            let paths = Command::FindPaths { addr: value, kind: INT, name: "x".into(), options: None, last: None };
            assert!(matches!(session.execute(Origin::User, paths), Err(Error::Static { .. })));
            let kept = Command::AddAddresses { parent: None, addresses: vec![(value, INT)] };
            session.execute(Origin::User, kept).unwrap();
            assert_eq!(session.table.table.entries().last().unwrap().address, format!("\"{name}\"+{offset:X}"));
            let start = Instant::now();
            while draw(&mut session)[0].address.is_none() {
                assert!(start.elapsed() < 2 * REFRESH, "the table does not follow");
                std::thread::sleep(Duration::from_millis(20));
            }
            let named = |addr| Symbol { owner: None, name: "late_symbol".into(), addr, by_lua: false, by_agent: false };
            places.add_symbol(named(value));
            assert_eq!(resolve(&mut session, Origin::User, "late_symbol+4"), Some(value + 4));

            // Nobody gets the old address, not even what is drawn and what a script has named.
            drop(library);
            assert!(draw(&mut session).iter().all(|v| v.address.is_none()));
            assert_eq!(resolve(&mut session, Origin::User, "late_symbol"), None);
            assert_eq!(places.module(value), None);
            places.keep_symbols(|_| false);
            if last == 0 {
                // So that it is loaded elsewhere.
                // SAFETY: a new mapping at a free address.
                unsafe {
                    let how = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE;
                    libc::mmap(base as *mut c_void, 4096, libc::PROT_READ, how, -1, 0);
                }
            }
            last = value;
        }
    }
}
