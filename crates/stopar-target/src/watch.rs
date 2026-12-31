//! „Find what writes/accesses" přes `perf_event_open`. Cíl se nezastavuje a po pádu Stoparu
//! watchpoint zruší kernel, protože patří k file descriptoru.
//!
//! Kernel po každém zásahu hlásí adresu *za* instrukcí. Zápisy, které za program udělá kernel
//! (třeba `read()` do bufferu), vidět nejsou: `perf_event_paranoid=2` dovolí jen user space.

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
    /// Adresa instrukce následující po té, která na paměť sáhla.
    pub next_ip: u64,
    /// Selektor `CS`: 0x23 je 32bit kód, 0x33 je 64bit.
    pub cs: u64,
    /// Registry v pořadí `REGS`.
    pub regs: [u64; REGS.len()],
}

/// Názvy registrů v `Hit::regs`; pořadí určuje kernel.
pub const REGS: [&str; 20] = [
    "ax", "bx", "cx", "dx", "si", "di", "bp", "sp", "ip", "flags", "cs", "ss", "r8", "r9", "r10", "r11", "r12", "r13",
    "r14", "r15",
];
const REGS_MASK: u64 = 0x00ff_0fff;
const CS_INDEX: usize = 10;

/// `struct perf_event_attr` do verze 5 (112 bajtů).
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

// SAFETY: ukazatel vede na mapování, které vlastní jen tahle struktura.
unsafe impl Send for Ring {}

impl Drop for Ring {
    fn drop(&mut self) {
        // SAFETY: base a délka pocházejí z úspěšného mmap v `Ring::open`.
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
        // SAFETY: attr je platný po celou dobu volání, výsledný fd vlastníme jen my.
        let fd = unsafe {
            let fd = libc::syscall(libc::SYS_perf_event_open, &attr, tid, -1, -1, PERF_FLAG_FD_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd as i32)
        };
        // SAFETY: mapujeme nový úsek, nic existujícího se nepřepíše.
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
        // SAFETY: head a tail leží v první stránce ringu, data v dalších; indexy bereme modulo DATA.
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
                // Po IP a TID následuje ABI registrů; nula znamená, že registry chybí.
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

/// Watchpoint na všech vláknech cíle.
pub struct Watchpoint {
    pid: i32,
    addr: u64,
    len: u64,
    access: Access,
    rings: HashMap<i32, Ring>,
}

impl Watchpoint {
    /// `len` je 1, 2, 4 nebo 8 a `addr` je na něj zarovnaná.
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

    /// Přidá vlákna, která od posledka vznikla.
    fn add_threads(&mut self) -> Result<()> {
        for entry in fs::read_dir(format!("/proc/{}/task", self.pid))?.flatten() {
            let Some(tid) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else { continue };
            if self.rings.contains_key(&tid) {
                continue;
            }
            match Ring::open(tid, self.addr, self.len, self.access) {
                Ok(ring) => drop(self.rings.insert(tid, ring)),
                // Vlákno mezitím skončilo.
                Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Čeká nejvýš `timeout` na zásah a vrátí vše, co se nasbíralo.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<Hit>> {
        self.add_threads()?;
        let mut fds: Vec<libc::pollfd> = self
            .rings
            .values()
            .map(|r| libc::pollfd { fd: r.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 })
            .collect();
        // SAFETY: fds je platné pole dané délky.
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
