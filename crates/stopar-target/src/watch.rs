//! "Find what writes/accesses" through `perf_event_open`. The target is not stopped, and after a
//! crash of Stopar the kernel removes the watchpoint, because it belongs to file descriptors.
//!
//! After each hit the kernel reports the address *behind* the instruction. Writes the kernel makes
//! for the program (such as `read()` into a buffer) are not seen: `perf_event_paranoid=2` allows only user space.
//!
//! Every thread has an event for each processor. Only such events may be inherited by new threads and
//! write into a buffer at the same time, so a thread is watched from its first instruction on.
//!
//! Each hit costs the game a trip to the kernel. When there are too many, the watchpoint is turned off
//! for a while again and again, so that the game keeps most of its speed; see [`Totals`].

use crate::Error;
use std::{
    collections::HashSet,
    fmt, fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr,
    sync::atomic::{AtomicU32, Ordering, fence},
    time::{Duration, Instant},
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
    /// Registers in the order of `REGS`, after the access.
    pub regs: [u64; REGS.len()],
    /// The top of the stack after the access, zeros where it could not be read.
    pub stack: [u8; STACK],
}

/// Watchpoints a processor has.
pub const SLOTS: usize = 4;
/// Bytes one of them covers, if they are aligned.
const SLOT_BYTES: u64 = 8;

/// Why memory cannot be watched.
#[derive(Debug)]
pub enum Refused {
    /// `perf_event_paranoid` is higher than what a user may use.
    Setting(i32),
    /// The kernel refuses it for this program.
    Permission,
    /// All debug registers are taken, by Stopar or by somebody else.
    Occupied,
    /// The value needs more debug registers than there are.
    TooLong,
    /// The kernel, processor or virtual machine has no watchpoints that work.
    Unsupported(String),
    /// The limit of open files or of locked memory.
    Limit(&'static str),
    Gone,
    Io(io::Error),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Setting(level) => write!(
                f,
                "this system does not allow watching memory: the kernel setting perf_event_paranoid is {level}, and \
                 at most 2 is needed. Stopar does not change it"
            ),
            Refused::Permission => write!(f, "the system does not allow Stopar to watch this program"),
            Refused::Occupied => write!(
                f,
                "all {SLOTS} watchpoints of the processor are taken. Stop another search, or a debugger that uses them"
            ),
            Refused::TooLong => write!(f, "at most {} bytes can be watched at once", SLOTS as u64 * SLOT_BYTES),
            Refused::Unsupported(why) => {
                write!(f, "memory cannot be watched here, {why}. In a virtual machine this is common")
            }
            Refused::Limit(what) => write!(f, "the limit of {what} is too low to watch all threads of the game"),
            Refused::Gone => write!(f, "the game has ended"),
            Refused::Io(e) => write!(f, "memory cannot be watched: {e}"),
        }
    }
}

impl std::error::Error for Refused {}

impl From<Refused> for Error {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Setting(_) | Refused::Permission => Error::Permission,
            Refused::Gone => Error::Gone,
            Refused::Io(e) => Error::Io(e),
            other => Error::Io(io::Error::other(other.to_string())),
        }
    }
}

fn paranoid() -> Option<i32> {
    fs::read_to_string("/proc/sys/kernel/perf_event_paranoid").ok()?.trim().parse().ok()
}

/// What an error of `perf_event_open` means for a watchpoint.
fn refused(e: io::Error) -> Refused {
    match e.raw_os_error() {
        Some(libc::EPERM | libc::EACCES) => match paranoid() {
            Some(level) if level > 2 => Refused::Setting(level),
            _ => Refused::Permission,
        },
        Some(libc::ENOSPC) => Refused::Occupied,
        Some(libc::ENOSYS | libc::ENOENT) => Refused::Unsupported("the kernel is built without them".into()),
        Some(libc::ENODEV | libc::EOPNOTSUPP) => Refused::Unsupported("the processor does not offer them".into()),
        Some(libc::EMFILE | libc::ENFILE) => Refused::Limit("open files"),
        Some(libc::ESRCH) => Refused::Gone,
        _ => Refused::Io(e),
    }
}

