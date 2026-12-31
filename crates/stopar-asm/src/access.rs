//! Which instruction touched the watched memory.
//!
//! The processor stops *after* the access and tells only the address of the instruction that would run
//! next. The one before it has to be found: it must end there, touch memory, and with the registers of
//! that moment lead to the watched address. Where that leaves more than one, the borders of instructions
//! decide, and the result says that it is not certain.

use crate::{Bits, MAX_LEN, back::APPROACH, back::Votes, first};
use iced_x86::{CodeSize, FlowControl, Instruction, InstructionInfoFactory, OpAccess, OpKind, Register, UsedMemory};

/// Memory with code. Returns how many bytes could be read from the start.
pub trait Code {
    fn read(&self, addr: u64, buf: &mut [u8]) -> usize;
}

/// General registers and flags at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Registers {
    /// In the order of the processor: ax, cx, dx, bx, sp, bp, si, di, r8 to r15.
    pub general: [u64; 16],
    pub flags: u64,
}

const SP: usize = 4;
const DIRECTION: u64 = 1 << 10;

/// What is known about a hit.
#[derive(Debug, Clone, Copy)]
pub struct Moment<'a> {
    /// The instruction that would run next.
    pub next: u64,
    /// Registers after the access.
    pub registers: &'a Registers,
    /// The top of the stack after the access; may be empty.
    pub stack: &'a [u64],
    /// The watched bytes.
    pub addr: u64,
    pub len: u64,
    /// Only writes were watched.
    pub writes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sure {
    /// No other instruction fits.
    Yes,
    /// Others fit as well, this one is the most likely.
    Likely,
}

/// The register a memory operand starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base {
    /// Position in [`Registers::general`].
    pub register: usize,
    /// Its value when the memory was accessed.
    pub value: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Accessor {
    pub addr: u64,
    pub sure: Sure,
    pub reads: bool,
    pub writes: bool,
    /// `None` when the address does not come from a register alone, or the register is no longer known.
    pub base: Option<Base>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fit {
    No,
    /// The address cannot be computed, because the instruction has overwritten a register.
    Unknown,
    Yes,
}

struct Candidate {
    accessor: Accessor,
    fit: Fit,
}

/// A copy of blocks for vectors can be reported a few steps late.
const LATE: u64 = 64;

fn general(register: Register) -> Option<(usize, u64)> {
    let full = register.full_register();
    let index = (full as usize).checked_sub(Register::RAX as usize).filter(|i| *i < 16)?;
    let mask = match register.size() {
        8 => u64::MAX,
        4 => u32::MAX.into(),
        2 => u16::MAX.into(),
        _ => return None,
    };
    Some((index, mask))
}

/// Registers before the instruction ran. Those it has overwritten are unknown, except where the change is.
struct Before<'a> {
    after: &'a Registers,
    overwritten: u32,
    stack: u64,
}

impl Before<'_> {
    fn get(&self, register: Register) -> Option<u64> {
        match register {
            Register::ES | Register::CS | Register::SS | Register::DS => return Some(0),
            _ => {}
        }
        let (index, mask) = general(register)?;
        let value = match index {
            SP => self.after.general[SP].wrapping_sub(self.stack),
            i if self.overwritten >> i & 1 == 1 => return None,
            i => self.after.general[i],
        };
        Some(value & mask)
    }
}

fn is_string(instruction: &Instruction) -> bool {
    instruction.op_kinds().any(|k| {
        use OpKind::*;
        matches!(k, MemorySegSI | MemorySegESI | MemorySegRSI | MemoryESDI | MemoryESEDI | MemoryESRDI)
    })
}

fn repeats(instruction: &Instruction) -> bool {
    is_string(instruction) && (instruction.has_rep_prefix() || instruction.has_repne_prefix())
}

fn touches(access: OpAccess) -> (bool, bool) {
    use OpAccess::*;
    match access {
        Read | CondRead => (true, false),
        Write | CondWrite => (false, true),
        ReadWrite | ReadCondWrite => (true, true),
        _ => (false, false),
    }
}

fn overlaps(moment: &Moment, start: u64, len: u64) -> bool {
    // Distances, so that nothing overflows at the end of the address space.
    moment.addr.wrapping_sub(start) < len || start.wrapping_sub(moment.addr) < moment.len
}

/// Whether one step of a string instruction could have touched the watched bytes: its registers have
/// already moved behind them.
fn string_fits(memory: &UsedMemory, moment: &Moment, repeats: bool) -> Fit {
    let size = memory.memory_size().size().max(1) as u64;
    let Some((index, mask)) = general(memory.base()) else { return Fit::Unknown };
    let now = moment.registers.general[index] & mask;
    let reach = if repeats { LATE.max(size) } else { size };
    let start = if moment.registers.flags & DIRECTION == 0 { now.wrapping_sub(reach) } else { now.wrapping_add(size) };
    if overlaps(moment, start & mask, reach) { Fit::Yes } else { Fit::No }
}

/// The base register of an operand written as `[register + number]`.
fn base_of(instruction: &Instruction, before: &Before) -> Option<Base> {
    if !instruction.op_kinds().any(|k| k == OpKind::Memory) || instruction.memory_index() != Register::None {
        return None;
    }
    let register = instruction.memory_base();
    let (index, _) = general(register)?;
    Some(Base { register: index, value: before.get(register)? })
}

