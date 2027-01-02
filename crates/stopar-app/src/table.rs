//! The address table of the session: its file, edits that can be undone, and live values of entries.

use crate::{
    Error, Origin,
    freeze::{Path as AddressPath, Paused, follow},
    lua,
    places::Places,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use stopar_table::{
    AddressError, Entry, EntryKind, Fields, Key, Lookup, Stamp, Table, ValueKind, is_relative, resolve,
};

/// How long a value is marked after it changes.
const CHANGED_FOR: Duration = Duration::from_millis(1500);
/// Versions of the table for undo. They share nothing, so their size is limited as well.
const MAX_UNDO: usize = 100;
const MAX_UNDO_BYTES: usize = 64 << 20;
/// Steps of agents in a row. Older ones become one, so that they do not push out what the user did before.
const MAX_AGENT_STEPS: usize = 20;

#[derive(Debug, Clone)]
pub struct TableInfo {
    /// `None` for a table that has not been saved yet.
    pub path: Option<PathBuf>,
    /// There are changes that are not in the file.
    pub modified: bool,
    /// Each entry before its children.
    pub entries: Arc<Vec<Entry>>,
    /// Entries that Stopar keeps in the file but cannot use yet.
    pub unsupported: usize,
    /// The table has a Lua script of its own.
    pub has_lua: bool,
    /// Lua is in the table at all, also only in one of its entries.
    pub lua: bool,
    /// Why entries with Lua cannot be used.
    reasons: Reasons,
    /// Changes with every edit.
    pub version: u64,
}

type Reasons = Arc<HashMap<Key, String>>;

impl TableInfo {
    /// Why Stopar cannot use the entry.
    pub fn unsupported(&self, entry: &Entry) -> Option<String> {
        match &entry.kind {
            EntryKind::Group | EntryKind::Value(_) => None,
            EntryKind::Script { .. } => self.reasons.get(&entry.key).cloned(),
            EntryKind::Unknown(name) => Some(format!("Type {name} is not supported")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Live {
    /// A script that is on.
    Enabled,
    /// Groups, scripts that are off and entries that are not supported have no value, nor does anything without a process.
    Nothing,
    Value {
        text: String,
        /// It is different than a moment ago.
        changed: bool,
    },
    /// What to tell the user, for example that a module is not loaded.
    Problem(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryValue {
    pub key: Key,
    pub address: Option<u64>,
    pub live: Live,
    pub frozen: bool,
    /// It is frozen, but Stopar does not write there now, and why.
    pub paused: Option<&'static str>,
}

struct Seen {
    bytes: Vec<u8>,
    changed: Option<Instant>,
}

/// The table before an edit.
struct Step {
    time: u64,
    before: Table,
    from: Origin,
}

#[derive(Default)]
pub(crate) struct OpenTable {
    pub table: Table,
    path: Option<PathBuf>,
    stamp: Option<Stamp>,
    /// The table as it is in the file.
    saved: Table,
    undo: Vec<Step>,
    version: u64,
    seen: HashMap<Key, Seen>,
    /// The script whose text was changed last, and when. While it is being written, all of that is one edit.
    script: Option<(Key, u64)>,
    /// The next edit continues the last one.
    join: bool,
    /// Who edits now. All edits of Lua in a row are one step for undo, and so are those of agents.
    pub from: Origin,
    /// The game was changed since the last edit, which begins a new step for agents.
    pub apart: bool,
    /// The next edit is a step of its own, also among others of an agent: it changes or removes what was there.
    pub single: bool,
    /// Whose the last edit was, and when. Others of an agent may join it only while it is not a step of its own.
    row: Option<(Origin, u64)>,
    /// With the version they belong to.
    reasons: RefCell<Option<(u64, Reasons)>>,
}

impl OpenTable {
    pub fn open(&mut self, path: &Path) -> Result<(), Error> {
        let (source, stamp) = stopar_table::read(path)?;
        let table = Table::parse(source)?;
        let version = self.version + 1;
        *self = Self {
            saved: table.clone(),
            table,
            path: Some(path.to_owned()),
            stamp: Some(stamp),
            version,
            ..Self::default()
        };
        Ok(())
    }

    pub fn reset(&mut self) {
        *self = Self { version: self.version + 1, ..Self::default() };
    }

    pub fn modified(&self) -> bool {
        self.table.source() != self.saved.source()
    }

    pub fn save(&mut self, path: Option<&Path>, overwrite: bool) -> Result<(), Error> {
        let target = path.or(self.path.as_deref()).ok_or(Error::NoFile)?.to_owned();
        let same = self.path.as_ref() == Some(&target);
        let expected = self.stamp.as_ref().filter(|_| same && !overwrite);
        self.stamp = Some(stopar_table::write(&target, self.table.source(), expected)?);
        self.path = Some(target);
        self.saved = self.table.clone();
        Ok(())
    }

    pub fn info(&self) -> TableInfo {
        let entries = self.table.shared_entries();
        let has_lua = self.table.has_lua();
        let mut info = TableInfo {
            path: self.path.clone(),
            modified: self.modified(),
            unsupported: 0,
            has_lua,
            lua: has_lua || entries.iter().any(|e| e.kind == EntryKind::Script { lua: true }),
            reasons: self.reasons(),
            entries,
            version: self.version,
        };
        info.unsupported = info.entries.iter().filter(|e| info.unsupported(e).is_some()).count();
        info
    }

    fn reasons(&self) -> Reasons {
        let mut known = self.reasons.borrow_mut();
        if let Some((version, reasons)) = &*known
            && *version == self.version
        {
            return reasons.clone();
        }
        let mut scripts = lua::scripts(&self.table);
        if lua::too_large(&scripts) {
            scripts.clear();
        }
        let defined = lua::defined(&scripts);
        let one = |s: &lua::LuaText| Some((s.entry?, lua::reason(s, &defined)?));
        let reasons: Reasons = Arc::new(scripts.iter().filter_map(one).collect());
        *known = Some((self.version, reasons.clone()));
        reasons
    }

    /// Runs an edit. `time` orders it among writes to the game.
    pub fn edit<T>(
        &mut self,
        time: u64,
        edit: impl FnOnce(&mut Table) -> Result<T, stopar_table::Error>,
    ) -> Result<T, Error> {
        let before = self.table.clone();
        let result = edit(&mut self.table);
        if result.is_err() {
            self.table = before;
            return Ok(result?);
        }
        if before.source() != self.table.source() {
            self.version += 1;
            let same = self.row.is_some() && self.row == self.last_edit().map(|time| (self.from, time));
            let goes_on = same
                && match self.from {
                    Origin::User => false,
                    Origin::Lua => true,
                    Origin::Agent => !self.apart && !self.single,
                };
            if std::mem::take(&mut self.join) || goes_on {
                return Ok(result?);
            }
            self.undo.push(Step { time, before, from: self.from });
            self.row = (!self.single).then_some((self.from, time));
            let of_agents = self.undo.iter().rev().take_while(|step| step.from == Origin::Agent).count();
            if of_agents > MAX_AGENT_STEPS {
                // The one before it goes back further, so undo skips only what came in between.
                self.undo.remove(self.undo.len() - of_agents + 1);
            }
            let mut bytes = 0;
            let fits = |step: &&Step| {
                bytes += step.before.source().len();
                bytes <= MAX_UNDO_BYTES
            };
            let keep = self.undo.iter().rev().take(MAX_UNDO).take_while(fits).count().max(1);
            self.undo.drain(..self.undo.len() - keep);
        }
        Ok(result?)
    }

    /// Changes the text of a script. While nothing else happens, undo returns to the text before all such edits.
    /// `last_write` is when the game was changed last.
    pub fn edit_script(&mut self, time: u64, last_write: Option<u64>, key: Key, text: &str) -> Result<(), Error> {
        let (last, version) = (self.last_edit(), self.version);
        // What an agent has written and what the user has made of it are two steps.
        let same = self.undo.last().is_some_and(|step| (step.from == Origin::Agent) == (self.from == Origin::Agent));
        self.join = same && !self.single && self.script == last.map(|time| (key, time)) && last > last_write;
        let result = self.edit(time, |t| t.set_script(key, text));
        self.join = false;
        if self.version != version {
            self.script = self.last_edit().map(|time| (key, time));
        }
        result
    }

    pub fn last_edit(&self) -> Option<u64> {
        self.undo.last().map(|step| step.time)
    }

    /// Entries that would be in the table after [`undo`](Self::undo).
    pub fn keys_after_undo(&self) -> Vec<Key> {
        self.undo.last().map(|step| step.before.entries().iter().map(|e| e.key).collect()).unwrap_or_default()
    }

    /// Entries that [`undo`](Self::undo) would bring back or make different.
    pub fn changed_by_undo(&self) -> Vec<Key> {
        let Some(step) = self.undo.last() else { return Vec::new() };
        let same = |e: &Entry, now: &Entry| {
            (&e.description, &e.kind, &e.address, &e.offsets)
                == (&now.description, &now.kind, &now.address, &now.offsets)
                && step.before.script_of(e) == self.table.script_of(now)
        };
        let now: HashMap<Key, &Entry> = self.table.entries().iter().map(|e| (e.key, e)).collect();
        let changed = step.before.entries().iter().filter(|e| now.get(&e.key).is_none_or(|now| !same(e, now)));
        changed.map(|e| e.key).collect()
    }

    /// Scripts whose text an agent has changed in the last edit, so they must not stay on with it when that is undone.
    pub fn rewritten_by_agent(&self) -> Vec<Key> {
        let Some(step) = self.undo.last().filter(|step| step.from == Origin::Agent) else { return Vec::new() };
        let is_other = |key: &Key| self.table.script(*key).is_some_and(|now| step.before.script(*key) != Some(now));
        self.changed_by_undo().into_iter().filter(is_other).collect()
    }

    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.pop() else { return false };
        self.table = step.before;
        self.version += 1;
        true
    }

    /// The way to the address of an entry. A relative address counts from the nearest parent that has one.
    pub fn path_of(&self, key: Key) -> Option<AddressPath> {
        let entries = self.table.entries();
        let mut at = entries.iter().position(|e| e.key == key)?;
        let mut path = AddressPath::new();
        loop {
            let entry = &entries[at];
            if !entry.address.is_empty() {
                path.push((entry.address.clone(), entry.offsets.clone()));
                if !is_relative(&entry.address) {
                    break;
                }
            } else if path.is_empty() {
                return None;
            }
            match entry.parent {
                Some(parent) => at = parent,
                None => break,
            }
        }
        path.reverse();
        Some(path)
    }

    pub fn kind_of(&self, key: Key) -> Option<(ValueKind, &Entry)> {
        let entry = self.table.entry(key)?;
        if let EntryKind::Value(kind) = entry.kind { Some((kind, entry)) } else { None }
    }

    /// `read` returns nothing for memory that is not there.
    pub fn values(
        &mut self,
        keys: &[Key],
        places: &Places,
        read: impl Fn(u64, usize) -> Option<Vec<u8>>,
        frozen: &[(Key, Option<Paused>)],
    ) -> Vec<EntryValue> {
        let mut out = Vec::new();
        for &key in keys {
            let held = frozen.iter().find(|(held, _)| *held == key);
            let paused = held.and_then(|(_, why)| why.map(Paused::text));
            let mut value = EntryValue { key, address: None, live: Live::Nothing, frozen: held.is_some(), paused };
            if let Some((kind, entry)) = self.kind_of(key) {
                let style = entry.style;
                let found = self.path_of(key).ok_or(AddressError::Empty).and_then(|path| follow(&path, places));
                value.address = found.as_ref().ok().copied();
                value.live = match found {
                    Err(AddressError::Empty) => Live::Problem("No address".into()),
                    // The name of a module or a symbol stays as it is.
                    Err(e @ AddressError::UnknownName(_)) => Live::Problem(e.to_string()),
                    Err(e) => Live::Problem(capitalized(&e.to_string())),
                    Ok(addr) => match read(addr, kind.size()) {
                        None => Live::Problem("Unreadable".into()),
                        Some(bytes) => {
                            Live::Value { text: kind.show(&bytes, style), changed: self.changed(key, bytes) }
                        }
                    },
                };
            }
            out.push(value);
        }
        out
    }

    fn changed(&mut self, key: Key, bytes: Vec<u8>) -> bool {
        let seen = self.seen.entry(key).or_insert_with(|| Seen { bytes: bytes.clone(), changed: None });
        if seen.bytes != bytes {
            *seen = Seen { bytes, changed: Some(Instant::now()) };
        }
        seen.changed.is_some_and(|at| at.elapsed() < CHANGED_FOR)
    }

    /// Forgets values of the previous process.
    pub fn forget_values(&mut self) {
        self.seen.clear();
    }
}

pub(crate) fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// For checking what the user typed when no process is attached.
struct Nowhere;

impl Lookup for Nowhere {
    fn name(&self, _: &str) -> Option<u64> {
        Some(1)
    }

    fn prefix(&self, _: &str) -> Option<(usize, u64)> {
        None
    }

    fn pointer(&self, _: u64) -> Option<u64> {
        Some(1)
    }
}

/// Refuses an address that cannot work anywhere. One that only does not work now is fine.
pub(crate) fn check(fields: &Fields) -> Result<(), AddressError> {
    let offsets = fields.offsets.iter().map(|o| resolve(o, &[], Some(0), &Nowhere));
    for result in std::iter::once(resolve(&fields.address, &[], Some(0), &Nowhere)).chain(offsets) {
        if let Err(e @ (AddressError::Empty | AddressError::Syntax(_))) = result {
            return Err(e);
        }
    }
    Ok(())
}