/// The aligned parts of 1, 2, 4 or 8 bytes that cover the memory, as debug registers need them.
pub fn parts(addr: u64, len: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let (mut at, mut left) = (addr, len);
    while left > 0 {
        let aligned = if at == 0 { SLOT_BYTES } else { 1 << at.trailing_zeros().min(3) };
        let part = aligned.min(1 << left.ilog2().min(3));
        out.push((at, part));
        at = at.wrapping_add(part);
        left -= part;
    }
    out
}

/// Names of registers in `Hit::regs`; the kernel sets the order.
pub const REGS: [&str; 20] = [
    "ax", "bx", "cx", "dx", "si", "di", "bp", "sp", "ip", "flags", "cs", "ss", "r8", "r9", "r10", "r11", "r12", "r13",
    "r14", "r15",
];
/// Bytes of the stack in a hit: two words.
pub const STACK: usize = 16;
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
const SAMPLE_ID: u64 = 1 << 6;
const SAMPLE_REGS_USER: u64 = 1 << 12;
const SAMPLE_STACK_USER: u64 = 1 << 13;
const INHERIT: u64 = 1 << 1;
const EXCLUDE_KERNEL: u64 = 1 << 5;
const EXCLUDE_HV: u64 = 1 << 6;
const WATERMARK: u64 = 1 << 14;
/// Only threads inherit it, not new processes. Since Linux 5.13, like the next one.
const INHERIT_THREAD: u64 = 1 << 35;
const REMOVE_ON_EXEC: u64 = 1 << 36;
const PERF_FLAG_FD_CLOEXEC: u64 = 1 << 3;
const IOC_ENABLE: libc::Ioctl = 0x2400;
const IOC_DISABLE: libc::Ioctl = 0x2401;
const IOC_SET_OUTPUT: libc::Ioctl = 0x2405;
const RECORD_LOST: u32 = 2;
const RECORD_THROTTLE: u32 = 5;
const RECORD_SAMPLE: u32 = 9;
const DATA_HEAD: usize = 1024;
const DATA_TAIL: usize = 1032;
const PAGE: usize = 4096;
/// Pages of data in each buffer, less where locked memory is limited.
const PAGES: usize = 16;
/// Hits after which the reader wakes up before its time.
const WAKE_AFTER: usize = 50;
/// Words of a hit: header, IP, TID, ID, kind of registers, registers, and the stack between its sizes.
const HIT_WORDS: usize = 5 + REGS.len() + 2 + STACK / 8;

/// Hits a second the game has to bear for long, and how many at once.
const RATE: f64 = 10_000.;
const BURST: f64 = 1000.;
/// The watchpoint is turned on again for at least so many.
const SLICE: f64 = 100.;
/// Turning it on and off may take at most this part of the time.
const SWITCHING: u32 = 20;

fn open_event(attr: &mut Attr, tid: i32, cpu: i32) -> io::Result<OwnedFd> {
    let mut raised = false;
    loop {
        // SAFETY: attr is valid during the whole call, only we own the resulting fd.
        let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, &*attr, tid, cpu, -1, PERF_FLAG_FD_CLOEXEC) };
        if fd >= 0 {
            // SAFETY: the kernel has just given us this descriptor.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) });
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EMFILE) if !raised => {
                raised = true;
                raise_file_limit();
            }
            Some(libc::EINVAL | libc::E2BIG) if attr.flags & INHERIT_THREAD != 0 => {
                attr.flags &= !(INHERIT_THREAD | REMOVE_ON_EXEC);
            }
            _ => return Err(e),
        }
    }
}

/// Up to what the user may have anyway: threads times processors is easily more than the usual 1024.
fn raise_file_limit() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: limit is a valid structure for both calls.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            limit.rlim_cur = limit.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

