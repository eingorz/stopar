//! Where stopped threads will continue once they return from what they are in: addresses on their stacks.
//!
//! Anything that looks like such an address counts. A false alarm only means that a change waits or that memory
//! is not freed, while a missed one would crash the game.

use std::ops::Range;
use stopar_target::{Mapping, Memory};

/// Stacks are nearly always much shorter; the rest of a longer one is not searched.
const MAX_STACK: u64 = 8 << 20;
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

/// Whether some address on the stacks of the thread lies in one of the ranges.
pub fn leads_into(mem: &Memory, maps: &[Mapping], regs: &libc::user_regs_struct, ranges: &[Range<u64>]) -> bool {
    if ranges.iter().all(Range::is_empty) {
        return false;
    }
    let wide = ranges.iter().any(|r| r.end > LIMIT32);
    let hit = |value: u64| ranges.iter().any(|r| r.contains(&value));
    // Wine often maps something else right behind a stack.
    let known = [stack64(mem, regs.gs_base), stack32(mem, regs.fs_base)];
    let end = known.into_iter().flatten().find(|s| s.contains(&regs.rsp)).map(|s| s.end);
    let end = end.or_else(|| maps.iter().find(|m| m.contains(regs.rsp)).map(|m| m.end)).unwrap_or(regs.rsp);
    let own = read(mem, regs.rsp..end);
    // 32-bit addresses on the stack of 64-bit code are extended with zeros. Halves of others are not addresses.
    if any(&own, regs.cs != CODE32, hit) {
        return true;
    }
    if regs.cs == CODE32 {
        return false;
    }
    // In a system call of Wine, the thread is on another stack than the program.
    let teb64 = regs.gs_base;
    if let Some(stack) = stack64(mem, teb64).filter(|s| !s.contains(&regs.rsp)) {
        // Wine keeps the stack pointer of the program and pointers to its buffers, which lie above it.
        let live = words(&own).filter(|v| stack.contains(v)).min().unwrap_or(stack.start);
        if any(&read(mem, live..stack.end), true, hit) {
            return true;
        }
    }
    let teb32 = teb64.checked_add(0x2000).filter(|_| !wide);
    if let Some(stack) = teb32.and_then(|teb| stack32(mem, teb)).filter(|s| !s.contains(&regs.rsp)) {
        let saved = saved(mem, teb64, &stack);
        let live = saved.map_or(stack.start, |s| s.esp);
        return saved.is_some_and(|s| hit(s.eip.into())) || any(&read(mem, live..stack.end), false, hit);
    }
    false
}

/// The start of the range as far as it can be read.
fn read(mem: &Memory, range: Range<u64>) -> Vec<u8> {
    let start = range.start & !7;
    let mut bytes = vec![0; range.end.saturating_sub(start).min(MAX_STACK) as usize];
    let mut got = mem.read_partial(start, &mut bytes);
    if got == 0 {
        // The unused end of a stack in Wine cannot be read, only the pages above it.
        while got == 0 && !bytes.is_empty() {
            let skip = bytes.len().min(0x1000);
            bytes.drain(..skip);
            got = mem.read_partial(range.end - bytes.len() as u64, &mut bytes);
        }
    }
    bytes.truncate(got);
    bytes
}

fn words(bytes: &[u8]) -> impl Iterator<Item = u64> {
    bytes.as_chunks().0.iter().map(|b| u64::from_le_bytes(*b))
}

fn any(bytes: &[u8], wide: bool, hit: impl Fn(u64) -> bool) -> bool {
    if wide { words(bytes).any(hit) } else { bytes.as_chunks().0.iter().any(|b| hit(u32::from_le_bytes(*b).into())) }
}
