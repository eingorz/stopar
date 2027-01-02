//! Keeps chosen values as they are. A thread of this process writes them again and again, so nothing
//! has to be undone in the game: when Stopar ends or crashes, the game simply goes on.

use crate::{holds_code, holds_only_data, places::Places};
use std::{
    ops::Range,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::Duration,
};
use stopar_table::{AddressError, Key, Lookup, ValueKind, resolve};
use stopar_target::{Mapping, Memory, maps};

/// How to get to an address: the entry and its parents, the outermost one first.
pub type Path = Vec<(String, Vec<String>)>;

pub(crate) fn follow(path: &Path, places: &dyn Lookup) -> Result<u64, AddressError> {
    let mut at = None;
    for (text, offsets) in path {
        at = Some(resolve(text, offsets, at, places)?);
    }
    at.ok_or(AddressError::Empty)
}

/// Who has frozen a value. It decides what is checked before each write, and whether an agent may change the value
/// without a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    User,
    /// Never into memory that can run, not even if it is also for values. With `in_scripts` except for memory of scripts
    /// that are on, see [`Places::in_script_memory`].
    /// With `of_agent` neither over a value the user has frozen.
    Lua {
        in_scripts: bool,
        of_agent: bool,
    },
    /// An agent, and the user has agreed to exactly this. With `data` they have agreed to it in memory that is only for
    /// values, so it never goes anywhere else, also when a pointer leads elsewhere later or the memory changes.
    AgentAsked {
        data: bool,
    },
    /// An agent that may change values without a question: only into data of the game that the user has not set.
    AgentAlone,
}

impl Holder {
    pub fn is_agent(self) -> bool {
        matches!(self, Self::AgentAsked { .. } | Self::AgentAlone)
    }

    fn is_lua(self) -> bool {
        matches!(self, Self::Lua { .. })
    }
}

/// A frozen value with all that is needed to freeze it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// A new one each time something is frozen, so that the same value frozen once more is not mistaken for this one.
    id: u64,
    pub path: Path,
    pub kind: ValueKind,
    pub bytes: Vec<u8>,
    pub holder: Holder,
}

/// Why a frozen value is not being written now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paused {
    Code,
    NotWritable,
    OfTheUser,
}

impl Paused {
    pub fn text(self) -> &'static str {
        match self {
            Self::Code => "Not kept, leads into code now",
            Self::NotWritable => "Not kept, leads to memory that is not for values now",
            Self::OfTheUser => "Not kept, leads to a value you have set",
        }
    }
}

struct Frozen {
    key: Key,
    held: Held,
    /// Where it was found that a value can be written.
    checked: Option<u64>,
    paused: Option<Paused>,
}

#[derive(Default)]
struct State {
    frozen: Vec<Frozen>,
    /// Where the user has written values.
    of_user: Vec<Range<u64>>,
    next: u64,
    interval: Duration,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    memory: Arc<Memory>,
    places: Arc<Places>,
}

pub(crate) struct Freezer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

/// Puts the bits the value covers into what is in memory now.
fn merge(kind: ValueKind, value: &[u8], now: &[u8]) -> Vec<u8> {
    let ValueKind::Bits { start, len } = kind else { return value.to_vec() };
    let covered = |bit: usize| (usize::from(start)..usize::from(start) + usize::from(len)).contains(&bit);
    let mask = |byte: usize| (0..8).filter(|b| covered(byte * 8 + b)).fold(0u8, |m, b| m | 1 << b);
    value.iter().zip(now).enumerate().map(|(i, (v, n))| v & mask(i) | n & !mask(i)).collect()
}

fn range(addr: u64, len: usize) -> Range<u64> {
    addr..addr.saturating_add(len as u64)
}

fn overlap(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < b.end && b.start < a.end
}

