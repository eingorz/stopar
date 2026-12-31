//! Memory for code that the helper has allocated in the target.

use crate::{
    journal::Journal,
    target::Target,
    tracer::{Place, Result, Stopped, fail},
    wine,
};
use std::{
    ops::Range,
    time::{Duration, Instant},
};
use stopar_helper::protocol::FailKind;
use stopar_target::{Bits, maps, modules::CodeSpace};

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
        if let Some(addr) = self.take_from_pool(size) {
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
        self.pool.push(start..start + block);
        self.take_from_pool(size).map_or_else(|| fail(FailKind::NoSpace, "no free memory below 4 GB"), Ok)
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
