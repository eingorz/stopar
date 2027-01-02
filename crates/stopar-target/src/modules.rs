//! List of modules without the Windows API: ELF and PE headers in memory and the loader list in the PEB.
//!
//! A 32-bit game in new Wine (WoW64) runs in a 64-bit process and has two PEBs. Both are found
//! through the TEB: it points to itself and to the PEB, so it can be found without ptrace.

use crate::{Mapping, Memory, Result};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    os::unix::fs::FileExt,
};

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

impl Module {
    /// Belongs to the system and not to the game: libraries of Wine and Proton, drivers and what draws the picture.
    /// `program` is the path of the program, `native` tells that it does not run in Wine.
    pub fn is_system(&self, program: &str, native: bool) -> bool {
        // Direct3D is often replaced by a file next to the game.
        const GRAPHICS: [&str; 13] = [
            "d3d8.dll",
            "d3d9.dll",
            "d3d10.dll",
            "d3d10_1.dll",
            "d3d10core.dll",
            "d3d11.dll",
            "d3d12.dll",
            "d3d12core.dll",
            "dxgi.dll",
            "ddraw.dll",
            "opengl32.dll",
            "vulkan-1.dll",
            "winevulkan.dll",
        ];
        const SYSTEM: [&str; 8] =
            ["/usr/", "/lib/", "/lib64/", "/lib32/", "/run/host/", "/nix/store/", "/gnu/store/", "/overrides/"];
        let path = self.path.to_ascii_lowercase();
        let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        if self.kind == ModuleKind::Elf {
            // Windows programs have no such files of their own.
            let folder = program.rsplit_once('/').map_or("", |(folder, _)| folder);
            let own = !folder.is_empty() && self.path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'));
            let runtime = |p: &&str| p.starts_with("steamlinuxruntime") || *p == "steam-runtime";
            let overlay = self.name.starts_with("gameoverlayrenderer");
            return !native
                || overlay
                || !own && (SYSTEM.iter().any(|s| path.starts_with(s)) || parts.iter().any(runtime));
        }
        let name = self.name.to_ascii_lowercase();
        let follows = |first: fn(&str) -> bool, second: &str| parts.windows(2).any(|w| first(w[0]) && w[1] == second);
        GRAPHICS.contains(&name.as_str())
            || name.starts_with("nvapi")
            || follows(|p| p == "drive_c" || p.ends_with(':'), "windows")
            || follows(|p| p.starts_with("lib") || p == "share", "wine")
    }
}

struct LoaderEntry {
    name: String,
    path: String,
    size: u64,
    bits: Bits,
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
                size: elf_size(mem, m.start, bits).filter(|s| m.start.checked_add(*s).is_some()).unwrap_or(m.len()),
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
    // Those without a header at the start of a mapping: it was overwritten, or the kernel has joined its memory with
    // what lies before it.
    let known: HashSet<u64> = modules.iter().map(|m| m.base).collect();
    let others = loader.into_iter().filter(|(base, entry)| !known.contains(base) && entry.size > 0);
    modules.extend(others.filter(|(base, _)| mem.read_array::<1>(*base).is_ok()).map(|(base, entry)| Module {
        name: entry.name,
        path: entry.path,
        base,
        size: entry.size,
        kind: ModuleKind::Pe,
        bits: entry.bits,
        in_loader: true,
    }));
    modules
}

/// A number that differs when a module may have been loaded or unloaded. Comparing it is much cheaper than [`list`].
pub fn fingerprint(maps: &[Mapping]) -> u64 {
    let mut state = DefaultHasher::new();
    for m in maps.iter().filter(|m| m.read && m.offset == 0) {
        (m.start, m.end, m.inode).hash(&mut state);
    }
    state.finish()
}

/// A module by name, ignoring case. One known to the loader takes precedence.
pub fn find<'a>(modules: &'a [Module], name: &str) -> Option<&'a Module> {
    let mut hits: Vec<_> = modules.iter().filter(|m| m.name.eq_ignore_ascii_case(name)).collect();
    hits.sort_by_key(|m| !m.in_loader);
    hits.first().copied()
}

/// What is needed to choose a place for code. Finding it out means searching a lot of memory, so it is
/// done while the game runs; with the game stopped, a look at its maps is enough.
pub struct CodeSpace {
    pub bits: Bits,
    /// Ends of modules that are never unloaded; only in 32-bit programs under Wine.
    module_ends: Vec<u64>,
    /// The 32-bit `NtAllocateVirtualMemory`, there as well.
    pub wine_allocate: Option<u64>,
}

