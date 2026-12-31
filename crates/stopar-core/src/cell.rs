//! Memory is processed in cells: fixed windows aligned to their size. Results and snapshots taken
//! at different times therefore always line up, whatever happened to the memory map meanwhile.

use crate::{Region, Source, value::MAX_PATTERN};

pub(crate) const CELL: usize = 256 << 10;
/// Bytes read behind a cell for values that start in it and end in the next one.
pub(crate) const TAIL: usize = MAX_PATTERN;
pub(crate) const BUFFER: usize = CELL + TAIL;
/// Smallest unit of memory protection.
const PAGE: u64 = 4096;

/// Part of a cell, as offsets from its start.
pub(crate) type Span = (u32, u32);

/// Starts of all cells that touch the regions, which are sorted and do not overlap.
pub(crate) fn cells(regions: &[Region]) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    for region in regions.iter().filter(|r| r.start < r.end) {
        let first = region.start / CELL as u64;
        let last = (region.end - 1) / CELL as u64;
        let first = if out.last() == Some(&(first * CELL as u64)) { first + 1 } else { first };
        out.extend((first..=last).map(|i| i * CELL as u64));
    }
    out
}

/// Parts of the regions within the cell at `base` and `tail` bytes behind it.
pub(crate) fn wanted(regions: &[Region], base: u64, tail: usize) -> Vec<Span> {
    let end = base.saturating_add((CELL + tail) as u64);
    let first = regions.partition_point(|r| r.end <= base);
    let inside = regions[first..].iter().take_while(|r| r.start < end);
    inside.map(|r| ((r.start.max(base) - base) as u32, (r.end.min(end) - base) as u32)).collect()
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Amount {
    pub read: u64,
    pub failed: u64,
}

/// Reads `spans` to their offsets in `buf` and puts the readable parts in `valid`. Amounts count
/// only the cell itself; the tail belongs to the next one.
pub(crate) fn read(
    source: &impl Source,
    base: u64,
    spans: &[Span],
    buf: &mut [u8],
    valid: &mut Vec<Span>,
    mut failed: impl FnMut(u64, u64),
) -> Amount {
    valid.clear();
    let mut amount = Amount::default();
    let in_cell = |from: usize, to: usize| (to.min(CELL).saturating_sub(from)) as u64;
    for &(start, end) in spans {
        let (mut at, end) = (start as usize, end as usize);
        while at < end {
            let got = source.read(base + at as u64, &mut buf[at..end]);
            if got > 0 {
                amount.read += in_cell(at, at + got);
                match valid.last_mut() {
                    Some(last) if last.1 as usize == at => last.1 = (at + got) as u32,
                    _ => valid.push((at as u32, (at + got) as u32)),
                }
                at += got;
            }
            if at < end {
                let addr = base + at as u64;
                let next = (at + (PAGE - addr % PAGE) as usize).min(end);
                let lost = in_cell(at, next);
                if lost > 0 {
                    amount.failed += lost;
                    failed(addr, addr + lost);
                }
                at = next;
            }
        }
    }
    amount
}

/// Sets bits of all positions whose `width` bytes lie in one of the spans.
pub(crate) fn positions(spans: &[Span], width: usize, step: usize, bits: &mut [u64]) {
    bits.fill(0);
    for &(start, end) in spans {
        let Some(last_start) = (end as usize).checked_sub(width) else { continue };
        let first = (start as usize).div_ceil(step);
        let end = (last_start / step + 1).min(bits.len() * 64);
        set_range(bits, first, end);
    }
}

fn set_range(bits: &mut [u64], first: usize, end: usize) {
    if first >= end {
        return;
    }
    let (a, b) = (first / 64, (end - 1) / 64);
    let (head, tail) = (!0u64 << (first % 64), !0u64 >> (63 - (end - 1) % 64));
    if a == b {
        bits[a] |= head & tail;
    } else {
        bits[a] |= head;
        bits[a + 1..b].fill(!0);
        bits[b] |= tail;
    }
}

/// Bytes covered by candidates, one bit per byte of the buffer.
pub(crate) struct Cover(Vec<u64>);

impl Cover {
    pub fn new() -> Self {
        Self(vec![0; BUFFER / 64])
    }

    pub fn clear(&mut self) {
        self.0.fill(0);
    }

    pub fn add(&mut self, bits: &[u64], step: usize, width: usize) {
        for (index, &word) in bits.iter().enumerate() {
            let at = index * 64 * step;
            if word == !0 && step <= width {
                set_range(&mut self.0, at, at + 63 * step + width);
                continue;
            }
            let mut left = word;
            while left != 0 {
                let from = at + left.trailing_zeros() as usize * step;
                left &= left - 1;
                set_range(&mut self.0, from, from + width);
            }
        }
    }

    /// Covered runs. Gaps shorter than `gap` are included in the run around them.
    pub fn spans(&self, gap: usize, out: &mut Vec<Span>) {
        out.clear();
        let mut at = 0;
        while let Some(start) = self.next(at, true) {
            let end = self.next(start, false).unwrap_or(BUFFER);
            match out.last_mut() {
                Some(last) if start - (last.1 as usize) < gap => last.1 = end as u32,
                _ => out.push((start as u32, end as u32)),
            }
            at = end;
        }
    }

    /// First byte from `at` on that is (or is not) covered.
    fn next(&self, at: usize, covered: bool) -> Option<usize> {
        let word = |i: usize| if covered { self.0[i] } else { !self.0[i] };
        let mut index = at / 64;
        if index >= self.0.len() {
            return None;
        }
        let mut current = word(index) & (!0 << (at % 64));
        while current == 0 {
            index += 1;
            if index == self.0.len() {
                return None;
            }
            current = word(index);
        }
        Some(index * 64 + current.trailing_zeros() as usize)
    }
}

pub(crate) fn count(bits: &[u64]) -> u64 {
    bits.iter().map(|w| u64::from(w.count_ones())).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_cover_regions_once() {
        let c = CELL as u64;
        let r = |start, end| Region { start, end };
        assert_eq!(cells(&[r(5, 6), r(100, c + 1), r(3 * c, 4 * c), r(9 * c, 9 * c)]), [0, c, 3 * c]);
        assert_eq!(wanted(&[r(5, 6), r(100, c + 1), r(3 * c, 4 * c)], 0, 7), [(5, 6), (100, c as u32 + 1)]);
        assert_eq!(wanted(&[r(0, 9 * c)], c, 7), [(0, c as u32 + 7)]);
    }

    #[test]
    fn cover_joins_overlaps_and_short_gaps() {
        let mut cover = Cover::new();
        cover.clear();
        cover.add(&[1 | 1 << 1 | 1 << 20, !0], 1, 4);
        let mut spans = Vec::new();
        cover.spans(1, &mut spans);
        assert_eq!(spans, [(0, 5), (20, 24), (64, 131)]);
        cover.spans(16, &mut spans);
        assert_eq!(spans, [(0, 24), (64, 131)]);
        let last = CELL / 64 - 1;
        cover.clear();
        let mut bits = vec![0; CELL / 64];
        bits[last] = 1 << 63;
        cover.add(&bits, 1, TAIL + 1);
        cover.spans(1, &mut spans);
        assert_eq!(spans, [(CELL as u32 - 1, BUFFER as u32)]);
    }

    #[test]
    fn positions_need_the_whole_value() {
        let mut bits = vec![0; 1];
        positions(&[(1, 8), (12, 15), (200, 300)], 4, 4, &mut bits);
        assert_eq!(bits[0], 1 << 1 | (50..64).fold(0, |b, i| b | 1u64 << i));
        positions(&[(1, 8)], 4, 1, &mut bits);
        assert_eq!(bits[0], 0b11110);
    }
}
