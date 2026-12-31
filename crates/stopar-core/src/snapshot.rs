//! Snapshots of all selected memory, and the comparison of a group taken before an action with
//! a group taken after it.

use crate::{
    Error, Source,
    cell::{self, BUFFER, CELL, Span},
    compare::Test,
    engine::{Control, Data, Engine, Region, Stats, keep, lanes, merge_regions},
    results::{Lane, Piece, ResultSet},
    store::{Blob, Record},
    value::{InputError, ValueType},
};
use std::sync::Arc;

/// Longest number minus one, so that values across a cell border are complete.
const TAIL: usize = 7;

#[derive(Debug)]
struct Image {
    base: u64,
    file: u32,
    valid: Box<[Span]>,
    data: Record,
}

/// A copy of memory at one time. The target runs on meanwhile, so different places may differ by
/// the time it took.
#[derive(Debug)]
pub struct Snapshot {
    images: Vec<Image>,
    blobs: Arc<Vec<Blob>>,
    bytes: u64,
}

impl Snapshot {
    /// Memory it holds.
    pub fn len(&self) -> u64 {
        self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes == 0
    }

    pub fn disk_size(&self) -> u64 {
        self.blobs.iter().map(Blob::size).sum()
    }

    /// Bytes at the addresses, `None` where the snapshot does not have them all. The addresses should be
    /// sorted: each part of the snapshot is then unpacked only once.
    pub fn read(&self, addresses: &[u64], len: usize) -> Vec<Option<Vec<u8>>> {
        let (mut raw, mut out) = (vec![0; BUFFER], vec![0; BUFFER]);
        let mut open = None;
        addresses
            .iter()
            .map(|addr| {
                let base = addr / CELL as u64 * CELL as u64;
                let index = self.images.binary_search_by_key(&base, |i| i.base).ok()?;
                if open != Some(index) {
                    self.load(base, &mut raw, &mut out);
                    open = Some(index);
                }
                let (from, to) = ((addr - base) as usize, (addr - base) as usize + len);
                let valid = self.images[index].valid.iter();
                valid.clone().any(|s| s.0 as usize <= from && to <= s.1 as usize).then(|| out[from..to].to_vec())
            })
            .collect()
    }

    fn load(&self, base: u64, raw: &mut [u8], out: &mut [u8]) -> &[Span] {
        let index = self.images.binary_search_by_key(&base, |i| i.base).expect("caller checked the cell");
        let image = &self.images[index];
        self.blobs[image.file as usize].read(image.data, raw);
        let mut at = 0;
        for &(from, to) in &image.valid {
            let len = (to - from) as usize;
            out[from as usize..to as usize].copy_from_slice(&raw[at..at + len]);
            at += len;
        }
        &image.valid
    }
}

/// How values after the action differ from those before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Different,
    Higher,
    Lower,
}

/// Addresses with one value in all snapshots before and another in all snapshots after.
#[derive(Debug)]
pub struct Comparison {
    /// The same addresses with their value before the action.
    pub before: ResultSet,
    pub after: ResultSet,
    /// Addresses left out because they changed within a group.
    pub unstable: u64,
}

impl Engine {
    pub fn snapshot(
        &self,
        source: &impl Source,
        regions: Vec<Region>,
        control: &Control,
    ) -> Result<(Snapshot, Stats), Error> {
        let regions = merge_regions(regions);
        let cells = cell::cells(&regions);
        self.begin(control, cells.len());
        let (images, blobs, stats) = self.run(control, cells.len(), |w, index| {
            let base = cells[index];
            w.spans = cell::wanted(&regions, base, TAIL);
            w.read(source, base);
            self.tick(control, 0);
            if w.valid.is_empty() {
                return Ok(None);
            }
            w.raw.clear();
            for &(from, to) in &w.valid {
                w.raw.extend_from_slice(&w.new[from as usize..to as usize]);
            }
            Ok(Some(Image {
                base,
                file: w.file as u32,
                valid: w.valid.as_slice().into(),
                data: w.writer.append(&w.raw)?,
            }))
        })?;
        Ok((Snapshot { images, blobs, bytes: stats.bytes_read }, stats))
    }

