//! Memory below 4 GB in a 32-bit program under new Wine, allocated by Wine itself.
//!
//! Wine reserves all of the 4 GB and does not know about mappings that somebody else makes there; it would
//! overwrite them one day. So a thread of the program has to ask Wine. It gets there through a small piece of
//! code of ours, the gate, which saves all registers, calls `NtAllocateVirtualMemory`, restores them and jumps
//! back to where the thread was. The helper only sends the thread to the gate and does not have to be there when
//! it returns, so a crash of the helper at any moment leaves the program running.
//!
//! Only a thread in 32-bit code is sent there, never one inside Wine, where it could hold a lock. The gate itself
//! lies behind a module that is never unloaded, see `CodeSpace::wine_slack`.

use crate::{
    target::Target,
    tracer::{Result, fail, fault},
};
use std::{
    is_x86_feature_detected,
    time::{Duration, Instant},
};
use stopar_helper::protocol::FailKind;
use stopar_target::Memory;

/// How long to wait for a thread in 32-bit code. A running game has one nearly always.
const FIND_TIMEOUT: Duration = Duration::from_secs(3);
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// The program runs between two attempts.
const PAUSE: Duration = Duration::from_millis(4);

const DONE: u64 = 0x200;
const STATUS: u64 = 0x204;
const BASE: u64 = 0x208;
const SIZE: u64 = 0x20c;
/// State of the floating-point and vector registers, aligned to 64 bytes.
const STATE: u64 = 0x400;
const STATE_SIZE: usize = 0xc00;
/// x87, SSE, AVX and AVX-512; the last component ends at 2688 bytes.
const COMPONENTS: u32 = 0xe7;

/// Lets Wine allocate `size` bytes for code. `gate` is a page of ours below 4 GB and `function` the 32-bit
/// `NtAllocateVirtualMemory`.
pub fn allocate(target: &Target, gate: u64, function: u64, size: u64) -> Result<u64> {
    let mem = &target.mem;
    send_a_thread(target, gate, function, size)?;
    fault("wine-called");
    let deadline = Instant::now() + CALL_TIMEOUT;
    while mem.read_u32(gate + DONE)? == 0 {
        if Instant::now() > deadline {
            return fail(FailKind::Other, "the game did not finish an allocation in time");
        }
        std::thread::sleep(Duration::from_micros(200));
    }
    match mem.read_u32(gate + STATUS)? {
        0 => Ok(mem.read_u32(gate + BASE)?.into()),
        status => fail(FailKind::NoSpace, format!("Wine has no memory for the code (status {status:08X})")),
    }
}

fn send_a_thread(target: &Target, gate: u64, function: u64, size: u64) -> Result<()> {
    let mem = &target.mem;
    let page = gate..gate + 0x1000;
    let deadline = Instant::now() + FIND_TIMEOUT;
    loop {
        let stopped = target.stop()?;
        // The thread sent there before may still be on its way back.
        let busy = stopped.uses(mem, &[], std::slice::from_ref(&page));
        if !busy && let Some((tid, regs)) = stopped.in_wine32(mem) {
            write_gate(mem, gate, function, size, regs.rip)?;
            fault("wine-before-call");
            return stopped.send_to(tid, &regs, gate);
        }
        drop(stopped);
        if Instant::now() > deadline {
            return fail(
                FailKind::NoSpace,
                "no thread of the game runs its own code now, so Wine cannot be asked for memory",
            );
        }
        std::thread::sleep(PAUSE);
    }
}

fn write_gate(mem: &Memory, gate: u64, function: u64, size: u64, back: u64) -> Result<()> {
    let wide = is_x86_feature_detected!("xsave");
    let word = |value: u64| (value as u32).to_le_bytes();
    let mut code = vec![0x9c, 0x60, 0xfc]; // pushfd; pushad; cld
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
    code.extend([0x61, 0x9d]); // popad; popfd
    code.extend([0xc7, 0x05]); // mov dword [DONE], 1
    code.extend(word(gate + DONE));
    code.extend(1u32.to_le_bytes());
    code.push(0xe9); // jmp back
    let next = gate + code.len() as u64 + 4;
    code.extend(word(back.wrapping_sub(next)));
    debug_assert!(code.len() < DONE as usize);

    mem.write(gate + DONE, &[&[0; 8][..], &word(0), &word(size)].concat())?;
    mem.write(gate + STATE, &[0; STATE_SIZE])?;
    Ok(mem.write(gate, &code)?)
}
