//! Random numbers with a fixed seed and memory made of pages, for tests against a reference.

use std::{collections::BTreeMap, sync::RwLock};
use stopar_core::Source;

pub const PAGE: u64 = 4096;

pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }

    pub fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

/// Memory by pages; missing pages cannot be read.
#[derive(Clone)]
pub struct Pages(pub BTreeMap<u64, Vec<u8>>);

impl Pages {
    pub fn byte(&self, addr: u64) -> Option<u8> {
        Some(self.0.get(&(addr / PAGE))?[(addr % PAGE) as usize])
    }

    pub fn bytes(&self, addr: u64, len: usize) -> Option<Vec<u8>> {
        (addr..addr + len as u64).map(|a| self.byte(a)).collect()
    }

    /// Up to eight bytes, the rest is zero.
    pub fn number(&self, addr: u64, len: usize) -> Option<[u8; 8]> {
        let mut out = [0; 8];
        let at = (addr % PAGE) as usize;
        if at + len <= PAGE as usize {
            out[..len].copy_from_slice(&self.0.get(&(addr / PAGE))?[at..at + len]);
        } else {
            out[..len].copy_from_slice(&self.bytes(addr, len)?);
        }
        Some(out)
    }

    pub fn put(&mut self, addr: u64, bytes: &[u8]) {
        for (addr, byte) in (addr..).zip(bytes) {
            if let Some(page) = self.0.get_mut(&(addr / PAGE)) {
                page[(addr % PAGE) as usize] = *byte;
            }
        }
    }
}

pub struct Fake(pub RwLock<Pages>);

impl Source for Fake {
    fn read(&self, addr: u64, buf: &mut [u8]) -> usize {
        let pages = self.0.read().unwrap();
        let mut done = 0;
        while done < buf.len() {
            let at = addr + done as u64;
            let Some(page) = pages.0.get(&(at / PAGE)) else { break };
            let part = &page[(at % PAGE) as usize..];
            let len = part.len().min(buf.len() - done);
            buf[done..done + len].copy_from_slice(&part[..len]);
            done += len;
        }
        done
    }
}
