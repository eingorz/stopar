//! The speed of time in the game.
//!
//! Functions that tell the time jump to code from `stopar-inject`, which converts it. The helper puts all the
//! jumps there at once, at a moment when the code still changes nothing, and then leaves them: if they disappeared
//! together with Stopar, a game that is ahead of the real time would see it go back. A thread here then says
//! which speed is valid, always only for the next few seconds. When Stopar disappears, nobody prolongs that, and
//! the time of the game goes on from where it is at its real pace.

use crate::{Error, script::when_free};
use std::{
    fs,
    ops::RangeInclusive,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use stopar_asm::move_start;
use stopar_helper::{
    Client,
    protocol::{Change, FailKind},
};
use stopar_inject::{self as inject, Goal, LINES, Line, ONE, Payload, Record, at};
use stopar_target::{Bits, Mapping, Memory, ModuleKind, Runtime, maps, modules};

/// Speeds that can be set. Outside of them, games tend to break, and waits get very long or very short.
pub const SPEEDS: RangeInclusive<f64> = 0.1..=10.;

/// For how long a speed is valid without Stopar, and how often that is prolonged.
const LEASE: Duration = Duration::from_secs(3);
const RENEW: Duration = Duration::from_millis(500);
/// A change begins this much later, so that it is written before any thread needs it.
const LEAD: Duration = Duration::from_millis(20);
/// Waits that began in the original functions know nothing of the speed. Those that last about a picture may end
/// before the speed changes for the first time.
const FIRST: Duration = Duration::from_millis(100);
/// How long to wait before saying that the game does not ask for the time.
const LISTEN: Duration = Duration::from_secs(3);
/// How often to look for libraries that the game has loaded since.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// Longest part of a function that is replaced: a jump in the middle of its last instruction.
const MAX_START: usize = 24;
const JUMP: usize = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct SpeedInfo {
    /// The speed that was asked for.
    pub speed: f64,
    pub state: SpeedState,
    pub heard: Heard,
    /// By how much the time of the game is ahead of the real one, in seconds.
    pub ahead: f64,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedState {
    /// No code for it is used in the game.
    Off,
    On,
    /// Time is on its way back to the real one; after that, the original code returns.
    Returning {
        left: Duration,
    },
}

/// Whether the game asks for the time where Stopar can answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    Waiting,
    Yes,
    Never,
}

impl SpeedInfo {
    /// Nothing is changed.
    pub fn off() -> Self {
        Self { speed: 1., state: SpeedState::Off, heard: Heard::Waiting, ahead: 0., problem: None }
    }
}

/// Hooks that tell the time; the others only wait.
fn tells_time(hook: usize) -> bool {
    matches!(hook, 0..=3 | 32..=35 | 24..=29)
}

const NATIVE: [(&str, usize); 24] = [
    ("clock_gettime", 0),
    ("gettimeofday", 1),
    ("time", 2),
    ("timespec_get", 3),
    ("nanosleep", 4),
    ("clock_nanosleep", 5),
    ("usleep", 6),
    ("sleep", 7),
    ("pthread_cond_timedwait", 8),
    ("pthread_cond_clockwait", 9),
    ("sem_timedwait", 10),
    ("sem_clockwait", 11),
    ("pthread_mutex_timedlock", 12),
    ("pthread_mutex_clocklock", 13),
    ("pthread_rwlock_timedrdlock", 14),
    ("pthread_rwlock_timedwrlock", 15),
    ("pthread_rwlock_clockrdlock", 16),
    ("pthread_rwlock_clockwrlock", 17),
    ("pthread_timedjoin_np", 18),
    ("pthread_clockjoin_np", 19),
    ("cnd_timedwait", 20),
    ("mtx_timedlock", 21),
    ("syscall", 22),
    ("timerfd_settime", 23),
];
/// The same with 64-bit seconds in 32-bit programs.
const NATIVE_WIDE: [(&str, usize); 21] = [
    ("__clock_gettime64", 32),
    ("__gettimeofday64", 33),
    ("__time64", 34),
    ("__timespec_get64", 35),
    ("__nanosleep64", 36),
    ("__clock_nanosleep_time64", 37),
    ("__pthread_cond_timedwait64", 40),
    ("__pthread_cond_clockwait64", 41),
    ("__sem_timedwait64", 42),
    ("__sem_clockwait64", 43),
    ("__pthread_mutex_timedlock64", 44),
    ("__pthread_mutex_clocklock64", 45),
    ("__pthread_rwlock_timedrdlock64", 46),
    ("__pthread_rwlock_timedwrlock64", 47),
    ("__pthread_rwlock_clockrdlock64", 48),
    ("__pthread_rwlock_clockwrlock64", 49),
    ("__pthread_timedjoin_np64", 50),
    ("__pthread_clockjoin_np64", 51),
    ("__cnd_timedwait64", 52),
    ("__mtx_timedlock64", 53),
    ("__timerfd_settime64", 55),
];
/// `timeGetTime`, `QueryPerformanceCounter` and `Sleep` lead to the functions of `ntdll` in Wine.
const WINDOWS: [(&str, &str, usize); 7] = [
    ("ntdll.dll", "NtQueryPerformanceCounter", 24),
    ("ntdll.dll", "NtGetTickCount", 25),
    ("kernel32.dll", "GetTickCount", 26),
    ("kernelbase.dll", "GetTickCount", 27),
    ("kernel32.dll", "GetTickCount64", 28),
    ("kernelbase.dll", "GetTickCount64", 29),
    ("ntdll.dll", "NtDelayExecution", 30),
];

/// Libraries that get the real time: the C library itself, drivers, sound, the window system. They compare it with
/// the clock of the system, and with another time they could wait forever.
const SYSTEM: &[&str] = &[
    "gameoverlayrenderer",
    "ld-linux",
    "ld-musl",
    "libEGL",
    "libGL",
    "libLLVM",
    "libMangoHud",
    "libVkLayer",
    "libX11",
    "libXext",
    "libXi.",
    "libXrandr",
    "libasound",
    "libc-2",
    "libc.",
    "libcrypto",
    "libcurl",
    "libdbus",
    "libdecor",
    "libdl",
    "libdrm",
    "libgallium",
    "libgamemode",
    "libgbm",
    "libgio",
    "libglib",
    "libglapi",
    "libjack",
    "libm.",
    "libnss",
    "libnvidia",
    "libopenal",
    "libpipewire",
    "libpthread",
    "libpulse",
    "libresolv",
    "librt",
    "libspa",
    "libssl",
    "libsystemd",
    "libudev",
    "libvulkan",
    "libwayland",
    "libxcb",
    "vdso",
];

fn is_system(m: &Mapping) -> bool {
    if m.path == "[vdso]" {
        return true;
    }
    let Some(name) = m.file_name() else { return false };
    let folder = ["/dri/", "/pipewire", "/spa-", "/alsa-lib/", "/pulseaudio/", "/vdpau/", "/gbm/"];
    SYSTEM.iter().any(|s| name.starts_with(s)) || folder.iter().any(|f| m.path.contains(f))
}

/// Code of the system, sorted, with neighbours joined.
fn system_ranges(maps: &[Mapping]) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for m in maps.iter().filter(|m| m.exec && is_system(m)) {
        match out.last_mut() {
            Some(last) if last.1 == m.start => last.1 = m.end,
            _ => out.push((m.start, m.end)),
        }
    }
    out.truncate(inject::MAX_RANGES);
    out
}