impl Shared {
    /// `maps` are of this round, and so are `of_others`, what an agent must leave alone when it was not agreed to, and
    /// `of_user`, what the user has frozen.
    ///
    /// Returns whether the value is in the game now.
    fn hold(&self, f: &mut Frozen, maps: Option<&[Mapping]>, of_others: &[Range<u64>], of_user: &[Range<u64>]) -> bool {
        let Ok(addr) = follow(&f.held.path, &*self.places) else {
            f.paused = None;
            return false;
        };
        let len = f.held.bytes.len();
        // For a script or an agent it is decided each time, because memory at the same address can become code later.
        f.paused = match f.held.holder {
            Holder::Lua { of_agent: true, .. } if of_user.iter().any(|other| overlap(other, &range(addr, len))) => {
                Some(Paused::OfTheUser)
            }
            Holder::Lua { in_scripts, of_agent } => {
                if maps.is_some_and(|maps| self.places.closed_to_lua(maps, addr, len).is_none()) {
                    None
                } else {
                    // Lua may keep values in memory of a script while it is on.
                    let write = || self.write(f, addr);
                    let written = in_scripts.then(|| self.places.in_script_memory(addr, len, of_agent, write));
                    if let Some(written) = written.flatten() {
                        f.paused = None;
                        return written;
                    }
                    Some(Paused::Code)
                }
            }
            Holder::AgentAlone => match maps {
                Some(maps) if holds_only_data(maps, addr, len) => {
                    let here = range(addr, len);
                    of_others.iter().any(|other| overlap(other, &here)).then_some(Paused::OfTheUser)
                }
                Some(maps) if holds_code(maps, addr, len, true) => Some(Paused::Code),
                _ => Some(Paused::NotWritable),
            },
            Holder::AgentAsked { data: true } => match maps {
                Some(maps) if holds_only_data(maps, addr, len) => None,
                Some(maps) if holds_code(maps, addr, len, true) => Some(Paused::Code),
                _ => Some(Paused::NotWritable),
            },
            // A pointer may lead elsewhere each time, also into code, which must not be overwritten.
            Holder::User | Holder::AgentAsked { .. } if f.checked != Some(addr) => {
                let maps = maps::read(self.memory.pid());
                let is_code = maps.map_or(true, |maps| holds_code(&maps, addr, len, false));
                f.checked = (!is_code).then_some(addr);
                is_code.then_some(Paused::Code)
            }
            Holder::User | Holder::AgentAsked { .. } => None,
        };
        f.paused.is_none() && self.write(f, addr)
    }

    fn write(&self, f: &Frozen, addr: u64) -> bool {
        self.put(f.held.kind, &f.held.bytes, addr)
    }

    /// A failure shows up in the table, which reads the value as well.
    fn put(&self, kind: ValueKind, bytes: &[u8], addr: u64) -> bool {
        let mut now = vec![0; bytes.len()];
        if self.memory.read(addr, &mut now).is_err() {
            return false;
        }
        let wanted = merge(kind, bytes, &now);
        wanted == now || self.memory.write(addr, &wanted).is_ok()
    }

    /// Where the values are that the user has frozen.
    fn of_user(&self, state: &State) -> Vec<Range<u64>> {
        let frozen = state.frozen.iter().filter(|f| f.held.holder == Holder::User);
        frozen.filter_map(|f| Some(range(follow(&f.held.path, &*self.places).ok()?, f.held.bytes.len()))).collect()
    }

    /// Writes the values that `which` chooses, as far as their holders may. Everything that keeps a value comes through
    /// here: the thread does it again and again, and whoever freezes something or takes it back does it at once.
    /// Returns whether all of them are in the game now.
    fn round(&self, state: &mut State, which: impl Fn(&Frozen) -> bool) -> bool {
        let any = |is: &dyn Fn(Holder) -> bool| state.frozen.iter().any(|f| is(f.held.holder) && which(f));
        let maps = any(&|h| h.is_lua() || matches!(h, Holder::AgentAlone | Holder::AgentAsked { data: true }));
        let maps = maps.then(|| maps::read(self.memory.pid()).ok()).flatten();
        let mut of_others = Vec::new();
        if any(&|h| h == Holder::AgentAlone) {
            let others = state.frozen.iter().filter(|f| !f.held.holder.is_agent());
            let places =
                others.filter_map(|f| Some(range(follow(&f.held.path, &*self.places).ok()?, f.held.bytes.len())));
            of_others = places.chain(state.of_user.iter().cloned()).collect();
        }
        let of_user =
            if any(&|h| matches!(h, Holder::Lua { of_agent: true, .. })) { self.of_user(state) } else { Vec::new() };
        let mut all = true;
        for f in state.frozen.iter_mut().filter(|f| which(f)) {
            all &= self.hold(f, maps.as_deref(), &of_others, &of_user);
        }
        all
    }

