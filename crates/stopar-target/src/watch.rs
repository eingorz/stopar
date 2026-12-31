//! "Find what writes/accesses" through `perf_event_open`. The target is not stopped, and after a
//! crash of Stopar the kernel removes the watchpoint, because it belongs to a file descriptor.
//!
//! After each hit the kernel reports the address *behind* the instruction. Writes the kernel makes
//! for the program (such as `read()` into a buffer) are not seen: `perf_event_paranoid=2` allows only user space.

use crate::{Error, Result};
use std::{
    collections::HashMap,
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr,
    sync::atomic::{Ordering, fence},
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Write,
    ReadWrite,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub tid: u32,
    /// Address of the instruction after the one that touched the memory.
    pub next_ip: u64,
    /// The `CS` selector: 0x23 is 32-bit code, 0x33 is 64-bit.
    pub cs: u64,
    /// Registers in the order of `REGS`.
    pub regs: [u64; REGS.len()],
}

/// Names of registers in `Hit::regs`; the kernel sets the order.
pub const REGS: [&str; 20] = [
    "ax", "bx", "cx", "dx", "si", "di", "bp", "sp", "ip", "flags", "cs", "ss", "r8", "r9", "r10", "r11", "r12", "r13",
    "r14", "r15",
];
const REGS_MASK: u64 = 0x00ff_0fff;
const CS_INDEX: usize = 10;

/// `struct perf_event_attr` up to version 5 (112 bytes).
#[repr(C)]
#[derive(Default)]
struct Attr {
    kind: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    bp_addr: u64,
    bp_len: u64,
    branch_sample_type: u64,
    sample_regs_user: u64,
    sample_stack_user: u32,
    clockid: i32,
    sample_regs_intr: u64,
    aux_watermark: u32,
    sample_max_stack: u16,
    reserved: u16,
}

const PERF_TYPE_BREAKPOINT: u32 = 5;
const SAMPLE_IP: u64 = 1;
const SAMPLE_TID: u64 = 1 << 1;
const SAMPLE_REGS_USER: u64 = 1 << 12;
const EXCLUDE_KERNEL: u64 = 1 << 5;
const EXCLUDE_HV: u64 = 1 << 6;
const PERF_FLAG_FD_CLOEXEC: u64 = 1 << 3;
const RECORD_SAMPLE: u32 = 9;
const DATA_HEAD: usize = 1024;
const DATA_TAIL: usize = 1032;
const PAGE: usize = 4096;
const DATA: usize = PAGE;

struct Ring {
    fd: OwnedFd,
    base: *mut u8,
}

// SAFETY: the pointer leads to a mapping owned only by this structure.
unsafe impl Send for Ring {}

impl Drop for Ring {
    fn drop(&mut self) {
        // SAFETY: base and length come from a successful mmap in `Ring::open`.
        unsafe { libc::munmap(self.base.cast(), PAGE + DATA) };
    }
}

impl Ring {
    fn open(tid: i32, addr: u64, len: u64, access: Access) -> io::Result<Self> {
        let attr = Attr {
            kind: PERF_TYPE_BREAKPOINT,
            size: size_of::<Attr>() as u32,
            sample_period: 1,
            sample_type: SAMPLE_IP | SAMPLE_TID | SAMPLE_REGS_USER,
            flags: EXCLUDE_KERNEL | EXCLUDE_HV,
            wakeup_events: 1,
            bp_type: if access == Access::Write { 2 } else { 3 },
            bp_addr: addr,
            bp_len: len,
            sample_regs_user: REGS_MASK,
            ..Attr::default()
        };
        // SAFETY: attr is valid during the whole call, only we own the resulting fd.
        let fd = unsafe {
            let fd = libc::syscall(libc::SYS_perf_event_open, &attr, tid, -1, -1, PERF_FLAG_FD_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd as i32)
        };
        // SAFETY: we map a new area, nothing existing is overwritten.
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                PAGE + DATA,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, base: base.cast() })
    }

    fn drain(&mut self, out: &mut Vec<Hit>) {
        // SAFETY: head and tail lie in the first page of the ring, data in the next ones; indexes are
        // taken modulo DATA.
        unsafe {
            let head_ptr = self.base.add(DATA_HEAD).cast::<u64>();
            let tail_ptr = self.base.add(DATA_TAIL).cast::<u64>();
            let head = ptr::read_volatile(head_ptr);
            fence(Ordering::Acquire);
            let mut tail = ptr::read_volatile(tail_ptr);
            let word = |at: u64| ptr::read_volatile(self.base.add(PAGE + at as usize % DATA).cast::<u64>());
            while tail < head {
                let header = word(tail);
                let (kind, size) = (header as u32, header >> 48);
                if size == 0 {
                    break;
                }
                // The register ABI follows IP and TID; zero means the registers are missing.
                if kind == RECORD_SAMPLE && word(tail + 24) != 0 {
                    let mut regs = [0; REGS.len()];
                    for (i, r) in regs.iter_mut().enumerate() {
                        *r = word(tail + 32 + i as u64 * 8);
                    }
                    let tid = (word(tail + 16) >> 32) as u32;
                    out.push(Hit { tid, next_ip: word(tail + 8), cs: regs[CS_INDEX], regs });
                }
                tail += size;
            }
            fence(Ordering::Release);
            ptr::write_volatile(tail_ptr, tail);
        }
    }
}

/// A watchpoint on all threads of the target.
pub struct Watchpoint {
    pid: i32,
    addr: u64,
    len: u64,
    access: Access,
    rings: HashMap<i32, Ring>,
}

impl Watchpoint {
    /// `len` is 1, 2, 4 or 8, and `addr` is aligned to it.
    pub fn open(pid: i32, addr: u64, len: u64, access: Access) -> Result<Self> {
        if !matches!(len, 1 | 2 | 4 | 8) || !addr.is_multiple_of(len) {
            return Err(Error::Io(io::ErrorKind::InvalidInput.into()));
        }
        let mut watch = Self { pid, addr, len, access, rings: HashMap::new() };
        watch.add_threads()?;
        if watch.rings.is_empty() {
            return Err(Error::Gone);
        }
        Ok(watch)
    }

    /// Adds threads created since the last call.
    fn add_threads(&mut self) -> Result<()> {
        for entry in fs::read_dir(format!("/proc/{}/task", self.pid))?.flatten() {
            let Some(tid) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else { continue };
            if self.rings.contains_key(&tid) {
                continue;
            }
            match Ring::open(tid, self.addr, self.len, self.access) {
                Ok(ring) => drop(self.rings.insert(tid, ring)),
                // The thread has ended meanwhile.
                Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Waits for a hit at most `timeout` and returns all that have gathered.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<Hit>> {
        self.add_threads()?;
        let mut fds: Vec<libc::pollfd> = self
            .rings
            .values()
            .map(|r| libc::pollfd { fd: r.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 })
            .collect();
        // SAFETY: fds is a valid array of the given length.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as u64, timeout.as_millis() as i32) };
        let mut hits = Vec::new();
        for ring in self.rings.values_mut() {
            ring.drain(&mut hits);
        }
        let task = |tid: &i32| fs::exists(format!("/proc/{}/task/{tid}", self.pid)).unwrap_or(false);
        self.rings.retain(|tid, _| task(tid));
        Ok(hits)
    }
}
