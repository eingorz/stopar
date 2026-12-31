//! Where stopped threads will continue once they return from what they are in: addresses on their stacks.
//!
//! Anything that looks like such an address counts. A false alarm only means that a change waits or that memory
//! is not freed, while a missed one would crash the game.

use std::{ops::Range, time::Instant};
use stopar_target::{Mapping, Memory};

/// How much of a stack is read at once.
const BLOCK: u64 = 64 << 10;
const LIMIT32: u64 = 1 << 32;
/// Segment of 32-bit code.
const CODE32: u64 = 0x23;

/// Whether the thread runs 32-bit code of a Windows program, on its own stack and not in a system call.
/// It holds no lock of Wine then, because those are taken only in its 64-bit part.
pub fn in_wine32(mem: &Memory, regs: &libc::user_regs_struct) -> bool {
    regs.cs == CODE32
        && (regs.orig_rax as i64) < 0
        && stack32(mem, regs.fs_base).is_some_and(|s| s.start < regs.rsp && regs.rsp <= s.end)
}

/// Stack of the 32-bit part of a thread, from its block (TEB).
fn stack32(mem: &Memory, teb: u64) -> Option<Range<u64>> {
    let read = |offset| mem.read_u32(teb.checked_add(offset)?).ok().map(u64::from);
    let valid = teb != 0 && teb < LIMIT32 && read(0x18)? == teb;
    valid.then_some(read(8)?..read(4)?).filter(|s| s.start < s.end)
}

fn stack64(mem: &Memory, teb: u64) -> Option<Range<u64>> {
    let read = |offset| mem.read_u64(teb.checked_add(offset)?).ok();
    let valid = teb != 0 && read(0x30)? == teb;
    valid.then_some(read(0x10)?..read(8)?).filter(|s| s.start < s.end)
}

/// Where 32-bit code goes on after its call into the 64-bit part of Wine, as Wine keeps it.
#[derive(Debug, Clone, Copy)]
pub struct Saved {
    pub eip: u32,
    /// Where `eip` is stored.
    pub eip_at: u64,
    esp: u64,
}

fn saved(mem: &Memory, teb64: u64, stack: &Range<u64>) -> Option<Saved> {
    // Fixed in Windows: the second slot leads to the state of the processor, a small header and `I386_CONTEXT`.
    const TLS_CPU_AREA: u64 = 0x1488;
    const EIP: u64 = 0xb8;
    const SEG_CS: u64 = 0xbc;
    const ESP: u64 = 0xc4;
    let area = mem.read_u64(teb64.checked_add(TLS_CPU_AREA)?).ok()?;
    [4, 8, 16].iter().find_map(|header| {
        let context = area.checked_add(*header)?;
        let word = |offset| mem.read_u32(context.checked_add(offset)?).ok();
        let esp = u64::from(word(ESP)?);
        let valid = u64::from(word(SEG_CS)? & 0xffff) == CODE32 && stack.contains(&esp);
        valid.then_some(Saved { eip: word(EIP)?, eip_at: context + EIP, esp })
    })
}

/// The same for a thread that waits in a system call and will return to 32-bit code from there.
pub fn waits_in_wine32(mem: &Memory, regs: &libc::user_regs_struct) -> Option<Saved> {
    if regs.cs == CODE32 || (regs.orig_rax as i64) < 0 {
        return None;
    }
    let stack = stack32(mem, regs.gs_base.checked_add(0x2000)?)?;
    saved(mem, regs.gs_base, &stack)
}

/// Ranges that are looked for on stacks, and until when. The game stands still meanwhile.
pub struct Search {
    /// Sorted, without empty ones.
    ranges: Vec<Range<u64>>,
    deadline: Instant,
}

/// What a search of the stacks of a thread has found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leads {
    /// Nothing leads there.
    Nowhere,
    Inside,
    /// A part of a stack could not be searched, so nobody knows.
    Unknown,
}

/// Where the first whole address on a stack begins. Below it lies what is no longer in use.
fn top(at: u64, wide: bool) -> u64 {
    at & if wide { !7 } else { !3 }
}

impl Search {
    /// The deadline belongs to the whole time for which the game stands still, see `Stopped`.
    pub fn new(ranges: &[Range<u64>], deadline: Instant) -> Self {
        let mut ranges: Vec<_> = ranges.iter().filter(|r| !r.is_empty()).cloned().collect();
        ranges.sort_unstable_by_key(|r| r.start);
        // Overlapping ones are joined, so that the ends are sorted as well.
        ranges.dedup_by(|next, last| {
            let joined = next.start <= last.end;
            if joined {
                last.end = last.end.max(next.end);
            }
            joined
        });
        Self { ranges, deadline }
    }