impl CodeSpace {
    /// `exe` is the file `/proc/PID/exe`.
    pub fn find(mem: &Memory, maps: &[Mapping], exe: &File) -> Result<Self> {
        let image = main_image(mem, maps);
        let bits = program_bits(mem, image, exe)?;
        let Some(image) = image.filter(|_| bits == Bits::B32) else {
            return Ok(Self { bits, module_ends: Vec::new(), wine_allocate: None });
        };
        let modules = list(mem, maps);
        // Any file can have this name, so only the one that the loader knows counts.
        let ntdll = |m: &&Module| m.in_loader && m.bits == Bits::B32 && m.name.eq_ignore_ascii_case("ntdll.dll");
        let ntdll = modules.iter().find(ntdll);
        let wine_allocate = ntdll.and_then(|m| code_export(mem, maps, m, "NtAllocateVirtualMemory"));
        let wine_allocate = wine_allocate.filter(|function| *function < 1 << 32);
        Ok(Self { bits, module_ends: permanent_module_ends(&modules, image), wine_allocate })
    }

    /// Space for code in a 32-bit program under new Wine.
    ///
    /// Wine reserves the whole 4 GB there, so no address is free, and Wine would eventually overwrite
    /// a foreign mapping inside the reservation. It allocates only in 64 kB units, though, so it does not
    /// use the rest of the last block of a module while that is loaded. So only modules that are never unloaded count.
    pub fn wine_slack(&self, maps: &[Mapping], size: u64) -> Option<u64> {
        self.rests_of_blocks().find_map(|rest| {
            maps.iter().filter(|m| !m.read && !m.write && !m.exec && !m.is_file()).find_map(|m| {
                let start = m.start.max(rest.start);
                (start.checked_add(size)? <= m.end.min(rest.end)).then_some(start)
            })
        })
    }

    /// Memory that somebody has already allocated in the space from [`wine_slack`](Self::wine_slack).
    pub fn used_slack<'a>(&'a self, maps: &'a [Mapping]) -> impl Iterator<Item = Range<u64>> + 'a {
        self.rests_of_blocks().flat_map(|rest| {
            let own = maps.iter().filter(|m| m.read && m.write && m.exec && !m.is_file());
            own.map(move |m| m.start.max(rest.start)..m.end.min(rest.end)).filter(|r| r.start < r.end)
        })
    }

    fn rests_of_blocks(&self) -> impl Iterator<Item = Range<u64>> + '_ {
        const GRANULARITY: u64 = 0x1_0000;
        let block_end = |end: u64| end.checked_next_multiple_of(GRANULARITY).filter(|e| *e <= 1 << 32);
        self.module_ends.iter().filter_map(move |&end| Some(end..block_end(end)?))
    }
}

fn permanent_module_ends(modules: &[Module], image: u64) -> Vec<u64> {
    const PERMANENT: &[&str] =
        &["ntdll.dll", "kernel32.dll", "kernelbase.dll", "wow64.dll", "wow64cpu.dll", "wow64win.dll"];
    let permanent =
        |m: &Module| m.base == image || m.in_loader && PERMANENT.contains(&m.name.to_ascii_lowercase().as_str());
    let end = |m: &Module| m.base.checked_add(m.size)?.checked_next_multiple_of(0x1000);
    modules.iter().filter(|m| permanent(m)).filter_map(end).collect()
}

/// Bitness of the program: with Wine from the PE header of the main `.exe`, otherwise from ELF.
pub fn target_bits(mem: &Memory, maps: &[Mapping]) -> Result<Bits> {
    program_bits(mem, main_image(mem, maps), &File::open(format!("/proc/{}/exe", mem.pid()))?)
}

fn program_bits(mem: &Memory, image: Option<u64>, exe: &File) -> Result<Bits> {
    if let Some(header) = image.and_then(|image| pe_header(mem, image)) {
        return Ok(header.bits);
    }
    let mut class = [0; 5];
    exe.read_exact_at(&mut class, 0)?;
    Ok(if class[4] == 1 { Bits::B32 } else { Bits::B64 })
}

