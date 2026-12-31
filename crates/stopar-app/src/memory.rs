//! Memory as code and as bytes, for the part of it that is visible.

use crate::{
    places::{Place, Places},
    selection::is_device,
};
use std::{
    collections::HashMap,
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};
use stopar_asm::{Flow, Line, Part, disassemble, needed, raw, starts_before};
use stopar_target::{Bits, Mapping, Memory};

/// How long a byte is marked after it changes.
const CHANGED_FOR: Duration = Duration::from_millis(1500);
/// Most lines and bytes of one request.
const MAX_LINES: usize = 1000;
pub(crate) const MAX_BYTES: usize = 1 << 16;
/// Programs cannot use addresses from here on.
const END: u64 = 1 << 47;

/// Part of an instruction, with names for addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    Text(String),
    Register(String),
    Number(String),
    /// Where a jump leads or what is read, with the module it lies in.
    Address(u64, Option<(Arc<str>, u64)>),
}

/// One line of the disassembly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeLine {
    pub addr: u64,
    /// Empty where memory cannot be read.
    pub bytes: Vec<u8>,
    /// Bytes this line stands for; a lot where memory cannot be read.
    pub len: u64,
    pub module: Option<(Arc<str>, u64)>,
    pub mnemonic: String,
    pub operands: Vec<Operand>,
    pub flow: Flow,
    /// Where a jump or a call leads.
    pub target: Option<u64>,
    /// Memory the instruction works with, when the address does not depend on registers.
    pub memory: Option<u64>,
    /// Names from the address table for this address or for the one it works with, and what a watch has found.
    pub comment: Option<String>,
    /// A watch has found that this instruction works with the watched memory.
    pub hit: bool,
    /// Stopar has changed these bytes.
    pub patched: bool,
    /// The memory can be run, so the helper has to change it.
    pub code: bool,
}

impl CodeLine {
    pub fn readable(&self) -> bool {
        !self.bytes.is_empty()
    }

    /// The instruction with full names of modules, as it can be copied.
    pub fn text(&self) -> String {
        let mut out = self.mnemonic.clone();
        for (i, operand) in self.operands.iter().enumerate() {
            if i == 0 {
                out.push(' ');
            }
            match operand {
                Operand::Text(t) | Operand::Register(t) | Operand::Number(t) => out.push_str(t),
                Operand::Address(_, Some((module, offset))) => out.push_str(&format!("{module}+{offset:X}")),
                Operand::Address(addr, None) => out.push_str(&format!("{addr:X}")),
            }
        }
        out
    }

    pub fn end(&self) -> u64 {
        self.addr.saturating_add(self.len)
    }
}

/// Lines around an address; `at` is the position of the one that starts there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeView {
    pub lines: Vec<CodeLine>,
    pub at: usize,
}

/// Bytes with what they are part of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BytesView {
    pub addr: u64,
    /// `None` where memory cannot be read.
    pub bytes: Vec<Option<u8>>,
    /// Those that changed a moment ago.
    pub changed: Vec<bool>,
    pub place: Place,
    /// For example `read/write`; empty where nothing is mapped.
    pub access: &'static str,
}

/// What is known about addresses besides their bytes.
#[derive(Default)]
pub(crate) struct Notes {
    /// Names of the address table.
    pub labels: HashMap<u64, String>,
    /// What watches say about instructions.
    pub hits: HashMap<u64, String>,
    pub patched: Vec<Range<u64>>,
}

/// The memory of a game as it is mapped now.
pub(crate) struct Mapped<'a> {
    pub memory: &'a Memory,
    pub maps: &'a [Mapping],
    pub places: &'a Places,
    pub bits: Bits,
}

fn usable(m: &Mapping) -> bool {
    (m.read || m.exec) && !is_device(m)
}

pub(crate) fn asm_bits(bits: Bits) -> stopar_asm::Bits {
    match bits {
        Bits::B32 => stopar_asm::Bits::B32,
        Bits::B64 => stopar_asm::Bits::B64,
    }
}