/// A function that is replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Site {
    hook: usize,
    name: String,
    addr: u64,
    original: Vec<u8>,
    jump: Vec<u8>,
}

impl Site {
    fn range(&self) -> std::ops::Range<u64> {
        self.addr..self.addr + self.original.len() as u64
    }

    const SIZE: usize = 24 + 2 * MAX_START;

    /// Kept in the game, so that a later Stopar can put the original code back.
    fn to_bytes(&self) -> Vec<u8> {
        let numbers = [self.hook as u64, self.addr, self.original.len() as u64];
        let mut out: Vec<u8> = numbers.iter().flat_map(|n| n.to_le_bytes()).collect();
        for bytes in [&self.original, &self.jump] {
            out.extend(bytes);
            out.resize(out.len().next_multiple_of(MAX_START), 0);
        }
        out
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let number = |i: usize| u64::from_le_bytes(bytes.as_chunks::<8>().0[i]);
        let len = usize::try_from(number(2)).ok().filter(|len| (JUMP..=MAX_START).contains(len))?;
        let hook = usize::try_from(number(0)).ok().filter(|hook| *hook < inject::HOOKS)?;
        let part = |at: usize| bytes[at..at + len].to_vec();
        number(1).checked_add(len as u64)?;
        Some(Self { hook, name: String::new(), addr: number(1), original: part(24), jump: part(24 + MAX_START) })
    }
}

/// Functions of the game to replace, and what else the code needs to know about it.
struct Found {
    sites: Vec<(usize, String, u64)>,
    /// `__errno_location`
    error: u64,
}

fn unusable(why: impl Into<String>) -> Error {
    Error::NoSpeed(why.into())
}