/// Extent of the `PT_LOAD` segments including `.bss`, which has no file name in maps.
///
/// The target controls everything read here and below, so addresses are added with a check.
fn elf_size(mem: &Memory, base: u64, bits: Bits) -> Option<u64> {
    const PT_LOAD: u32 = 1;
    let wide = bits == Bits::B64;
    let word = |addr| if wide { mem.read_u64(addr).ok() } else { mem.read_u32(addr).ok().map(u64::from) };
    let (table, entry_size, count) = if wide { (0x20, 0x36, 0x38) } else { (0x1c, 0x2a, 0x2c) };
    let (vaddr, mem_size) = if wide { (0x10, 0x28) } else { (0x08, 0x14) };
    let field = |offset| base.checked_add(offset);
    let table = field(word(field(table)?)?)?;
    let entry_size = u64::from(mem.read_u16(field(entry_size)?).ok()?);
    let (mut low, mut high) = (u64::MAX, 0);
    for i in 0..u64::from(mem.read_u16(field(count)?).ok()?) {
        let header = table.checked_add(i * entry_size)?;
        if mem.read_u32(header).ok()? == PT_LOAD {
            let start = word(header.checked_add(vaddr)?)?;
            low = low.min(start);
            high = high.max(start.checked_add(word(header.checked_add(mem_size)?)?)?);
        }
    }
    high.checked_sub(low & !0xfff)
}

fn pe_header(mem: &Memory, base: u64) -> Option<PeHeader> {
    let offset = mem.read_u32(base.checked_add(0x3c)?).ok().filter(|o| *o < 0x1000)?;
    let pe = base.checked_add(offset.into())?;
    if mem.read_u32(pe).ok()? != u32::from_le_bytes(*b"PE\0\0") {
        return None;
    }
    let bits = match mem.read_u16(pe.checked_add(24)?).ok()? {
        0x10b => Bits::B32,
        0x20b => Bits::B64,
        _ => return None,
    };
    Some(PeHeader { size: mem.read_u32(pe.checked_add(24 + 56)?).ok()?.into(), bits })
}

/// [`export`] whose address is in memory that can run, for a function that is to be called or replaced.
pub fn code_export(mem: &Memory, maps: &[Mapping], module: &Module, name: &str) -> Option<u64> {
    export(mem, module, name).filter(|function| maps.iter().any(|m| m.exec && m.contains(*function)))
}

/// Address of a function that a PE module exports under a name. One that only leads to another module is not found,
/// and neither is one outside of the module.
pub fn export(mem: &Memory, module: &Module, name: &str) -> Option<u64> {
    const MAX_NAMES: u32 = 1 << 16;
    if module.kind != ModuleKind::Pe {
        return None;
    }
    let at = |offset: u32| module.base.checked_add(offset.into());
    let pe = at(mem.read_u32(at(0x3c)?).ok()?)?;
    let directory = pe.checked_add(if module.bits == Bits::B32 { 24 + 96 } else { 24 + 112 })?;
    let (start, size) = (mem.read_u32(directory).ok()?, mem.read_u32(directory.checked_add(4)?).ok()?);
    let field = |offset: u32| mem.read_u32(at(start.checked_add(offset)?)?).ok();
    let (function_count, count) = (field(20)?, field(24)?.min(MAX_NAMES));
    let (functions, names, ordinals) = (field(28)?, field(32)?, field(36)?);
    let names = mem.read_vec(at(names)?, count as usize * 4).ok()?;
    let names = names.as_chunks::<4>().0;
    // Names are sorted by their bytes.
    let name_at = |i: usize| {
        let mut text = vec![0; name.len() + 1];
        let got = mem.read_partial(at(u32::from_le_bytes(names[i]))?, &mut text);
        text.truncate(got);
        let end = text.iter().position(|b| *b == 0).unwrap_or(text.len());
        text.truncate(end);
        Some(text)
    };
    let (mut low, mut high) = (0, names.len());
    while low < high {
        let middle = (low + high) / 2;
        match name_at(middle)?.as_slice().cmp(name.as_bytes()) {
            std::cmp::Ordering::Less => low = middle + 1,
            std::cmp::Ordering::Greater => high = middle,
            std::cmp::Ordering::Equal => {
                let ordinal = mem.read_u16(at(ordinals.checked_add(middle as u32 * 2)?)?).ok()?;
                if u32::from(ordinal) >= function_count {
                    return None;
                }
                let function = functions.checked_add(u32::from(ordinal) * 4)?;
                let function = mem.read_u32(at(function)?).ok()?;
                let forwarded = (start..start.saturating_add(size)).contains(&function);
                let inside = function != 0 && u64::from(function) < module.size;
                return (!forwarded && inside).then(|| at(function))?;
            }
        }
    }
    None
}

/// A function from the table of an ELF module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElfFunction {
    pub name: String,
    pub addr: u64,
    /// The address is of code that chooses the real function when the program starts.
    pub chooses: bool,
}

