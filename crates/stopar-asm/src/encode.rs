//! From an instruction with known operands to its bytes.
//!
//! `iced-x86` knows every form of every instruction. Those that fit the operands are encoded and the shortest one
//! wins, so there is no list of supported instructions here. EVEX forms (AVX-512) are left out.

use crate::Bits;
use iced_x86::{
    Code, DecoderOptions, Encoder, EncodingKind, Instruction, Mnemonic, OpCodeOperandKind, OpKind, Register,
};
use std::{collections::HashMap, sync::LazyLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    /// Size in bytes, if it was written.
    pub size: Option<usize>,
    pub segment: Register,
    pub base: Register,
    pub index: Register,
    pub scale: u32,
    pub offset: u64,
    /// The offset comes from a name, so its size in the instruction must not depend on its value.
    pub named: bool,
    /// Without registers, the address itself is in the instruction instead of the distance to it.
    pub direct: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operand {
    Register(Register),
    Memory(Memory),
    Value {
        value: u64,
        /// See [`Memory::named`].
        named: bool,
    },
}

/// Repeats and locks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefix {
    Lock,
    Rep,
    Repne,
}

/// How far a jump may reach. Longer forms take more bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    Short,
    Near,
    /// Through an address stored behind the instruction, only in 64-bit code.
    Far,
}

static CODES: LazyLock<HashMap<Mnemonic, Vec<Code>>> = LazyLock::new(|| {
    let mut codes: HashMap<Mnemonic, Vec<Code>> = HashMap::new();
    for code in Code::values() {
        let info = code.op_code();
        // Some forms exist only on processors for which the decoder has to be told.
        let common = info.is_instruction() && info.decoder_option() == DecoderOptions::NONE;
        if common && matches!(info.encoding(), EncodingKind::Legacy | EncodingKind::VEX) {
            codes.entry(code.mnemonic()).or_default().push(code);
        }
    }
    codes
});

static MNEMONICS: LazyLock<HashMap<String, Mnemonic>> = LazyLock::new(|| {
    let mut names: HashMap<String, Mnemonic> =
        CODES.keys().map(|m| (format!("{m:?}").to_ascii_lowercase(), *m)).collect();
    // Other names of the same conditions.
    let conditions = [
        ("z", "e"),
        ("nz", "ne"),
        ("c", "b"),
        ("nae", "b"),
        ("nc", "ae"),
        ("nb", "ae"),
        ("na", "be"),
        ("nbe", "a"),
        ("nge", "l"),
        ("nl", "ge"),
        ("ng", "le"),
        ("nle", "g"),
        ("pe", "p"),
        ("po", "np"),
    ];
    for family in ["j", "set", "cmov"] {
        for (other, name) in conditions {
            if let Some(m) = names.get(&format!("{family}{name}")).copied() {
                names.insert(format!("{family}{other}"), m);
            }
        }
    }
    for (other, name) in [
        ("sal", "shl"),
        ("retn", "ret"),
        ("fwait", "wait"),
        ("movabs", "mov"),
        ("xlat", "xlatb"),
        ("loopz", "loope"),
        ("loopnz", "loopne"),
        ("icebp", "int1"),
    ] {
        if let Some(m) = names.get(name).copied() {
            names.insert(other.into(), m);
        }
    }
    names
});

pub fn mnemonic(name: &str) -> Option<Mnemonic> {
    MNEMONICS.get(name).copied()
}

pub fn register(name: &str) -> Option<Register> {
    static REGISTERS: LazyLock<HashMap<String, Register>> = LazyLock::new(|| {
        let mut names: HashMap<String, Register> = Register::values()
            .filter(|r| *r != Register::None && !r.is_ip())
            .map(|r| (format!("{r:?}").to_ascii_lowercase(), r))
            .collect();
        names.insert("st".into(), Register::ST0);
        for i in 8..16 {
            // Two spellings of the low byte.
            if let Some(r) = names.get(&format!("r{i}l")).copied() {
                names.insert(format!("r{i}b"), r);
            }
        }
        names
    });
    REGISTERS.get(name).copied()
}