impl Mapped<'_> {
    /// Memory that can be read without a gap around the address.
    fn area(&self, addr: u64) -> Option<Range<u64>> {
        let at = self.maps.partition_point(|m| m.end <= addr);
        let m = self.maps.get(at).filter(|m| m.contains(addr) && usable(m))?;
        let (mut start, mut end) = (m.start, m.end);
        for before in self.maps[..at].iter().rev().take_while(|m| usable(m)) {
            if before.end != start {
                break;
            }
            start = before.start;
        }
        for after in self.maps[at + 1..].iter().take_while(|m| usable(m)) {
            if after.start != end {
                break;
            }
            end = after.end;
        }
        Some(start..end)
    }

    fn limit(&self) -> u64 {
        if self.bits == Bits::B32 { 1 << 32 } else { END }
    }

    /// Whether code there is 32-bit: under Wine a 32-bit program also has 64-bit modules.
    fn code_bits(&self, addr: u64) -> stopar_asm::Bits {
        asm_bits(match self.places.bits_of(addr) {
            Some(bits) => bits,
            None if addr >> 32 != 0 => Bits::B64,
            None => self.bits,
        })
    }

    fn gap(&self, from: u64, to: u64, notes: &Notes) -> CodeLine {
        let nothing = Line {
            addr: from,
            len: 0,
            mnemonic: "??".into(),
            operands: Vec::new(),
            flow: Flow::Invalid,
            target: None,
            memory: None,
        };
        CodeLine { len: to - from, ..self.line(nothing, Vec::new(), notes) }
    }

    pub fn line(&self, line: Line, bytes: Vec<u8>, notes: &Notes) -> CodeLine {
        let operand = |part| match part {
            Part::Text(t) => Operand::Text(t),
            Part::Register(t) => Operand::Register(t),
            Part::Number(t) => Operand::Number(t),
            Part::Address(addr) => Operand::Address(addr, self.places.module(addr)),
        };
        let end = line.addr.saturating_add(line.len as u64);
        let own = notes.labels.get(&line.addr);
        let other = line.target.or(line.memory).and_then(|addr| notes.labels.get(&addr));
        let hit = notes.hits.get(&line.addr);
        let comments: Vec<&str> =
            [own, hit, other.filter(|_| hit.is_none())].into_iter().flatten().map(|s| &**s).collect();
        let mapping = self.maps.get(self.maps.partition_point(|m| m.end <= line.addr));
        CodeLine {
            code: mapping.is_some_and(|m| m.contains(line.addr) && m.exec),
            addr: line.addr,
            len: line.len as u64,
            bytes,
            module: self.places.module(line.addr),
            mnemonic: line.mnemonic,
            operands: line.operands.into_iter().map(operand).collect(),
            flow: line.flow,
            target: line.target,
            memory: line.memory,
            comment: (!comments.is_empty()).then(|| comments.join(", ")),
            hit: hit.is_some(),
            patched: notes.patched.iter().any(|p| p.start < end && line.addr < p.end),
        }
    }

    pub fn code(&self, addr: u64, before: usize, after: usize, notes: &Notes) -> CodeView {
        let addr = addr.min(self.limit() - 1);
        let mut lines = self.lines_before(addr, before.min(MAX_LINES), notes);
        let at = lines.len();
        lines.extend(self.lines_after(addr, after.min(MAX_LINES) + 1, notes));
        CodeView { lines, at }
    }

    fn lines_after(&self, addr: u64, count: usize, notes: &Notes) -> Vec<CodeLine> {
        let mut out: Vec<CodeLine> = Vec::new();
        let mut at = addr;
        while out.len() < count && at < self.limit() {
            let Some(area) = self.area(at) else {
                let next = self.maps[self.maps.partition_point(|m| m.end <= at)..].iter().find(|m| usable(m));
                let end = next.map_or(self.limit(), |m| m.start.min(self.limit()));
                // The rest of a mapping that starts below.
                let end = if end > at { end } else { break };
                out.push(self.gap(at, end, notes));
                at = end;
                continue;
            };
            let left = count - out.len();
            // One more, so that the last wanted one is not cut.
            let mut bytes = vec![0; ((left + 1) * stopar_asm::MAX_LEN).min((area.end - at) as usize)];
            let got = self.memory.read_partial(at, &mut bytes);
            bytes.truncate(got);
            if bytes.is_empty() {
                // It was unmapped a moment ago.
                out.push(self.gap(at, area.end, notes));
                at = area.end;
                continue;
            }
            for line in disassemble(&bytes, at, self.code_bits(at), left) {
                let start = (line.addr - at) as usize;
                let own = bytes[start..start + line.len].to_vec();
                out.push(self.line(line, own, notes));
            }
            at = out.last().map_or(area.end, CodeLine::end);
        }
        out
    }

    fn lines_before(&self, addr: u64, count: usize, notes: &Notes) -> Vec<CodeLine> {
        let mut out: Vec<CodeLine> = Vec::new();
        let mut at = addr;
        // From the last one to the first one.
        while out.len() < count && at > 0 {
            let area = self.area(at - 1);
            let mut bytes = Vec::new();
            if let Some(area) = &area {
                bytes = vec![0; needed(count - out.len()).min((at - area.start) as usize)];
                let start = at - bytes.len() as u64;
                if self.memory.read_partial(start, &mut bytes) < bytes.len() {
                    bytes.clear();
                }
            }
            if bytes.is_empty() {
                let below = self.maps[..self.maps.partition_point(|m| m.start < at)].iter().rev();
                let end = match area {
                    Some(area) => area.start,
                    None => below.filter(|m| usable(m)).map(|m| m.end).find(|end| *end < at).unwrap_or(0),
                };
                out.push(self.gap(end, at, notes));
                at = end;
                continue;
            }
            let bits = self.code_bits(at - 1);
            let first = at - bytes.len() as u64;
            let mut end = at;
            for start in starts_before(&bytes, at, bits, count - out.len()).into_iter().rev() {
                let own = &bytes[(start - first) as usize..(end - first) as usize];
                let line = disassemble(own, start, bits, 1).pop().filter(|l| l.len == own.len());
                out.push(self.line(line.unwrap_or_else(|| raw(own[0], start)), own.to_vec(), notes));
                end = start;
            }
            at = end;
        }
        out.reverse();
        out
    }

    /// Instructions these bytes would be.
    pub fn preview(&self, addr: u64, bytes: &[u8]) -> Vec<CodeLine> {
        let notes = Notes::default();
        let lines = disassemble(bytes, addr, self.code_bits(addr), MAX_LINES).into_iter();
        lines
            .map(|line| {
                let start = (line.addr - addr) as usize;
                let own = bytes[start..start + line.len].to_vec();
                self.line(line, own, &notes)
            })
            .collect()
    }

    fn bytes(&self, addr: u64, len: usize) -> Vec<Option<u8>> {
        let mut out = vec![None; len.min(MAX_BYTES)];
        let end = addr.saturating_add(out.len() as u64);
        let mut at = addr;
        for m in &self.maps[self.maps.partition_point(|m| m.end <= addr)..] {
            if m.start >= end {
                break;
            }
            at = at.max(m.start);
            let mut part = vec![0; (m.end.min(end) - at) as usize];
            if usable(m) {
                let got = self.memory.read_partial(at, &mut part);
                let start = (at - addr) as usize;
                out[start..].iter_mut().zip(&part[..got]).for_each(|(to, from)| *to = Some(*from));
            }
            at = m.end;
        }
        out
    }
}

