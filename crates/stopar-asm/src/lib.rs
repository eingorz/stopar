//! Disassembler for 32-bit and 64-bit x86 over bytes that somebody else has read, so nothing here touches a
//! process. Bytes that are no instruction are shown as they are, and nothing panics on any input.

mod access;
mod back;
mod encode;
mod expr;
mod link;
mod lua;
mod moved;
mod paint;
mod parse;

pub use access::{Accessor, Base, Code, Moment, Registers, Sure, accessor};
pub use back::{needed, starts_before};
pub use link::{Alloc, Area, Chunk, Game, Known, Linked, Resolved, Uses, assemble};
pub use lua::{Expanded, Piece, commands, contains_lua, pieces};
pub use moved::{Moved, move_start};
pub use paint::{Paint, paint};
pub use parse::{MAX_SCRIPT, Pattern, Problem, Script, pattern};

use iced_x86::{
    Decoder, DecoderError, DecoderOptions, FlowControl, Formatter, FormatterOutput, FormatterTextKind, Instruction,
    NasmFormatter, NumberKind, OpKind,
};

/// Longest instruction there is.
pub const MAX_LEN: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bits {
    B32,
    B64,
}

impl Bits {
    fn number(self) -> u32 {
        match self {
            Bits::B32 => 32,
            Bits::B64 => 64,
        }
    }

    pub fn pointer(self) -> u64 {
        u64::from(self.number() / 8)
    }
}

/// What happens after an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Next,
    /// Always continues elsewhere.
    Jump,
    /// Continues elsewhere under a condition.
    Branch,
    Call,
    Return,
    /// The bytes are no instruction.
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(String),
    Register(String),
    Number(String),
    /// An address known without running the code: where a jump leads, or what is read there.
    Address(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub addr: u64,
    pub len: usize,
    pub mnemonic: String,
    pub operands: Vec<Part>,
    pub flow: Flow,
    /// Where a jump or a call leads.
    pub target: Option<u64>,
    /// Address of the memory the instruction works with, when it does not depend on registers.
    pub memory: Option<u64>,
}

impl Line {
    /// The instruction as text; `name` turns addresses into names.
    pub fn text(&self, name: impl Fn(u64) -> String) -> String {
        let mut out = self.mnemonic.clone();
        if !self.operands.is_empty() {
            out.push(' ');
        }
        for part in &self.operands {
            match part {
                Part::Text(t) | Part::Register(t) | Part::Number(t) => out.push_str(t),
                Part::Address(addr) => out.push_str(&name(*addr)),
            }
        }
        out
    }
}

pub(crate) fn decoder(code: &[u8], addr: u64, bits: Bits) -> Decoder<'_> {
    Decoder::with_ip(bits.number(), code, addr, DecoderOptions::NONE)
}

/// The first instruction of `code`, if there is one.
pub(crate) fn first(code: &[u8], addr: u64, bits: Bits) -> Option<Instruction> {
    let mut decoder = decoder(&code[..code.len().min(MAX_LEN)], addr, bits);
    let instruction = decoder.decode();
    (decoder.last_error() == DecoderError::None && !instruction.is_invalid()).then_some(instruction)
}

#[derive(Default)]
struct Output {
    mnemonic: String,
    operands: Vec<Part>,
    /// Address of a memory operand that does not depend on registers.
    memory: Option<u64>,
}

impl Output {
    fn push(&mut self, text: &str) {
        match self.operands.last_mut() {
            Some(Part::Text(last)) => last.push_str(text),
            _ => self.operands.push(Part::Text(text.to_owned())),
        }
    }
}

impl FormatterOutput for Output {
    fn write(&mut self, text: &str, kind: FormatterTextKind) {
        match kind {
            FormatterTextKind::Prefix | FormatterTextKind::Mnemonic => {
                // Such as "rep movsb".
                self.mnemonic.push_str(text);
            }
            _ if self.operands.is_empty() && text.trim().is_empty() => {
                if !self.mnemonic.is_empty() && !self.mnemonic.ends_with(' ') {
                    self.mnemonic.push(' ');
                }
            }
            // Relative to the instruction; the whole address is shown, so it would say nothing.
            FormatterTextKind::Keyword if text == "rel" => {}
            FormatterTextKind::Register => self.operands.push(Part::Register(text.to_owned())),
            FormatterTextKind::Number => self.operands.push(Part::Number(text.to_owned())),
            _ if text == " " && matches!(self.operands.last(), Some(Part::Text(t)) if t.ends_with('[')) => {}
            _ => self.push(text),
        }
    }

    fn write_number(
        &mut self,
        _: &Instruction,
        _: u32,
        _: Option<u32>,
        text: &str,
        value: u64,
        _: NumberKind,
        kind: FormatterTextKind,
    ) {
        match kind {
            FormatterTextKind::LabelAddress | FormatterTextKind::FunctionAddress => {
                self.operands.push(Part::Address(value));
            }
            _ if self.memory == Some(value)
                && matches!(self.operands.last(), Some(Part::Text(t)) if t.ends_with(['[', ':'])) =>
            {
                self.operands.push(Part::Address(value));
            }
            _ => self.write(text, kind),
        }
    }
}

