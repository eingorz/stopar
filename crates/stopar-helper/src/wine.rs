//! Memory below 4 GB in a 32-bit program under new Wine, allocated by Wine itself.
//!
//! Wine reserves all of the 4 GB and does not know about mappings that somebody else makes there; it would
//! overwrite them one day. So a thread of the program has to ask Wine. It gets there through a small piece of
//! code of ours, the gate, which saves all registers, calls `NtAllocateVirtualMemory`, restores them and jumps
//! back to where the thread was. The helper only sends the thread to the gate and does not have to be there when
//! it returns, so a crash of the helper at any moment leaves the program running.
//!
//! Only a thread in 32-bit code is sent there, never one inside Wine, where it could hold a lock. If all of them
//! wait in Wine, as in a game that is in the background, the address where each will go on in 32-bit code is
//! replaced by the gate, and the first one to wake up does the work. The gate itself lies behind a module that is
//! never unloaded, see `CodeSpace::wine_slack`.

use crate::{
    stacks,
    target::Target,
    tracer::{Result, fail, fault},
};
use std::{
    is_x86_feature_detected,
    time::{Duration, Instant},
};
use stopar_helper::protocol::FailKind;
use stopar_target::Memory;

/// How long to wait for a thread in 32-bit code. One of a running game wakes up many times a second.
const TIMEOUT: Duration = Duration::from_secs(3);
/// While an earlier thread is still in the gate, the program runs between two attempts.
const PAUSE: Duration = Duration::from_millis(4);

const DONE: u64 = 0x200;
const STATUS: u64 = 0x204;
const BASE: u64 = 0x208;
const SIZE: u64 = 0x20c;
/// Set by the first thread, the others only pass through.
const TAKEN: u64 = 0x210;
/// Says that the page is a gate, so that another helper can use it later.
const MARK: (u64, [u8; 16]) = (0x300, *b"stopar gate v1\0\0");
/// State of the floating-point and vector registers, aligned to 64 bytes.
const STATE: u64 = 0x400;
const STATE_SIZE: usize = 0xa80;
/// x87, SSE, AVX and AVX-512; the last component ends at 2688 bytes.
const COMPONENTS: u32 = 0xe7;
/// For each thread a push of the address where it goes on, and a jump to the start.
const ENTRIES: u64 = 0xe80;
const ENTRY: u64 = 10;
const MAX_ENTRIES: usize = 38;

/// Whether an earlier helper made this page. Everything in it is written again before use.
pub fn is_gate(mem: &Memory, page: u64) -> bool {
    mem.read_array(page + MARK.0).is_ok_and(|mark: [u8; 16]| mark == MARK.1)
}

/// Lets Wine allocate `size` bytes for code. `gate` is a page of ours below 4 GB and `function` the 32-bit
/// `NtAllocateVirtualMemory`.
pub fn allocate(target: &Target, gate: u64, function: u64, size: u64) -> Result<u64> {
    let mem = &target.mem;
    let waiting = send_threads(target, gate, function, size)?;
    fault("wine-called");
    let deadline = Instant::now() + TIMEOUT;
    while mem.read_u32(gate + DONE)? == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_micros(200));
    }
    if !waiting.is_empty() {
        // Those that have not woken up yet. Should this not happen, they would only pass through the gate.
        let stopped = target.stop()?;
        for (at, entry, back) in waiting {
            if mem.read_u32(at).is_ok_and(|eip| eip == entry) {
                mem.write(at, &back.to_le_bytes())?;
            }
        }
        drop(stopped);
    }
    if mem.read_u32(gate + DONE)? == 0 {
        return fail(
            FailKind::NoSpace,
            "the game does not run its own code now, so Wine cannot be asked for memory; let the game run",
        );
    }
    match mem.read_u32(gate + STATUS)? {
        0 => Ok(mem.read_u32(gate + BASE)?.into()),
        status => fail(FailKind::NoSpace, format!("Wine has no memory for the code (status {status:08X})")),
    }
}

/// An address where a thread goes on that was replaced: where it is stored, the new one and the old one.
type Waiting = (u64, u32, u32);

/// Threads that wait in Wine may still be set to go on in the gate, if an earlier helper has crashed before it put
/// their addresses back. Each entry of the gate holds the right one.
fn take_back(mem: &Memory, gate: u64, threads: &[(i32, libc::user_regs_struct)]) -> Result<()> {
    for saved in threads.iter().filter_map(|(_, regs)| stacks::waits_in_wine32(mem, regs)) {
        if let Some(back) = goes_back_to(mem, gate, saved.eip.into()) {
            mem.write(saved.eip_at, &back.to_le_bytes())?;
        }
    }
    Ok(())
}

/// Where an entry of the gate leads in the end. `None` if this is no entry.
fn goes_back_to(mem: &Memory, gate: u64, entry: u64) -> Option<u32> {
    let offset = entry.checked_sub(gate + ENTRIES)?;
    if !offset.is_multiple_of(ENTRY) || offset / ENTRY >= MAX_ENTRIES as u64 {
        return None;
    }
    // push back; jmp gate
    let code: [u8; ENTRY as usize] = mem.read_array(entry).ok()?;
    (code[0] == 0x68 && code[5] == 0xe9).then(|| u32::from_le_bytes([code[1], code[2], code[3], code[4]]))
}

