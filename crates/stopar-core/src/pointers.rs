//! Pointer scan: which chains of pointers lead from an address that never moves to a wanted one.
//!
//! First all pointers in memory are written to a temporary file. Then a search goes backwards from the
//! wanted address and remembers from which places it can be reached and in how many steps. Paths are then
//! followed forwards from the modules, only through those places, so almost every step leads to a result.
//! Shorter paths come first, because they break less often.

use crate::{
    Error, Source, cell,
    engine::{Control, Engine, Output, Region, Stats, Worker, merge_regions},
    paths::{Chunk, MAX_DEPTH, Path, PathSet, Shelf},
    store::{Blob, Record},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerSize {
    Four,
    Eight,
}

impl PointerSize {
    /// Also the alignment pointers must have.
    pub fn bytes(self) -> usize {
        match self {
            PointerSize::Four => 4,
            PointerSize::Eight => 8,
        }
    }

    pub(crate) fn decode(self, bytes: &[u8]) -> u64 {
        match self {
            PointerSize::Four => u32::from_le_bytes(bytes[..4].try_into().unwrap()).into(),
            PointerSize::Eight => u64::from_le_bytes(bytes[..8].try_into().unwrap()),
        }
    }
}

/// Offsets a path may add to a pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reach {
    /// Largest offset.
    pub ahead: u32,
    /// Largest negative offset; zero for none.
    pub behind: u32,
}

impl Reach {
    /// Offsets are stored in 32 bits with a sign.
    pub const MAX: u32 = i32::MAX as u32;
}

struct MapPiece {
    base: u64,
    file: u32,
    count: u32,
    record: Record,
}

/// All pointers that lead near the memory they may lead to. It stays on disk.
pub struct PointerMap {
    size: PointerSize,
    reach: Reach,
    pieces: Vec<MapPiece>,
    blobs: Arc<Vec<Blob>>,
    count: u64,
}

impl PointerMap {
    /// Number of pointers.
    pub fn len(&self) -> u64 {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn disk_size(&self) -> u64 {
        self.blobs.iter().map(Blob::size).sum()
    }

    /// Calls `each` with the address and the value of each pointer of a piece.
    fn visit(&self, piece: &MapPiece, raw: &mut Vec<u8>, mut each: impl FnMut(u64, u64)) {
        let (count, size) = (piece.count as usize, self.size.bytes());
        raw.resize(raw.len().max(piece.record.raw_len()), 0);
        self.blobs[piece.file as usize].read(piece.record, raw);
        let (slots, values) = raw[..count * (2 + size)].split_at(count * 2);
        for (slot, value) in slots.as_chunks::<2>().0.iter().zip(values.chunks_exact(size)) {
            each(piece.base + u64::from(u16::from_le_bytes(*slot)) * size as u64, self.size.decode(value));
        }
    }
}

/// A module paths may start in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base {
    pub region: Region,
    /// Number of the module, stored with each path instead of its address.
    pub module: u16,
}

pub struct PathQuery<'a> {
    pub target: u64,
    /// Sorted and without overlaps.
    pub bases: &'a [Base],
    /// Most pointers a path may follow, at most [`MAX_DEPTH`].
    pub depth: usize,
    pub reach: Reach,
    /// The last offset, when it is known. It may be larger than `reach`.
    pub last: Option<i32>,
    pub max_paths: u64,
    /// Most RAM for places on the way, in bytes.
    pub memory: u64,
}

/// Why there may be more paths than were found. All those with at most `complete` pointers are there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathLimit {
    pub what: Limited,
    pub complete: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limited {
    Paths,
    Memory,
    Disk,
}

/// Values from which a wanted address is within reach, as ranges with both ends included.
struct Windows {
    starts: Vec<u64>,
    ends: Vec<u64>,
}

impl Windows {
    /// `addresses` are sorted.
    fn new(addresses: impl Iterator<Item = u64>, reach: Reach) -> Self {
        let mut out = Self { starts: Vec::new(), ends: Vec::new() };
        for addr in addresses {
            let (start, end) = (addr.saturating_sub(reach.ahead.into()), addr.saturating_add(reach.behind.into()));
            match out.ends.last_mut() {
                Some(last) if start <= *last => *last = end,
                _ => {
                    out.starts.push(start);
                    out.ends.push(end);
                }
            }
        }
        out
    }

