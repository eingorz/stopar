//! Modules of the attached process: names for addresses, and addresses for names.

use std::{
    ops::Range,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};
use stopar_core::Region;
use stopar_table::{Key, Lookup};
use stopar_target::{Bits, Mapping, Memory, Module, ModuleKind, maps, modules};

/// A name that is missing makes the list be read again, but not more often than this.
const REFRESH: Duration = Duration::from_secs(2);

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
    sections: Vec<(String, u64, u64)>,
}

/// Shared with the thread that freezes values.
pub(crate) struct Places {
    game: Arc<Memory>,
    bits: Bits,
    /// Sorted by address.
    known: RwLock<Vec<Known>>,
    read: Mutex<Instant>,
    /// Names from scripts with the script they belong to; of two that are the same, the later one counts.
    symbols: RwLock<Vec<Symbol>>,
    /// The program itself, for `$process`.
    program: String,
    /// What `alloc` of scripts that are on has given them, each allocation on its own. Only there may Lua write to
    /// memory that can run, and Lua of an agent only where the last one says so.
    memory: RwLock<Vec<(Owner, Range<u64>, bool)>>,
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
        let known = RwLock::new(read(&memory, maps));
        Self {
            game: memory,
            bits,
            known,
            read: Mutex::new(Instant::now()),
            symbols: RwLock::default(),
            program: program.to_owned(),
            memory: RwLock::default(),
        }
    }

    /// A script has been turned on. `by_agent` if it belongs to Lua of an agent that runs.
    pub fn add_memory(&self, owner: Owner, allocations: &[Range<u64>], by_agent: bool) {
        self.memory.write().unwrap().extend(allocations.iter().map(|range| (owner, range.clone(), by_agent)));
    }

    /// The script is being turned off. Once this returns, nothing is being written there and nothing will be, also
    /// when the memory itself stays in the game.
    pub fn forget_memory(&self, which: impl Fn(Owner) -> bool) {
        self.memory.write().unwrap().retain(|(owner, ..)| !which(*owner));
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
        let mut symbols = self.symbols.write().unwrap();
        symbols.retain(|s| s.owner != symbol.owner || !s.name.eq_ignore_ascii_case(&symbol.name));
        symbols.push(symbol);
    }

    pub fn count_symbols(&self) -> usize {
        self.symbols.read().unwrap().len()
    }

    pub fn keep_symbols(&self, keep: impl Fn(&Symbol) -> bool) {
        self.symbols.write().unwrap().retain(keep);
    }

    fn symbol(&self, name: &str) -> Option<u64> {
        let symbols = self.symbols.read().unwrap();
        symbols.iter().rev().find(|s| s.name.eq_ignore_ascii_case(name)).map(|s| s.addr)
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
        match symbols.iter().rev().find(foreign) {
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
        if symbols.iter().any(|s| same(s) && !(if agent { s.by_agent } else { s.by_lua })) {
            return Err(format!("{name} is a name of a script in the table, Lua cannot change it"));
        }
        symbols.retain(|s| !same(s));
        Ok(())
    }

    /// The name a script gave to the address.
    pub fn symbol_at(&self, addr: u64) -> Option<String> {
        let symbols = self.symbols.read().unwrap();
        symbols.iter().rev().find(|s| s.addr == addr).map(|s| s.name.clone())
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

    fn refresh(&self) -> bool {
        // Only one thread at a time, the others go on with what is known.
        let Ok(mut last) = self.read.try_lock() else { return false };
        if last.elapsed() < REFRESH {
            return false;
        }
        let found = maps::read(self.game.pid()).map(|maps| read(&self.game, &maps)).unwrap_or_default();
        let changed = !found.is_empty();
        if changed {
            *self.known.write().unwrap() = found;
        }
        *last = Instant::now();
        changed
    }

    /// Reads the list of modules again.
    pub fn reload(&self) {
        let found = maps::read(self.game.pid()).map(|maps| read(&self.game, &maps)).unwrap_or_default();
        if !found.is_empty() {
            *self.known.write().unwrap() = found;
        }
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
        find(&known, addr).map(|k| (k.name.clone(), addr - k.module.base))
    }

    /// Bitness of the module at the address.
    pub fn bits_of(&self, addr: u64) -> Option<Bits> {
        find(&self.known.read().unwrap(), addr).map(|k| k.module.bits)
    }

    /// `maps` are passed in, so that many places need them only once.
    pub fn place(&self, addr: u64, maps: &[Mapping]) -> Place {
        let known = self.known.read().unwrap();
        if let Some(k) = find(&known, addr) {
            let offset = addr - k.module.base;
            let section = k.sections.iter().find(|(_, start, size)| (*start..start + size).contains(&offset));
            let region = match section {
                Some((section, ..)) => format!("{} {section}", k.name),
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
            module,
        })
        .collect();
    known.sort_by_key(|k| k.module.base);
    known
}

fn find(known: &[Known], addr: u64) -> Option<&Known> {
    let before = known.partition_point(|k| k.module.base <= addr);
    known[..before].last().filter(|k| addr - k.module.base < k.module.size)
}

impl Lookup for Places {
    fn name(&self, name: &str) -> Option<u64> {
        let look = || {
            let known = self.known.read().unwrap();
            let hits = known.iter().map(|k| &k.module).filter(|m| m.name.eq_ignore_ascii_case(name));
            // One known to the loader takes precedence, as in `modules::find`.
            hits.min_by_key(|m| !m.in_loader).map(|m| m.base)
        };
        if name.eq_ignore_ascii_case("$process") {
            return self.program().map(|m| m.base);
        }
        self.symbol(name).or_else(look).or_else(|| if self.refresh() { look() } else { None })
    }

    fn prefix(&self, text: &str) -> Option<(usize, u64)> {
        let known = self.known.read().unwrap();
        let starts = |m: &&Module| text.get(..m.name.len()).is_some_and(|head| head.eq_ignore_ascii_case(&m.name));
        let longest = known.iter().map(|k| &k.module).filter(|m| !m.name.is_empty()).filter(starts);
        let module = longest.max_by_key(|m| (m.name.len(), m.in_loader)).map(|m| (m.name.len(), m.base));
        let symbols = self.symbols.read().unwrap();
        let starts = |s: &&Symbol| text.get(..s.name.len()).is_some_and(|head| head.eq_ignore_ascii_case(&s.name));
        let symbol = symbols.iter().filter(starts).max_by_key(|s| s.name.len()).map(|s| (s.name.len(), s.addr));
        symbol.max(module)
    }

    fn pointer(&self, addr: u64) -> Option<u64> {
        match self.bits {
            Bits::B64 => self.game.read_u64(addr).ok(),
            Bits::B32 => self.game.read_u32(addr).ok().map(u64::from),
        }
    }
}