/// Processors that are online, from a list such as `0-7,16`.
fn processors() -> Vec<i32> {
    let text = fs::read_to_string("/sys/devices/system/cpu/online").unwrap_or_default();
    let range = |part: &str| {
        let (from, to) = part.split_once('-').unwrap_or((part, part));
        Some(from.parse::<i32>().ok()?..=to.parse().ok()?)
    };
    let found: Vec<i32> = text.trim().split(',').filter_map(range).flatten().collect();
    if found.is_empty() { vec![0] } else { found }
}

/// The buffer into which all events of one processor write.
struct Ring {
    fd: OwnedFd,
    cpu: i32,
    base: *mut u8,
    data: usize,
    /// The last hit and the events that reported it.
    last: Option<(Hit, Vec<u64>)>,
}

// SAFETY: the pointer leads to a mapping owned only by this structure.
unsafe impl Send for Ring {}

impl Drop for Ring {
    fn drop(&mut self) {
        // SAFETY: base and length come from a successful mmap in `Ring::open`.
        unsafe { libc::munmap(self.base.cast(), PAGE + self.data) };
    }
}

/// What a look into the buffers brought besides hits.
#[derive(Default)]
struct Missed {
    lost: u64,
    throttled: bool,
}

impl Ring {
    fn open(fd: OwnedFd, cpu: i32) -> io::Result<Self> {
        let mut pages = PAGES;
        loop {
            let data = pages * PAGE;
            // SAFETY: we map a new area, nothing existing is overwritten.
            let base = unsafe {
                let access = libc::PROT_READ | libc::PROT_WRITE;
                libc::mmap(ptr::null_mut(), PAGE + data, access, libc::MAP_SHARED, fd.as_raw_fd(), 0)
            };
            if base != libc::MAP_FAILED {
                return Ok(Self { fd, cpu, base: base.cast(), data, last: None });
            }
            let e = io::Error::last_os_error();
            // The kernel says this when the limit of locked memory is reached.
            if e.raw_os_error() != Some(libc::EPERM) || pages == 1 {
                return Err(e);
            }
            pages /= 2;
        }
    }

    fn drain(&mut self, out: &mut Vec<Hit>) -> Missed {
        let mut missed = Missed::default();
        // SAFETY: head and tail lie in the first page of the ring, data in the next ones; indexes are
        // taken modulo its length.
        unsafe {
            let head_ptr = self.base.add(DATA_HEAD).cast::<u64>();
            let tail_ptr = self.base.add(DATA_TAIL).cast::<u64>();
            let head = ptr::read_volatile(head_ptr);
            fence(Ordering::Acquire);
            let mut tail = ptr::read_volatile(tail_ptr);
            let (base, len) = (self.base, self.data);
            let word = |at: u64| ptr::read_volatile(base.add(PAGE + at as usize % len).cast::<u64>());
            while tail < head {
                let header = word(tail);
                let (kind, size) = (header as u32, header >> 48);
                if size == 0 {
                    break;
                }
                match kind {
                    // Without registers it would not be known where the access came from.
                    RECORD_SAMPLE if word(tail + 32) != 0 => {
                        let (hit, id) = sample(|n| word(tail + n * 8));
                        self.add(hit, id, out);
                    }
                    RECORD_SAMPLE => missed.lost += 1,
                    RECORD_LOST => missed.lost += word(tail + 16),
                    RECORD_THROTTLE => missed.throttled = true,
                    _ => {}
                }
                tail += size;
            }
            fence(Ordering::Release);
            ptr::write_volatile(tail_ptr, tail);
        }
        missed
    }

    /// One access can be reported by several events: of neighbouring parts, or of a thread that was found
    /// just when it inherited one.
    fn add(&mut self, hit: Hit, id: u64, out: &mut Vec<Hit>) {
        if let Some((last, ids)) = &mut self.last
            && *last == hit
            && !ids.contains(&id)
        {
            ids.push(id);
            return;
        }
        out.push(hit.clone());
        self.last = Some((hit, vec![id]));
    }
}