fn is_branch(mnemonic: Mnemonic) -> bool {
    let near = |code: &Code| {
        let kinds = code.op_code().op_kinds();
        use OpCodeOperandKind::{br32_1, br32_4, br64_1, br64_4, xbegin_4};
        matches!(kinds.first(), Some(br32_1 | br32_4 | br64_1 | br64_4 | xbegin_4))
    };
    CODES.get(&mnemonic).is_some_and(|codes| codes.iter().any(near))
}

/// Where a jump leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub to: u64,
    /// Size in bits of the register in which `loop` counts, if it is not the usual one.
    pub counter: Option<u32>,
}

fn is_loop(mnemonic: Mnemonic) -> bool {
    matches!(mnemonic, Mnemonic::Loop | Mnemonic::Loope | Mnemonic::Loopne)
}

/// The place to jump to, if the operands are one.
pub fn jumps_to(mnemonic: Mnemonic, operands: &[Operand]) -> Option<Target> {
    match operands {
        [Operand::Value { value, .. }] if is_branch(mnemonic) => Some(Target { to: *value, counter: None }),
        [Operand::Value { value, .. }, Operand::Register(r)] if is_loop(mnemonic) => {
            let counter = match r {
                Register::CX => 16,
                Register::ECX => 32,
                Register::RCX => 64,
                _ => return None,
            };
            Some(Target { to: *value, counter: Some(counter) })
        }
        _ => None,
    }
}

/// The place to which a decoded instruction jumps.
pub fn target(instruction: &Instruction) -> Option<Target> {
    let to = crate::near_target(instruction)?;
    let counter = is_loop(instruction.mnemonic()).then(|| instruction.op_code().address_size());
    Some(Target { to, counter })
}

/// Bytes of a jump or call with at least the given reach, and the reach that was needed.
pub fn branch(
    mnemonic: Mnemonic,
    Target { to, counter }: Target,
    at: u64,
    bits: Bits,
    reach: Reach,
    prefix: Option<Prefix>,
) -> Result<(Vec<u8>, Reach), String> {
    let long = bits == Bits::B64;
    if !long && to > u64::from(u32::MAX) {
        return Err(format!("{to:X} is not an address in a 32-bit program"));
    }
    let counter = counter.unwrap_or(bits.number());
    let find = |kinds: &[OpCodeOperandKind]| {
        let codes = CODES.get(&mnemonic).into_iter().flatten().copied();
        codes.filter(|c| c.op_code().is_available_in_mode(bits.number())).find(|c| {
            let counts = !is_loop(mnemonic) || c.op_code().address_size() == counter;
            counts && c.op_code().op_kinds().first().is_some_and(|k| kinds.contains(k))
        })
    };
    use OpCodeOperandKind::{br32_1, br32_4, br64_1, br64_4, xbegin_4};
    let short = find(if long { &[br64_1] } else { &[br32_1] });
    let near = find(if long { &[br64_4, xbegin_4] } else { &[br32_4, xbegin_4] });
    if short.is_none() && near.is_none() {
        available(mnemonic, bits)?;
        return Err(wrong_operands(mnemonic));
    }
    let make = |code: Code| {
        let instruction = if mnemonic == Mnemonic::Xbegin {
            Instruction::with_xbegin(bits.number(), to)
        } else {
            Instruction::with_branch(code, to)
        };
        let mut instruction = instruction.ok()?;
        set_prefix(&mut instruction, prefix);
        encode(&instruction, at, bits)
    };
    if reach == Reach::Short
        && let Some(bytes) = short.and_then(make)
    {
        return Ok((bytes, Reach::Short));
    }
    if reach <= Reach::Near
        && let Some(bytes) = near.and_then(make)
    {
        return Ok((bytes, Reach::Near));
    }
    let too_far = || format!("{to:X} is too far for this jump");
    if !long || near.is_none() {
        return Err(too_far());
    }
    let mut bytes = Vec::new();
    match mnemonic {
        Mnemonic::Jmp => bytes.extend([0xff, 0x25, 0, 0, 0, 0]),
        // call [rip+2]; jmp over the address
        Mnemonic::Call => bytes.extend([0xff, 0x15, 2, 0, 0, 0, 0xeb, 8]),
        _ => {
            // The opposite condition jumps over an absolute jump.
            let condition = near.and_then(make_near_condition).ok_or_else(too_far)?;
            bytes.extend([0x70 | condition ^ 1, 14, 0xff, 0x25, 0, 0, 0, 0]);
        }
    }
    bytes.extend(to.to_le_bytes());
    Ok((bytes, Reach::Far))
}