    fn run(&self) {
        let mut state = self.state.lock().unwrap();
        while !state.stop {
            if state.frozen.is_empty() {
                state = self.wake.wait(state).unwrap();
                continue;
            }
            self.round(&mut state, |_| true);
            let interval = state.interval;
            state = self.wake.wait_timeout(state, interval).unwrap().0;
        }
    }
}

impl Freezer {
    pub fn new(memory: Arc<Memory>, places: Arc<Places>, interval: Duration) -> Self {
        let state = Mutex::new(State { interval, ..State::default() });
        Self { shared: Arc::new(Shared { state, wake: Condvar::new(), memory, places }), thread: None }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state.lock().unwrap()
    }

    /// The value is in the game when this returns, if its holder may write there. Returns what is held now, so that it can be told later whether that is still so.
    pub fn freeze(&mut self, key: Key, path: Path, kind: ValueKind, bytes: Vec<u8>, holder: Holder) -> Held {
        let id = {
            let mut state = self.state();
            state.next += 1;
            state.next
        };
        let held = Held { id, path, kind, bytes, holder };
        self.put_back(key, held.clone());
        held
    }

    /// Freezes what was held before in the same way, with the one who has frozen it. Returns whether the value is in the
    /// game now.
    pub fn put_back(&mut self, key: Key, held: Held) -> bool {
        let written = {
            let mut state = self.state();
            state.frozen.retain(|f| f.key != key);
            state.frozen.push(Frozen { key, held, checked: None, paused: None });
            self.shared.round(&mut state, |f| f.key == key)
        };
        self.shared.wake.notify_all();
        if self.thread.is_none() {
            let shared = self.shared.clone();
            self.thread = thread::Builder::new().name("freeze".into()).spawn(move || shared.run()).ok();
        }
        written
    }

    /// Lets go of an entry and writes the value from before it was frozen, if it still leads to `addr`. Returns whether
    /// that is in the game now. What the game has made of the frozen value since the last round does not matter: it would
    /// not have lasted.
    pub fn take_back(&self, key: Key, addr: u64, before: &[u8]) -> bool {
        let mut state = self.state();
        let is_there = self.shared.round(&mut state, |f| f.key == key);
        let Some(at) = state.frozen.iter().position(|f| f.key == key) else { return false };
        let held = state.frozen.remove(at).held;
        let here = follow(&held.path, &*self.shared.places) == Ok(addr);
        is_there && here && self.shared.put(held.kind, before, addr)
    }

    /// Without its thread, as when that does not get to the processor.
    #[cfg(test)]
    pub fn without_thread(&mut self) {
        self.thread = Some(thread::spawn(|| {}));
    }

    pub fn held(&self, key: Key) -> Option<Held> {
        self.state().frozen.iter().find(|f| f.key == key).map(|f| f.held.clone())
    }

    /// Frozen values and why they are not being written, if they are not.
    pub fn states(&self) -> Vec<(Key, Option<Paused>)> {
        self.state().frozen.iter().map(|f| (f.key, f.paused)).collect()
    }

    /// Whether it was frozen.
    pub fn release(&self, key: Key) -> bool {
        let mut state = self.state();
        let before = state.frozen.len();
        state.frozen.retain(|f| f.key != key);
        state.frozen.len() != before
    }