/// Decodes a hit from the words of its record, and the event it comes from.
fn sample(word: impl Fn(u64) -> u64) -> (Hit, u64) {
    let mut regs = [0; REGS.len()];
    for (i, r) in regs.iter_mut().enumerate() {
        *r = word(5 + i as u64);
    }
    let at = 5 + REGS.len() as u64;
    let mut stack = [0; STACK];
    let words = STACK as u64 / 8;
    // The size asked for, the bytes, and how many of them are valid.
    if word(at) == STACK as u64 {
        let valid = word(at + 1 + words);
        for (i, bytes) in stack.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            if (i as u64 + 1) * 8 <= valid {
                *bytes = word(at + 1 + i as u64).to_le_bytes();
            }
        }
    }
    (Hit { tid: (word(2) >> 32) as u32, next_ip: word(1), cs: regs[CS_INDEX], regs, stack }, word(3))
}

/// What the hits do not say themselves.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Totals {
    /// Not every access was counted, because there were too many.
    pub incomplete: bool,
    /// How long the memory was watched, and since when.
    pub watched: Duration,
    pub elapsed: Duration,
}

/// Decides when the game had enough hits.
struct Budget {
    tokens: f64,
    counted: Instant,
}

impl Budget {
    fn refill(&mut self, now: Instant) -> Duration {
        let passed = now - self.counted;
        self.tokens = (self.tokens + passed.as_secs_f64() * RATE).min(BURST);
        self.counted = now;
        passed
    }

    /// Time until there is enough for another slice.
    fn wait(&self) -> Duration {
        Duration::from_secs_f64(((SLICE - self.tokens) / RATE).max(0.))
    }
}

/// A watchpoint on all threads of the target, also those that start later.
pub struct Watchpoint {
    rings: Vec<Ring>,
    /// Events that write into a buffer of another one.
    events: Vec<OwnedFd>,
    budget: Budget,
    /// Turned off until then.
    paused: Option<Instant>,
    /// How long it took to turn it off or on.
    switching: Duration,
    started: Instant,
    /// Since when it is on.
    resumed: Instant,
    totals: Totals,
}

impl Watchpoint {
    /// Watches up to 32 bytes. Memory that is not aligned takes more of the [`SLOTS`].
    pub fn open(pid: i32, addr: u64, len: u64, access: Access) -> Result<Self, Refused> {
        let tasks = || -> Result<HashSet<i32>, Refused> {
            let entries = fs::read_dir(format!("/proc/{pid}/task")).map_err(|_| Refused::Gone)?;
            Ok(entries.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect())
        };
        Self::on(addr, len, access, tasks)
    }

    fn on(
        addr: u64,
        len: u64,
        access: Access,
        tasks: impl Fn() -> Result<HashSet<i32>, Refused>,
    ) -> Result<Self, Refused> {
        let parts = parts(addr, len);
        if parts.is_empty() || parts.len() > SLOTS {
            return Err(Refused::TooLong);
        }
        let cpus = processors();
        let now = Instant::now();
        let mut watch = Self {
            rings: Vec::new(),
            events: Vec::new(),
            budget: Budget { tokens: BURST, counted: now },
            paused: None,
            switching: Duration::ZERO,
            started: now,
            resumed: now,
            totals: Totals::default(),
        };
        let mut known = HashSet::new();
        // Threads that start meanwhile inherit the events only from those that already have them. One that
        // gets them twice is recognized by its hits.
        for round in 0..4 {
            let new: Vec<i32> = tasks()?.difference(&known).copied().collect();
            if new.is_empty() {
                break;
            }
            for tid in new {
                known.insert(tid);
                match watch.add_thread(tid, &cpus, &parts, access) {
                    // The thread has ended meanwhile, or it has inherited the events already.
                    Err(Refused::Gone) => {}
                    Err(Refused::Occupied) if round > 0 => {}
                    result => result?,
                }
            }
        }
        if watch.rings.is_empty() {
            return Err(Refused::Gone);
        }
        Ok(watch)
    }