    pub fn contains(&self, value: u64) -> bool {
        let after = self.ranges.partition_point(|r| r.end <= value);
        self.ranges.get(after).is_some_and(|r| r.start <= value)
    }

    /// Where the addresses on the stacks of the thread lead.
    pub fn thread(&self, mem: &Memory, maps: &[Mapping], regs: &libc::user_regs_struct) -> Leads {
        if self.ranges.is_empty() {
            return Leads::Nowhere;
        }
        // Wine often maps something else right behind a stack.
        let known = [stack64(mem, regs.gs_base), stack32(mem, regs.fs_base)];
        let known = known.into_iter().flatten().find(|s| s.contains(&regs.rsp)).map(|s| s.end);
        let end = maps.iter().find(|m| m.contains(regs.rsp)).map_or(regs.rsp, |m| m.end);
        let end = known.unwrap_or(end);
        // 32-bit addresses on the stack of 64-bit code are extended with zeros. Halves of others are not addresses.
        let wide = regs.cs != CODE32;
        let own = match known {
            Some(end) => self.stack(mem, regs.rsp..end, wide, true),
            None => self.up_to_guard(mem, regs.rsp..end, wide),
        };
        if own != Leads::Nowhere || regs.cs == CODE32 {
            return own;
        }
        // In a system call of Wine, the thread is on another stack than the program.
        let teb64 = regs.gs_base;
        let mut unknown = false;
        if let Some(stack) = stack64(mem, teb64).filter(|s| !s.contains(&regs.rsp)) {
            // Wine keeps the stack pointer of the program and pointers to its buffers, which lie above it.
            let live = self.lowest(mem, regs.rsp..end, &stack);
            match self.stack(mem, live.unwrap_or(stack.start)..stack.end, true, live.is_some()) {
                Leads::Inside => return Leads::Inside,
                leads => unknown |= leads == Leads::Unknown,
            }
        }
        // Code above 4 GB is never called from 32-bit code, but some of the ranges may lie below.
        let low = self.ranges.first().is_some_and(|r| r.start < LIMIT32);
        let teb32 = teb64.checked_add(0x2000).filter(|_| low);
        if let Some(stack) = teb32.and_then(|teb| stack32(mem, teb)).filter(|s| !s.contains(&regs.rsp)) {
            let saved = saved(mem, teb64, &stack);
            if saved.is_some_and(|s| self.contains(s.eip.into())) {
                return Leads::Inside;
            }
            match self.stack(mem, saved.map_or(stack.start, |s| s.esp)..stack.end, false, saved.is_some()) {
                Leads::Inside => return Leads::Inside,
                leads => unknown |= leads == Leads::Unknown,
            }
        }
        if unknown { Leads::Unknown } else { Leads::Nowhere }
    }

    /// Searches a stack whose end is not known: other stacks may lie behind it in the same mapping, with a page in
    /// between that cannot be read, which the map does not show.
    fn up_to_guard(&self, mem: &Memory, range: Range<u64>, wide: bool) -> Leads {
        let first = top(range.start, wide);
        let mut at = first;
        let mut block = [0; BLOCK as usize];
        while at < range.end {
            if Instant::now() > self.deadline {
                return Leads::Unknown;
            }
            let bytes = &mut block[..(range.end - at).min(BLOCK) as usize];
            let got = mem.read_partial(at, bytes);
            if self.any(&bytes[..got], wide) {
                return Leads::Inside;
            }
            if got < bytes.len() {
                // Not even the top of the stack can be read.
                return if at == first && got == 0 { Leads::Unknown } else { Leads::Nowhere };
            }
            at += got as u64;
        }
        Leads::Nowhere
    }