/// The number of the condition in `0F 8x`.
fn make_near_condition(code: Code) -> Option<u8> {
    let op = code.op_code().op_code();
    (op & 0xf0 == 0x80).then_some(op as u8 & 0xf)
}

fn set_prefix(instruction: &mut Instruction, prefix: Option<Prefix>) {
    match prefix {
        Some(Prefix::Lock) => instruction.set_has_lock_prefix(true),
        Some(Prefix::Rep) => instruction.set_has_rep_prefix(true),
        Some(Prefix::Repne) => instruction.set_has_repne_prefix(true),
        None => {}
    }
}

pub fn encode(instruction: &Instruction, at: u64, bits: Bits) -> Option<Vec<u8>> {
    let mut encoder = Encoder::new(bits.number());
    encoder.encode(instruction, at).ok()?;
    Some(encoder.take_buffer())
}

/// Bytes of an instruction at the address `at`. Jumps to a place go through [`branch`].
pub fn instruction(
    mnemonic: Mnemonic,
    operands: &[Operand],
    at: u64,
    bits: Bits,
    prefix: Option<Prefix>,
) -> Result<Vec<u8>, String> {
    let codes = available(mnemonic, bits)?;
    let name = name_of(mnemonic);
    let mut orders = vec![operands.to_vec()];
    orders.extend(other_operands(mnemonic, &name, operands));
    for direct in [false, true] {
        for order in &mut orders {
            for operand in order.iter_mut() {
                if let Operand::Memory(m) = operand {
                    m.direct = direct;
                }
            }
            if let Some(bytes) = try_operands(&codes, order, at, bits, prefix)? {
                return Ok(bytes);
            }
        }
    }
    let fits = orders.iter().any(|o| codes.iter().any(|c| fill(*c, o, bits).is_some()));
    Err(if fits {
        format!("the instruction {name} cannot reach that address from here")
    } else {
        wrong_operands(mnemonic)
    })
}

fn name_of(mnemonic: Mnemonic) -> String {
    format!("{mnemonic:?}").to_ascii_lowercase()
}

/// Forms of the instruction that exist in such code, at least one.
fn available(mnemonic: Mnemonic, bits: Bits) -> Result<Vec<Code>, String> {
    let codes = CODES.get(&mnemonic).ok_or("unknown instruction")?;
    let codes: Vec<Code> = codes.iter().copied().filter(|c| c.op_code().is_available_in_mode(bits.number())).collect();
    if codes.is_empty() {
        return Err(format!("there is no {} in {}-bit code", name_of(mnemonic), bits.number()));
    }
    Ok(codes)
}

fn wrong_operands(mnemonic: Mnemonic) -> String {
    format!("the instruction {} cannot have these operands", name_of(mnemonic))
}

/// The same operands as `iced-x86` lists them.
fn other_operands(mnemonic: Mnemonic, name: &str, operands: &[Operand]) -> Vec<Vec<Operand>> {
    let st = |r| Operand::Register(r);
    match operands {
        [a, value @ Operand::Value { .. }] if mnemonic == Mnemonic::Imul => vec![vec![*a, *a, *value]],
        [a, b] if matches!(mnemonic, Mnemonic::Test | Mnemonic::Xchg) => vec![vec![*b, *a]],
        // `fadd` alone would take a number off the stack, which only `faddp` says.
        [] if name.starts_with('f') && (name.ends_with('p') || name.contains("com") || name == "fxch") => {
            vec![vec![st(Register::ST1), st(Register::ST0)], vec![st(Register::ST0), st(Register::ST1)]]
        }
        [Operand::Register(r)] if r.is_st() => {
            vec![vec![st(Register::ST0), st(*r)], vec![st(*r), st(Register::ST0)]]
        }
        _ => Vec::new(),
    }
}

struct Candidate {
    bytes: Vec<u8>,
    /// Size of the memory operand.
    memory: usize,
    /// The first operand is a register given by the register field, as compilers write it.
    usual: bool,
}

