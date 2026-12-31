//! List of modules without the Windows API: ELF and PE headers in memory and the loader list in the PEB.
//!
//! A 32-bit game in new Wine (WoW64) runs in a 64-bit process and has two PEBs. Both are found
//! through the TEB: it points to itself and to the PEB, so it can be found without ptrace.

use crate::{Mapping, Memory, Result};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bits {
    B32,
    B64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleKind {
    Elf,
    Pe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    pub name: String,
    /// The Linux path from maps, or else the Windows path from the loader.
    pub path: String,
    pub base: u64,
    pub size: u64,
    pub kind: ModuleKind,
    pub bits: Bits,
    /// The PE module is also in the loader list in the PEB. Always `false` for ELF.
    pub in_loader: bool,
}

struct LoaderEntry {
    name: String,
    path: String,
}

struct PeHeader {
    size: u64,
    bits: Bits,
}

pub fn list(mem: &Memory, maps: &[Mapping]) -> Vec<Module> {
    let loader = loader_entries(mem, maps);
    let mut modules = Vec::new();
    for m in maps {
        if !m.read || m.offset != 0 {
            continue;
        }
        let Ok(magic) = mem.read_array::<5>(m.start) else { continue };
        if magic[..4] == *b"\x7fELF" && m.is_file() {
            let bits = if magic[4] == 1 { Bits::B32 } else { Bits::B64 };
            modules.push(Module {
                name: m.file_name().unwrap_or_default().to_owned(),
                path: m.path.clone(),
                base: m.start,
                size: elf_size(mem, m.start, bits).unwrap_or(m.len()),
                kind: ModuleKind::Elf,
                bits,
                in_loader: false,
            });
        } else if magic[..2] == *b"MZ"
            && let Some(header) = pe_header(mem, m.start)
        {
            let entry = loader.get(&m.start);
            let name = m.file_name().map(str::to_owned).or(entry.map(|e| e.name.clone()));
            let path = if m.is_file() { m.path.clone() } else { entry.map(|e| e.path.clone()).unwrap_or_default() };
            modules.push(Module {
                name: name.unwrap_or_else(|| format!("unknown_{:x}", m.start)),
                path,
                base: m.start,
                size: header.size,
                kind: ModuleKind::Pe,
                bits: header.bits,
                in_loader: entry.is_some(),
            });
        }
    }
    modules
}

/// A module by name, ignoring case. One known to the loader takes precedence.
pub fn find<'a>(modules: &'a [Module], name: &str) -> Option<&'a Module> {
    let mut hits: Vec<_> = modules.iter().filter(|m| m.name.eq_ignore_ascii_case(name)).collect();
    hits.sort_by_key(|m| !m.in_loader);
    hits.first().copied()
}

/// Space for code in a 32-bit program under new Wine.
///
/// Wine reserves the whole 4 GB there, so no address is free, and Wine would eventually overwrite
/// a foreign mapping inside the reservation. It allocates only in 64 kB units, though, so it does not
/// use the rest of the last block of a module while that is loaded. So only modules that are never unloaded count.
pub fn wine_slack(mem: &Memory, maps: &[Mapping], size: u64) -> Option<u64> {
    const GRANULARITY: u64 = 0x1_0000;
    const PERMANENT: &[&str] =
        &["ntdll.dll", "kernel32.dll", "kernelbase.dll", "wow64.dll", "wow64cpu.dll", "wow64win.dll"];
    let image = main_image(mem, maps);
    let permanent =
        |m: &Module| Some(m.base) == image || m.in_loader && PERMANENT.contains(&m.name.to_ascii_lowercase().as_str());
    list(mem, maps).iter().filter(|m| permanent(m)).find_map(|module| {
        let end = module.base + module.size.next_multiple_of(0x1000);
        let block_end = end.next_multiple_of(GRANULARITY);
        maps.iter().filter(|m| !m.read && !m.write && !m.exec && !m.is_file()).find_map(|m| {
            let start = m.start.max(end);
            (block_end <= 1 << 32 && start + size <= m.end.min(block_end)).then_some(start)
        })
    })
}

/// Bitness of the program: with Wine from the PE header of the main `.exe`, otherwise from ELF.
pub fn target_bits(mem: &Memory, maps: &[Mapping]) -> Result<Bits> {
    if let Some(image) = main_image(mem, maps)
        && let Some(header) = pe_header(mem, image)
    {
        return Ok(header.bits);
    }
    let mut class = [0; 5];
    let exe = std::fs::File::open(format!("/proc/{}/exe", mem.pid()))?;
    std::os::unix::fs::FileExt::read_exact_at(&exe, &mut class, 0)?;
    Ok(if class[4] == 1 { Bits::B32 } else { Bits::B64 })
}

/// Extent of the `PT_LOAD` segments including `.bss`, which has no file name in maps.
fn elf_size(mem: &Memory, base: u64, bits: Bits) -> Option<u64> {
    const PT_LOAD: u32 = 1;
    let wide = bits == Bits::B64;
    let word = |addr| if wide { mem.read_u64(addr).ok() } else { mem.read_u32(addr).ok().map(u64::from) };
    let (table, entry_size, count) = if wide { (0x20, 0x36, 0x38) } else { (0x1c, 0x2a, 0x2c) };
    let (vaddr, mem_size) = if wide { (0x10, 0x28) } else { (0x08, 0x14) };
    let (table, entry_size) = (base + word(base + table)?, u64::from(mem.read_u16(base + entry_size).ok()?));
    let (mut low, mut high) = (u64::MAX, 0);
    for i in 0..u64::from(mem.read_u16(base + count).ok()?) {
        let header = table + i * entry_size;
        if mem.read_u32(header).ok()? == PT_LOAD {
            let start = word(header + vaddr)?;
            low = low.min(start);
            high = high.max(start.checked_add(word(header + mem_size)?)?);
        }
    }
    high.checked_sub(low & !0xfff)
}