    /// Searches a stack from its end, where the oldest calls are. `exact` says that all of the range is in use;
    /// otherwise its start is a guess and memory that cannot be read there is its unused part.
    fn stack(&self, mem: &Memory, range: Range<u64>, wide: bool, exact: bool) -> Leads {
        let start = top(range.start, wide);
        let mut end = range.end;
        let mut block = [0; BLOCK as usize];
        while end > start {
            if Instant::now() > self.deadline {
                return Leads::Unknown;
            }
            // Blocks begin at a multiple of their size, so that no address is cut in two.
            let from = ((end - 1) / BLOCK * BLOCK).max(start);
            let bytes = &mut block[..(end - from) as usize];
            let got = mem.read_partial(from, bytes);
            if got == bytes.len() {
                if self.any(bytes, wide) {
                    return Leads::Inside;
                }
            } else if exact {
                return Leads::Unknown;
            } else {
                // The border of what is used lies in this block.
                for page in (0..(end - from) as usize).step_by(0x1000).rev().map(|at| from + at as u64) {
                    let bytes = &mut block[..(end.min(page + 0x1000) - page) as usize];
                    if mem.read_partial(page, bytes) < bytes.len() {
                        return Leads::Nowhere;
                    }
                    if self.any(bytes, wide) {
                        return Leads::Inside;
                    }
                }
            }
            end = from;
        }
        Leads::Nowhere
    }

    fn any(&self, bytes: &[u8], wide: bool) -> bool {
        match wide {
            true => bytes.as_chunks().0.iter().any(|b| self.contains(u64::from_le_bytes(*b))),
            false => bytes.as_chunks().0.iter().any(|b| self.contains(u32::from_le_bytes(*b).into())),
        }
    }

    /// The lowest address in `stack` that is stored in the range.
    fn lowest(&self, mem: &Memory, range: Range<u64>, stack: &Range<u64>) -> Option<u64> {
        let start = range.start & !7;
        let size = range.end.saturating_sub(start);
        // The part of Wine for system calls has a small stack. Of a part of it, the lowest one says nothing.
        if size > 1 << 20 {
            return None;
        }
        let bytes = mem.read_vec(start, size as usize).ok()?;
        let words = bytes.as_chunks().0.iter().map(|b| u64::from_le_bytes(*b));
        words.filter(|v| stack.contains(v)).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use stopar_target::maps;

    fn soon() -> Instant {
        // The tests are not optimized, so they get more time.
        Instant::now() + Duration::from_secs(60)
    }

    /// A stack of this process: `size` bytes of which only the last `used` are there.
    fn stack(size: usize, used: usize) -> Range<u64> {
        // SAFETY: a new mapping, of which a part disappears.
        let start = unsafe {
            let (rights, flags) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS);
            // One more page keeps it apart from whatever lies behind it.
            let start = libc::mmap(std::ptr::null_mut(), size + 0x1000, rights, flags | libc::MAP_NORESERVE, -1, 0);
            assert_ne!(start, libc::MAP_FAILED);
            assert_eq!(libc::mprotect(start.byte_add(size), 0x1000, libc::PROT_NONE), 0);
            assert!(size == used || libc::munmap(start, size - used) == 0);
            start as u64
        };
        start..start + size as u64
    }

    fn put(at: u64, value: u64) {
        // SAFETY: called only for the readable part of the stacks above.
        unsafe { (at as *mut u64).write(value) };
    }

    fn thread(rsp: u64) -> libc::user_regs_struct {
        // SAFETY: the structure holds only numbers, zeros are a valid value.
        libc::user_regs_struct { rsp, cs: 0x33, ..unsafe { std::mem::zeroed() } }
    }

    #[test]
    fn many_ranges_are_searched_like_one_by_one() {
        let ranges = [50..60, 10..20, 15..30, 0..0, 70..71, 60..62];
        let search = Search::new(&ranges, soon());
        for value in 0..100 {
            assert_eq!(search.contains(value), ranges.iter().any(|r| r.contains(&value)), "{value}");
        }
    }