fn send_threads(target: &Target, gate: u64, function: u64, size: u64) -> Result<Vec<Waiting>> {
    let mem = &target.mem;
    let page = gate..gate + 0x1000;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let stopped = target.stop()?;
        take_back(mem, gate, &stopped.registers())?;
        // A thread sent there before may still be on its way back.
        if stopped.uses(mem, &[], std::slice::from_ref(&page)) {
            drop(stopped);
            if Instant::now() > deadline {
                return fail(FailKind::NoSpace, "an earlier request for memory has not finished yet");
            }
            std::thread::sleep(PAUSE);
            continue;
        }
        let threads = stopped.registers();
        let running = threads.iter().find(|(_, regs)| stacks::in_wine32(mem, regs));
        if let Some((tid, regs)) = running {
            write_gate(mem, gate, function, size, &[regs.rip as u32])?;
            fault("wine-before-call");
            stopped.send_to(*tid, regs, gate + ENTRIES)?;
            return Ok(Vec::new());
        }
        let mut waiting: Vec<_> = threads.iter().filter_map(|(_, r)| stacks::waits_in_wine32(mem, r)).collect();
        waiting.truncate(MAX_ENTRIES);
        let back: Vec<u32> = waiting.iter().map(|w| w.eip).collect();
        write_gate(mem, gate, function, size, &back)?;
        fault("wine-before-call");
        let mut out = Vec::new();
        for (i, saved) in waiting.iter().enumerate() {
            let entry = (gate + ENTRIES + i as u64 * ENTRY) as u32;
            mem.write(saved.eip_at, &entry.to_le_bytes())?;
            out.push((saved.eip_at, entry, saved.eip));
        }
        return Ok(out);
    }
}

fn write_gate(mem: &Memory, gate: u64, function: u64, size: u64, back: &[u32]) -> Result<()> {
    let wide = is_x86_feature_detected!("xsave");
    let word = |value: u64| (value as u32).to_le_bytes();
    let mut code = vec![0x9c, 0x60, 0xfc]; // pushfd; pushad; cld
    code.extend([0xb8, 1, 0, 0, 0, 0x87, 0x05]); // mov eax, 1; xchg [TAKEN], eax
    code.extend(word(gate + TAKEN));
    code.extend([0x85, 0xc0, 0x75, 0]); // test eax, eax; jnz to the end
    let skip = code.len();
    // mov eax, COMPONENTS; xor edx, edx; xsave [STATE], or without it: fxsave [STATE]
    let state = |code: &mut Vec<u8>, wide_op: u8, old_op: u8| {
        if wide {
            code.push(0xb8);
            code.extend(COMPONENTS.to_le_bytes());
            code.extend([0x31, 0xd2]);
        }
        code.extend([0x0f, 0xae, if wide { wide_op } else { old_op }]);
        code.extend(word(gate + STATE));
    };
    state(&mut code, 0x25, 0x05);
    code.extend([0x6a, 0x40]); // PAGE_EXECUTE_READWRITE
    code.push(0x68); // MEM_COMMIT | MEM_RESERVE | MEM_TOP_DOWN: high addresses are not mistaken for small numbers
    code.extend(0x10_3000u32.to_le_bytes());
    code.push(0x68);
    code.extend(word(gate + SIZE));
    code.extend([0x6a, 0x00]);
    code.push(0x68);
    code.extend(word(gate + BASE));
    code.extend([0x6a, 0xff]); // the current process
    code.push(0xb8);
    code.extend(word(function));
    code.extend([0xff, 0xd0]); // call eax
    code.push(0xa3); // mov [STATUS], eax
    code.extend(word(gate + STATUS));
    state(&mut code, 0x2d, 0x0d);
    code.extend([0xc7, 0x05]); // mov dword [DONE], 1
    code.extend(word(gate + DONE));
    code.extend(1u32.to_le_bytes());
    code[skip - 1] = (code.len() - skip) as u8;
    code.extend([0x61, 0x9d, 0xc3]); // popad; popfd; ret
    debug_assert!(code.len() < DONE as usize);
    for (i, back) in back.iter().enumerate() {
        let at = gate + ENTRIES + i as u64 * ENTRY;
        let entry = [&[0x68][..], &back.to_le_bytes(), &[0xe9], &word(gate.wrapping_sub(at + ENTRY))].concat();
        mem.write(at, &entry)?;
    }

    mem.write(gate + DONE, &[&[0; 8][..], &word(0), &word(size), &word(0)].concat())?;
    mem.write(gate + STATE, &[0; STATE_SIZE])?;
    mem.write(gate + MARK.0, &MARK.1)?;
    Ok(mem.write(gate, &code)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_of_the_gate_know_the_way_back() {
        // Entries are written for a gate below 4 GB; only their distance matters here.
        let page = vec![0u8; 0x3000];
        let gate = (page.as_ptr() as u64).next_multiple_of(0x1000);
        let mem = Memory::open(std::process::id() as i32).unwrap();
        write_gate(&mem, gate, 0x7bc0_1000, 0x10_0000, &[0x40_1234, 0x40_5678]).unwrap();
        let entry = |i: u64| gate + ENTRIES + i * ENTRY;
        assert_eq!(goes_back_to(&mem, gate, entry(0)), Some(0x40_1234));
        assert_eq!(goes_back_to(&mem, gate, entry(1)), Some(0x40_5678));
        for other in [entry(2), entry(0) + 1, gate, gate - 0x10, entry(MAX_ENTRIES as u64), 0, u64::MAX] {
            assert_eq!(goes_back_to(&mem, gate, other), None, "{other:x}");
        }
        std::hint::black_box(&page);
    }
}