fn pe_header(mem: &Memory, base: u64) -> Option<PeHeader> {
    let pe = base + u64::from(mem.read_u32(base + 0x3c).ok().filter(|o| *o < 0x1000)?);
    if mem.read_u32(pe).ok()? != u32::from_le_bytes(*b"PE\0\0") {
        return None;
    }
    let bits = match mem.read_u16(pe + 24).ok()? {
        0x10b => Bits::B32,
        0x20b => Bits::B64,
        _ => return None,
    };
    Some(PeHeader { size: mem.read_u32(pe + 24 + 56).ok()?.into(), bits })
}

/// Layout of the TEB, PEB and loader entries for one bitness.
struct Layout {
    pointer: u64,
    teb_self: u64,
    teb_peb: u64,
    peb_image: u64,
    peb_ldr: u64,
    ldr_list: u64,
    entry_base: u64,
    entry_full_name: u64,
    entry_base_name: u64,
}

const LAYOUT64: Layout = Layout {
    pointer: 8,
    teb_self: 0x30,
    teb_peb: 0x60,
    peb_image: 0x10,
    peb_ldr: 0x18,
    ldr_list: 0x10,
    entry_base: 0x30,
    entry_full_name: 0x48,
    entry_base_name: 0x58,
};

const LAYOUT32: Layout = Layout {
    pointer: 4,
    teb_self: 0x18,
    teb_peb: 0x30,
    peb_image: 0x08,
    peb_ldr: 0x0c,
    ldr_list: 0x0c,
    entry_base: 0x18,
    entry_full_name: 0x24,
    entry_base_name: 0x2c,
};

impl Layout {
    fn ptr(&self, mem: &Memory, addr: u64) -> Option<u64> {
        if self.pointer == 8 { mem.read_u64(addr).ok() } else { mem.read_u32(addr).ok().map(u64::from) }
    }

    fn ptr_in(&self, page: &[u8], offset: u64) -> u64 {
        let bytes = &page[offset as usize..][..self.pointer as usize];
        bytes.iter().rev().fold(0, |value, b| value << 8 | u64::from(*b))
    }

    /// The PEB whose image base points to a PE and that has a loader list.
    fn find_peb(&self, mem: &Memory, maps: &[Mapping]) -> Option<u64> {
        const PAGE: u64 = 0x1000;
        const MAX: u64 = 16 << 20;
        let candidates = maps.iter().filter(|m| m.read && m.write && !m.is_file() && m.len() <= MAX);
        for m in candidates {
            let mut data = vec![0; m.len() as usize];
            let got = mem.read_partial(m.start, &mut data);
            for (i, page) in data[..got].as_chunks::<{ PAGE as usize }>().0.iter().enumerate() {
                let addr = m.start + i as u64 * PAGE;
                if self.ptr_in(page, self.teb_self) != addr {
                    continue;
                }
                let peb = self.ptr_in(page, self.teb_peb);
                let valid = self
                    .ptr(mem, peb + self.peb_image)
                    .is_some_and(|image| image != 0 && pe_header(mem, image).is_some())
                    && self.ptr(mem, peb + self.peb_ldr).is_some_and(|ldr| ldr != 0);
                if valid {
                    return Some(peb);
                }
            }
        }
        None
    }

    fn unicode_string(&self, mem: &Memory, addr: u64) -> Option<String> {
        let len = mem.read_u16(addr).ok()? as usize;
        let bytes = mem.read_vec(self.ptr(mem, addr + self.pointer)?, len).ok()?;
        let units: Vec<u16> = bytes.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        Some(String::from_utf16_lossy(&units))
    }

    fn collect(&self, mem: &Memory, maps: &[Mapping], out: &mut HashMap<u64, LoaderEntry>) -> Option<()> {
        let peb = self.find_peb(mem, maps)?;
        let head = self.ptr(mem, peb + self.peb_ldr)? + self.ldr_list;
        let mut entry = self.ptr(mem, head)?;
        // The list may change while we read it, hence a fixed cap.
        for _ in 0..4096 {
            if entry == head || entry == 0 {
                break;
            }
            let base = self.ptr(mem, entry + self.entry_base)?;
            let name = self.unicode_string(mem, entry + self.entry_base_name).unwrap_or_default();
            let path = self.unicode_string(mem, entry + self.entry_full_name).unwrap_or_default();
            out.insert(base, LoaderEntry { name, path });
            entry = self.ptr(mem, entry)?;
        }
        Some(())
    }
}

fn is_wine(maps: &[Mapping]) -> bool {
    maps.iter().any(|m| m.file_name() == Some("ntdll.so"))
}

fn loader_entries(mem: &Memory, maps: &[Mapping]) -> HashMap<u64, LoaderEntry> {
    let mut out = HashMap::new();
    if is_wine(maps) {
        LAYOUT64.collect(mem, maps, &mut out);
        LAYOUT32.collect(mem, maps, &mut out);
    }
    out
}

fn main_image(mem: &Memory, maps: &[Mapping]) -> Option<u64> {
    if !is_wine(maps) {
        return None;
    }
    [&LAYOUT32, &LAYOUT64].into_iter().find_map(|l| l.find_peb(mem, maps).and_then(|peb| l.ptr(mem, peb + l.peb_image)))
}