    #[test]
    fn a_32_bit_stack_is_searched_whatever_else_is_looked_for() {
        // Blocks of a thread as Wine has them: the 32-bit one lies 0x2000 behind the other, all below 4 GB.
        // SAFETY: a new mapping, written only below.
        let block = unsafe {
            let (rights, low) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_32BIT);
            let block =
                libc::mmap(std::ptr::null_mut(), 0x5000, rights, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | low, -1, 0);
            assert_ne!(block, libc::MAP_FAILED);
            block as u64
        };
        let (teb32, stack) = (block + 0x2000, block + 0x3000..block + 0x5000);
        // The end and the start of the stack, and the block itself.
        put(teb32, stack.end << 32);
        put(teb32 + 8, stack.start);
        put(teb32 + 0x18, teb32);
        put(stack.end - 0x20, 0x40_1234);
        // The thread is in Wine, on another stack.
        let own = stack_of(0x2000);
        let regs = libc::user_regs_struct { gs_base: block, ..thread(own.start) };
        let pid = std::process::id() as i32;
        let (mem, maps) = (Memory::open(pid).unwrap(), maps::read(pid).unwrap());
        let (code, far) = (0x40_1000..0x40_2000, 0x1_4000_0000..0x1_4000_1000);
        let leads = |ranges: &[Range<u64>]| Search::new(ranges, soon()).thread(&mem, &maps, &regs);
        assert_eq!(leads(&[code.clone(), far.clone()]), Leads::Inside, "a range above 4 GB hides the other one");
        assert_eq!(leads(&[far.clone(), 0x50_0000..0x50_1000]), Leads::Nowhere);
        assert_eq!(leads(&[far.clone(), far.start + 0x5000..far.end + 0x5000]), Leads::Nowhere);
    }

    #[test]
    fn what_lies_below_the_top_of_a_stack_does_not_count() {
        let mem = Memory::open(std::process::id() as i32).unwrap();
        let search = Search::new(std::slice::from_ref(&(0x95_1009..0x95_100e)), soon());
        let used = stack(0x2000, 0x2000);
        // The upper half of the first address is in use, the lower one is left from before.
        let at = used.start + 0x1000;
        put(at, 0x95_100a);
        for exact in [false, true] {
            assert_eq!(search.stack(&mem, at + 4..used.end, false, exact), Leads::Nowhere);
            assert_eq!(search.stack(&mem, at..used.end, false, exact), Leads::Inside);
        }
        assert_eq!(search.up_to_guard(&mem, at + 4..used.end, false), Leads::Nowhere);
        assert_eq!(search.up_to_guard(&mem, at..used.end, false), Leads::Inside);
    }

    fn stack_of(size: usize) -> Range<u64> {
        stack(size, size)
    }

    #[test]
    fn the_old_end_of_a_long_stack_is_searched_first() {
        let pid = std::process::id() as i32;
        let mem = Memory::open(pid).unwrap();
        let code = 0x1234_5678_9000..0x1234_5678_9100;
        let search = || Search::new(std::slice::from_ref(&code), soon());
        // Longer than most, and in use up to its start.
        let long = stack(32 << 20, 32 << 20);
        put(long.end - 64, code.start + 5);
        let maps = maps::read(pid).unwrap();
        assert_eq!(search().thread(&mem, &maps, &thread(long.start + 8)), Leads::Inside);
        put(long.end - 64, 0);
        assert_eq!(search().thread(&mem, &maps, &thread(long.start + 8)), Leads::Nowhere);
        put(long.start + 8, code.start);
        assert_eq!(search().thread(&mem, &maps, &thread(long.start + 8)), Leads::Inside);
        assert_eq!(search().thread(&mem, &maps, &thread(long.end - (1 << 20))), Leads::Nowhere);

        // Only a guess where it starts: the unused part is not there, whatever its size.
        let half = stack(64 << 20, 0x5000);
        // The shortest of some attempts, because other programs can only make it longer.
        let took = (0..5).map(|_| {
            put(half.end - 0x5000, 0);
            let started = Instant::now();
            assert_eq!(search().stack(&mem, half.clone(), true, false), Leads::Nowhere);
            put(half.end - 0x5000, code.start);
            assert_eq!(search().stack(&mem, half.clone(), true, false), Leads::Inside);
            started.elapsed()
        });
        let took = took.min().unwrap();
        assert!(took < Duration::from_millis(50), "{took:?}");
        // A thread that says its stack is where nothing can be read.
        let bad = stack(1 << 20, 0x1000);
        assert_eq!(search().stack(&mem, bad, true, true), Leads::Unknown);
        // Two stacks in one mapping, and a guard page between them that the map does not show.
        let pair = stack(1 << 20, 1 << 20);
        let guard = pair.start + 0x8_0000;
        put(guard + 0x2000, code.start);
        // SAFETY: a page of the mapping above.
        let hidden = unsafe { libc::madvise(guard as *mut _, 0x1000, 102) } == 0;
        let own = search().up_to_guard(&mem, guard - 0x3000..pair.end, true);
        // Older kernels do not have such pages.
        assert_eq!(own, if hidden { Leads::Nowhere } else { Leads::Inside });
        put(guard - 8, code.start);
        assert_eq!(search().up_to_guard(&mem, guard - 0x3000..pair.end, true), Leads::Inside);
        assert_eq!(search().up_to_guard(&mem, 0x1000..0x3000, true), Leads::Unknown);
        // Out of time: what was not searched is not said to be clear.
        let late = Search { deadline: Instant::now() - Duration::from_millis(1), ..search() };
        assert_eq!(late.thread(&mem, &maps, &thread(long.end - 64)), Leads::Unknown);
    }
}