fn try_operands(
    codes: &[Code],
    operands: &[Operand],
    at: u64,
    bits: Bits,
    prefix: Option<Prefix>,
) -> Result<Option<Vec<u8>>, String> {
    let mut found: Vec<Candidate> = Vec::new();
    let sized_16 = operands.iter().any(|o| match o {
        Operand::Register(r) => r.is_gpr16(),
        Operand::Memory(m) => m.size == Some(2),
        Operand::Value { .. } => false,
    });
    let mut only_16 = Vec::new();
    let mut lockable = false;
    for &code in codes {
        let info = code.op_code();
        let Some(mut instruction) = fill(code, operands, bits) else { continue };
        if prefix == Some(Prefix::Lock) && !info.can_use_lock_prefix() {
            continue;
        }
        lockable = true;
        set_prefix(&mut instruction, prefix);
        let Some(bytes) = encode(&instruction, at, bits) else { continue };
        use OpCodeOperandKind::{r8_reg, r16_reg, r32_reg, r64_reg};
        let candidate = Candidate {
            bytes,
            memory: info.memory_size().size(),
            usual: matches!(info.op_kinds().first(), Some(r8_reg | r16_reg | r32_reg | r64_reg)),
        };
        // `push 1234` could also push two bytes. Nobody means that without saying it.
        if info.operand_size() == 16 && !sized_16 { only_16.push(candidate) } else { found.push(candidate) }
    }
    if found.is_empty() {
        found = only_16;
    }
    if found.is_empty() {
        let fits = codes.iter().any(|c| fill(*c, operands, bits).is_some());
        return if fits && !lockable { Err("this instruction cannot have the prefix lock".into()) } else { Ok(None) };
    }
    let memory = operands.iter().find_map(|o| if let Operand::Memory(m) = o { Some(m) } else { None });
    if memory.is_some_and(|m| m.size.is_none()) {
        let mut sizes: Vec<usize> = found.iter().map(|c| c.memory).filter(|s| *s != 0).collect();
        sizes.sort_unstable();
        sizes.dedup();
        if sizes.len() > 1 {
            let pointer = bits.pointer() as usize;
            let alone = operands.len() == 1;
            let stack = matches!(codes[0].mnemonic(), Mnemonic::Push | Mnemonic::Pop | Mnemonic::Call | Mnemonic::Jmp);
            let extends = matches!(codes[0].mnemonic(), Mnemonic::Movzx | Mnemonic::Movsx);
            let size = if alone && stack { pointer } else { 4 };
            if extends || !sizes.contains(&size) {
                return Err("write the size of the value, for example byte ptr".into());
            }
            found.retain(|c| c.memory == size || c.memory == 0);
        }
    }
    Ok(found.into_iter().min_by_key(|c| (c.bytes.len(), !c.usual)).map(|c| c.bytes))
}

/// The instruction in the given form, if the operands fit it.
fn fill(code: Code, operands: &[Operand], bits: Bits) -> Option<Instruction> {
    let info = code.op_code();
    let kinds = info.op_kinds();
    let mut out = Instruction::default();
    out.set_code(code);
    let implied = |k: &OpCodeOperandKind| {
        use OpCodeOperandKind::{es_rDI, seg_rBX_al, seg_rDI, seg_rSI};
        matches!(k, es_rDI | seg_rSI | seg_rDI | seg_rBX_al)
    };
    if operands.is_empty() && !kinds.is_empty() {
        return string_operands(kinds, bits).map(|ops| {
            for (i, (kind, register)) in ops.into_iter().enumerate() {
                out.set_op_kind(i as u32, kind);
                if kind == OpKind::Register {
                    out.set_op_register(i as u32, register);
                }
            }
            if kinds.contains(&OpCodeOperandKind::seg_rBX_al) {
                out.set_memory_base(if bits == Bits::B64 { Register::RBX } else { Register::EBX });
                out.set_memory_index(Register::AL);
            }
            out
        });
    }
    if kinds.len() != operands.len() || kinds.iter().any(implied) {
        return None;
    }
    let whole = matches!((code, operands.first()), (Code::Mov_rm64_imm32, Some(Operand::Register(_))));
    let mut immediate = false;
    for (i, (kind, operand)) in kinds.iter().zip(operands).enumerate() {
        let i = i as u32;
        match operand {
            Operand::Register(r) => {
                if !takes_register(*kind, *r) {
                    return None;
                }
                out.set_op_kind(i, OpKind::Register);
                out.set_op_register(i, *r);
            }
            Operand::Memory(m) => set_memory(&mut out, i, *kind, m, info.memory_size().size(), bits)?,
            Operand::Value { value, named } => {
                set_value(&mut out, i, *kind, *value, *named, whole, immediate)?;
                immediate = true;
            }
        }
    }
    Some(out)
}

