//! Moving the start of a function elsewhere, so that a jump fits in its place and the function can still be called.

use crate::{
    Bits, decoder,
    encode::{self, Reach},
    link::relocate,
    near_target,
};
use iced_x86::{DecoderError, FlowControl, Mnemonic};

/// How far a function is searched for jumps back into its start.
const SEARCH: usize = 1024;

/// The start of a function as it works at another address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    /// Bytes of the function that it stands for, whole instructions.
    pub len: usize,
    /// The instructions for the new address, with a jump behind them to the rest of the function.
    pub code: Vec<u8>,
    /// Where each instruction was and where it is now.
    pub steps: Vec<(u64, u64)>,
}

/// Moves at least `room` bytes of the function at `addr` to `to`. `code` holds the function as far as it can be
/// read. Says why if that cannot be done safely.
pub fn move_start(code: &[u8], addr: u64, room: usize, bits: Bits, to: u64) -> Result<Moved, String> {
    let mut out = Moved { len: 0, code: Vec::new(), steps: Vec::new() };
    let mut decoder = decoder(code, addr, bits);
    let mut ended = false;
    while out.len < room {
        let instruction = decoder.decode();
        if ended || decoder.last_error() != DecoderError::None || instruction.is_invalid() {
            return Err("the function is too short".into());
        }
        let at = to.wrapping_add(out.code.len() as u64);
        out.steps.push((instruction.ip(), at));
        out.len += instruction.len();
        match instruction.flow_control() {
            FlowControl::Call | FlowControl::IndirectCall => {
                // The function that is called may look at where it returns to, as 32-bit code does to find out its own
                // address. So it returns to the original place, which is right only behind the replaced bytes.
                let target = near_target(&instruction).filter(|_| out.len >= room);
                let target = target.ok_or("the function starts with a call that cannot be moved")?;
                let back = instruction.next_ip();
                out.code.push(0x68);
                out.code.extend((back as u32).to_le_bytes());
                if bits == Bits::B64 {
                    out.code.extend([0xc7, 0x44, 0x24, 4]); // mov dword [rsp+4], the upper half
                    out.code.extend(((back >> 32) as u32).to_le_bytes());
                }
                jump(&mut out.code, target, to, bits)?;
                ended = true;
            }
            flow => {
                out.code.extend(relocate(&instruction, at, bits, &mut Reach::Near)?);
                ended |= matches!(flow, FlowControl::Return | FlowControl::UnconditionalBranch);
                ended |= matches!(flow, FlowControl::IndirectBranch | FlowControl::Interrupt);
            }
        }
    }
    let end = addr.wrapping_add(out.len as u64);
    if !ended {
        jump(&mut out.code, end, to, bits)?;
    }
    // Whether the function itself jumps back to one of the bytes that will not be there any more.
    let mut decoder = self::decoder(&code[..code.len().min(SEARCH)], addr, bits);
    while decoder.can_decode() {
        let instruction = decoder.decode();
        if near_target(&instruction).is_some_and(|t| t > addr && t < end) {
            return Err("the function jumps back to its start".into());
        }
    }
    Ok(out)
}

fn jump(code: &mut Vec<u8>, target: u64, to: u64, bits: Bits) -> Result<(), String> {
    let at = to.wrapping_add(code.len() as u64);
    code.extend(
        encode::branch(Mnemonic::Jmp, encode::Target { to: target, counter: None }, at, bits, Reach::Near, None)?.0,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disassemble;

    fn text(moved: &Moved, to: u64, bits: Bits) -> Vec<String> {
        let lines = disassemble(&moved.code, to, bits, 20);
        lines.iter().map(|l| l.text(|a| format!("{a:X}"))).collect()
    }

    #[test]
    fn instructions_keep_their_meaning() {
        // endbr64; mov rax,[rip+0x100]; ret
        let code = [&[0xf3, 0x0f, 0x1e, 0xfa, 0x48, 0x8b, 0x05, 0, 1, 0, 0, 0xc3][..], &[0xcc; 32]].concat();
        let moved = move_start(&code, 0x1_4000_0000, 5, Bits::B64, 0x1_3fff_0000).unwrap();
        assert_eq!(moved.len, 11);
        assert_eq!(text(&moved, 0x1_3fff_0000, Bits::B64)[1..], ["mov rax, [14000010B]", "jmp 14000000B"]);
        assert_eq!(moved.steps, [(0x1_4000_0000, 0x1_3fff_0000), (0x1_4000_0004, 0x1_3fff_0004)]);
        // test edi,edi; je +2, which gets longer; nop
        let code = [&[0x85, 0xff, 0x74, 0x10, 0x90][..], &[0x90; 32]].concat();
        let moved = move_start(&code, 0x1000, 5, Bits::B32, 0x9000).unwrap();
        assert_eq!(text(&moved, 0x9000, Bits::B32), ["test edi, edi", "je 1014", "nop", "jmp 1005"]);
    }

    #[test]
    fn a_call_returns_to_the_original_place() {
        // endbr32; call +0x100; add eax,1
        let code = [&[0xf3, 0x0f, 0x1e, 0xfb, 0xe8, 0, 1, 0, 0, 0x83, 0xc0, 1][..], &[0x90; 32]].concat();
        let moved = move_start(&code, 0x1000, 5, Bits::B32, 0x9000).unwrap();
        assert_eq!(moved.len, 9);
        assert_eq!(text(&moved, 0x9000, Bits::B32)[1..], ["push 1009", "jmp 1109"]);
        let long = move_start(&code, 0x1_4000_1000, 5, Bits::B64, 0x1_3fff_0000).unwrap();
        let bytes = &long.code[4..];
        assert_eq!(bytes[..13], [0x68, 9, 0x10, 0, 0x40, 0xc7, 0x44, 0x24, 4, 1, 0, 0, 0]);
        // A call in the middle would return into the jump.
        assert!(move_start(&code[4..], 0x1000, 8, Bits::B32, 0x9000).is_err());
    }

    #[test]
    fn unsafe_places_are_refused() {
        // ret, and then something else
        assert!(move_start(&[0xc3, 0x90, 0x90, 0x90, 0x90, 0x90], 0x1000, 5, Bits::B64, 0x2000).is_err());
        // nop; nop; nop; dec eax; jne back to the third nop
        let code = [&[0x90, 0x90, 0x90, 0xff, 0xc8, 0x75, 0xfb][..], &[0xc3; 8]].concat();
        assert!(move_start(&code, 0x1000, 5, Bits::B64, 0x2000).unwrap_err().contains("jumps back"));
        assert!(move_start(&[], 0x1000, 5, Bits::B64, 0x2000).is_err());
        assert!(move_start(&[0x0f, 0xff], 0x1000, 5, Bits::B64, 0x2000).is_err());
    }
}