fn find(memory: &Memory, maps: &[Mapping], bits: Bits, runtime: Runtime) -> Result<Found, Error> {
    let modules = modules::list(memory, maps);
    if runtime != Runtime::Native {
        let mut sites = Vec::new();
        for (module, name, hook) in WINDOWS {
            let loaded = |m: &&modules::Module| {
                m.kind == ModuleKind::Pe && m.bits == bits && m.in_loader && m.name.eq_ignore_ascii_case(module)
            };
            let module = modules.iter().find(loaded);
            if let Some(addr) = module.and_then(|m| modules::code_export(memory, maps, m, name)) {
                sites.push((hook, name.to_owned(), addr));
            }
        }
        for needed in [24, 30] {
            if !sites.iter().any(|(hook, ..)| *hook == needed) {
                return Err(unusable("the functions that tell the time were not found in Wine, is the game starting?"));
            }
        }
        return Ok(Found { sites, error: 0 });
    }
    let namespace = |pid: &str| fs::read_link(format!("/proc/{pid}/ns/time")).ok();
    if namespace(&memory.pid().to_string()) != namespace("self") {
        return Err(unusable("the game runs in a container with a time of its own"));
    }
    let library = |m: &&modules::Module| {
        let named = ["libc.so", "libc-2", "libpthread", "librt", "ld-musl", "libc.musl"];
        m.kind == ModuleKind::Elf && m.bits == bits && named.iter().any(|n| m.name.starts_with(n))
    };
    let mut libraries: Vec<_> = modules.iter().filter(library).collect();
    // In an old C library, threads have a library of their own and the main one only leads there.
    libraries.sort_by_key(|m| !m.name.starts_with("libpthread"));
    let names: Vec<_> = NATIVE.iter().chain(NATIVE_WIDE.iter().filter(|_| bits == Bits::B32)).collect();
    let (mut sites, mut error) = (Vec::<(usize, String, u64)>::new(), 0);
    for library in libraries {
        let threads = library.name.starts_with("libpthread");
        let wanted = |n: &str| n == "__errno_location" || names.iter().any(|(name, _)| *name == n);
        for function in modules::elf_functions(memory, library.base, bits, wanted) {
            let Some((name, hook)) = names.iter().find(|(name, _)| *name == function.name) else {
                error = function.addr;
                continue;
            };
            let of_threads = ["pthread_", "__pthread_", "sem_", "__sem_"].iter().any(|p| name.starts_with(p));
            let known = sites.iter().any(|(h, _, addr)| h == hook || *addr == function.addr);
            if known || threads && !of_threads {
                continue;
            }
            let addr = if function.chooses {
                // The game calls the function of the kernel directly then.
                let kernel = maps.iter().find(|m| m.path == "[vdso]").map(|m| m.start);
                let name = format!("__vdso_{name}");
                let found = kernel.map(|base| modules::elf_functions(memory, base, bits, |n| n == name));
                let found = found.and_then(|f| f.first().map(|f| f.addr));
                found.ok_or_else(|| unusable(format!("{name} was not found in the kernel")))?
            } else {
                function.addr
            };
            sites.push((*hook, (*name).to_owned(), addr));
        }
    }
    let has = |hook| sites.iter().any(|(h, ..)| *h == hook);
    if !has(0) || !has(5) || error == 0 {
        return Err(unusable("this program has no C library of the system, so its waits could not follow the time"));
    }
    Ok(Found { sites, error })
}

/// A page with jumps to the hooks and the moved starts of functions, near the functions.
mod page {
    pub const MARK: &[u8; 16] = b"stopar jumps v1\0";
    pub const CODE: u64 = 0x40;
    /// Space for one function: a jump to its hook, then its start.
    pub const SLOT: u64 = 0x40;
    pub const START: u64 = 0x10;
    /// Where the list of functions begins.
    pub const SITES: u64 = 0x1000;
    pub const SIZE: u32 = 0x3000;
    pub const MOST: usize = 0x2000 / super::Site::SIZE;
}
/// Functions this close share a page.
const CLOSE: u64 = 1 << 30;

/// The code in a game.
#[derive(Debug, Clone)]
struct Installed {
    /// Where its data are.
    data: u64,
    sites: Vec<Site>,
}

impl Installed {
    /// Finds what an earlier Stopar has left. `None` if there is nothing.
    fn left(memory: &Memory, maps: &[Mapping], bits: Bits, runtime: Runtime) -> Result<Option<Self>, Error> {
        let Ok(found) = find(memory, maps, bits, runtime) else { return Ok(None) };
        let payload = payload(bits);
        for (_, _, addr) in &found.sites {
            let Some(target) = jump_target(memory, *addr, bits) else { continue };
            let page = target & !0xfff;
            let Ok(head) = memory.read_array::<32>(page) else { continue };
            if head[..16] != *page::MARK {
                continue;
            }
            let word = |i: usize| u64::from_le_bytes(head.as_chunks::<8>().0[i]);
            let (code, version) = (word(2), word(3));
            if version != payload.version {
                return Err(unusable(
                    "another version of Stopar has left its speed control in the game, restart the game",
                ));
            }
            let data = code.wrapping_add(payload.data());
            let mut sites = Vec::new();
            for i in 0..3 {
                let page = memory.read_u64(data.wrapping_add(at::PAGES + i * 8))?;
                if page == 0 {
                    continue;
                }
                let count = (memory.read_u64(page.wrapping_add(32))? as usize).min(page::MOST);
                let bytes = memory.read_vec(page.wrapping_add(page::SITES), count * Site::SIZE)?;
                for bytes in bytes.as_chunks::<{ Site::SIZE }>().0 {
                    let mut site =
                        Site::from_bytes(bytes).ok_or_else(|| unusable("its data in the game are damaged"))?;
                    // Only functions that would be replaced now may ever be written to.
                    let known = found.sites.iter().find(|(hook, _, addr)| (*hook, *addr) == (site.hook, site.addr));
                    let Some((_, name, _)) = known else { continue };
                    site.name = name.clone();
                    sites.push(site);
                }
            }
            return Ok(Some(Self { data, sites }));
        }
        Ok(None)
    }

