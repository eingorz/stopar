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
use stopar_inject::{self as inject, COUNTER, Goal, LINES, Line, ONE, Payload, Record, TICKS, at};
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
/// How long to try to write a speed while the clocks of the game stand still, and how long at the end.
const TRY: Duration = Duration::from_millis(500);
const TRY_AT_THE_END: Duration = Duration::from_millis(100);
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
    /// It should be there, but only an answer that the game gets can prove it. Until then the code stays.
    Listening,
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

const NATIVE: [(&str, usize); 25] = [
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
    ("pthread_cancel", 31),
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
    "amdvlk",
    "gameoverlayrenderer",
    "iHD_drv",
    "i965_drv",
    "nvidia_drv",
    "radeonsi_drv",
    "libOpenCL",
    "libVk",
    "libamd",
    "libcuda",
    "libigc",
    "libigd",
    "libnvcuvid",
    "libnvoptix",
    "libsndio",
    "libva-",
    "libva.",
    "libvdpau",
    "libvk_",
    "libze_",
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
    /// `dlopen` and `dlsym`, or 0
    loader: [u64; 2],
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
        return Ok(Found { sites, error: 0, loader: [0; 2] });
    }
    let namespace = |pid: &str| fs::read_link(format!("/proc/{pid}/ns/time")).ok();
    if namespace(&memory.pid().to_string()) != namespace("self") {
        return Err(unusable("the game runs in a container with a time of its own"));
    }
    let library = |m: &&modules::Module| {
        let named = ["libc.so", "libc-2", "libpthread", "librt", "libdl", "ld-musl", "libc.musl"];
        m.kind == ModuleKind::Elf && m.bits == bits && named.iter().any(|n| m.name.starts_with(n))
    };
    let mut libraries: Vec<_> = modules.iter().filter(library).collect();
    // In an old C library, threads have a library of their own and the main one only leads there.
    libraries.sort_by_key(|m| !m.name.starts_with("libpthread"));
    let names: Vec<_> = NATIVE.iter().chain(NATIVE_WIDE.iter().filter(|_| bits == Bits::B32)).collect();
    let (mut sites, mut error, mut loader) = (Vec::<(usize, String, u64)>::new(), 0, [0; 2]);
    for library in libraries {
        let threads = library.name.starts_with("libpthread");
        let others = ["__errno_location", "dlopen", "dlsym"];
        let wanted = |n: &str| others.contains(&n) || names.iter().any(|(name, _)| *name == n);
        for function in modules::elf_functions(memory, library.base, bits, wanted) {
            let Some((name, hook)) = names.iter().find(|(name, _)| *name == function.name) else {
                match function.name.as_str() {
                    "dlopen" => loader[0] = function.addr,
                    "dlsym" => loader[1] = function.addr,
                    _ => error = function.addr,
                }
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
    Ok(Found { sites, error, loader })
}

/// A page with jumps to the hooks and the moved starts of functions, near the functions.
mod page {
    pub const MARK: &[u8; 16] = b"stopar jumps v2\0";
    /// What the pages of all versions begin with.
    pub const FAMILY: &[u8] = b"stopar jumps v";
    /// Mark, code, version of the data, count of functions, hash and size of the code.
    pub const HEAD: usize = 56;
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
    /// Finds what an earlier Stopar has left. `None` if there is nothing. The game can write to all of it, so nothing
    /// there is believed before it is checked.
    fn left(memory: &Memory, maps: &[Mapping], bits: Bits, runtime: Runtime) -> Result<Option<Self>, Error> {
        let Ok(found) = find(memory, maps, bits, runtime) else { return Ok(None) };
        for (hook, _, addr) in &found.sites {
            let Some(target) = jump_target(memory, *addr, bits) else { continue };
            let page = target & !0xfff;
            let Ok(head) = memory.read_array::<{ page::HEAD }>(page) else { continue };
            if !head.starts_with(page::FAMILY) {
                continue;
            }
            let words = head.as_chunks::<8>().0;
            if head[..16] != *page::MARK || u64::from_le_bytes(words[3]) != inject::VERSION {
                return Err(unusable(
                    "another version of Stopar has left its speed control in the game, restart the game",
                ));
            }
            let left = Self::check(memory, maps, bits, &found.sites, &head, *hook);
            return left
                .map(Some)
                .ok_or_else(|| unusable("what an earlier Stopar has left in the game is damaged, restart the game"));
        }
        Ok(None)
    }

    /// What the head of a page describes, if all of it is really there: the whole code, and for each function a jump
    /// that leads to its hook. `through` is the hook of the function that has led here.
    fn check(
        memory: &Memory,
        maps: &[Mapping],
        bits: Bits,
        functions: &[(usize, String, u64)],
        head: &[u8; page::HEAD],
        through: usize,
    ) -> Option<Self> {
        let word = |head: &[u8; page::HEAD], i: usize| u64::from_le_bytes(head.as_chunks::<8>().0[i]);
        let (code, hash, size) = (word(head, 2), word(head, 5), usize::try_from(word(head, 6)).ok()?);
        if size > inject::MAX_IMAGE || !is_own_memory(maps, code, size + inject::DATA) {
            return None;
        }
        let hooks = inject::check_image(&memory.read_vec(code, size).ok()?, hash)?;
        let data = code + size as u64;
        let mut sites: Vec<Site> = Vec::new();
        for i in 0..3 {
            let page = memory.read_u64(data + at::PAGES + i * 8).ok()?;
            if page == 0 {
                continue;
            }
            if !is_own_memory(maps, page, page::SIZE as usize) {
                return None;
            }
            let own: [u8; page::HEAD] = memory.read_array(page).ok()?;
            let count = usize::try_from(word(&own, 4)).ok().filter(|count| (1..=page::MOST).contains(count))?;
            if own[..16] != *page::MARK || word(&own, 2) != code {
                return None;
            }
            let bytes = memory.read_vec(page + page::SITES, count * Site::SIZE).ok()?;
            for bytes in bytes.as_chunks::<{ Site::SIZE }>().0 {
                let mut site = Site::from_bytes(bytes)?;
                // Only functions that would be replaced now may ever be written to.
                let known = functions.iter().find(|(hook, _, addr)| (*hook, *addr) == (site.hook, site.addr));
                site.name = known?.1.clone();
                let slot = leads_to(&site.jump, site.addr, bits)?;
                let there: [u8; 14] = memory.read_array(slot).ok()?;
                let hook_at = match bits {
                    Bits::B64 if there[..6] == [0xff, 0x25, 0, 0, 0, 0] => {
                        Some(u64::from_le_bytes(*there[6..].as_chunks::<8>().0.first()?))
                    }
                    Bits::B64 => None,
                    Bits::B32 => leads_to(&there, slot, bits),
                };
                let expected = hooks.iter().find(|(hook, _)| *hook == site.hook).map(|(_, offset)| code + offset);
                let inside = (page..page + u64::from(page::SIZE)).contains(&slot);
                if !inside || hook_at.is_none() || hook_at != expected {
                    return None;
                }
                sites.push(site);
            }
        }
        sites.iter().any(|s| s.hook == through).then_some(Self { data, sites })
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
            let size = payload.image.len() as u64;
            let numbers = [code, inject::VERSION, list.len() as u64, payload.hash, size];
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
        write(at::OPEN, found.loader[0])?;
        write(at::FIND, found.loader[1])?;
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

/// Whether all of it is memory that belongs to no file and can be written and run, as the helper allocates it.
fn is_own_memory(maps: &[Mapping], start: u64, size: usize) -> bool {
    let Some(end) = start.checked_add(size as u64) else { return false };
    let mut at = start;
    for m in maps.iter().filter(|m| m.end > start && m.start < end) {
        if m.start > at || !(m.read && m.write && m.exec) || m.is_file() {
            return false;
        }
        at = m.end;
    }
    at >= end
}

fn jump_target(memory: &Memory, addr: u64, bits: Bits) -> Option<u64> {
    leads_to(&memory.read_array::<JUMP>(addr).ok()?, addr, bits)
}

/// Where a `jmp rel32` at the address leads. `None` if the bytes are something else.
fn leads_to(bytes: &[u8], addr: u64, bits: Bits) -> Option<u64> {
    let bytes = bytes.first_chunk::<JUMP>()?;
    let distance = i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let target = addr.wrapping_add(JUMP as u64).wrapping_add_signed(distance.into());
    (bytes[0] == 0xe9).then_some(if bits == Bits::B32 { target & 0xffff_ffff } else { target })
}

/// Where the clocks of the system are read. Tests have clocks of their own, because the real ones cannot be moved.
#[derive(Clone, Copy)]
struct Source {
    clock: fn(i32) -> i64,
    /// Address of `TickCount` in the game.
    ticks: u64,
}

/// `TickCount` in the page that Windows shares with all programs.
const SYSTEM_CLOCKS: Source = Source { clock, ticks: 0x7ffe_0320 };

/// The clocks of the game as Stopar reads them, in the units of the code.
struct Clocks {
    memory: Arc<Memory>,
    data: u64,
    native: bool,
    source: Source,
    counter: Counter,
}

/// Wine and Proton use different ones, and some are the same until the computer sleeps for the first time.
const CANDIDATES: [i32; 3] = [libc::CLOCK_MONOTONIC_RAW, libc::CLOCK_BOOTTIME, libc::CLOCK_MONOTONIC];
/// By how much clocks may move apart until nobody knows any more which one the game has, in units of 100 ns.
const APART: i64 = 500_000;

/// Which clock of the system is behind `QueryPerformanceCounter`. The answers that the game gets say so: each new one
/// lies between the last look and this one, but only by the right clock. That is checked all the time, because
/// clocks that were the same differ once the computer has slept.
struct Counter {
    known: Option<usize>,
    /// The last answer, and the candidates at the look before.
    raw: i64,
    looked: Option<[i64; CANDIDATES.len()]>,
    /// The candidates when the known one was confirmed last.
    confirmed: [i64; CANDIDATES.len()],
    /// How closely each of them has followed the answers so far; `None` once it could not be the right one.
    distances: [Option<i64>; CANDIDATES.len()],
    answers: u32,
}

impl Counter {
    const UNKNOWN: Self = Self {
        known: None,
        raw: 0,
        looked: None,
        confirmed: [0; CANDIDATES.len()],
        distances: [Some(i64::MAX); CANDIDATES.len()],
        answers: 0,
    };

    fn candidates(source: Source) -> [i64; CANDIDATES.len()] {
        CANDIDATES.map(|id| (source.clock)(id) / 100)
    }

    fn forget(&mut self) {
        *self = Self { raw: self.raw, looked: self.looked, ..Self::UNKNOWN };
    }

    /// The counter now, if the clocks have moved together since the known one was confirmed.
    fn now(&self, source: Source) -> Option<i64> {
        let known = self.known?;
        let now = Self::candidates(source);
        let together = |i: usize| {
            let passed = |i: usize| now[i] - self.confirmed[i];
            (passed(i) - passed(known)).abs() < APART
        };
        (0..CANDIDATES.len()).all(together).then_some(now[known])
    }

    /// Looks at the last answer. Returns whether the clock has just become known.
    fn look(&mut self, source: Source, read: impl FnOnce() -> Option<i64>) -> bool {
        const ANSWERS: u32 = 4;
        let before = Self::candidates(source);
        let Some(raw) = read().filter(|raw| *raw != 0) else { return false };
        let after = Self::candidates(source);
        let last = self.looked.replace(before);
        let fresh = std::mem::replace(&mut self.raw, raw) != raw;
        if self.known.is_some() && self.now(source).is_none() {
            self.forget();
        }
        let Some(last) = last.filter(|_| fresh) else { return false };
        let fits = |i: usize| (last[i]..=after[i]).contains(&raw);
        if let Some(known) = self.known {
            if fits(known) {
                self.confirmed = after;
            } else {
                self.forget();
            }
            return false;
        }
        for (i, distance) in self.distances.iter_mut().enumerate() {
            *distance = distance.filter(|_| fits(i)).map(|d| d.min(after[i] - raw));
        }
        self.answers += 1;
        if self.answers < ANSWERS {
            return false;
        }
        let possible = (0..CANDIDATES.len()).filter_map(|i| Some((self.distances[i]?, i)));
        match possible.min() {
            Some((_, best)) => (self.known, self.confirmed) = (Some(best), after),
            None => self.forget(),
        }
        self.known.is_some()
    }
}

fn clock(id: i32) -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: t is a valid variable.
    unsafe { libc::clock_gettime(id, &mut t) };
    t.tv_sec * 1_000_000_000 + t.tv_nsec
}

const NATIVE_CLOCKS: [i32; LINES] =
    [libc::CLOCK_REALTIME, libc::CLOCK_MONOTONIC, libc::CLOCK_MONOTONIC_RAW, libc::CLOCK_BOOTTIME];

fn read_ticks(memory: &Memory, source: Source) -> Option<i64> {
    memory.read_u64(source.ticks).ok().map(|t| (t as i64).saturating_mul(10_000))
}

/// The last answer of the performance counter that the game has got, without the change.
fn read_raw(memory: &Memory, data: u64) -> Option<i64> {
    memory.read_u64(data + at::RAW).ok().map(|raw| raw as i64)
}

impl Clocks {
    fn unit(&self, time: Duration) -> i64 {
        time.as_nanos() as i64 / if self.native { 1 } else { 100 }
    }

    fn now(&self) -> [Option<i64>; LINES] {
        if self.native {
            return NATIVE_CLOCKS.map(|id| Some((self.source.clock)(id)));
        }
        [self.counter.now(self.source), read_ticks(&self.memory, self.source), None, None]
    }

    /// Checks the clock of the counter. Returns whether it has just become known.
    fn listen(&mut self) -> bool {
        !self.native && self.counter.look(self.source, || read_raw(&self.memory, self.data))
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
    /// The clock behind `QueryPerformanceCounter`, only to estimate how long something takes.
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

    fn is_stopped(&self) -> bool {
        self.state().stop
    }

    /// Whether this Stopar still sets the speed.
    fn is_ours(clocks: &Clocks, owner: u32) -> bool {
        clocks.memory.read_u32(clocks.data + at::OWNER).is_ok_and(|now| now == owner)
    }

    fn run(&self, mut clocks: Clocks, owner: u32, begin: Instant) {
        let mut state = self.state();
        while Instant::now() < begin && !state.stop {
            let left = begin.saturating_duration_since(Instant::now());
            state = self.wake.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        if state.stop {
            // Nothing was written, and what was there before ends on its own.
            return;
        }
        drop(state);
        // Only now: until a moment ago, another Stopar may have written.
        let Ok((mut number, record)) = read_record(&clocks.memory, clocks.data) else { return };
        self.state().record = record;
        let mut ranges = None;
        let mut looked = Instant::now();
        let mut written = Instant::now();
        loop {
            let mut state = self.state();
            let fixed = matches!(state.wanted, Wanted::Speed(speed) if speed != 1.);
            let wait = match () {
                _ if state.changed || state.stop => Duration::ZERO,
                _ if !clocks.native && clocks.counter.known.is_none() => Duration::from_millis(25),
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
            if !Self::is_ours(&clocks, owner) {
                self.state().problem = Some("another window of Stopar has taken over the speed of this game".into());
                return;
            }
            let known = clocks.listen();
            self.state().counter = clocks.counter.known.map(|i| CANDIDATES[i]);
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
                    let until = Instant::now() + if stop { TRY_AT_THE_END } else { TRY };
                    let go_on = || (stop || !self.is_stopped()) && Self::is_ours(&clocks, owner);
                    match publish(&clocks, record, number.wrapping_add(1), goal, until, &go_on) {
                        Ok(Some(record)) => {
                            number = number.wrapping_add(1);
                            written = Instant::now();
                            self.state().record = record;
                        }
                        // The clocks of the game stand still, so the game does as well. The speed that is valid ends
                        // on its own.
                        Ok(None) if stop => {}
                        Ok(None) => self.state().changed = true,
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

/// The number of the valid record, and the record.
fn read_record(memory: &Memory, data: u64) -> stopar_target::Result<(u8, Record)> {
    let [number] = memory.read_array(data + at::ACTIVE)?;
    let bytes = memory.read_array::<{ inject::RECORD_SIZE }>(data + inject::record_at(number))?;
    Ok((number, inject::record_from(&bytes)))
}

/// Writes a record that goes on from the last one and says that it is valid. `None` if that was not possible in
/// time, or if `go_on` said no.
fn publish(
    clocks: &Clocks,
    last: Record,
    number: u8,
    goal: Goal,
    until: Instant,
    go_on: &dyn Fn() -> bool,
) -> stopar_target::Result<Option<Record>> {
    let lead = clocks.unit(LEAD);
    while Instant::now() < until && go_on() {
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
        // When this thread was held up, the moment of the change would be over already, or another Stopar may have
        // come meanwhile.
        if go_on() && started.elapsed() < LEAD / 2 {
            clocks.memory.write(clocks.data + at::ACTIVE, &[number])?;
            return Ok(Some(record));
        }
    }
    Ok(None)
}

impl Keeper {
    fn start(memory: Arc<Memory>, data: u64, native: bool, source: Source, begin: Instant) -> Result<Self, Error> {
        /// The one before notices within this time that it is not the owner any more.
        const TAKE_OVER: Duration = Duration::from_millis(100);
        static OWNERS: AtomicU32 = AtomicU32::new(0);
        let owner = std::process::id().wrapping_mul(0x9e37_79b1).wrapping_add(OWNERS.fetch_add(1, Ordering::Relaxed));
        memory.write(data + at::OWNER, &owner.to_le_bytes())?;
        let begin = begin.max(Instant::now() + TAKE_OVER);
        // Only to be shown until then.
        let (_, record) = read_record(&memory, data)?;
        let state =
            State { wanted: Wanted::Speed(1.), changed: true, stop: false, record, counter: None, problem: None };
        let shared = Arc::new(Shared { state: Mutex::new(state), wake: Condvar::new() });
        let clocks = Clocks { memory, data, native, source, counter: Counter::UNKNOWN };
        let run = shared.clone();
        let thread = thread::Builder::new().name("speed".into()).spawn(move || run.run(clocks, owner, begin));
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
    source: Source,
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
        Self::with(installed, memory, runtime == Runtime::Native, SYSTEM_CLOCKS)
    }

    fn with(installed: Installed, memory: &Arc<Memory>, native: bool, source: Source) -> Result<Self, Error> {
        let keeper = Some(Keeper::start(memory.clone(), installed.data, native, source, Instant::now() + FIRST)?);
        Ok(Self { keeper, installed, memory: memory.clone(), native, source, asked: 1., since: None, failed: None })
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
            self.keeper =
                Some(Keeper::start(self.memory.clone(), self.installed.data, self.native, self.source, begin)?);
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
        !tried && state.wanted == Wanted::Real && !state.changed && self.is_real(&state.record)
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

    /// Whether every clock of the game is the real one. For the counter, only an answer that the game has got since
    /// proves that: Stopar may be wrong about the clock behind it, for example after the computer has slept.
    fn is_real(&self, record: &Record) -> bool {
        if self.native {
            return (0..LINES).all(|i| record[i].is_real((self.source.clock)(NATIVE_CLOCKS[i])));
        }
        let ticks = record[TICKS].is_real(read_ticks(&self.memory, self.source).unwrap_or(i64::MIN));
        // 32-bit code writes the answer in two halves, so it has to be the same for a moment, and not in the future.
        let answer = || read_raw(&self.memory, self.installed.data);
        let latest = Counter::candidates(self.source).into_iter().max().unwrap_or(0);
        let is_real = |raw: i64| record[COUNTER].is_real(raw) && raw <= latest + APART;
        ticks && (record[COUNTER] == Line::SAME || (0..2).all(|_| answer().is_some_and(is_real)))
    }

    /// The clocks as well as Stopar knows them, to show how far time is.
    fn now(&self, state: &State) -> [Option<i64>; LINES] {
        if self.native {
            return NATIVE_CLOCKS.map(|id| Some((self.source.clock)(id)));
        }
        let counter = state.counter.map(|id| (self.source.clock)(id) / 100);
        let counter = counter.or_else(|| read_raw(&self.memory, self.installed.data).filter(|raw| *raw != 0));
        [counter, read_ticks(&self.memory, self.source), None, None]
    }

    /// In the units of the clocks.
    fn left_until_real(&self, state: &State) -> i64 {
        let now = self.now(state);
        let left = |i: usize| {
            now[i].filter(|_| state.record[i] != Line::SAME).map_or(0, |now| (state.record[i].r2 - now).max(0))
        };
        (0..LINES).map(left).max().unwrap_or(0)
    }

    /// Memory of the code in the game, also while the functions do not lead to it.
    pub fn memory(&self, memory: &Memory, bits: Bits) -> Vec<std::ops::Range<u64>> {
        let (data, image) = (self.installed.data, payload(bits).image.len() as u64);
        let pages = (0..3).filter_map(|i| memory.read_u64(data + at::PAGES + i * 8).ok()).filter(|page| *page != 0);
        let pages = pages.map(|page| page..page.saturating_add(page::SIZE.into()));
        pages.chain(std::iter::once(data.saturating_sub(image)..data + inject::DATA as u64)).collect()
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
                Wanted::Real if left == 0. && !self.is_real(&state.record) && !state.changed => SpeedState::Listening,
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
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};

    /// A game that is only the data of the code, in memory of the test, and asks for the time when it is told to.
    struct Fake {
        _data: Vec<u64>,
        at: u64,
        memory: Arc<Memory>,
        ticks: Arc<AtomicU64>,
        frozen: Arc<AtomicBool>,
        source: Source,
        /// The clock that the game really has.
        real: i32,
        last: AtomicI64,
    }

    impl Fake {
        fn new(clock: fn(i32) -> i64, real: i32) -> Self {
            let data = vec![0u64; inject::DATA / 8 + 1];
            let ticks = Arc::new(AtomicU64::new(1_000_000));
            let frozen = Arc::new(AtomicBool::new(false));
            let source = Source { clock, ticks: Arc::as_ptr(&ticks) as u64 };
            let (weak, stop) = (Arc::downgrade(&ticks), frozen.clone());
            thread::spawn(move || {
                while let Some(ticks) = weak.upgrade() {
                    if !stop.load(Ordering::SeqCst) {
                        ticks.fetch_add(1, Ordering::SeqCst);
                    }
                    drop(ticks);
                    thread::sleep(Duration::from_millis(1));
                }
            });
            let memory = Arc::new(Memory::open(std::process::id() as i32).unwrap());
            let at = data.as_ptr() as u64;
            let game = Self { _data: data, at, memory, ticks, frozen, source, real, last: AtomicI64::new(0) };
            game.publish(0, &[Line::SAME; LINES]);
            game
        }

        fn publish(&self, number: u8, record: &Record) {
            self.memory.write(self.at + inject::record_at(number), &inject::record_bytes(record)).unwrap();
            self.memory.write(self.at + at::ACTIVE, &[number]).unwrap();
        }

        fn speed(&self) -> Speed {
            let installed = Installed { data: self.at, sites: Vec::new() };
            Speed::with(installed, &self.memory, false, self.source).unwrap()
        }

        /// The real counter and what the game gets for it, like the code does it.
        fn ask(&self) -> (i64, i64) {
            let real = (self.source.clock)(self.real) / 100;
            self.memory.write(self.at + at::RAW, &real.to_le_bytes()).unwrap();
            let time = loop {
                let (number, record) = read_record(&self.memory, self.at).unwrap();
                if self.memory.read_array(self.at + at::ACTIVE).unwrap() == [number] {
                    break record[COUNTER].at(real);
                }
            };
            let last = self.last.fetch_max(time, Ordering::SeqCst);
            assert!(time >= last, "time went back by {} ms", (last - time) / 10_000);
            (real, time)
        }

        /// Asks for so long, and returns how fast time went in the last part.
        fn play(&self, time: Duration) -> f64 {
            let (start, mut first) = (Instant::now(), None);
            loop {
                let now = self.ask();
                if start.elapsed() > time / 2 {
                    first.get_or_insert(now);
                }
                if let Some(first) = first.filter(|_| start.elapsed() > time) {
                    return (now.1 - first.1) as f64 / (now.0 - first.0) as f64;
                }
                thread::sleep(Duration::from_millis(3));
            }
        }
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "did not happen: {what}");
            thread::sleep(Duration::from_millis(3));
        }
    }

    const SECOND: i64 = 1_000_000_000;

    /// The computer sleeps, which only one of the clocks counts. Until then it was the same as the one that Stopar
    /// has chosen.
    fn sleeps(clock: fn(i32) -> i64, slept: &AtomicI64, real: i32) {
        let game = Fake::new(clock, real);
        let mut speed = game.speed();
        speed.set(2., None).unwrap();
        assert!((game.play(Duration::from_millis(1200)) - 2.).abs() < 0.05);
        let chosen = speed.keeper.as_ref().unwrap().shared.state().counter;
        assert!(chosen.is_some_and(|id| id != real), "the test has to begin with the wrong clock, not {chosen:?}");
        slept.store(100 * SECOND, Ordering::SeqCst);
        // The change is noticed, and the speed is valid again after a moment.
        let pace = game.play(Duration::from_millis(3000));
        assert!((pace - 2.).abs() < 0.05, "{pace} after the sleep");
        // And once more while time returns.
        speed.stop();
        game.play(Duration::from_millis(300));
        slept.store(200 * SECOND, Ordering::SeqCst);
        until("the return", || {
            let returned = speed.has_returned();
            let (real, time) = game.ask();
            assert!(!returned || real == time, "said to be back, but {} ms ahead", (time - real) / 10_000);
            returned
        });
    }

    #[test]
    fn a_sleep_that_the_counter_goes_through_does_no_harm() {
        static SLEPT: AtomicI64 = AtomicI64::new(0);
        fn time(id: i32) -> i64 {
            clock(libc::CLOCK_MONOTONIC) + if id == libc::CLOCK_BOOTTIME { SLEPT.load(Ordering::SeqCst) } else { 0 }
        }
        sleeps(time, &SLEPT, libc::CLOCK_BOOTTIME);
    }

    #[test]
    fn a_sleep_that_the_counter_does_not_see_does_no_harm() {
        static SLEPT: AtomicI64 = AtomicI64::new(0);
        fn time(id: i32) -> i64 {
            let slept = SLEPT.load(Ordering::SeqCst);
            let now = clock(libc::CLOCK_MONOTONIC);
            match id {
                libc::CLOCK_BOOTTIME => now + slept,
                // Far from the others from the beginning.
                libc::CLOCK_MONOTONIC_RAW => now - 10 * SECOND,
                _ => now,
            }
        }
        sleeps(time, &SLEPT, libc::CLOCK_MONOTONIC);
    }

    #[test]
    fn code_stays_until_a_game_that_was_left_ahead_asks_for_the_time() {
        let game = Fake::new(clock, libc::CLOCK_MONOTONIC_RAW);
        // An earlier Stopar has crashed and left the game 0.4 s ahead.
        let (real, _) = game.ask();
        let ahead =
            Line { r0: 0, g0: 0, r1: real, g1: real + 4_000_000, r2: real, g2: real + 4_000_000, s0: ONE, s1: ONE };
        game.publish(7, &[ahead, Line::SAME, Line::SAME, Line::SAME]);
        assert!(game.ask().1 > game.ask().0);
        let mut speed = game.speed();
        speed.stop();
        // The game is paused.
        for _ in 0..60 {
            thread::sleep(Duration::from_millis(20));
            assert!(!speed.has_returned(), "the code would go while the game is ahead");
        }
        assert_eq!(speed.info().state, SpeedState::Listening);
        let mut seen = false;
        until("the return", || {
            let returned = speed.has_returned();
            let (real, time) = game.ask();
            assert!(!returned || real == time);
            seen |= matches!(speed.info().state, SpeedState::Returning { left } if left > Duration::from_millis(100));
            returned
        });
        assert!(seen, "it does not say how long it takes");
    }

    #[test]
    fn a_game_that_stands_still_holds_nobody() {
        let game = Fake::new(clock, libc::CLOCK_MONOTONIC_RAW);
        let mut speed = game.speed();
        speed.set(2., None).unwrap();
        assert!((game.play(Duration::from_millis(1000)) - 2.).abs() < 0.05);
        // The moment of the next change is in the future of its clocks, which do not move any more.
        for wait in [5, 1200] {
            speed.set(if wait == 5 { 3. } else { 4. }, None).unwrap();
            thread::sleep(Duration::from_millis(wait));
            game.frozen.store(true, Ordering::SeqCst);
        }
        let start = Instant::now();
        drop(speed);
        assert!(start.elapsed() < Duration::from_millis(400), "it took {:?}", start.elapsed());
        // It goes on, and the speed has ended.
        game.frozen.store(false, Ordering::SeqCst);
        thread::sleep(LEASE);
        assert!((game.play(Duration::from_millis(400)) - 1.).abs() < 0.05);
        drop(game.ticks);
    }

    #[test]
    fn a_new_window_goes_on_from_the_last_thing_the_old_one_wrote() {
        let game = Fake::new(clock, libc::CLOCK_MONOTONIC_RAW);
        let keeper = Keeper::start(game.memory.clone(), game.at, false, game.source, Instant::now()).unwrap();
        // The old one has checked that it is the owner, was held up, and writes only now.
        thread::sleep(Duration::from_millis(40));
        let (real, _) = game.ask();
        let late = Line { r0: real, g0: real, r1: real, g1: real, r2: real, g2: real + 9_000_000, s0: ONE, s1: ONE };
        let record = [late, Line::SAME, Line::SAME, Line::SAME];
        game.publish(1, &record);
        for _ in 0..100 {
            game.ask();
            thread::sleep(Duration::from_millis(3));
        }
        let first = inject::record_from(&game.memory.read_array(game.at + inject::record_at(1)).unwrap());
        assert_eq!(first, record, "a record that was valid has been overwritten");
        let (number, _) = read_record(&game.memory, game.at).unwrap();
        let (real, time) = game.ask();
        assert!(number >= 2 && time - real == 9_000_000, "{number}, {} ms", (time - real) / 10_000);
        drop(keeper);
    }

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