fn formatter() -> NasmFormatter {
    let mut formatter = NasmFormatter::new();
    let options = formatter.options_mut();
    options.set_hex_suffix("");
    options.set_uppercase_hex(true);
    options.set_add_leading_zero_to_hex_numbers(false);
    options.set_space_after_operand_separator(true);
    options.set_rip_relative_addresses(false);
    options.set_show_branch_size(false);
    formatter
}

fn flow(instruction: &Instruction) -> Flow {
    match instruction.flow_control() {
        FlowControl::UnconditionalBranch | FlowControl::IndirectBranch => Flow::Jump,
        FlowControl::ConditionalBranch | FlowControl::XbeginXabortXend => Flow::Branch,
        FlowControl::Call | FlowControl::IndirectCall => Flow::Call,
        FlowControl::Return => Flow::Return,
        _ => Flow::Next,
    }
}

/// Address of a memory operand without registers.
fn fixed_memory(instruction: &Instruction) -> Option<u64> {
    if !instruction.op_kinds().any(|k| k == OpKind::Memory) {
        return None;
    }
    if instruction.is_ip_rel_memory_operand() {
        return Some(instruction.ip_rel_memory_address());
    }
    use iced_x86::Register::{FS, GS, None as Nothing};
    let fixed = instruction.memory_base() == Nothing && instruction.memory_index() == Nothing;
    // Relative to a block of the thread, whose address is not known here.
    (fixed && ![FS, GS].contains(&instruction.memory_segment())).then(|| instruction.memory_displacement64())
}

fn near_target(instruction: &Instruction) -> Option<u64> {
    let near = |k| matches!(k, OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64);
    instruction.op_kinds().any(near).then(|| instruction.near_branch_target())
}

/// Lines for all of `code`, at most `most`. A byte that starts no instruction becomes a line of its own.
/// The end of `code` must not cut an instruction, or its bytes come out one by one.
pub fn disassemble(code: &[u8], addr: u64, bits: Bits, most: usize) -> Vec<Line> {
    let mut formatter = formatter();
    let mut out = Vec::new();
    let mut at = 0;
    while at < code.len() && out.len() < most {
        let here = addr.wrapping_add(at as u64);
        let line = match first(&code[at..], here, bits) {
            None => raw(code[at], here),
            Some(instruction) => {
                let memory = fixed_memory(&instruction);
                let mut text = Output { memory, ..Output::default() };
                formatter.format(&instruction, &mut text);
                Line {
                    addr: here,
                    len: instruction.len(),
                    mnemonic: text.mnemonic.trim_end().to_owned(),
                    operands: text.operands,
                    flow: flow(&instruction),
                    target: near_target(&instruction),
                    memory,
                }
            }
        };
        at += line.len;
        out.push(line);
    }
    out
}

/// A byte that is not part of any instruction.
pub fn raw(byte: u8, addr: u64) -> Line {
    Line {
        addr,
        len: 1,
        mnemonic: "db".into(),
        operands: vec![Part::Number(format!("{byte:02X}"))],
        flow: Flow::Invalid,
        target: None,
        memory: None,
    }
}

/// Length of the first instruction and its bytes as a pattern: those that hold an address or a distance may be
/// anything, because they are different after an update or a restart of the game. `is_address` tells whether
/// a number in the instruction is an address.
pub fn lasting_bytes(code: &[u8], addr: u64, bits: Bits, is_address: impl Fn(u64) -> bool) -> Option<Pattern> {
    let mut decoder = decoder(&code[..code.len().min(MAX_LEN)], addr, bits);
    let instruction = decoder.decode();
    if decoder.last_error() != DecoderError::None || instruction.is_invalid() {
        return None;
    }
    let offsets = decoder.get_constant_offsets(&instruction);
    let mut out: Pattern = code[..instruction.len()].iter().map(|b| (*b, 0xff)).collect();
    let mut hide = |at: usize, len: usize| out[at..at + len].fill((0, 0));
    let value = |at: usize, len: usize| code[at..at + len].iter().rev().fold(0, |v, b| v << 8 | u64::from(*b));
    let holds_address = |at: usize, len: usize| len >= 4 && is_address(value(at, len));
    let (at, len) = (offsets.displacement_offset(), offsets.displacement_size());
    if offsets.has_displacement() && (fixed_memory(&instruction).is_some() || holds_address(at, len)) {
        hide(at, len);
    }
    // A short jump stays inside the function, so it is more likely to last.
    let (at, len) = (offsets.immediate_offset(), offsets.immediate_size());
    if offsets.has_immediate() && (near_target(&instruction).is_some() && len > 1 || holds_address(at, len)) {
        hide(at, len);
    }
    Some(out)
}