    fn contain(&self, value: u64) -> bool {
        let (Some(first), Some(last)) = (self.starts.first(), self.ends.last()) else { return false };
        // Most pointers lead elsewhere.
        (*first..=*last).contains(&value)
            && self.ends[self.starts.partition_point(|start| *start <= value) - 1] >= value
    }
}

/// Places on the way to the target, sorted by address.
#[derive(Default)]
struct Nodes {
    addrs: Vec<u64>,
    values: Vec<u64>,
    /// Bit `n` is set where `n` pointers lead to the target.
    steps: Vec<u16>,
}

/// Bytes of a node, twice because two lists exist while they are merged.
const NODE: u64 = 2 * 18 + 16;

impl Nodes {
    fn merge(&mut self, found: &[(u64, u64)], bit: u16) {
        let old = std::mem::take(self);
        let room = old.addrs.len() + found.len();
        self.addrs.reserve(room);
        self.values.reserve(room);
        self.steps.reserve(room);
        let mut at = 0;
        let mut push = |addr, value, steps| {
            self.addrs.push(addr);
            self.values.push(value);
            self.steps.push(steps);
        };
        for &(addr, value) in found {
            while at < old.addrs.len() && old.addrs[at] < addr {
                push(old.addrs[at], old.values[at], old.steps[at]);
                at += 1;
            }
            let known = old.addrs.get(at) == Some(&addr);
            push(addr, value, bit | if known { old.steps[at] } else { 0 });
            at += usize::from(known);
        }
        for at in at..old.addrs.len() {
            push(old.addrs[at], old.values[at], old.steps[at]);
        }
    }
}

fn base_of(bases: &[Base], addr: u64) -> Option<&Base> {
    bases.get(bases.partition_point(|b| b.region.end <= addr)).filter(|b| b.region.start <= addr)
}

/// Follows paths of one length from one place in a module.
struct Walk<'a> {
    nodes: &'a Nodes,
    query: &'a PathQuery<'a>,
    /// Addresses the path goes through, so that it never goes in circles.
    through: Vec<u64>,
    offsets: Vec<i32>,
    stop: &'a mut dyn FnMut() -> bool,
}

impl Walk<'_> {
    /// `node` is `left` pointers away from the target. Returns whether to go on.
    fn from(
        &mut self,
        node: usize,
        left: usize,
        found: &mut dyn FnMut(&[i32]) -> Result<bool, Error>,
    ) -> Result<bool, Error> {
        if (self.stop)() {
            return Ok(false);
        }
        let value = self.nodes.values[node];
        if left == 1 {
            self.offsets.push(self.query.target.wrapping_sub(value) as i64 as i32);
            let on = found(&self.offsets);
            self.offsets.pop();
            return on;
        }
        self.through.push(self.nodes.addrs[node]);
        let (low, high) =
            (value.saturating_sub(self.query.reach.behind.into()), value.saturating_add(self.query.reach.ahead.into()));
        let first = self.nodes.addrs.partition_point(|a| *a < low);
        for next in first..self.nodes.addrs.len() {
            let addr = self.nodes.addrs[next];
            if addr > high {
                break;
            }
            if self.nodes.steps[next] >> (left - 1) & 1 == 0
                || addr == self.query.target
                || self.through.contains(&addr)
                || base_of(self.query.bases, addr).is_some()
            {
                continue;
            }
            self.offsets.push(addr.wrapping_sub(value) as i64 as i32);
            let on = self.from(next, left - 1, found)?;
            self.offsets.pop();
            if !on {
                return Ok(false);
            }
        }
        self.through.pop();
        Ok(true)
    }
}

type Chunks = (Vec<Chunk>, Arc<Vec<Blob>>);

/// Work of a search as shown to the user: each of its parts counts the same.
const PART: u64 = 1 << 24;