    /// Entries that the user has frozen or an agent, not a script.
    pub fn keys_but_of_lua(&self) -> Vec<Key> {
        self.state().frozen.iter().filter(|f| !f.held.holder.is_lua()).map(|f| f.key).collect()
    }

    /// Entries that no agent has frozen.
    pub fn keys_but_of_agents(&self) -> Vec<Key> {
        self.state().frozen.iter().filter(|f| !f.held.holder.is_agent()).map(|f| f.key).collect()
    }

    /// Where the values are that the user has frozen.
    pub fn of_user(&self) -> Vec<Range<u64>> {
        self.shared.of_user(&self.state())
    }

    /// Lets go of everything that scripts have frozen.
    pub fn release_lua(&self) {
        self.state().frozen.retain(|f| !f.held.holder.is_lua());
    }

    pub fn has_path(&self, key: Key, path: &Path) -> bool {
        self.state().frozen.iter().any(|f| f.key == key && f.held.path == *path)
    }

    pub fn keys(&self) -> Vec<Key> {
        self.state().frozen.iter().map(|f| f.key).collect()
    }

    /// Where the user has written values, all of it.
    pub fn set_of_user(&self, ranges: Vec<Range<u64>>) {
        self.state().of_user = ranges;
    }

    /// Runs `write` while nothing is being written, and then keeps the new bytes where they belong to a
    /// frozen value. Otherwise the old value would come back.
    ///
    /// A value frozen by an agent belongs to the one who changes it now, as far as `by` tells. Returns what was held
    /// before by others, for [`Self::give_back`].
    pub fn change<T, E>(
        &self,
        addr: u64,
        bytes: &[u8],
        by: Option<Holder>,
        write: impl FnOnce() -> Result<T, E>,
    ) -> Result<(T, Vec<Taken>), E> {
        let mut state = self.state();
        let here = range(addr, bytes.len());
        // The game may have changed a frozen value since the last round. What `write` finds there is what was kept.
        let is_here = |f: &Frozen| {
            let start = follow(&f.held.path, &*self.shared.places);
            start.is_ok_and(|start| overlap(&range(start, f.held.bytes.len()), &here))
        };
        self.shared.round(&mut state, is_here);
        let done = write()?;
        let mut taken = Vec::new();
        for f in &mut state.frozen {
            let held = &mut f.held;
            let Ok(start) = follow(&held.path, &*self.shared.places) else { continue };
            if !overlap(&range(start, held.bytes.len()), &here) {
                continue;
            }
            for (i, byte) in held.bytes.iter_mut().enumerate() {
                let at = start.wrapping_add(i as u64).wrapping_sub(addr);
                if let Some(new) = usize::try_from(at).ok().and_then(|at| bytes.get(at)) {
                    *byte = *new;
                }
            }
            if let Some(by) = by.filter(|by| *by != held.holder && held.holder.is_agent()) {
                taken.push(Taken { key: f.key, id: held.id, from: held.holder, by });
                held.holder = by;
            }
        }
        if by == Some(Holder::User) {
            state.of_user.push(here);
        }
        Ok((done, taken))
    }

    /// The change was undone, so the values belong to whom they did before, unless they were frozen anew since.
    pub fn give_back(&self, taken: &[Taken]) {
        for f in &mut self.state().frozen {
            if let Some(t) = taken.iter().find(|t| (t.key, t.id, t.by) == (f.key, f.held.id, f.held.holder)) {
                f.held.holder = t.from;
            }
        }
    }
}

/// A frozen value that someone else has changed, and who had frozen it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    key: Key,
    id: u64,
    from: Holder,
    by: Holder,
}

impl Drop for Freezer {
    fn drop(&mut self) {
        self.state().stop = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frozen_bits_leave_the_others_alone() {
        let kind = ValueKind::Bits { start: 6, len: 3 };
        assert_eq!(merge(kind, &[0b0100_0000, 1], &[0b1000_0011, 0b10]), [0b0100_0011, 0b11]);
        assert_eq!(merge(ValueKind::Bytes(1), &[1], &[2]), [1]);
    }
}