/// Functions that an ELF module at `base` offers to others and that `wanted` picks, in the versions that new
/// programs get.
pub fn elf_functions(mem: &Memory, base: u64, bits: Bits, wanted: impl Fn(&str) -> bool) -> Vec<ElfFunction> {
    read_elf_functions(mem, base, bits, wanted).unwrap_or_default()
}

fn read_elf_functions(mem: &Memory, base: u64, bits: Bits, wanted: impl Fn(&str) -> bool) -> Option<Vec<ElfFunction>> {
    const PT_LOAD: u32 = 1;
    const PT_DYNAMIC: u32 = 2;
    let [strtab, symtab, strsz, versym] = [5u64, 6, 10, 0x6fff_fff0];
    const MAX_SYMBOLS: u64 = 1 << 16;
    const FUNCTION: u64 = 2;
    const CHOOSES: u64 = 10;
    let wide = bits == Bits::B64;
    let size = if wide { 8 } else { 4 };
    let word = |addr| if wide { mem.read_u64(addr).ok() } else { mem.read_u32(addr).ok().map(u64::from) };
    let field = |offset| base.checked_add(offset);
    let (table, entry, count) = if wide { (0x20, 0x36, 0x38) } else { (0x1c, 0x2a, 0x2c) };
    let vaddr = if wide { 0x10 } else { 0x08 };
    let table = field(word(field(table)?)?)?;
    let entry = u64::from(mem.read_u16(field(entry)?).ok()?);
    let (mut dynamic, mut low) = (None, u64::MAX);
    for i in 0..u64::from(mem.read_u16(field(count)?).ok()?) {
        let header = table.checked_add(i * entry)?;
        match mem.read_u32(header).ok()? {
            PT_LOAD => low = low.min(word(header.checked_add(vaddr)?)?),
            PT_DYNAMIC => dynamic = Some(word(header.checked_add(vaddr)?)?),
            _ => {}
        }
    }
    // Where the module lies relative to the addresses written in it.
    let moved = base.wrapping_sub(low & !0xfff);
    // The loader of the C library replaces offsets in this table by addresses, that of others does not.
    let address = |value: u64| if value < base { value.wrapping_add(moved) } else { value };
    let mut tags = HashMap::new();
    let mut at = dynamic?.wrapping_add(moved);
    for _ in 0..256 {
        let (tag, value) = (word(at)?, word(at.checked_add(size)?)?);
        if tag == 0 {
            break;
        }
        tags.insert(tag, value);
        at = at.checked_add(2 * size)?;
    }
    let (symbols, names) = (address(*tags.get(&symtab)?), address(*tags.get(&strtab)?));
    let names_size = (*tags.get(&strsz)?).min(16 << 20);
    let strings = mem.read_vec(names, names_size as usize).ok()?;
    // The number of symbols is not written anywhere. In practice names follow right behind them.
    let entry = if wide { 24 } else { 16 };
    let count = names.checked_sub(symbols)? / entry;
    let table = mem.read_vec(symbols, (count.min(MAX_SYMBOLS) * entry) as usize).ok()?;
    let versions = tags.get(&versym).map(|v| address(*v));
    let versions = versions.and_then(|v| mem.read_vec(v, count.min(MAX_SYMBOLS) as usize * 2).ok());
    let mut out = Vec::new();
    for (i, symbol) in table.chunks_exact(entry as usize).enumerate() {
        let number = |at: usize, len: usize| symbol[at..at + len].iter().rev().fold(0, |v, b| v << 8 | u64::from(*b));
        let (value, info, section) = if wide {
            (number(8, 8), number(4, 1), number(6, 2))
        } else {
            (number(4, 4), number(12, 1), number(14, 2))
        };
        let kind = info & 0xf;
        // The highest bit marks a version that only programs built long ago ask for.
        let old = versions.as_ref().is_some_and(|v| v[i * 2 + 1] & 0x80 != 0);
        if old || section == 0 || value == 0 || ![FUNCTION, CHOOSES].contains(&kind) {
            continue;
        }
        let name = strings.get(number(0, 4) as usize..).unwrap_or_default();
        let name = std::str::from_utf8(name.split(|b| *b == 0).next().unwrap_or_default()).unwrap_or_default();
        if wanted(name) {
            let addr = value.wrapping_add(moved);
            out.push(ElfFunction { name: name.to_owned(), addr, chooses: kind == CHOOSES });
        }
    }
    Some(out)
}

/// A part of a PE module, such as `.data`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    /// From the start of the module.
    pub offset: u64,
    pub size: u64,
    /// It is for values: the file says that it can be written and neither holds code nor runs.
    pub is_data: bool,
}