/// Operands of `movsb` and similar instructions, which are written without them.
fn string_operands(kinds: &[OpCodeOperandKind], bits: Bits) -> Option<Vec<(OpKind, Register)>> {
    let long = bits == Bits::B64;
    let pick = |a, b| Some((if long { a } else { b }, Register::None));
    let one = |kind: &OpCodeOperandKind| match kind {
        OpCodeOperandKind::es_rDI => pick(OpKind::MemoryESRDI, OpKind::MemoryESEDI),
        OpCodeOperandKind::seg_rSI => pick(OpKind::MemorySegRSI, OpKind::MemorySegESI),
        OpCodeOperandKind::seg_rDI => pick(OpKind::MemorySegRDI, OpKind::MemorySegEDI),
        OpCodeOperandKind::seg_rBX_al => pick(OpKind::Memory, OpKind::Memory),
        OpCodeOperandKind::al => Some((OpKind::Register, Register::AL)),
        OpCodeOperandKind::ax => Some((OpKind::Register, Register::AX)),
        OpCodeOperandKind::eax => Some((OpKind::Register, Register::EAX)),
        OpCodeOperandKind::rax => Some((OpKind::Register, Register::RAX)),
        OpCodeOperandKind::dx => Some((OpKind::Register, Register::DX)),
        _ => None,
    };
    let operands: Option<Vec<_>> = kinds.iter().map(one).collect();
    // Something has to be implied, or `mov` without operands would be an instruction.
    operands.filter(|o| o.iter().any(|(kind, _)| *kind != OpKind::Register))
}

fn takes_register(kind: OpCodeOperandKind, r: Register) -> bool {
    use OpCodeOperandKind as K;
    let number = r.number();
    match kind {
        K::r8_or_mem | K::r8_reg | K::r8_opcode => r.is_gpr8(),
        K::r16_or_mem | K::r16_reg | K::r16_reg_mem | K::r16_rm | K::r16_opcode => r.is_gpr16(),
        K::r32_or_mem | K::r32_or_mem_mpx | K::r32_reg | K::r32_reg_mem | K::r32_rm | K::r32_opcode | K::r32_vvvv => {
            r.is_gpr32()
        }
        K::r64_or_mem | K::r64_or_mem_mpx | K::r64_reg | K::r64_reg_mem | K::r64_rm | K::r64_opcode | K::r64_vvvv => {
            r.is_gpr64()
        }
        K::mm_or_mem | K::mm_reg | K::mm_rm => r.is_mm(),
        K::xmm_or_mem | K::xmm_reg | K::xmm_rm | K::xmm_vvvv | K::xmm_is4 | K::xmm_is5 => r.is_xmm() && number < 16,
        K::ymm_or_mem | K::ymm_reg | K::ymm_rm | K::ymm_vvvv | K::ymm_is4 | K::ymm_is5 => r.is_ymm() && number < 16,
        K::seg_reg => r.is_segment_register(),
        K::cr_reg => r.is_cr(),
        K::dr_reg => r.is_dr(),
        K::sti_opcode => r.is_st(),
        K::st0 => r == Register::ST0,
        K::es => r == Register::ES,
        K::cs => r == Register::CS,
        K::ss => r == Register::SS,
        K::ds => r == Register::DS,
        K::fs => r == Register::FS,
        K::gs => r == Register::GS,
        K::al => r == Register::AL,
        K::cl => r == Register::CL,
        K::ax => r == Register::AX,
        K::dx => r == Register::DX,
        K::eax => r == Register::EAX,
        K::rax => r == Register::RAX,
        _ => false,
    }
}