    /// Puts the code into the game. It does nothing yet, and the functions do not lead to it.
    fn new(
        memory: &Memory,
        maps: &[Mapping],
        bits: Bits,
        runtime: Runtime,
        client: &mut Client,
        taken: &[std::ops::Range<u64>],
    ) -> Result<Self, Error> {
        let mut memory_taken = Vec::new();
        let result = Self::build(memory, maps, bits, runtime, client, &mut memory_taken).and_then(|installed| {
            let overlaps = |s: &&Site| taken.iter().any(|t| t.start < s.range().end && s.range().start < t.end);
            match installed.sites.iter().find(overlaps) {
                Some(site) => Err(Error::SpeedTaken(site.name.clone())),
                None => Ok(installed),
            }
        });
        if result.is_err() {
            // Nothing leads there yet.
            memory_taken.into_iter().for_each(|addr| _ = client.free(addr));
        }
        result
    }

    fn build(
        memory: &Memory,
        maps: &[Mapping],
        bits: Bits,
        runtime: Runtime,
        client: &mut Client,
        taken: &mut Vec<u64>,
    ) -> Result<Self, Error> {
        let found = find(memory, maps, bits, runtime)?;
        let payload = payload(bits);
        let mut take = |near, size| -> Result<u64, Error> {
            let addr = client.alloc(near, size)?;
            taken.push(addr);
            Ok(addr)
        };
        let code = take(None, payload.size())?;
        let data = code + payload.data();
        let mut groups: Vec<Vec<&(usize, String, u64)>> = Vec::new();
        for site in &found.sites {
            let near = |g: &&mut Vec<&(usize, String, u64)>| g[0].2.abs_diff(site.2) < CLOSE && g.len() < page::MOST;
            match groups.iter_mut().find(near) {
                Some(group) => group.push(site),
                None => groups.push(vec![site]),
            }
        }
        if groups.len() > 3 {
            return Err(unusable("the functions that tell the time are too far from each other"));
        }
        let mut originals = [0u64; inject::HOOKS];
        let mut sites = Vec::new();
        let mut pages = Vec::new();
        for group in groups {
            let page = take(Some(group[0].2), page::SIZE)?;
            pages.push(page);
            let mut list = Vec::new();
            for (i, (hook, name, addr)) in group.iter().enumerate() {
                let slot = page + page::CODE + i as u64 * page::SLOT;
                if slot + page::SLOT > page + page::SITES {
                    return Err(unusable("there are too many functions that tell the time"));
                }
                let mut function = vec![0; 1024];
                let got = memory.read_partial(*addr, &mut function);
                let moved = move_start(&function[..got], *addr, JUMP, asm_bits(bits), slot + page::START);
                let moved = moved.map_err(|why| unusable(format!("{name} cannot be replaced: {why}")))?;
                let hook_at = code + payload.hook(*hook).ok_or(Error::Internal)?;
                let jump = jump(*addr, slot, bits).ok_or_else(|| unusable(format!("{name} is too far for a jump")))?;
                if moved.code.len() as u64 > page::SLOT - page::START || moved.len > MAX_START {
                    return Err(unusable(format!("{name} cannot be replaced: its start is too long")));
                }
                let there = match bits {
                    Bits::B64 => [&[0xff, 0x25, 0, 0, 0, 0][..], &hook_at.to_le_bytes()].concat(),
                    Bits::B32 => crate::speed::jump(slot, hook_at, bits).ok_or(Error::Internal)?,
                };
                memory.write(slot, &there)?;
                memory.write(slot + page::START, &moved.code)?;
                originals[*hook] = slot + page::START;
                let mut bytes = jump;
                bytes.resize(moved.len, 0x90);
                let original = function[..moved.len].to_vec();
                list.push(Site { hook: *hook, name: name.clone(), addr: *addr, original, jump: bytes });
            }
            let numbers = [code, payload.version, list.len() as u64];
            let head = [&page::MARK[..], &numbers.map(u64::to_le_bytes).concat()].concat();
            memory.write(page, &head)?;
            memory.write(page + page::SITES, &list.iter().flat_map(Site::to_bytes).collect::<Vec<u8>>())?;
            sites.extend(list);
        }
        // Whatever was in the memory before must not be taken for a time that the game has seen.
        let mut image = payload.image.to_vec();
        image.resize(payload.size() as usize, 0);
        memory.write(code, &image)?;
        let write = |offset: u64, value: u64| memory.write(data + offset, &value.to_le_bytes());
        let wide = originals[32] != 0 && originals[37] != 0;
        write(at::NOW, originals[if wide { 32 } else { 0 }])?;
        write(at::SLEEP, originals[if wide { 37 } else { 5 }])?;
        write(at::ERROR, found.error)?;
        memory.write(data + at::WIDE, &[u8::from(wide)])?;
        for (i, page) in pages.iter().enumerate() {
            write(at::PAGES + i as u64 * 8, *page)?;
        }
        memory.write(data + at::ORIGINAL, &originals.map(u64::to_le_bytes).concat())?;
        memory.write(data + inject::record_at(0), &inject::record_bytes(&[Line::SAME; LINES]))?;
        if runtime == Runtime::Native {
            let (offset, bytes) = inject::list_at(0, &system_ranges(maps));
            memory.write(data + offset, &bytes)?;
        }
        Ok(Self { data, sites })
    }

