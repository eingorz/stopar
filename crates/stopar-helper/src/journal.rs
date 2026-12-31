//! Záznam zásahů ve sdílené paměti pracovního a hlídacího procesu.
//!
//! Pracovní proces zapíše původní stav dřív, než cíl změní. Po `kill -9` paměť zůstane
//! a hlídací proces podle ní cíl vrátí.

use std::{
    io, ptr,
    sync::atomic::{AtomicU32, Ordering},
};
use stopar_helper::protocol::MAX_PATCH;

pub const MAX_PATCHES: usize = 64;

/// Vlákno, které právě provádí náš syscall.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Hijack {
    pub tid: i32,
    pub regs: libc::user_regs_struct,
    pub sigmask: u64,
    /// Nastavení syscall user dispatch, pokud ho vlákno mělo zapnuté.
    pub dispatch: Option<[u64; 4]>,
    pub stub: u64,
    pub stub_original: [u8; 4],
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Patch {
    pub addr: u64,
    pub len: usize,
    pub original: [u8; MAX_PATCH],
    pub new: [u8; MAX_PATCH],
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Target {
    pub pid: i32,
    /// Čas startu: pozná, že PID mezitím dostal jiný proces.
    pub start_time: u64,
}

#[repr(C)]
struct Slot<T> {
    active: AtomicU32,
    value: T,
}

#[repr(C)]
struct Shared {
    target: Slot<Target>,
    hijack: Slot<Hijack>,
    patches: [Slot<Patch>; MAX_PATCHES],
}

#[derive(Clone, Copy)]
pub struct Journal(*mut Shared);

impl Journal {
    pub fn new() -> io::Result<Self> {
        // SAFETY: nové anonymní mapování; nuly znamenají neaktivní sloty.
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

    pub fn set_target(&self, value: Target) {
        // SAFETY: ukazatel míří do mapování, které se nikdy neuvolní.
        unsafe { set(&raw mut (*self.0).target, value) }
    }

    pub fn target(&self) -> Option<Target> {
        // SAFETY: viz set_target.
        unsafe { get(&raw const (*self.0).target) }
    }

    pub fn set_hijack(&self, value: Hijack) {
        // SAFETY: viz set_target.
        unsafe { set(&raw mut (*self.0).hijack, value) }
    }

    pub fn hijack(&self) -> Option<Hijack> {
        // SAFETY: viz set_target.
        unsafe { get(&raw const (*self.0).hijack) }
    }

    pub fn clear_hijack(&self) {
        // SAFETY: viz set_target.
        unsafe { clear(&raw const (*self.0).hijack) }
    }

    pub fn add_patch(&self, value: Patch) -> Option<u32> {
        let id = (0..MAX_PATCHES as u32).find(|id| self.patch(*id).is_none())?;
        // SAFETY: id je v mezích pole, jinak viz set_target.
        unsafe { set(&raw mut (*self.0).patches[id as usize], value) }
        Some(id)
    }

    pub fn patch(&self, id: u32) -> Option<Patch> {
        if id as usize >= MAX_PATCHES {
            return None;
        }
        // SAFETY: id je v mezích pole, jinak viz set_target.
        unsafe { get(&raw const (*self.0).patches[id as usize]) }
    }

    pub fn clear_patch(&self, id: u32) {
        assert!((id as usize) < MAX_PATCHES);
        // SAFETY: id je v mezích pole, jinak viz set_target.
        unsafe { clear(&raw const (*self.0).patches[id as usize]) }
    }

    pub fn patches(&self) -> Vec<(u32, Patch)> {
        (0..MAX_PATCHES as u32).filter_map(|id| Some((id, self.patch(id)?))).collect()
    }

    pub fn is_dirty(&self) -> bool {
        self.hijack().is_some() || !self.patches().is_empty()
    }
}

/// Příznak se nastaví až po hodnotě, takže pád uprostřed nenechá napůl zapsaný záznam.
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