/// Bytes shown last, to mark those that change.
#[derive(Default)]
pub(crate) struct Seen(HashMap<u64, (u8, Option<Instant>)>);

impl Seen {
    pub fn view(&mut self, mapped: &Mapped, addr: u64, len: usize) -> BytesView {
        let bytes = mapped.bytes(addr, len);
        let mut now = HashMap::new();
        let mut changed = vec![false; bytes.len()];
        for (i, byte) in bytes.iter().enumerate() {
            let (Some(byte), at) = (*byte, addr.wrapping_add(i as u64)) else { continue };
            let since = match self.0.get(&at) {
                Some((old, _)) if *old != byte => Some(Instant::now()),
                Some((_, since)) => since.filter(|s| s.elapsed() < CHANGED_FOR),
                None => None,
            };
            changed[i] = since.is_some();
            now.insert(at, (byte, since));
        }
        // Only visible ones are remembered, so it cannot grow.
        self.0 = now;
        let mapping = mapped.maps.get(mapped.maps.partition_point(|m| m.end <= addr)).filter(|m| m.contains(addr));
        let access = mapping.map_or("", |m| match (m.read, m.write, m.exec) {
            _ if is_device(m) => "memory of a device, not read",
            (_, true, true) => "read/write/execute",
            (_, true, false) => "read/write",
            (_, false, true) => "code",
            (true, false, false) => "read only",
            _ => "no access",
        });
        BytesView { addr, bytes, changed, place: mapped.places.place(addr, mapped.maps), access }
    }
}
