//! Record of interventions in memory shared by the worker and the watchdog.
//!
//! The worker stores the original state before it changes the target. The memory outlives
//! `kill -9`, and the watchdog restores the target from it.

use std::{
    io,
    ops::Range,
    ptr,
    sync::atomic::{AtomicU32, Ordering},
};
use stopar_helper::protocol::MAX_CHANGE;

/// Most changes at once, of all patches together.
const MAX_ACTIVE: usize = 2048;

/// A thread that is executing our syscall.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Hijack {
    pub tid: i32,
    pub regs: libc::user_regs_struct,
    pub sigmask: u64,
    /// Settings of syscall user dispatch, if the thread had it enabled.
    pub dispatch: Option<[u64; 4]>,
    pub stub: u64,
    pub stub_original: [u8; 4],
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Patched {
    /// The patch this change belongs to.
    pub patch: u32,
    pub addr: u64,
    len: usize,
    original: [u8; MAX_CHANGE],
    new: [u8; MAX_CHANGE],
}

impl Patched {
    /// Both have the same length, at most `MAX_CHANGE`.
    pub fn new(patch: u32, addr: u64, original: &[u8], new: &[u8]) -> Self {
        let mut change = Self { patch, addr, len: new.len(), original: [0; MAX_CHANGE], new: [0; MAX_CHANGE] };
        change.original[..original.len()].copy_from_slice(original);
        change.new[..new.len()].copy_from_slice(new);
        change
    }

    pub fn original(&self) -> &[u8] {
        &self.original[..self.len]
    }

    pub fn new_bytes(&self) -> &[u8] {
        &self.new[..self.len]
    }

    pub fn range(&self) -> Range<u64> {
        self.addr..self.addr + self.len as u64
    }

    /// Without the first byte: a thread that is to continue here would land inside an instruction.
    pub fn inside(&self) -> Range<u64> {
        self.addr + 1..self.addr + self.len as u64
    }
}

#[repr(C)]
struct Slot<T> {
    active: AtomicU32,
    value: T,
}

#[repr(C)]
struct Shared {
    hijack: Slot<Hijack>,
    changes: [Slot<Patched>; MAX_ACTIVE],
}

#[derive(Clone, Copy)]
pub struct Journal(*mut Shared);

impl Journal {
    pub fn new() -> io::Result<Self> {
        // SAFETY: a new anonymous mapping; zeros mean inactive slots.
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size_of::<Shared>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(Self(base.cast())) }
    }

    pub fn set_hijack(&self, value: Hijack) {
        // SAFETY: the pointer leads to a mapping that is never freed.
        unsafe { set(&raw mut (*self.0).hijack, value) }
    }

    pub fn hijack(&self) -> Option<Hijack> {
        // SAFETY: see set_hijack.
        unsafe { get(&raw const (*self.0).hijack) }
    }

    pub fn clear_hijack(&self) {
        // SAFETY: see set_hijack.
        unsafe { clear(&raw const (*self.0).hijack) }
    }

    /// Records all changes of a patch, or none if there is no room.
    pub fn add(&self, changes: &[Patched]) -> bool {
        let free: Vec<usize> = (0..MAX_ACTIVE).filter(|i| !self.is_active(*i)).take(changes.len()).collect();
        if free.len() < changes.len() {
            return false;
        }
        for (i, change) in free.into_iter().zip(changes) {
            // SAFETY: i is within the array, otherwise see set_hijack.
            unsafe { set(&raw mut (*self.0).changes[i], *change) }
        }
        true
    }

    fn is_active(&self, i: usize) -> bool {
        // SAFETY: every caller passes an index within the array, otherwise see set_hijack.
        unsafe { (*self.0).changes[i].active.load(Ordering::SeqCst) == 1 }
    }

    /// All active changes with their place in the record.
    pub fn changes(&self) -> Vec<(usize, Patched)> {
        // SAFETY: i is within the array, otherwise see set_hijack.
        (0..MAX_ACTIVE).filter_map(|i| Some((i, unsafe { get(&raw const (*self.0).changes[i]) }?))).collect()
    }

    pub fn of_patch(&self, patch: u32) -> Vec<(usize, Patched)> {
        self.changes().into_iter().filter(|(_, c)| c.patch == patch).collect()
    }

    /// Numbers of patches with something left to revert.
    pub fn patches(&self) -> Vec<u32> {
        let mut patches: Vec<u32> = self.changes().iter().map(|(_, c)| c.patch).collect();
        patches.sort_unstable();
        patches.dedup();
        patches
    }

    pub fn clear(&self, i: usize) {
        assert!(i < MAX_ACTIVE);
        // SAFETY: i is within the array, otherwise see set_hijack.
        unsafe { clear(&raw const (*self.0).changes[i]) }
    }

    pub fn is_dirty(&self) -> bool {
        self.hijack().is_some() || (0..MAX_ACTIVE).any(|i| self.is_active(i))
    }
}

/// The flag is set after the value, so a crash in between leaves no half-written record.
unsafe fn set<T>(slot: *mut Slot<T>, value: T) {
    unsafe {
        ptr::write_volatile(&raw mut (*slot).value, value);
        (*slot).active.store(1, Ordering::SeqCst);
    }
}

unsafe fn get<T: Copy>(slot: *const Slot<T>) -> Option<T> {
    unsafe {
        let active = (*slot).active.load(Ordering::SeqCst) == 1;
        active.then(|| ptr::read_volatile(&raw const (*slot).value))
    }
}

unsafe fn clear<T>(slot: *const Slot<T>) {
    unsafe { (*slot).active.store(0, Ordering::SeqCst) }
}