pub fn sections(mem: &Memory, module: &Module) -> Vec<Section> {
    const CODE: u64 = 0x20;
    const EXECUTE: u64 = 0x2000_0000;
    const WRITE: u64 = 0x8000_0000;
    let read = || {
        let pe = module.base.checked_add(mem.read_u32(module.base.checked_add(0x3c)?).ok()?.into())?;
        let count = mem.read_u16(pe.checked_add(6)?).ok()?.min(96);
        let table = pe.checked_add(24)?.checked_add(mem.read_u16(pe.checked_add(20)?).ok()?.into())?;
        mem.read_vec(table, usize::from(count) * 40).ok()
    };
    let Some(headers) = (module.kind == ModuleKind::Pe).then(read).flatten() else { return Vec::new() };
    let word = |h: &[u8; 40], at: usize| u64::from(u32::from_le_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]));
    let headers = headers.as_chunks::<40>().0.iter();
    headers
        .map(|h| Section {
            name: String::from_utf8_lossy(h[..8].split(|b| *b == 0).next().unwrap_or_default()).into_owned(),
            offset: word(h, 12),
            size: word(h, 8),
            is_data: word(h, 36) & (CODE | EXECUTE | WRITE) == WRITE,
        })
        .collect()
}

/// Libraries of Windows programs that nothing of a game lies in and that no game changes the rights of.
const OF_WINE: [&str; 2] = ["ntdll.dll", "kernel32.dll"];

/// Whether the rights of memory say nothing about code, because all of it can run.
///
/// Wine does that in a 32-bit program as soon as one of its modules does not say that it can do with data that cannot
/// run (`IMAGE_DLLCHARACTERISTICS_NX_COMPAT`), and it stays so until the program ends. It is seen from the values of
/// Wine's own libraries, which their files do not want to run.
pub fn all_memory_runs(maps: &[Mapping], modules: &[(&Module, &[Section])]) -> bool {
    let runs = |(module, sections): &(&Module, &[Section])| {
        let mut data = sections.iter().filter(|s| s.is_data && s.size > 0).peekable();
        data.peek().is_some()
            && data.all(|s| {
                let at = module.base.saturating_add(s.offset);
                maps.get(maps.partition_point(|m| m.end <= at)).is_some_and(|m| m.contains(at) && m.write && m.exec)
            })
    };
    let wine = |name: &str| {
        let known =
            |(m, _): &&(&Module, &[Section])| m.in_loader && m.bits == Bits::B32 && m.name.eq_ignore_ascii_case(name);
        modules.iter().find(known)
    };
    OF_WINE.iter().all(|name| wine(name).is_some_and(runs))
}

/// PE images that lie in memory of the program without being a module, as some protections load them: each start with
/// its size. Windows hands out memory at multiples of 64 kB.
pub fn images_in(mem: &Memory, maps: &[Mapping]) -> Vec<Range<u64>> {
    const GRANULARITY: u64 = 0x1_0000;
    let memory = maps.iter().filter(|m| m.read && m.write && !m.is_file() && m.end <= 1 << 32);
    let starts = memory.flat_map(|m| (m.start.next_multiple_of(GRANULARITY)..m.end).step_by(GRANULARITY as usize));
    let image = |at: u64| {
        let header = (mem.read_array::<2>(at).ok()? == *b"MZ").then(|| pe_header(mem, at))??;
        Some(at..at.saturating_add(header.size))
    };
    starts.filter_map(image).collect()
}

/// Layout of the TEB, PEB and loader entries for one bitness.
struct Layout {
    bits: Bits,
    pointer: u64,
    teb_self: u64,
    teb_peb: u64,
    peb_image: u64,
    peb_ldr: u64,
    ldr_list: u64,
    entry_base: u64,
    entry_size: u64,
    entry_full_name: u64,
    entry_base_name: u64,
}

const LAYOUT64: Layout = Layout {
    bits: Bits::B64,
    pointer: 8,
    teb_self: 0x30,
    teb_peb: 0x60,
    peb_image: 0x10,
    peb_ldr: 0x18,
    ldr_list: 0x10,
    entry_base: 0x30,
    entry_size: 0x40,
    entry_full_name: 0x48,
    entry_base_name: 0x58,
};

const LAYOUT32: Layout = Layout {
    bits: Bits::B32,
    pointer: 4,
    teb_self: 0x18,
    teb_peb: 0x30,
    peb_image: 0x08,
    peb_ldr: 0x0c,
    ldr_list: 0x0c,
    entry_base: 0x18,
    entry_size: 0x20,
    entry_full_name: 0x24,
    entry_base_name: 0x2c,
};

