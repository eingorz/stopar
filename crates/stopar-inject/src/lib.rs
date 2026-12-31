//! Changing the speed of time in a game: the code that is added to it (`c/speed.c`), the layout of its data, and
//! the same computation as there. Nothing here touches a process.

use std::sync::LazyLock;

/// 1.0 as the code counts speeds.
pub const ONE: u32 = 1 << 20;
/// Clocks that run on their own. In a Windows program, only the first two are used.
pub const LINES: usize = 4;
pub const REAL: usize = 0;
pub const MONO: usize = 1;
pub const RAW: usize = 2;
pub const BOOT: usize = 3;
/// `QueryPerformanceCounter`, in units of 100 ns.
pub const COUNTER: usize = 0;
/// `GetTickCount` and `GetTickCount64`, in the same units.
pub const TICKS: usize = 1;

/// Offsets in the data, the same as in `speed.c`.
pub mod at {
    pub const ACTIVE: u64 = 0;
    pub const ACTIVE_LIST: u64 = 1;
    pub const WIDE: u64 = 2;
    pub const OWNER: u64 = 4;
    pub const NOW: u64 = 8;
    pub const SLEEP: u64 = 16;
    pub const ERROR: u64 = 24;
    pub const RAW: u64 = 32;
    pub const PAGES: u64 = 40;
    pub const USED: u64 = 64;
    pub const ORIGINAL: u64 = 128;
    pub const LISTS: u64 = 1664;
    pub const RECORDS: u64 = 18016;
}
const MARK: &[u8; 16] = b"stopar speed v1\0";
const RECORD: usize = 64 * LINES;
const RECORDS: usize = 256;
const LIST: usize = 8 + 16 * MAX_RANGES;
const LISTS: usize = 4;
/// Most ranges of addresses in one list.
pub const MAX_RANGES: usize = 255;
/// Most hooks, and the number that is added for functions with 64-bit seconds in 32-bit programs.
pub const HOOKS: usize = 64;
pub const WIDE: usize = 32;
const DATA: usize = at::RECORDS as usize + RECORDS * RECORD;

/// The code for one bitness. Its data follow right behind it.
pub struct Payload {
    pub image: &'static [u8],
    hooks: [Option<u32>; HOOKS],
    /// Tells this version of the code from others.
    pub version: u64,
}

impl Payload {
    pub fn for_bits(bits: u32) -> &'static Self {
        static WIDE: LazyLock<Payload> =
            LazyLock::new(|| Payload::read(include_bytes!(concat!(env!("OUT_DIR"), "/speed64.bin"))));
        static NARROW: LazyLock<Payload> =
            LazyLock::new(|| Payload::read(include_bytes!(concat!(env!("OUT_DIR"), "/speed32.bin"))));
        if bits == 64 { &WIDE } else { &NARROW }
    }

    fn read(image: &'static [u8]) -> Self {
        assert!(image.starts_with(MARK) && image.len().is_multiple_of(4096));
        let mut hooks = [None; HOOKS];
        for entry in image[MARK.len()..].as_chunks::<8>().0 {
            let [number, offset] = [0, 4].map(|i| u32::from_le_bytes([0, 1, 2, 3].map(|k| entry[i + k])));
            let Some(slot) = hooks.get_mut(number as usize) else { break };
            *slot = Some(offset);
        }
        let version =
            image.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| (hash ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3));
        Self { image, hooks, version }
    }

    /// Where the data begin, from the start of the code.
    pub fn data(&self) -> u64 {
        self.image.len() as u64
    }

    /// Memory for the code and its data.
    pub fn size(&self) -> u32 {
        (self.image.len() + DATA) as u32
    }

    /// Where the function for a hook begins.
    pub fn hook(&self, number: usize) -> Option<u64> {
        self.hooks.get(number).copied().flatten().map(u64::from)
    }
}

/// How the time of one clock goes: `g + (real - r) * speed`, in three parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    pub r0: i64,
    pub g0: i64,
    pub r1: i64,
    pub g1: i64,
    pub r2: i64,
    pub g2: i64,
    pub s0: u32,
    pub s1: u32,
}

/// Where time is to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goal {
    /// This speed for so long, then the real pace.
    Speed { speed: u32, lease: i64 },
    /// Back to the real time: slower than it when the game is ahead, faster when it is behind.
    Real,
}

/// While time returns to the real one. Ahead of it, the game runs at half the speed, and behind it at twice.
const SLOWER: u32 = ONE / 2;
const FASTER: u32 = ONE * 2;

