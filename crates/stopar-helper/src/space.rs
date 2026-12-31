//! Memory for code that the helper has allocated in the target.

use crate::{
    journal::Journal,
    target::Target,
    tracer::{Place, Result, Stopped, fail},
    wine,
};
use std::{
    iter,
    ops::Range,
    time::{Duration, Instant},
};
use stopar_helper::protocol::FailKind;
use stopar_target::{Bits, Mapping, Memory, maps, modules::CodeSpace};

const PAGE: u64 = 0x1000;
/// Most memory for one target.
const MAX_TOTAL: u64 = 256 << 20;
/// What Wine is asked for at once, so that a thread of the program has to do it only rarely.
const WINE_BLOCK: u64 = 1 << 20;
/// How long to wait for threads to leave memory that is to be freed.
const LEAVE_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct Space {
    /// Mappings that belong to one allocation each.
    mapped: Vec<Range<u64>>,
    /// Blocks from Wine and what of them is used. They stay in the program, freed parts are used again.
    pool: Vec<Range<u64>>,
    used: Vec<Range<u64>>,
    /// A page with code that asks Wine for memory.
    gate: Option<u64>,
}

impl Space {
    pub fn alloc(&mut self, target: &Target, journal: &Journal, near: Option<u64>, size: u32) -> Result<u64> {
        const LIMIT32: u64 = 0xffff_0000;
        const LIMIT64: u64 = 0x7fff_ffff_0000;
        const MIDDLE32: u64 = 0x4000_0000;
        let size = u64::from(size).next_multiple_of(PAGE);
        let total: u64 = self.mapped.iter().chain(&self.pool).map(|r| r.end - r.start).sum();
        if total + size > MAX_TOTAL {
            return fail(FailKind::NoSpace, "too much memory is allocated in the game already");
        }
        if let Some(addr) = self.take_empty(&target.mem, size)? {
            return Ok(addr);
        }
        let Target { process, mem } = target;
        // The search takes long, so it comes before the game is stopped.
        let space = CodeSpace::find(mem, &maps::read_in(&process.dir)?, &process.dir.file("exe")?)?;
        let stopped = target.intervene()?;
        let maps = maps::read_in(&process.dir)?;
        let place = match (space.bits, near) {
            (Bits::B64, None) => Some(Place::Anywhere),
            (Bits::B64, Some(near)) => maps::free_near(&maps, near, size, LIMIT64).map(Place::Free),
            (Bits::B32, near) => maps::free_near(&maps, near.unwrap_or(MIDDLE32), size, LIMIT32).map(Place::Free),
        };
        if let Some(place) = place {
            let addr = stopped.mmap(mem, &maps, journal, place, size)?;
            self.mapped.push(addr..addr + size);
            return Ok(addr);
        }
        let Some(function) = space.wine_allocate else {
            return fail(FailKind::NoSpace, "no free memory within jump range");
        };
        // There are only a few such pages, so one from an earlier helper is used again.
        let mut old = space.used_slack(&maps).flat_map(|r| (r.start..r.end).step_by(PAGE as usize));
        let gate = match self.gate.or_else(|| old.find(|page| wine::is_gate(mem, *page))) {
            Some(gate) => gate,
            None => {
                let Some(place) = space.wine_slack(&maps, PAGE) else {
                    return fail(FailKind::NoSpace, "no free memory below 4 GB");
                };
                stopped.mmap(mem, &maps, journal, Place::Reserved(place), PAGE)?
            }
        };
        drop(stopped);
        self.gate = Some(gate);
        let block = size.max(WINE_BLOCK);
        let start = wine::allocate(target, gate, function, block)?;
        // The address was read from memory that the game can change, and code is going to be written there.
        let taken = self.mapped.iter().chain(&self.pool).cloned().chain(iter::once(gate..gate + PAGE));
        if !is_new_block(&maps::read_in(&process.dir)?, start, block, taken) {
            return fail(FailKind::Other, format!("Wine has returned memory at {start:#x} that cannot be used"));
        }
        self.pool.push(start..start + block);
        self.take_empty(mem, size)?.map_or_else(|| fail(FailKind::NoSpace, "no free memory below 4 GB"), Ok)
    }

    /// Memory from the blocks, without what an earlier use has left there.
    fn take_empty(&mut self, mem: &Memory, size: u64) -> Result<Option<u64>> {
        let Some(addr) = self.take_from_pool(size) else { return Ok(None) };
        if let Err(e) = mem.write(addr, &vec![0; size as usize]) {
            self.used.retain(|u| u.start != addr);
            return Err(e.into());
        }
        Ok(Some(addr))
    }

    /// The first gap in the blocks from Wine. It starts at a page nobody else uses.
    fn take_from_pool(&mut self, size: u64) -> Option<u64> {
        let start = self.pool.iter().find_map(|block| {
            let mut at = block.start;
            for used in self.used.iter().filter(|u| block.contains(&u.start)) {
                if used.start - at >= size {
                    break;
                }
                at = used.end;
            }
            (at + size <= block.end).then_some(at)
        })?;
        self.used.push(start..start + size);
        self.used.sort_by_key(|u| u.start);
        Some(start)
    }