impl Layout {
    /// The pointer stored `offset` bytes behind `base`.
    fn ptr(&self, mem: &Memory, base: u64, offset: u64) -> Option<u64> {
        let addr = base.checked_add(offset)?;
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
                    .ptr(mem, peb, self.peb_image)
                    .is_some_and(|image| image != 0 && pe_header(mem, image).is_some())
                    && self.ptr(mem, peb, self.peb_ldr).is_some_and(|ldr| ldr != 0);
                if valid {
                    return Some(peb);
                }
            }
        }
        None
    }

    fn unicode_string(&self, mem: &Memory, entry: u64, offset: u64) -> Option<String> {
        let addr = entry.checked_add(offset)?;
        let len = mem.read_u16(addr).ok()? as usize;
        let bytes = mem.read_vec(self.ptr(mem, addr, self.pointer)?, len).ok()?;
        let units: Vec<u16> = bytes.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        Some(String::from_utf16_lossy(&units))
    }

    fn collect(&self, mem: &Memory, maps: &[Mapping], out: &mut HashMap<u64, LoaderEntry>) -> Option<()> {
        let peb = self.find_peb(mem, maps)?;
        let head = self.ptr(mem, peb, self.peb_ldr)?.checked_add(self.ldr_list)?;
        let mut entry = self.ptr(mem, head, 0)?;
        // The list may change while we read it, hence a fixed cap.
        for _ in 0..4096 {
            if entry == head || entry == 0 {
                break;
            }
            let base = self.ptr(mem, entry, self.entry_base)?;
            let name = self.unicode_string(mem, entry, self.entry_base_name).unwrap_or_default();
            let path = self.unicode_string(mem, entry, self.entry_full_name).unwrap_or_default();
            let size = entry.checked_add(self.entry_size).and_then(|at| mem.read_u32(at).ok()).unwrap_or(0).into();
            out.insert(base, LoaderEntry { name, path, size, bits: self.bits });
            entry = self.ptr(mem, entry, 0)?;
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
    [&LAYOUT32, &LAYOUT64].into_iter().find_map(|l| l.find_peb(mem, maps).and_then(|peb| l.ptr(mem, peb, l.peb_image)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maps::parse;

    #[test]
    fn libraries_of_the_system_are_not_of_the_game() {
        let system = |kind, path: &str, program: &str, native| {
            let name = path.rsplit(['/', '\\']).next().unwrap().to_owned();
            let (base, size, bits) = (0, 0, Bits::B64);
            Module { name, path: path.into(), base, size, kind, bits, in_loader: true }.is_system(program, native)
        };
        let windows = |path| system(ModuleKind::Pe, path, r"Z:\games\Some Game\Game.exe", false);
        for path in [
            r"C:\windows\system32\kernel32.dll",
            r"C:\Windows\SysWOW64\user32.dll",
            "/home/me/pfx/drive_c/windows/system32/nvcuda.dll",
            "/usr/lib/wine/x86_64-windows/ntdll.dll",
            "/opt/Proton/files/lib64/wine/dxvk/d3d11.dll",
            r"Z:\games\Some Game\d3d9.dll",
            r"Z:\games\Some Game\nvapi64.dll",
        ] {
            assert!(windows(path), "{path}");
        }
        for path in [
            r"Z:\games\Some Game\engine.dll",
            "/games/Some Game/bin/client.dll",
            r"Z:\home\windows\Some Game\engine.dll",
            "/home/wine/games/engine.dll",
            "",
        ] {
            assert!(!windows(path), "{path}");
        }
        assert!(system(ModuleKind::Elf, "/games/Some Game/libfoo.so", r"Z:\games\Some Game\Game.exe", false));

        let native = |path| system(ModuleKind::Elf, path, "/games/some game/run", true);
        for path in ["/usr/lib/libc.so.6", "/lib64/ld-linux-x86-64.so.2", "/run/host/usr/lib/libGLX_nvidia.so.0"] {
            assert!(native(path), "{path}");
        }
        assert!(native("/home/me/Steam/ubuntu12_32/steam-runtime/usr/lib/libz.so.1"));
        assert!(native("/home/me/Steam/ubuntu12_64/gameoverlayrenderer.so"));
        assert!(!native("/games/some game/bin/libengine.so") && !native("/games/shared/libengine.so"));
        let packaged = |path| system(ModuleKind::Elf, path, "/usr/lib/some-game/run", true);
        assert!(!packaged("/usr/lib/some-game/libengine.so") && packaged("/usr/lib/some-game-2/libengine.so"));
    }

    /// A file in RAM stands in for the memory of a program with broken or hostile headers.
    fn memory(name: &str, parts: &[(u64, &[u8])]) -> Memory {
        let name = std::ffi::CString::new(name).unwrap();
        // SAFETY: name is a valid C string and nobody else owns the returned fd.
        let file = unsafe {
            let fd = libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC);
            assert!(fd >= 0);
            <File as std::os::fd::FromRawFd>::from_raw_fd(fd)
        };
        file.set_len(0x4000).unwrap();
        for (at, bytes) in parts {
            file.write_all_at(bytes, *at).unwrap();
        }
        Memory::from_fd(0, file.into())
    }

    #[test]
    fn header_addresses_do_not_overflow() {
        let mem = memory("empty", &[]);
        for base in [u64::MAX, u64::MAX - 0x3c, u64::MAX - 0x40] {
            assert!(pe_header(&mem, base).is_none());
            assert!(elf_size(&mem, base, Bits::B64).is_none());
            assert!(LAYOUT64.ptr(&mem, base, 0x40).is_none());
            assert!(LAYOUT32.unicode_string(&mem, base, 0x40).is_none());
        }
    }

    #[test]
    fn elf_with_extreme_offsets_keeps_the_mapped_size() {
        let maps = parse("1000-2000 r--p 0 0:0 7 /lib/bad.so\n");
        let max = u64::MAX.to_le_bytes();
        // The program header table lies past the end of the address space.
        let far_table = memory("far-table", &[(0x1000, b"\x7fELF\x02"), (0x1020, &max), (0x1038, &[1])]);
        // A segment so large that the end of the module does not fit into 64 bits.
        let (table, entry, huge) = (0x40u64.to_le_bytes(), [56u8, 0], (u64::MAX - 0xfff).to_le_bytes());
        let huge_segment = memory(
            "huge-segment",
            &[
                (0x1000, b"\x7fELF\x02"),
                (0x1020, &table),
                (0x1036, &entry),
                (0x1038, &[1]),
                (0x1040, &[1]),
                (0x1068, &huge),
            ],
        );
        for mem in [far_table, huge_segment] {
            assert_eq!(list(&mem, &maps)[0].size, 0x1000);
        }
    }

    #[test]
    fn finds_functions_of_its_own_libraries() {
        let pid = std::process::id() as i32;
        let mem = Memory::open(pid).unwrap();
        let maps = crate::maps::read(pid).unwrap();
        let modules = list(&mem, &maps);
        let library = modules.iter().find(|m| m.name.starts_with("libc.so")).unwrap();
        let names = ["nanosleep", "pthread_cond_timedwait"];
        let found = elf_functions(&mem, library.base, Bits::B64, |n| names.contains(&n));
        let real = [libc::nanosleep as *const () as u64, libc::pthread_cond_timedwait as *const () as u64];
        for (name, addr) in names.iter().zip(real) {
            let same: Vec<_> = found.iter().filter(|f| f.name == *name).collect();
            assert!(matches!(same[..], [f] if f.addr == addr && !f.chooses), "{name} {same:?}");
        }
        let vdso = maps.iter().find(|m| m.path == "[vdso]").unwrap();
        assert_eq!(elf_functions(&mem, vdso.start, Bits::B64, |n| n == "__vdso_gettimeofday").len(), 1);
        assert!(elf_functions(&mem, vdso.start + 0x10, Bits::B64, |_| true).is_empty());
    }

    /// The sections of Wine's own libraries tell whether rights say something, and one of them alone does not.
    #[test]
    fn a_program_whose_data_can_run_is_known_by_the_libraries_of_wine() {
        let module = |name: &str, base: u64| Module {
            name: name.into(),
            path: String::new(),
            base,
            size: 0x3000,
            kind: ModuleKind::Pe,
            bits: Bits::B32,
            in_loader: true,
        };
        let section = |offset, is_data| Section { name: "x".into(), offset, size: 0x1000, is_data };
        let sections = [section(0x1000, false), section(0x2000, true)];
        let (ntdll, kernel) = (module("ntdll.dll", 0x10000), module("KERNEL32.dll", 0x20000));
        let both = [(&ntdll, &sections[..]), (&kernel, &sections[..])];
        let maps = |first: &str, second: &str| {
            parse(&format!(
                "10000-12000 r-xp 0 0:0 0\n12000-13000 {first} 0 0:0 0\n20000-22000 r-xp 0 0:0 0\n22000-23000 {second} 0 0:0 0\n"
            ))
        };
        assert!(all_memory_runs(&maps("rwxp", "rwxp"), &both));
        for (first, second) in [("rw-p", "rw-p"), ("rwxp", "rw-p"), ("rw-p", "rwxp")] {
            assert!(!all_memory_runs(&maps(first, second), &both));
        }
        assert!(!all_memory_runs(&maps("rwxp", "rwxp"), &both[..1]), "one is missing");
        let wide = Module { bits: Bits::B64, ..kernel.clone() };
        assert!(!all_memory_runs(&maps("rwxp", "rwxp"), &[both[0], (&wide, &sections[..])]));
        let foreign = Module { in_loader: false, ..kernel.clone() };
        assert!(!all_memory_runs(&maps("rwxp", "rwxp"), &[both[0], (&foreign, &sections[..])]));
        assert!(!all_memory_runs(&maps("rwxp", "rwxp"), &[both[0], (&kernel, &sections[..1])]), "nothing to see");
    }

    #[test]
    fn exports_outside_of_the_module_are_not_found() {
        let base = 0x1000u64;
        // A table with one function, whose place and number are given.
        let function = |place: u32, ordinal: u16| {
            let numbers = |values: &[u32]| values.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
            let directory = numbers(&[1, 1, 0x340, 0x348, 0x350]);
            memory(
                "exports",
                &[
                    (base, b"MZ"),
                    (base + 0x3c, &[0x80]),
                    (base + 0x80, b"PE\0\0"),
                    (base + 0x80 + 24, &0x10bu16.to_le_bytes()),
                    (base + 0x80 + 24 + 96, &numbers(&[0x300, 0x40])),
                    (base + 0x300 + 20, &directory),
                    (base + 0x340, &numbers(&[place])),
                    (base + 0x348, &numbers(&[0x360])),
                    (base + 0x350, &ordinal.to_le_bytes()),
                    (base + 0x360, b"Function\0"),
                ],
            )
        };
        let module = Module {
            name: "a.dll".into(),
            path: String::new(),
            base,
            size: 0x2000,
            kind: ModuleKind::Pe,
            bits: Bits::B32,
            in_loader: true,
        };
        let maps = parse("1000-2000 r--p 0 0:0 0\n2000-3000 r-xp 0 0:0 0\n");
        let find = |mem: &Memory| (export(mem, &module, "Function"), code_export(mem, &maps, &module, "Function"));
        assert_eq!(find(&function(0x1800, 0)), (Some(0x2800), Some(0x2800)));
        assert_eq!(find(&function(0x800, 0)), (Some(0x1800), None), "not in memory that can run");
        for (place, ordinal) in [(0x2000, 0), (u32::MAX, 0), (0, 0), (0x1800, 1), (0x1800, u16::MAX)] {
            assert_eq!(find(&function(place, ordinal)), (None, None), "{place:x} {ordinal}");
        }
    }

    #[test]
    fn teb_with_an_extreme_peb_is_skipped() {
        let maps = parse("1000-2000 rw-p 0 0:0 0\n1000-2000 r-xp 0 0:0 7 /wine/ntdll.so\n");
        let peb = (u64::MAX - 8).to_le_bytes();
        let mem = memory("teb", &[(0x1030, &0x1000u64.to_le_bytes()), (0x1060, &peb)]);
        assert!(LAYOUT64.find_peb(&mem, &maps).is_none());
        assert!(loader_entries(&mem, &maps).is_empty());
    }

    #[test]
    fn wine_slack_uses_only_reserved_space_behind_a_module() {
        let space = |end| CodeSpace { bits: Bits::B32, module_ends: vec![end], wine_allocate: None };
        let maps = parse("400000-40a000 r-xp 0 0:0 7 /g.exe\n40a000-900000 ---p 0 0:0 0\n");
        assert_eq!(space(0x40a000).wine_slack(&maps, 0x1000), Some(0x40a000));
        assert_eq!(space(0x40a000).wine_slack(&maps, 0x7000), None);
        assert_eq!(space(0x400000).wine_slack(&maps, 0x1000), None);
        assert_eq!(space(u64::MAX - 0xfff).wine_slack(&maps, 0x1000), None);
        assert_eq!(space(0x40a000).wine_slack(&maps, u64::MAX), None);
        let used = parse("400000-40a000 r-xp 0 0:0 7 /g.exe\n40a000-40b000 rwxp 0 0:0 0\n40b000-900000 ---p 0 0:0 0\n");
        assert_eq!(space(0x40a000).wine_slack(&used, 0x1000), Some(0x40b000));
        assert!(space(0x40a000).used_slack(&used).eq(std::iter::once(0x40a000..0x40b000)));
        assert_eq!(space(0x40a000).used_slack(&maps).count(), 0);
    }
}