fn scaled(d: i64, speed: u32) -> i64 {
    if d < 0 || speed == ONE { d } else { ((i128::from(d) * i128::from(speed)) >> 20) as i64 }
}

impl Line {
    /// The real time.
    pub const SAME: Line =
        Line { r0: 0, g0: 0, r1: i64::MAX, g1: i64::MAX, r2: i64::MAX, g2: i64::MAX, s0: ONE, s1: ONE };

    /// Time of the game at a real time.
    pub fn at(&self, real: i64) -> i64 {
        let (r, g, s) = self.part(real);
        g.wrapping_add(scaled(real.wrapping_sub(r), s))
    }

    fn part(&self, real: i64) -> (i64, i64, u32) {
        if real < self.r1 {
            (self.r0, self.g0, self.s0)
        } else if real < self.r2 {
            (self.r1, self.g1, self.s1)
        } else {
            (self.r2, self.g2, ONE)
        }
    }

    pub fn speed(&self, real: i64) -> u32 {
        self.part(real).2
    }

    /// Continues from `now` with a change at `from`, a moment later. Until then nothing is different. This is
    /// possible only while no other change lies between them, see [`is_settled`](Self::is_settled).
    pub fn then(&self, now: i64, from: i64, goal: Goal) -> Line {
        let (r0, g0, s0) = self.part(now);
        let g1 = g0 + scaled(from - r0, s0);
        let ahead = g1 - from;
        let (s1, lasts) = match goal {
            Goal::Speed { speed: ONE, .. } => (ONE, 0),
            Goal::Speed { speed, lease } => (speed, lease),
            Goal::Real if ahead > 0 => (SLOWER, 2 * ahead),
            Goal::Real => (FASTER, -ahead),
        };
        Line { r0, g0, r1: from, g1, r2: from + lasts, g2: g1 + scaled(lasts, s1), s0, s1 }
    }

    /// Whether nothing changes on its own from `now` until `from`. The wall clock may have been set back far
    /// before the last change, which would not come for a long time.
    pub fn is_settled(&self, now: i64, from: i64) -> bool {
        const FAR: i64 = 1_000_000_000;
        let changes = |at: i64| now < at && at <= from.saturating_add(FAR) && (at <= from || at == self.r1);
        !changes(self.r1) && !changes(self.r2)
    }

    pub fn to_bytes(&self) -> [u8; 64] {
        let mut out = [0; 64];
        let times = [self.r0, self.g0, self.r1, self.g1, self.r2, self.g2];
        for (i, value) in times.iter().enumerate() {
            out[i * 8..][..8].copy_from_slice(&value.to_le_bytes());
        }
        out[48..52].copy_from_slice(&self.s0.to_le_bytes());
        out[52..56].copy_from_slice(&self.s1.to_le_bytes());
        out
    }

    pub fn from_bytes(bytes: &[u8; 64]) -> Line {
        let word = |i: usize| i64::from_le_bytes(bytes.as_chunks::<8>().0[i]);
        let speeds = word(6) as u64;
        Line {
            r0: word(0),
            g0: word(1),
            r1: word(2),
            g1: word(3),
            r2: word(4),
            g2: word(5),
            s0: speeds as u32,
            s1: (speeds >> 32) as u32,
        }
    }
}

pub type Record = [Line; LINES];

/// Offset of a record in the data.
pub fn record_at(number: u8) -> u64 {
    at::RECORDS + u64::from(number) * RECORD as u64
}

pub fn record_bytes(record: &Record) -> Vec<u8> {
    record.iter().flat_map(Line::to_bytes).collect()
}

pub fn record_from(bytes: &[u8; RECORD]) -> Record {
    let lines = bytes.as_chunks::<64>().0;
    std::array::from_fn(|i| Line::from_bytes(&lines[i]))
}

pub const RECORD_SIZE: usize = RECORD;

/// Offset of a list of ranges in the data and its bytes. The ranges are sorted and do not touch.
pub fn list_at(number: u8, ranges: &[(u64, u64)]) -> (u64, Vec<u8>) {
    let count = ranges.len().min(MAX_RANGES);
    let mut bytes = (count as u64).to_le_bytes().to_vec();
    bytes.extend(ranges[..count].iter().flat_map(|(a, b)| [a.to_le_bytes(), b.to_le_bytes()]).flatten());
    (at::LISTS + u64::from(number % LISTS as u8) * LIST as u64, bytes)
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests;