    fn add_thread(&mut self, tid: i32, cpus: &[i32], parts: &[(u64, u64)], access: Access) -> Result<(), Refused> {
        let mut attr = Attr {
            kind: PERF_TYPE_BREAKPOINT,
            size: size_of::<Attr>() as u32,
            sample_period: 1,
            sample_type: SAMPLE_IP | SAMPLE_TID | SAMPLE_ID | SAMPLE_REGS_USER | SAMPLE_STACK_USER,
            flags: INHERIT | EXCLUDE_KERNEL | EXCLUDE_HV | WATERMARK | INHERIT_THREAD | REMOVE_ON_EXEC,
            wakeup_events: (WAKE_AFTER * HIT_WORDS * 8) as u32,
            bp_type: if access == Access::Write { 2 } else { 3 },
            sample_regs_user: REGS_MASK,
            sample_stack_user: STACK as u32,
            ..Attr::default()
        };
        for &(addr, len) in parts {
            (attr.bp_addr, attr.bp_len) = (addr, len);
            for &cpu in cpus {
                let fd = open_event(&mut attr, tid, cpu).map_err(refused)?;
                let Some(ring) = self.rings.iter().find(|r| r.cpu == cpu) else {
                    self.rings.push(Ring::open(fd, cpu).map_err(|e| match e.raw_os_error() {
                        Some(libc::EPERM | libc::ENOMEM) => Refused::Limit("locked memory"),
                        _ => Refused::Io(e),
                    })?);
                    continue;
                };
                // SAFETY: both descriptors are open events.
                if unsafe { libc::ioctl(fd.as_raw_fd(), IOC_SET_OUTPUT, ring.fd.as_raw_fd()) } < 0 {
                    return Err(Refused::Io(io::Error::last_os_error()));
                }
                self.events.push(fd);
            }
        }
        Ok(())
    }

    fn switch(&mut self, on: bool) {
        let start = Instant::now();
        for fd in self.rings.iter().map(|r| &r.fd).chain(&self.events) {
            // SAFETY: the descriptor is an open event. It also covers threads that inherited it.
            unsafe { libc::ioctl(fd.as_raw_fd(), if on { IOC_ENABLE } else { IOC_DISABLE }, 0) };
        }
        let now = Instant::now();
        self.switching = now - start;
        if on {
            (self.paused, self.resumed) = (None, start);
        } else {
            self.totals.watched += now - self.resumed;
            self.totals.incomplete = true;
            let pause = self.budget.wait().max(self.switching * SWITCHING);
            self.paused = Some(now + pause);
        }
    }

    fn drain(&mut self, hits: &mut Vec<Hit>) -> Missed {
        let mut all = Missed::default();
        for ring in &mut self.rings {
            let missed = ring.drain(hits);
            all.lost += missed.lost;
            all.throttled |= missed.throttled;
        }
        self.totals.incomplete |= all.throttled || all.lost > 0;
        all
    }

    /// Waits at most `timeout`, less when there are many hits, and returns all that have gathered.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<Hit>, Refused> {
        let mut hits = Vec::new();
        if let Some(until) = self.paused {
            let now = Instant::now();
            if until > now + timeout {
                std::thread::sleep(timeout);
                return Ok(hits);
            }
            std::thread::sleep(until.saturating_duration_since(now));
            self.budget.refill(Instant::now());
            self.switch(true);
        }
        let mut fds: Vec<libc::pollfd> = self
            .rings
            .iter()
            .map(|r| libc::pollfd { fd: r.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 })
            .collect();
        // SAFETY: fds is a valid array of the given length.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as u64, timeout.as_millis() as i32) };
        // Buffers of processors where the thread has ended are always ready.
        if fds.iter().any(|fd| fd.revents & libc::POLLHUP != 0) && fds.iter().all(|fd| fd.revents & libc::POLLIN == 0) {
            std::thread::sleep(timeout);
        }
        let missed = self.drain(&mut hits);
        let passed = self.budget.refill(Instant::now());
        // The kernel stops counting at some point, but each access still costs about a microsecond.
        let uncounted = if missed.throttled { passed.as_secs_f64() * 1e6 } else { 0. };
        self.budget.tokens -= uncounted.max(hits.len() as f64 + missed.lost as f64);
        if self.budget.tokens <= 0. {
            self.switch(false);
            self.drain(&mut hits);
        }
        Ok(hits)
    }

    pub fn totals(&self) -> Totals {
        let on = if self.paused.is_none() { self.resumed.elapsed() } else { Duration::ZERO };
        Totals { watched: self.totals.watched + on, elapsed: self.started.elapsed(), ..self.totals }
    }
}

