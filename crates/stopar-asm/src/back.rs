//! Where instructions before an address start. They have different lengths, so code can only be read
//! forwards for sure. Reading from different starts soon ends up at the same borders, though, so the ones
//! most starts agree on are taken.

use crate::{Bits, MAX_LEN, first};

/// Bytes before the first wanted instruction that let the starts agree.
pub(crate) const APPROACH: usize = 64;

/// How many starts lead over each offset of `code`, and the length of the instruction there.
pub(crate) struct Votes {
    lengths: Vec<u8>,
    votes: Vec<u32>,
}

impl Votes {
    /// `code` ends at `end`.
    pub fn count(code: &[u8], end: u64, bits: Bits) -> Self {
        let start = end.wrapping_sub(code.len() as u64);
        let length = |at: usize| {
            first(&code[at..], start.wrapping_add(at as u64), bits).map_or(0, |instruction| instruction.len() as u8)
        };
        let lengths: Vec<u8> = (0..code.len()).map(length).collect();
        let mut votes = vec![0; code.len() + MAX_LEN + 1];
        for at in 0..code.len() {
            votes[at] += 1;
            if lengths[at] > 0 {
                votes[at + usize::from(lengths[at])] += votes[at];
            }
        }
        Self { lengths, votes }
    }

    pub fn of(&self, at: usize) -> u32 {
        self.votes[at]
    }

    /// The most likely start of the instruction that ends at the offset.
    pub fn before(&self, end: usize) -> Option<usize> {
        let ends_here = |at: &usize| *at + usize::from(self.lengths[*at]) == end;
        // Among equal ones the longest, because the shorter one is it without a prefix.
        (end.saturating_sub(MAX_LEN)..end).rev().filter(ends_here).max_by_key(|at| self.votes[*at])
    }
}

/// Bytes to pass to [`starts_before`] for so many instructions.
pub fn needed(count: usize) -> usize {
    count * MAX_LEN + APPROACH
}

/// Addresses of the last `count` instructions of `code`, in ascending order. `code` and the last of them
/// end at `end`. A byte that fits no instruction counts as one of its own.
pub fn starts_before(code: &[u8], end: u64, bits: Bits, count: usize) -> Vec<u64> {
    let code = &code[code.len().saturating_sub(needed(count))..];
    let votes = Votes::count(code, end, bits);
    let mut out = Vec::new();
    let mut at = code.len();
    while at > 0 && out.len() < count {
        at = votes.before(at).unwrap_or(at - 1);
        out.push(end.wrapping_sub((code.len() - at) as u64));
    }
    out.reverse();
    out
}