impl Engine {
    /// Writes down all pointers in `regions` from which `leads_to` is within reach. Null is no pointer.
    pub fn map_pointers(
        &self,
        source: &impl Source,
        regions: Vec<Region>,
        leads_to: &[Region],
        size: PointerSize,
        reach: Reach,
        control: &Control,
    ) -> Result<(PointerMap, Stats), Error> {
        let regions = merge_regions(regions);
        // A value may lie outside of the memory it leads to by as much as an offset.
        let widened = |r: &Region| Region {
            start: r.start.saturating_sub(reach.ahead.into()).max(1),
            end: r.end.saturating_add(reach.behind.into()),
        };
        let wanted = merge_regions(leads_to.iter().map(widened).collect());
        let (low, high) = (wanted.first().map_or(1, |r| r.start), wanted.last().map_or(0, |r| r.end));
        let cells = cell::cells(&regions);
        self.begin(control, cells.len());
        let width = size.bytes();
        let (pieces, blobs, stats) = self.run(control, cells.len(), |w, index| {
            let base = cells[index];
            w.spans = cell::wanted(&regions, base, 0);
            w.read(source, base);
            let (mut slots, mut values) = (std::mem::take(&mut w.raw), std::mem::take(&mut w.other));
            slots.clear();
            values.clear();
            // Neighbouring pointers mostly lead to the same region.
            let mut near = Region { start: 0, end: 0 };
            for &(from, to) in &w.valid {
                let first = (from as usize).next_multiple_of(width);
                let end = first.max(to as usize);
                for (i, bytes) in w.new[first..end].chunks_exact(width).enumerate() {
                    let value = size.decode(bytes);
                    if value < low || value >= high {
                        continue;
                    }
                    if !(near.start..near.end).contains(&value) {
                        let next = wanted[wanted.partition_point(|r| r.end <= value)];
                        if next.start > value {
                            continue;
                        }
                        near = next;
                    }
                    slots.extend((((first / width) + i) as u16).to_le_bytes());
                    values.push(value);
                }
            }
            let count = values.len();
            for value in &values {
                slots.extend(&value.to_le_bytes()[..width]);
            }
            let record = if count > 0 { Some(w.writer.append(&slots)?) } else { None };
            (w.raw, w.other) = (slots, values);
            self.tick(control, 0);
            Ok(record.map(|record| MapPiece { base, file: w.file as u32, count: count as u32, record }))
        })?;
        let count = pieces.iter().map(|p| u64::from(p.count)).sum();
        Ok((PointerMap { size, reach, pieces, blobs, count }, stats))
    }

    /// Places whose pointer leads into `windows`, sorted. `None` when there are more than `room`.
    fn places(
        &self,
        map: &PointerMap,
        windows: &Windows,
        only: Option<&[Base]>,
        room: usize,
        control: &Control,
    ) -> Result<Option<Vec<(u64, u64)>>, Error> {
        let pieces: Vec<&MapPiece> = match only {
            None => map.pieces.iter().collect(),
            Some(bases) => {
                let regions: Vec<Region> = bases.iter().map(|b| b.region).collect();
                map.pieces.iter().filter(|p| !cell::wanted(&regions, p.base, 0).is_empty()).collect()
            }
        };
        let (count, full) = (AtomicUsize::new(0), AtomicBool::new(false));
        let (found, ..) = self.run(control, pieces.len(), |w, index| {
            let mut out = Vec::new();
            if !full.load(Relaxed) {
                map.visit(pieces[index], &mut w.raw, |addr, value| {
                    if windows.contain(value) && only.is_none_or(|bases| base_of(bases, addr).is_some()) {
                        out.push((addr, value));
                    }
                });
                if count.fetch_add(out.len(), Relaxed) + out.len() > room {
                    full.store(true, Relaxed);
                }
            }
            control.advance(PART / pieces.len() as u64);
            Ok(Some(out))
        })?;
        Ok((!full.into_inner()).then(|| found.concat()))
    }