fn set_memory(
    out: &mut Instruction,
    i: u32,
    kind: OpCodeOperandKind,
    m: &Memory,
    size: usize,
    bits: Bits,
) -> Option<()> {
    use OpCodeOperandKind as K;
    let absolute = m.base == Register::None && m.index == Register::None;
    let takes = matches!(
        kind,
        K::mem
            | K::mem_offs
            | K::mem_mib
            | K::r8_or_mem
            | K::r16_or_mem
            | K::r32_or_mem
            | K::r64_or_mem
            | K::mm_or_mem
            | K::xmm_or_mem
            | K::ymm_or_mem
    );
    // `lea` has no size of its own.
    if !takes || (size != 0 && m.size.is_some_and(|s| s != size)) {
        return None;
    }
    out.set_op_kind(i, OpKind::Memory);
    out.set_segment_prefix(m.segment);
    out.set_memory_base(m.base);
    out.set_memory_index(m.index);
    out.set_memory_index_scale(m.scale);
    let long = bits == Bits::B64;
    let address = if long { 8 } else { 4 };
    let extended = m.offset as i32 as i64 as u64 == m.offset;
    if kind == K::mem_offs {
        if !absolute {
            return None;
        }
        out.set_memory_displacement64(m.offset);
        out.set_memory_displ_size(address);
        return Some(());
    }
    if !long && m.offset > u64::from(u32::MAX) && !extended {
        return None;
    }
    if long && absolute && !m.direct && !matches!(m.segment, Register::FS | Register::GS) {
        out.set_memory_base(Register::RIP);
        out.set_memory_displacement64(m.offset);
        out.set_memory_displ_size(8);
        return Some(());
    }
    // Registers of half the size address memory only below 4 GB.
    let half = long && (m.base.is_gpr32() || m.index.is_gpr32());
    if long && !extended && !(half && m.offset <= u64::from(u32::MAX)) {
        return None;
    }
    let offset = if long && !half { m.offset } else { u64::from(m.offset as u32) };
    out.set_memory_displacement64(offset);
    out.set_memory_displ_size(match () {
        () if absolute || m.named => address,
        () if m.offset == 0 => 0,
        () => 1,
    });
    Some(())
}

fn set_value(
    out: &mut Instruction,
    i: u32,
    kind: OpCodeOperandKind,
    value: u64,
    named: bool,
    // An address goes into a register whole, so that the size does not depend on it.
    whole: bool,
    second: bool,
) -> Option<()> {
    use OpCodeOperandKind as K;
    // A number is written as positive or as negative, and both may mean the same bytes.
    let fits = |bits: u32| value >> bits == 0 || value as i64 >> (bits - 1) == -1;
    let extended = |bits: u32, of: u32| {
        let shift = 64 - bits;
        let back = ((value << shift) as i64 >> shift) as u64;
        !named && fits(of) && (back ^ value) << (64 - of) == 0
    };
    match kind {
        K::imm8 if fits(8) && !named => {
            if second {
                out.set_op_kind(i, OpKind::Immediate8_2nd);
                out.set_immediate8_2nd(value as u8);
            } else {
                out.set_op_kind(i, OpKind::Immediate8);
                out.set_immediate8(value as u8);
            }
        }
        K::imm8_const_1 if value == 1 && !named => {
            out.set_op_kind(i, OpKind::Immediate8);
            out.set_immediate8(1);
        }
        K::imm8sex16 if extended(8, 16) => {
            out.set_op_kind(i, OpKind::Immediate8to16);
            out.set_immediate8to16(value as i8 as i16);
        }
        K::imm8sex32 if extended(8, 32) => {
            out.set_op_kind(i, OpKind::Immediate8to32);
            out.set_immediate8to32(value as i8 as i32);
        }
        K::imm8sex64 if !named && value as i8 as i64 as u64 == value => {
            out.set_op_kind(i, OpKind::Immediate8to64);
            out.set_immediate8to64(value as i8 as i64);
        }
        K::imm16 if fits(16) => {
            out.set_op_kind(i, OpKind::Immediate16);
            out.set_immediate16(value as u16);
        }
        K::imm32 if fits(32) => {
            out.set_op_kind(i, OpKind::Immediate32);
            out.set_immediate32(value as u32);
        }
        K::imm32sex64 if value as i32 as i64 as u64 == value && !(named && whole) => {
            out.set_op_kind(i, OpKind::Immediate32to64);
            out.set_immediate32to64(value as i32 as i64);
        }
        K::imm64 => {
            out.set_op_kind(i, OpKind::Immediate64);
            out.set_immediate64(value);
        }
        _ => return None,
    }
    Some(())
}