/// Tries a watchpoint on this program itself. Some virtual machines accept one and never report a hit.
pub fn check() -> Result<(), Refused> {
    let value = AtomicU32::new(0);
    let addr = value.as_ptr() as u64;
    // SAFETY: only returns a number.
    let tid = unsafe { libc::gettid() };
    let mut watch = Watchpoint::on(addr, 4, Access::Write, || Ok(HashSet::from([tid])))?;
    value.store(1, Ordering::SeqCst);
    let mut hits = Vec::new();
    watch.drain(&mut hits);
    if hits.is_empty() { Err(Refused::Unsupported("the processor does not report any access".into())) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_split_into_aligned_parts() {
        assert_eq!(parts(0x1000, 4), [(0x1000, 4)]);
        assert_eq!(parts(0x1008, 8), [(0x1008, 8)]);
        assert_eq!(parts(0x1002, 4), [(0x1002, 2), (0x1004, 2)]);
        assert_eq!(parts(0x1001, 4), [(0x1001, 1), (0x1002, 2), (0x1004, 1)]);
        assert_eq!(parts(0x1004, 8), [(0x1004, 4), (0x1008, 4)]);
        assert_eq!(parts(0x1000, 32).len(), SLOTS);
        assert!(parts(0x1000, 33).len() > SLOTS && parts(0x1000, 0).is_empty());
        for addr in 0..16 {
            for len in 1..20 {
                let parts = parts(addr, len);
                assert!(parts.iter().all(|(a, l)| a.is_multiple_of(*l) && [1, 2, 4, 8].contains(l)));
                assert_eq!(parts.iter().map(|(_, l)| l).sum::<u64>(), len);
            }
        }
    }

    #[test]
    fn errors_of_the_kernel_are_explained() {
        let of = |code| refused(io::Error::from_raw_os_error(code));
        assert!(matches!(of(libc::ENOSPC), Refused::Occupied));
        assert!(matches!(of(libc::ESRCH), Refused::Gone));
        assert!(matches!(of(libc::EACCES), Refused::Permission | Refused::Setting(_)));
        for code in [libc::ENOENT, libc::ENODEV, libc::EOPNOTSUPP, libc::ENOSYS] {
            assert!(of(code).to_string().contains("virtual machine"));
        }
        assert!(of(libc::EMFILE).to_string().contains("open files"));
        assert!(Refused::Setting(4).to_string().contains("perf_event_paranoid is 4"));
        assert!(Refused::Occupied.to_string().contains("all 4 watchpoints"));
    }

    #[test]
    fn the_budget_lets_bursts_through_and_stops_a_flood() {
        let start = Instant::now();
        let mut budget = Budget { tokens: BURST, counted: start };
        budget.tokens -= 900.;
        assert!(budget.tokens > 0. && budget.wait() == Duration::ZERO);
        budget.tokens -= 600.;
        assert_eq!(budget.wait(), Duration::from_millis(60));
        budget.refill(start + Duration::from_millis(60));
        assert!((budget.tokens - SLICE).abs() < 1.);
        budget.refill(start + Duration::from_secs(60));
        assert_eq!(budget.tokens, BURST);
    }
}