    /// Lets the functions lead to the code, or the other way round. The ones that already do are left alone.
    fn switch(&self, on: bool, memory: &Memory, client: &mut Client) -> Result<(), Error> {
        let mut changes = Vec::new();
        for site in &self.sites {
            let (from, to) = if on { (&site.original, &site.jump) } else { (&site.jump, &site.original) };
            let now = memory.read_vec(site.addr, to.len())?;
            if now == *to {
                continue;
            }
            if now != *from {
                return Err(Error::SpeedTaken(site.name.clone()));
            }
            // Both begin with whole instructions at the same places only at the start, so a thread in between waits
            // for the next attempt.
            changes.push(Change { addr: site.addr, expect: now, new: to.clone(), moves: Vec::new() });
        }
        if changes.is_empty() {
            return Ok(());
        }
        let patch = when_free(|| client.patch_all(changes.clone())).map_err(|e| match e {
            e if e.is(FailKind::Busy) => Error::CodeInUse,
            e if e.is(FailKind::Conflict) => Error::SpeedTaken("a function that tells the time".into()),
            e => e.into(),
        })?;
        // Before this, a crash of the helper puts back what was there, which changes no time either.
        Ok(client.keep(patch)?)
    }
}

fn payload(bits: Bits) -> &'static Payload {
    Payload::for_bits(if bits == Bits::B64 { 64 } else { 32 })
}

fn asm_bits(bits: Bits) -> stopar_asm::Bits {
    crate::memory::asm_bits(bits)
}

/// `jmp rel32`
fn jump(from: u64, to: u64, bits: Bits) -> Option<Vec<u8>> {
    let distance = to.wrapping_sub(from + JUMP as u64);
    // Addresses of 32-bit code start again after the last one, so every place can be reached.
    let distance = if bits == Bits::B32 { distance as i32 } else { i32::try_from(distance as i64).ok()? };
    Some([&[0xe9][..], &distance.to_le_bytes()].concat())
}

fn jump_target(memory: &Memory, addr: u64, bits: Bits) -> Option<u64> {
    let bytes: [u8; JUMP] = memory.read_array(addr).ok()?;
    let distance = i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let target = addr.wrapping_add(JUMP as u64).wrapping_add_signed(distance.into());
    (bytes[0] == 0xe9).then_some(if bits == Bits::B32 { target & 0xffff_ffff } else { target })
}

/// The clocks of the game as Stopar reads them, in the units of the code.
struct Clocks {
    memory: Arc<Memory>,
    data: u64,
    native: bool,
    /// The clock of the system behind `QueryPerformanceCounter`, once it is known.
    counter: Option<i32>,
    /// How closely each candidate has followed it so far.
    distances: [i64; CANDIDATES.len()],
    looks: u32,
}

/// Wine and Proton use different ones, and some are the same until the computer sleeps for the first time.
const CANDIDATES: [i32; 3] = [libc::CLOCK_MONOTONIC_RAW, libc::CLOCK_BOOTTIME, libc::CLOCK_MONOTONIC];
/// `TickCount` in the page that Windows shares with all programs.
const TICK_COUNT: u64 = 0x7ffe_0320;

fn clock(id: i32) -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: t is a valid variable.
    unsafe { libc::clock_gettime(id, &mut t) };
    t.tv_sec * 1_000_000_000 + t.tv_nsec
}

impl Clocks {
    fn unit(&self, time: Duration) -> i64 {
        time.as_nanos() as i64 / if self.native { 1 } else { 100 }
    }

    fn now(&self) -> [Option<i64>; LINES] {
        if self.native {
            return [libc::CLOCK_REALTIME, libc::CLOCK_MONOTONIC, libc::CLOCK_MONOTONIC_RAW, libc::CLOCK_BOOTTIME]
                .map(|id| Some(clock(id)));
        }
        let ticks = self.memory.read_u64(TICK_COUNT).ok().map(|t| (t as i64).saturating_mul(10_000));
        [self.counter.map(|id| clock(id) / 100), ticks, None, None]
    }