    /// Paths from `bases` to the target, shorter ones first. A path never visits an address twice and
    /// never goes through another base, because the rest of it would be a shorter path of its own.
    pub fn find_paths(
        &self,
        map: &PointerMap,
        query: &PathQuery,
        control: &Control,
    ) -> Result<(PathSet, Option<PathLimit>), Error> {
        let depth = query.depth.clamp(1, MAX_DEPTH);
        let reach = query.reach;
        assert!(reach.ahead <= map.reach.ahead && reach.behind <= map.reach.behind, "the map covers less");
        assert!(reach.ahead <= Reach::MAX && reach.behind <= Reach::MAX);
        self.begin(control, 2 * depth * PART as usize);
        let max_nodes = (query.memory / NODE) as usize;
        let mut nodes = Nodes::default();
        let mut windows = match query.last {
            None => Windows::new([query.target].into_iter(), reach),
            Some(last) => {
                let object = query.target.wrapping_sub(i64::from(last) as u64);
                Windows::new([object].into_iter(), Reach { ahead: 0, behind: 0 })
            }
        };
        let mut limit = None;
        let mut complete = depth;
        for step in 1..=depth {
            let room = max_nodes.saturating_sub(nodes.addrs.len());
            let mut last = step == depth;
            let mut found = self.places(map, &windows, last.then_some(query.bases), room, control)?;
            if found.is_none() && !last {
                // Too many to go on from, but paths of this length can still be found.
                last = true;
                found = self.places(map, &windows, Some(query.bases), room, control)?;
                limit = Some(PathLimit { what: Limited::Memory, complete: step });
            }
            let Some(found) = found else {
                limit = Some(PathLimit { what: Limited::Memory, complete: step - 1 });
                complete = step - 1;
                break;
            };
            if found.is_empty() {
                complete = step - 1;
                break;
            }
            nodes.merge(&found, 1 << step);
            if last {
                complete = step;
                break;
            }
            let between = found.iter().map(|(addr, _)| *addr);
            windows = Windows::new(between.filter(|a| *a != query.target && base_of(query.bases, *a).is_none()), reach);
        }

        let mut set = PathSet::new(depth);
        for length in 1..=complete {
            // The search may have ended early, and a part may have had nothing to do.
            control.reach((2 * depth - complete + length - 1) as u64 * PART);
            match self.walk(&nodes, query, length, &set, control) {
                Ok(((chunks, blobs), full)) => {
                    set.extend(chunks, blobs);
                    if full {
                        set.truncate(query.max_paths);
                        limit = Some(PathLimit { what: Limited::Paths, complete: length - 1 });
                        break;
                    }
                }
                Err(Error::DiskLimit { .. }) => {
                    limit = Some(PathLimit { what: Limited::Disk, complete: length - 1 });
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        control.reach(2 * depth as u64 * PART);
        Ok((set, limit))
    }

    /// All paths of one length.
    fn walk(
        &self,
        nodes: &Nodes,
        query: &PathQuery,
        length: usize,
        before: &PathSet,
        control: &Control,
    ) -> Result<(Chunks, bool), Error> {
        /// Neighbouring places share the way, so they stay together.
        const BATCHES: usize = 1024;
        let mut starts = Vec::new();
        for base in query.bases {
            let first = nodes.addrs.partition_point(|a| *a < base.region.start);
            let inside = (first..nodes.addrs.len()).take_while(|i| nodes.addrs[*i] < base.region.end);
            let good = |i: &usize| nodes.steps[*i] >> length & 1 == 1 && nodes.addrs[*i] != query.target;
            starts.extend(inside.filter(good).map(|i| (i, base)));
        }
        let batches: Vec<_> = starts.chunks(starts.len().div_ceil(BATCHES).max(1)).collect();
        let (total, full) = (AtomicU64::new(before.len()), AtomicBool::new(false));
        let (out, blobs, _) = self.run(control, batches.len(), |w, index| {
            let mut shelf = Shelf::new(before.depth(), w.file);
            let mut steps = 0u32;
            let mut stop = || {
                steps = steps.wrapping_add(1);
                steps.is_multiple_of(1024) && (control.is_cancelled() || full.load(Relaxed))
            };
            let mut walk =
                Walk { nodes, query, through: Vec::new(), offsets: Vec::with_capacity(length), stop: &mut stop };
            for (node, base) in batches[index] {
                let addr = nodes.addrs[*node];
                let mut found = |offsets: &[i32]| {
                    shelf.push(base.module, (addr - base.region.start) as u32, offsets, &mut w.writer)?;
                    control.add_found(1);
                    let last = total.fetch_add(1, Relaxed) + 1 >= query.max_paths;
                    if last {
                        full.store(true, Relaxed);
                    }
                    Ok(!last)
                };
                if full.load(Relaxed) || !walk.from(*node, length, &mut found)? {
                    break;
                }
            }
            control.advance(PART / batches.len() as u64);
            shelf.finish(&mut w.writer).map(Some)
        })?;
        Ok(((out.concat(), blobs), full.into_inner()))
    }

    /// Splits `set` into paths that lead to `target` now and those that do not, both in the same order.
    /// `modules` are the addresses of modules by their number, `None` for one that is not loaded.
    pub fn check_paths(
        &self,
        source: &impl Source,
        set: &PathSet,
        modules: &[Option<u64>],
        size: PointerSize,
        target: u64,
        control: &Control,
    ) -> Result<(PathSet, PathSet), Error> {
        let (out, blobs, _) = self.follow_all(source, set, modules, size, control, |w, paths| {
            let shelf = || Shelf::new(set.depth(), w.file);
            let (mut good, mut bad) = (shelf(), shelf());
            for (path, addr) in paths {
                let good_one = addr == Some(target);
                control.add_found(good_one.into());
                let shelf = if good_one { &mut good } else { &mut bad };
                shelf.push(path.module, path.offset, &path.offsets, &mut w.writer)?;
            }
            Ok((good.finish(&mut w.writer)?, bad.finish(&mut w.writer)?))
        })?;
        let (good, bad): (Vec<_>, Vec<_>) = out.into_iter().unzip();
        let whole = |chunks: Vec<Vec<Chunk>>| {
            let mut out = PathSet::new(set.depth());
            out.extend(chunks.concat(), blobs.clone());
            out
        };
        Ok((whole(good), whole(bad)))
    }

    /// Where the paths lead now, and how many of them to each address; the most frequent ones first.
    pub fn count_ends(
        &self,
        source: &impl Source,
        set: &PathSet,
        modules: &[Option<u64>],
        size: PointerSize,
        control: &Control,
    ) -> Result<Vec<(u64, u64)>, Error> {
        let (out, ..) = self.follow_all(source, set, modules, size, control, |_, paths| {
            Ok(paths.filter_map(|(_, addr)| addr).collect::<Vec<u64>>())
        })?;
        let mut ends = out.concat();
        ends.sort_unstable();
        let mut counts: Vec<_> = ends.chunk_by(|a, b| a == b).map(|same| (same[0], same.len() as u64)).collect();
        counts.sort_by_key(|(addr, count)| (std::cmp::Reverse(*count), *addr));
        Ok(counts)
    }

    fn follow_all<T: Send>(
        &self,
        source: &impl Source,
        set: &PathSet,
        modules: &[Option<u64>],
        size: PointerSize,
        control: &Control,
        each: impl Fn(&mut Worker, &mut dyn Iterator<Item = (Path, Option<u64>)>) -> Result<T, Error> + Sync,
    ) -> Result<Output<T>, Error> {
        self.begin(control, set.chunks());
        self.run(control, set.chunks(), |w, index| {
            let mut follower = Follower::new(source, modules, size);
            let paths = set.read(index, 0, usize::MAX);
            let mut paths = paths.into_iter().map(|path| {
                let end = follower.follow(&path);
                (path, end)
            });
            let out = each(w, &mut paths)?;
            self.tick(control, 0);
            Ok(Some(out))
        })
    }
}

/// Follows many paths. Neighbours have the same beginning, which is followed only once.
struct Follower<'a, S> {
    source: &'a S,
    modules: &'a [Option<u64>],
    size: PointerSize,
    last: Option<Path>,
    /// Addresses the last path went through.
    at: Vec<Option<u64>>,
    pages: Vec<u8>,
    /// Which page is in each slot, and how much of it could be read.
    slots: Vec<(u64, u32)>,
}

const PAGE: usize = 4096;
const SLOTS: usize = 256;

impl<'a, S: Source> Follower<'a, S> {
    fn new(source: &'a S, modules: &'a [Option<u64>], size: PointerSize) -> Self {
        let slots = vec![(u64::MAX, 0); SLOTS];
        Self { source, modules, size, last: None, at: Vec::new(), pages: vec![0; SLOTS * PAGE], slots }
    }

    fn pointer(&mut self, addr: u64) -> Option<u64> {
        let (page, at) = (addr / PAGE as u64, (addr % PAGE as u64) as usize);
        if at + self.size.bytes() > PAGE {
            return pointer(self.source, addr, self.size);
        }
        let slot = page as usize % SLOTS;
        let data = &mut self.pages[slot * PAGE..][..PAGE];
        if self.slots[slot].0 != page {
            self.slots[slot] = (page, self.source.read(page * PAGE as u64, data) as u32);
        }
        let readable = at + self.size.bytes() <= self.slots[slot].1 as usize;
        readable.then(|| self.size.decode(&data[at..])).filter(|value| *value != 0)
    }

    fn follow(&mut self, path: &Path) -> Option<u64> {
        let same = match &self.last {
            Some(last) if (last.module, last.offset) == (path.module, path.offset) => {
                last.offsets.iter().zip(&path.offsets).take_while(|(a, b)| a == b).count()
            }
            _ => {
                self.at.clear();
                let base = self.modules.get(usize::from(path.module)).copied().flatten();
                self.at.push(base.map(|base| base.wrapping_add(path.offset.into())));
                0
            }
        };
        self.at.truncate(same + 1);
        for offset in &path.offsets[same..] {
            let from = *self.at.last().unwrap();
            let to = from.and_then(|addr| self.pointer(addr));
            self.at.push(to.map(|to| to.wrapping_add_signed((*offset).into())));
        }
        let end = *self.at.last().unwrap();
        self.last = Some(path.clone());
        end
    }
}

/// The pointer at an address, `None` for null and for memory that cannot be read.
fn pointer(source: &impl Source, addr: u64, size: PointerSize) -> Option<u64> {
    let mut bytes = [0; 8];
    let bytes = &mut bytes[..size.bytes()];
    (source.read(addr, bytes) == bytes.len()).then(|| size.decode(bytes)).filter(|value| *value != 0)
}

/// Follows one path and returns each address it goes through, up to the first pointer that is not valid.
pub fn follow(source: &impl Source, base: u64, path: &Path, size: PointerSize) -> Vec<u64> {
    let mut out = vec![base.wrapping_add(path.offset.into())];
    for offset in &path.offsets {
        let Some(to) = pointer(source, *out.last().unwrap(), size) else { break };
        out.push(to.wrapping_add_signed((*offset).into()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::CELL;

    #[test]
    fn windows_join_and_include_both_ends() {
        let w = Windows::new([100, 105, 300].into_iter(), Reach { ahead: 10, behind: 2 });
        assert_eq!((w.starts.clone(), w.ends.clone()), (vec![90, 290], vec![107, 302]));
        let inside = [89, 90, 107, 108, 289, 290, 302, 303].map(|v| w.contain(v));
        assert_eq!(inside, [false, true, true, false, false, true, true, false]);
        assert!(!Windows::new([].into_iter(), Reach { ahead: 1, behind: 0 }).contain(0));
    }

    #[test]
    fn nodes_merge_and_keep_all_steps() {
        let mut nodes = Nodes::default();
        nodes.merge(&[(8, 1), (24, 2)], 1 << 1);
        nodes.merge(&[(0, 5), (24, 2), (32, 3)], 1 << 2);
        assert_eq!(nodes.addrs, [0, 8, 24, 32]);
        assert_eq!(nodes.values, [5, 1, 2, 3]);
        assert_eq!(nodes.steps, [0b100, 0b10, 0b110, 0b100]);
    }

    #[test]
    fn one_cell_fits_the_format_of_the_map() {
        assert!(CELL / PointerSize::Four.bytes() <= 1 << 16);
    }
}