    /// Frees memory once no thread runs in it or returns there.
    pub fn free(&mut self, target: &Target, journal: &Journal, addr: u64) -> Result<()> {
        let find = |list: &[Range<u64>]| list.iter().position(|r| r.start == addr);
        if let Some(i) = find(&self.used) {
            drop(wait_until_left(target, &self.used[i])?);
            self.used.remove(i);
            return Ok(());
        }
        let Some(i) = find(&self.mapped) else { return fail(FailKind::Invalid, "unknown allocation") };
        let range = self.mapped[i].clone();
        let stopped = wait_until_left(target, &range)?;
        let maps = maps::read_in(&target.process.dir)?;
        stopped.munmap(&target.mem, &maps, journal, addr, range.end - range.start)?;
        self.mapped.remove(i);
        Ok(())
    }
}

/// Whether a block that Wine is said to have allocated can be one: below 4 GB, at the start of a unit of Wine,
/// all of it memory of no file that can be written and run, and nothing that is in use already.
fn is_new_block(maps: &[Mapping], start: u64, size: u64, taken: impl IntoIterator<Item = Range<u64>>) -> bool {
    const UNIT: u64 = 0x1_0000;
    let Some(end) = start.checked_add(size).filter(|end| *end <= 1 << 32) else { return false };
    if start == 0 || !start.is_multiple_of(UNIT) || taken.into_iter().any(|t| t.start < end && start < t.end) {
        return false;
    }
    let mut at = start;
    for m in maps.iter().filter(|m| m.end > start && m.start < end) {
        if m.start > at || !(m.read && m.write && m.exec) || m.shared || m.is_file() {
            return false;
        }
        at = m.end;
    }
    at >= end
}

fn wait_until_left(target: &Target, range: &Range<u64>) -> Result<Stopped> {
    let deadline = Instant::now() + LEAVE_TIMEOUT;
    loop {
        let stopped = target.intervene()?;
        let maps = maps::read_in(&target.process.dir)?;
        if !stopped.uses(&target.mem, &maps, std::slice::from_ref(range)) {
            return Ok(stopped);
        }
        drop(stopped);
        if Instant::now() > deadline {
            return fail(FailKind::Busy, "a thread may still run in the memory");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_that_is_used_again_is_empty() {
        let block = vec![0x5au8; 0x4000];
        let start = (block.as_ptr() as u64).next_multiple_of(PAGE);
        let mem = Memory::open(std::process::id() as i32).unwrap();
        let mut space = Space { pool: iter::once(start..start + 0x2000).collect(), ..Space::default() };
        let taken = space.take_empty(&mem, 0x1000).unwrap().unwrap();
        assert_eq!((taken, mem.read_vec(start, 0x1000).unwrap()), (start, vec![0; 0x1000]));
        assert_eq!(mem.read_vec(start + 0x1000, 1).unwrap(), [0x5a], "memory of somebody else was changed");
        // What cannot be written is not given out, and is free for the next attempt.
        let mut gone = Space { pool: iter::once(0x1000..0x3000).collect(), ..Space::default() };
        assert!(gone.take_empty(&mem, 0x1000).is_err() && gone.used.is_empty());
        std::hint::black_box(&block);
    }

    #[test]
    fn only_a_new_block_from_wine_is_used() {
        let maps = maps::parse(
            "100000-180000 rwxp 0 0:0 0\n180000-200000 rwxp 0 0:0 0\n300000-400000 rw-p 0 0:0 0\n\
             500000-600000 rwxp 0 0:0 7 /g.exe\n700000-740000 rwxp 0 0:0 0\nfff00000-100100000 rwxp 0 0:0 0\n",
        );
        let new = |start, size, taken: Range<u64>| is_new_block(&maps, start, size, iter::once(taken));
        assert!(new(0x10_0000, 0x10_0000, 0x20_0000..0x30_0000));
        assert!(new(0xfff0_0000, 0x10_0000, 0..0));
        for start in
            [0, 0x10_1000, 0x11_0000, 0x30_0000, 0x50_0000, 0x70_0000, 0x80_0000, 0xffff_0000, u64::MAX - 0xffff]
        {
            assert!(!new(start, 0x10_0000, 0..0), "{start:x}");
        }
        assert!(!new(0x10_0000, 0x10_0000, 0x1f_f000..0x20_0000), "in use");
    }

    #[test]
    fn freed_parts_of_a_block_are_used_again() {
        let mut space = Space { pool: vec![0x1000..0x5000, 0x9000..0xa000], ..Space::default() };
        assert_eq!(space.take_from_pool(0x2000), Some(0x1000));
        assert_eq!(space.take_from_pool(0x1000), Some(0x3000));
        assert_eq!(space.take_from_pool(0x2000), None);
        assert_eq!(space.take_from_pool(0x1000), Some(0x4000));
        assert_eq!(space.take_from_pool(0x1000), Some(0x9000));
        assert_eq!(space.take_from_pool(0x1000), None);
        space.used.retain(|u| u.start != 0x3000);
        assert_eq!(space.take_from_pool(0x1000), Some(0x3000));
    }
}