    /// Finds out which clock the counter is from what the game was told last. Returns whether it has just become known.
    fn listen(&mut self) -> bool {
        const LOOKS: u32 = 8;
        const NEAR: i64 = 500_000;
        if self.native || self.counter.is_some() {
            return false;
        }
        let Some(raw) = self.memory.read_u64(self.data + at::RAW).ok().filter(|raw| *raw != 0) else { return false };
        for (distance, id) in self.distances.iter_mut().zip(CANDIDATES) {
            let now = clock(id) / 100 - raw as i64;
            // The game asked before this moment.
            *distance = if now < 0 { i64::MAX } else { now.min(*distance) };
        }
        self.looks += 1;
        if self.looks < LOOKS {
            return false;
        }
        let best = (0..CANDIDATES.len()).min_by_key(|i| self.distances[*i]).filter(|i| self.distances[*i] < NEAR);
        self.counter = best.map(|i| CANDIDATES[i]);
        self.counter.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Wanted {
    Speed(f64),
    Real,
}

struct State {
    wanted: Wanted,
    /// Not written yet.
    changed: bool,
    stop: bool,
    record: Record,
    /// The clock behind `QueryPerformanceCounter`, see [`Clocks`].
    counter: Option<i32>,
    problem: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

/// The thread that writes speeds into the game.
struct Keeper {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run(&self, mut clocks: Clocks, mut number: u8, owner: u32, begin: Instant) {
        thread::sleep(begin.saturating_duration_since(Instant::now()));
        let mut ranges = None;
        let mut looked = Instant::now();
        let mut written = Instant::now();
        loop {
            let mut state = self.state();
            let fixed = matches!(state.wanted, Wanted::Speed(speed) if speed != 1.);
            let wait = match () {
                _ if state.changed || state.stop => Duration::ZERO,
                _ if !clocks.native && clocks.counter.is_none() => Duration::from_millis(25),
                _ => RENEW,
            };
            if !wait.is_zero() {
                state = self.wake.wait_timeout(state, wait).unwrap_or_else(|e| e.into_inner()).0;
            }
            let (wanted, stop) = (state.wanted, state.stop);
            let (changed, record) = (std::mem::take(&mut state.changed), state.record);
            drop(state);
            let memory = clocks.memory.clone();
            if !memory.is_alive() {
                return;
            }
            if !memory.read_u32(clocks.data + at::OWNER).is_ok_and(|now| now == owner) {
                self.state().problem = Some("another window of Stopar has taken over the speed of this game".into());
                return;
            }
            let known = clocks.listen();
            if known {
                self.state().counter = clocks.counter;
            }
            if changed || known || stop || fixed && written.elapsed() >= RENEW {
                // At the end, only a speed has to be ended; the way back to the real time does so on its own.
                let goal = match wanted {
                    Wanted::Speed(_) if stop => Some(Goal::Speed { speed: ONE, lease: 0 }),
                    Wanted::Speed(speed) => {
                        Some(Goal::Speed { speed: (speed * f64::from(ONE)).round() as u32, lease: clocks.unit(LEASE) })
                    }
                    Wanted::Real if stop => None,
                    Wanted::Real => Some(Goal::Real),
                };
                if let Some(goal) = goal {
                    match publish(&clocks, record, number.wrapping_add(1), goal) {
                        Ok(record) => {
                            number = number.wrapping_add(1);
                            written = Instant::now();
                            self.state().record = record;
                        }
                        // The game has ended.
                        Err(_) => return,
                    }
                }
            }
            if stop {
                return;
            }
            if clocks.native && looked.elapsed() > LOOK_AGAIN {
                looked = Instant::now();
                let now = maps::read(memory.pid()).map(|maps| system_ranges(&maps)).unwrap_or_default();
                if !now.is_empty() && ranges.as_ref() != Some(&now) {
                    let next = memory.read_array::<1>(clocks.data + at::ACTIVE_LIST).map_or(0, |[n]| (n + 1) % 4);
                    let (offset, bytes) = inject::list_at(next, &now);
                    let done = memory.write(clocks.data + offset, &bytes);
                    if done.and_then(|()| memory.write(clocks.data + at::ACTIVE_LIST, &[next])).is_err() {
                        return;
                    }
                    ranges = Some(now);
                }
            }
        }
    }
}

/// Writes a record that goes on from the last one and says that it is valid.
fn publish(clocks: &Clocks, last: Record, number: u8, goal: Goal) -> stopar_target::Result<Record> {
    let lead = clocks.unit(LEAD);
    loop {
        let started = Instant::now();
        let now = clocks.now();
        // Another change may come on its own soon: the one before, or the end of its time.
        let settled = |i: usize| now[i].is_none_or(|now| last[i].is_settled(now, now + lead));
        if !(0..LINES).all(settled) {
            thread::sleep(Duration::from_millis(1));
            continue;
        }
        let record: Record = std::array::from_fn(|i| now[i].map_or(last[i], |now| last[i].then(now, now + lead, goal)));
        clocks.memory.write(clocks.data + inject::record_at(number), &inject::record_bytes(&record))?;
        // When this thread was held up, the moment of the change would be over already.
        if started.elapsed() < LEAD / 2 {
            clocks.memory.write(clocks.data + at::ACTIVE, &[number])?;
            return Ok(record);
        }
    }
}

impl Keeper {
    fn start(memory: Arc<Memory>, data: u64, native: bool, begin: Instant) -> Result<Self, Error> {
        static OWNERS: AtomicU32 = AtomicU32::new(0);
        let owner = std::process::id().wrapping_mul(0x9e37_79b1).wrapping_add(OWNERS.fetch_add(1, Ordering::Relaxed));
        memory.write(data + at::OWNER, &owner.to_le_bytes())?;
        let [number] = memory.read_array(data + at::ACTIVE)?;
        let record =
            inject::record_from(&memory.read_array::<{ inject::RECORD_SIZE }>(data + inject::record_at(number))?);
        let state =
            State { wanted: Wanted::Speed(1.), changed: true, stop: false, record, counter: None, problem: None };
        let shared = Arc::new(Shared { state: Mutex::new(state), wake: Condvar::new() });
        let mut clocks =
            Clocks { memory, data, native, counter: None, distances: [i64::MAX; CANDIDATES.len()], looks: 0 };
        clocks.listen();
        let run = shared.clone();
        let thread = thread::Builder::new().name("speed".into()).spawn(move || run.run(clocks, number, owner, begin));
        Ok(Self { shared, thread: Some(thread.map_err(|e| Error::Helper(e.into()))?) })
    }

    fn set(&self, wanted: Wanted) {
        let mut state = self.shared.state();
        state.changed |= state.wanted != wanted;
        state.wanted = wanted;
        drop(state);
        self.shared.wake.notify_all();
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.shared.state().stop = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The speed control of one game.
pub(crate) struct Speed {
    // Dropped first: the game goes on at its real pace.
    keeper: Option<Keeper>,
    installed: Installed,
    memory: Arc<Memory>,
    native: bool,
    asked: f64,
    /// When a speed was set for the first time.
    since: Option<Instant>,
    /// Why the original code could not be put back, and when that was tried.
    failed: Option<(Instant, String)>,
}

impl Speed {
    /// What an earlier Stopar has left in the game, now at the real pace.
    pub fn left(memory: &Arc<Memory>, maps: &[Mapping], bits: Bits, runtime: Runtime) -> Result<Option<Self>, Error> {
        let Some(installed) = Installed::left(memory, maps, bits, runtime)? else { return Ok(None) };
        Self::of(installed, memory, runtime).map(Some)
    }

    fn of(installed: Installed, memory: &Arc<Memory>, runtime: Runtime) -> Result<Self, Error> {
        let native = runtime == Runtime::Native;
        let keeper = Some(Keeper::start(memory.clone(), installed.data, native, Instant::now() + FIRST)?);
        Ok(Self { keeper, installed, memory: memory.clone(), native, asked: 1., since: None, failed: None })
    }

    /// Adds the code to the game. `taken` are ranges that others have replaced, with what they are.
    pub fn install(
        memory: &Arc<Memory>,
        bits: Bits,
        runtime: Runtime,
        client: &mut Client,
        taken: &[std::ops::Range<u64>],
    ) -> Result<Self, Error> {
        let maps = maps::read(memory.pid())?;
        let installed = Installed::new(memory, &maps, bits, runtime, client, taken)?;
        // After a failure here the memory stays: some functions may lead there if the helper has crashed.
        installed.switch(true, memory, client)?;
        Self::of(installed, memory, runtime)
    }

    pub fn needs_helper(&self) -> bool {
        self.installed.sites.iter().any(|s| !self.memory.read_vec(s.addr, s.jump.len()).is_ok_and(|now| now == s.jump))
    }

    pub fn set(&mut self, speed: f64, client: Option<&mut Client>) -> Result<(), Error> {
        let mut begin = Instant::now();
        if let Some(client) = client {
            self.installed.switch(true, &self.memory, client)?;
            begin += FIRST;
        }
        if self.keeper.as_ref().is_none_or(|k| k.shared.state().problem.is_some()) {
            self.keeper = None;
            self.keeper = Some(Keeper::start(self.memory.clone(), self.installed.data, self.native, begin)?);
        }
        if let Some(keeper) = &self.keeper {
            keeper.set(Wanted::Speed(speed));
        }
        if speed != 1. {
            self.since.get_or_insert_with(Instant::now);
        }
        (self.asked, self.failed) = (speed, None);
        Ok(())
    }

    /// Lets time return to the real one. Then [`has_returned`](Self::has_returned).
    pub fn stop(&mut self) {
        if let Some(keeper) = &self.keeper {
            keeper.set(Wanted::Real);
        }
        (self.asked, self.failed) = (1., None);
    }

    /// Whether the time is the real one, so that the original code can be put back.
    pub fn has_returned(&self) -> bool {
        let Some(keeper) = &self.keeper else { return false };
        let tried = self.failed.as_ref().is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(2));
        let state = keeper.shared.state();
        !tried && state.wanted == Wanted::Real && !state.changed && self.left_until_real(&state) == 0
    }

    /// Takes the functions away from the code, which stays in the memory: a thread may still be in it.
    pub fn restore(&mut self, client: &mut Client) -> Result<(), Error> {
        self.installed.switch(false, &self.memory, client)?;
        (self.keeper, self.since) = (None, None);
        Ok(())
    }

    pub fn restore_failed(&mut self, why: String) {
        self.failed = Some((Instant::now(), why));
    }

    fn now(&self, state: &State) -> [Option<i64>; LINES] {
        let (memory, data, counter) = (self.memory.clone(), self.installed.data, state.counter);
        Clocks { memory, data, native: self.native, counter, distances: [0; 3], looks: 0 }.now()
    }

    /// In the units of the clocks.
    fn left_until_real(&self, state: &State) -> i64 {
        let now = self.now(state);
        // A counter that is not known has never been changed.
        let left = |i: usize| {
            now[i].filter(|_| state.record[i] != Line::SAME).map_or(0, |now| (state.record[i].r2 - now).max(0))
        };
        (0..LINES).map(left).max().unwrap_or(0)
    }

    pub fn ranges(&self) -> impl Iterator<Item = std::ops::Range<u64>> + '_ {
        self.installed.sites.iter().filter(|_| self.keeper.is_some()).map(Site::range)
    }

    pub fn is_on(&self) -> bool {
        self.keeper.is_some()
    }

    pub fn info(&self) -> SpeedInfo {
        let Some(keeper) = &self.keeper else { return SpeedInfo::off() };
        let state = keeper.shared.state();
        let per_second = if self.native { 1e9 } else { 1e7 };
        let now = self.now(&state);
        let ahead = (0..LINES).filter_map(|i| {
            let now = now[i]?;
            Some((state.record[i].at(now) - now) as f64 / per_second)
        });
        let ahead = ahead.fold(0., |most: f64, a| if a.abs() > most.abs() { a } else { most });
        let used = self.memory.read_array::<{ inject::HOOKS }>(self.installed.data + at::USED);
        let used = used.is_ok_and(|used| used.iter().enumerate().any(|(hook, used)| *used != 0 && tells_time(hook)));
        let heard = match self.since {
            _ if used => Heard::Yes,
            Some(since) if since.elapsed() > LISTEN => Heard::Never,
            _ => Heard::Waiting,
        };
        let left = self.left_until_real(&state) as f64 / per_second;
        SpeedInfo {
            speed: self.asked,
            state: match state.wanted {
                Wanted::Real => SpeedState::Returning { left: Duration::from_secs_f64(left) },
                Wanted::Speed(_) => SpeedState::On,
            },
            heard,
            ahead,
            problem: state.problem.clone().or_else(|| self.failed.as_ref().map(|(_, why)| why.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drivers_and_sound_get_the_real_time() {
        let maps = maps::parse(
            "1000-2000 r-xp 0 0:0 7 /games/x/game\n2000-3000 r-xp 0 0:0 7 /games/x/libgame.so\n\
             3000-4000 r--p 0 0:0 7 /usr/lib/libc.so.6\n4000-5000 r-xp 0 0:0 7 /usr/lib/libc.so.6\n\
             5000-6000 r-xp 0 0:0 7 /usr/lib/libpipewire-0.3.so.0\n7000-8000 r-xp 0 0:0 7 /usr/lib/libstdc++.so.6\n\
             8000-9000 r-xp 0 0:0 7 /usr/lib/libSDL2-2.0.so.0\n9000-a000 r-xp 0 0:0 7 /usr/lib/dri/radeonsi_dri.so\n\
             b000-c000 r-xp 0 0:0 0 [vdso]\n",
        );
        assert_eq!(system_ranges(&maps), [(0x4000, 0x6000), (0x9000, 0xa000), (0xb000, 0xc000)]);
    }

    #[test]
    fn a_site_is_read_as_it_was_written() {
        let site = Site { hook: 30, name: String::new(), addr: 0x1234, original: vec![7; 11], jump: vec![9; 11] };
        assert_eq!(site.to_bytes().len(), Site::SIZE);
        assert_eq!(Site::from_bytes(&site.to_bytes()), Some(site.clone()));
        for (at, value) in [(16, 255), (16, 0), (0, 200)] {
            let mut bytes = site.to_bytes();
            bytes[at] = value;
            assert_eq!(Site::from_bytes(&bytes), None);
        }
    }

    #[test]
    fn jumps_lead_where_they_should() {
        assert_eq!(jump(0x1000, 0x2000, Bits::B64), Some(vec![0xe9, 0xfb, 0x0f, 0, 0]));
        assert_eq!(jump(0x2000, 0x1000, Bits::B64), Some(vec![0xe9, 0xfb, 0xef, 0xff, 0xff]));
        assert_eq!(jump(0x1000, 0x1_0000_0000, Bits::B64), None);
        assert_eq!(jump(0x1000, 0xf000_0000, Bits::B32), Some(vec![0xe9, 0xfb, 0xef, 0xff, 0xef]));
    }
}