fn candidate(factory: &mut InstructionInfoFactory, instruction: &Instruction, moment: &Moment) -> Option<Candidate> {
    let info = factory.info(instruction);
    let mut overwritten = 0;
    for used in info.used_registers() {
        if touches(used.access()).1
            && let Some(index) =
                (used.register().full_register() as usize).checked_sub(Register::RAX as usize).filter(|i| *i < 16)
        {
            overwritten |= 1u32 << index;
        }
    }
    let before =
        Before { after: moment.registers, overwritten, stack: i64::from(instruction.stack_pointer_increment()) as u64 };
    let string = is_string(instruction);
    let mut found: Option<(Fit, bool, bool)> = None;
    for memory in info.used_memory() {
        let (reads, writes) = touches(memory.access());
        if !(writes || reads && !moment.writes) {
            continue;
        }
        let fit = if string {
            string_fits(memory, moment, repeats(instruction))
        } else {
            let get = |register: Register, _: usize, _: usize| before.get(register);
            match (memory.virtual_address(0, get), memory.memory_size().size() as u64) {
                (Some(start), size @ 1..) => {
                    // The formula of the processor wraps addresses around like this.
                    let start = if memory.address_size() == CodeSize::Code32 { start & 0xffff_ffff } else { start };
                    if overlaps(moment, start, size) { Fit::Yes } else { Fit::No }
                }
                _ => Fit::Unknown,
            }
        };
        let better = match (fit, found) {
            (Fit::No, _) => false,
            (_, None) => true,
            (Fit::Yes, Some((Fit::Unknown, ..))) => true,
            _ => false,
        };
        if better {
            found = Some((fit, reads, writes));
        }
    }
    let (fit, reads, writes) = found?;
    let accessor = Accessor {
        addr: instruction.ip(),
        sure: Sure::Yes,
        reads,
        writes,
        base: base_of(instruction, &before).filter(|_| fit == Fit::Yes),
    };
    Some(Candidate { accessor, fit })
}

/// Reads bytes that end at `end`, at most `want`, fewer where memory starts.
fn read_before(code: &dyn Code, end: u64, want: usize) -> Vec<u8> {
    const PAGE: u64 = 0x1000;
    let mut start = end.saturating_sub(want as u64);
    while start < end {
        let mut buf = vec![0; (end - start) as usize];
        if code.read(start, &mut buf) == buf.len() {
            return buf;
        }
        let Some(next) = (start + 1).checked_next_multiple_of(PAGE) else { break };
        start = next;
    }
    Vec::new()
}

fn read_at(code: &dyn Code, addr: u64) -> Vec<u8> {
    let mut buf = vec![0; MAX_LEN];
    let got = code.read(addr, &mut buf);
    buf.truncate(got);
    buf
}

/// Finds the instruction that touched the watched bytes, or `None` if none fits.
pub fn accessor(code: &dyn Code, moment: &Moment, bits: Bits) -> Option<Accessor> {
    let mut factory = InstructionInfoFactory::new();
    // The one that ends where the next one starts.
    let mut found = ending_at(&mut factory, code, moment.next, moment, bits, |_| true);

    // A repeated instruction that is not finished yet is also the next one.
    if let Some(instruction) = first(&read_at(code, moment.next), moment.next, bits)
        && repeats(&instruction)
        && let Some(c) = candidate(&mut factory, &instruction, moment)
        && c.fit == Fit::Yes
    {
        let other = found.as_ref().is_some_and(|f| f.fit == Fit::Yes);
        found = Some(c);
        if let (true, Some(f)) = (other, &mut found) {
            f.accessor.sure = Sure::Likely;
        }
    }

    // A call reads its target or writes the address to return to, and goes on elsewhere.
    if found.as_ref().is_none_or(|f| f.fit != Fit::Yes)
        && let Some(back) = moment.stack.first()
    {
        let calls = |i: &Instruction| match i.flow_control() {
            FlowControl::Call => i.near_branch_target() == moment.next,
            FlowControl::IndirectCall => true,
            _ => false,
        };
        if let Some(call) = ending_at(&mut factory, code, *back, moment, bits, calls)
            && call.fit == Fit::Yes
        {
            found = Some(call);
        }
    }
    found.map(|f| f.accessor)
}

fn ending_at(
    factory: &mut InstructionInfoFactory,
    code: &dyn Code,
    end: u64,
    moment: &Moment,
    bits: Bits,
    wanted: impl Fn(&Instruction) -> bool,
) -> Option<Candidate> {
    let bytes = read_before(code, end, MAX_LEN + APPROACH);
    let votes = Votes::count(&bytes, end, bits);
    let mut all = Vec::new();
    for len in 1..=MAX_LEN.min(bytes.len()) {
        let at = bytes.len() - len;
        let Some(instruction) = first(&bytes[at..], end.wrapping_sub(len as u64), bits) else { continue };
        if instruction.len() == len
            && wanted(&instruction)
            && let Some(c) = candidate(factory, &instruction, moment)
        {
            all.push((votes.of(at), c));
        }
    }
    // One whose address is right beats those where it is not known.
    if all.iter().any(|(_, c)| c.fit == Fit::Yes) {
        all.retain(|(_, c)| c.fit == Fit::Yes);
    }
    let likely = votes.before(bytes.len()).map(|at| end.wrapping_sub((bytes.len() - at) as u64));
    let best = all.iter().map(|(v, c)| (Some(c.accessor.addr) == likely, *v)).max()?;
    let second = all.iter().map(|(v, _)| *v).filter(|v| *v < best.1).max().unwrap_or(0);
    let others = all.len() > 1;
    let (_, mut chosen) =
        all.into_iter().find(|(v, c)| (Some(c.accessor.addr) == likely, *v) == best).expect("the best one is there");
    if !best.0 && chosen.fit == Fit::Unknown {
        // The instruction that really ends here touches no memory, so this would be a guess from its middle.
        return None;
    }
    // Reading from most starts leads over it, and hardly any over the others.
    let clear = best.0 && best.1 >= 4 * second.max(1);
    if !best.0 || others && !clear {
        chosen.accessor.sure = Sure::Likely;
    }
    Some(chosen)
}
