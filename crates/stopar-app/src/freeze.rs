//! Keeps chosen values as they are. A thread of this process writes them again and again, so nothing
//! has to be undone in the game: when Stopar ends or crashes, the game simply goes on.

use crate::{holds_code, places::Places};
use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::Duration,
};
use stopar_table::{AddressError, Key, ValueKind, resolve};
use stopar_target::{Mapping, Memory, maps};

/// How to get to an address: the entry and its parents, the outermost one first.
pub(crate) type Path = Vec<(String, Vec<String>)>;

pub(crate) fn follow(path: &Path, places: &Places) -> Result<u64, AddressError> {
    let mut at = None;
    for (text, offsets) in path {
        at = Some(resolve(text, offsets, at, places)?);
    }
    at.ok_or(AddressError::Empty)
}

struct Frozen {
    key: Key,
    path: Path,
    kind: ValueKind,
    bytes: Vec<u8>,
    /// Never into memory that can run, not even if it is also for values.
    strict: bool,
    /// Except for memory of scripts that are on, see [`Places::in_script_memory`].
    in_scripts: bool,
    /// Where it was found that a value can be written.
    checked: Option<u64>,
}

#[derive(Default)]
struct State {
    frozen: Vec<Frozen>,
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

impl Shared {
    /// `maps` are of this round.
    fn hold(&self, f: &mut Frozen, maps: Option<&[Mapping]>) {
        let Ok(addr) = follow(&f.path, &self.places) else { return };
        // For a script it is decided each time, because memory at the same address can become code later.
        if f.strict {
            let is_code = maps.is_none_or(|maps| holds_code(maps, addr, f.bytes.len(), true));
            match is_code {
                false => self.write(f, addr),
                // Lua may keep values in memory of a script while it is on.
                true if f.in_scripts => {
                    self.places.in_script_memory(addr, f.bytes.len(), || self.write(f, addr));
                }
                true => {}
            }
            return;
        }
        // A pointer may lead elsewhere each time, also into code, which must not be overwritten.
        if f.checked != Some(addr) {
            let maps = maps::read(self.memory.pid());
            if maps.map_or(true, |maps| holds_code(&maps, addr, f.bytes.len(), false)) {
                return;
            }
            f.checked = Some(addr);
        }
        self.write(f, addr);
    }

    fn write(&self, f: &Frozen, addr: u64) {
        let mut now = vec![0; f.bytes.len()];
        if self.memory.read(addr, &mut now).is_ok() {
            let wanted = merge(f.kind, &f.bytes, &now);
            if wanted != now {
                // A failure shows up in the table, which reads the value as well.
                let _ = self.memory.write(addr, &wanted);
            }
        }
    }

    fn run(&self) {
        let mut state = self.state.lock().unwrap();
        while !state.stop {
            if state.frozen.is_empty() {
                state = self.wake.wait(state).unwrap();
                continue;
            }
            let strict = state.frozen.iter().any(|f| f.strict);
            let maps = strict.then(|| maps::read(self.memory.pid()).ok()).flatten();
            state.frozen.iter_mut().for_each(|f| self.hold(f, maps.as_deref()));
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

    /// `strict` keeps it away from all memory that can run, `in_scripts` makes an exception for that of scripts.
    pub fn freeze(&mut self, key: Key, path: Path, kind: ValueKind, bytes: Vec<u8>, strict: bool, in_scripts: bool) {
        {
            let mut state = self.state();
            state.frozen.retain(|f| f.key != key);
            state.frozen.push(Frozen { key, path, kind, bytes, strict, in_scripts, checked: None });
        }
        self.shared.wake.notify_all();
        if self.thread.is_none() {
            let shared = self.shared.clone();
            self.thread = thread::Builder::new().name("freeze".into()).spawn(move || shared.run()).ok();
        }
    }

    /// What is needed to freeze the value again: the way to it, its type and bytes.
    pub fn held(&self, key: Key) -> Option<(Path, ValueKind, Vec<u8>)> {
        self.state().frozen.iter().find(|f| f.key == key).map(|f| (f.path.clone(), f.kind, f.bytes.clone()))
    }

    /// Whether it was frozen.
    pub fn release(&self, key: Key) -> bool {
        let mut state = self.state();
        let before = state.frozen.len();
        state.frozen.retain(|f| f.key != key);
        state.frozen.len() != before
    }

    /// Entries that the user has frozen, not a script.
    pub fn keys_of_the_user(&self) -> Vec<Key> {
        self.state().frozen.iter().filter(|f| !f.strict).map(|f| f.key).collect()
    }

    /// Lets go of everything that scripts have frozen.
    pub fn release_strict(&self) {
        self.state().frozen.retain(|f| !f.strict);
    }

    pub fn has_path(&self, key: Key, path: &Path) -> bool {
        self.state().frozen.iter().any(|f| f.key == key && f.path == *path)
    }

    pub fn keys(&self) -> Vec<Key> {
        self.state().frozen.iter().map(|f| f.key).collect()
    }

    /// Runs `write` while nothing is being written, and then keeps the new bytes where they belong to a
    /// frozen value. Otherwise the old value would come back.
    pub fn change<T, E>(&self, addr: u64, bytes: &[u8], write: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let mut state = self.state();
        let done = write()?;
        for f in &mut state.frozen {
            let Ok(start) = follow(&f.path, &self.shared.places) else { continue };
            for (i, byte) in f.bytes.iter_mut().enumerate() {
                let at = start.wrapping_add(i as u64).wrapping_sub(addr);
                if let Some(new) = usize::try_from(at).ok().and_then(|at| bytes.get(at)) {
                    *byte = *new;
                }
            }
        }
        Ok(done)
    }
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