    /// Finds numbers that stay the same within both groups and differ between them.
    pub fn compare(
        &self,
        before: &[Arc<Snapshot>],
        after: &[Arc<Snapshot>],
        value_type: ValueType,
        step: Option<usize>,
        relation: Relation,
        control: &Control,
    ) -> Result<Comparison, Error> {
        if matches!(value_type, ValueType::Text { .. } | ValueType::Bytes) {
            return Err(InputError::NotForType.into());
        }
        let (Some(first), Some(_)) = (before.first(), after.first()) else {
            return Err(InputError::NeedsPrevious.into());
        };
        let lanes = lanes(&value_type, step)?;
        let test = match relation {
            Relation::Different => Test::Changed,
            Relation::Higher => Test::Increased,
            Relation::Lower => Test::Decreased,
        };
        let others = || before[1..].iter().chain(after);
        let has = |s: &Snapshot, base| s.images.binary_search_by_key(&base, |i| i.base).is_ok();
        let cells: Vec<u64> =
            first.images.iter().map(|i| i.base).filter(|base| others().all(|s| has(s, *base))).collect();
        self.begin(control, cells.len());
        let (out, blobs, _) = self.run(control, cells.len(), |w, index| {
            let base = cells[index];
            // `old` holds the first snapshot before, `reference` the first of the current group.
            w.raw.resize(BUFFER, 0);
            w.bits.resize(Lane::words(&lanes), 0);
            w.other.resize(w.bits.len(), 0);
            let valid = first.load(base, &mut w.raw, &mut w.old);
            for (lane, range) in Lane::ranges(&lanes) {
                cell::positions(valid, lane.width, lane.step, &mut w.bits[range]);
            }
            // First keep what every snapshot has, then what is stable.
            let mut everywhere = std::mem::take(&mut w.bits);
            let mut stable = everywhere.clone();
            let mut reference = w.old.clone();
            for (position, snapshot) in others().enumerate() {
                let valid = snapshot.load(base, &mut w.raw, &mut w.new);
                for (lane, range) in Lane::ranges(&lanes) {
                    cell::positions(valid, lane.width, lane.step, &mut w.other[range.clone()]);
                    everywhere[range.clone()].iter_mut().zip(&w.other[range.clone()]).for_each(|(a, b)| *a &= b);
                    stable[range.clone()].iter_mut().zip(&w.other[range.clone()]).for_each(|(a, b)| *a &= b);
                    if position + 1 != before.len() {
                        keep(lane, &Test::Unchanged, &w.new, &reference, &mut stable[range]);
                    }
                }
                if position + 1 == before.len() {
                    reference.copy_from_slice(&w.new);
                }
            }
            let unstable = cell::count(&everywhere) - cell::count(&stable);
            for (lane, range) in Lane::ranges(&lanes) {
                keep(lane, &test, &reference, &w.old, &mut stable[range]);
            }
            w.bits = stable;
            w.new = reference;
            let found = cell::count(&w.bits);
            self.tick(control, found);
            let pieces = if found == 0 {
                None
            } else {
                Some((w.write(base, &lanes, Data::Old)?, w.write(base, &lanes, Data::New)?))
            };
            Ok(Some((unstable, pieces)))
        })?;
        let unstable = out.iter().map(|(n, _)| n).sum();
        let (old, new): (Vec<Piece>, Vec<Piece>) = out.into_iter().filter_map(|(_, pieces)| pieces).unzip();
        let set = |pieces| ResultSet::new(value_type, lanes.clone(), pieces, blobs.clone(), None);
        Ok(Comparison { before: set(old), after: set(new), unstable })
    }
}
