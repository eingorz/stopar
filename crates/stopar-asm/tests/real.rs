//! Real code compared with `objdump`, and random bytes.

use iced_x86::{Decoder, DecoderOptions, InstructionInfoFactory, OpAccess, OpKind, Register};
use std::{
    collections::{BTreeMap, HashSet},
    process::Command,
    thread,
};
use stopar_asm::{
    Area, Bits, Code, Flow, Game, Moment, Pattern, Registers, Sure, accessor, assemble, disassemble, needed,
    starts_before,
};
use stopar_testprogs as programs;

struct Known {
    addr: u64,
    bytes: Vec<u8>,
    mnemonic: String,
    target: Option<u64>,
}

/// Runs of instructions without gaps, as `objdump` reads them. `None` when it is missing or does not know
/// the format.
fn objdump(program: &str) -> Option<Vec<Vec<Known>>> {
    let out = Command::new("objdump").args(["-d", "-w", "-M", "intel", program]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut runs: Vec<Vec<Known>> = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut fields = line.split('\t');
        let addr = fields.next().and_then(|f| u64::from_str_radix(f.trim().strip_suffix(':')?, 16).ok());
        let (Some(addr), Some(bytes), Some(text)) = (addr, fields.next(), fields.next()) else { continue };
        let bytes: Vec<u8> = bytes.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
        // They write useless prefixes as words of their own.
        let useless = |w: &&str| ["cs", "ds", "es", "ss", "data16", "addr32"].contains(w) || w.starts_with("rex");
        let mut words = text.split_whitespace().skip_while(useless);
        let mnemonic = words.next().unwrap_or_default().to_owned();
        let target = words.next().and_then(|w| u64::from_str_radix(w.trim_start_matches("0x"), 16).ok());
        let target = target.filter(|_| mnemonic.starts_with('j') || mnemonic == "call");
        let goes_on = runs.last().and_then(|r| r.last()).is_some_and(|k| k.addr + k.bytes.len() as u64 == addr);
        if !goes_on {
            runs.push(Vec::new());
        }
        runs.last_mut().unwrap().push(Known { addr, bytes, mnemonic, target });
    }
    Some(runs)
}

fn programs() -> Vec<(&'static str, Bits)> {
    let all = [
        (programs::linux64(), Bits::B64),
        (programs::linux32(), Bits::B32),
        (programs::win64(), Bits::B64),
        (programs::win32(), Bits::B32),
    ];
    all.into_iter().filter_map(|(p, bits)| Some((p.ok()?, bits))).collect()
}

struct Run {
    start: u64,
    code: Vec<u8>,
    known: Vec<Known>,
}

impl Code for Run {
    fn read(&self, addr: u64, buf: &mut [u8]) -> usize {
        let Some(at) = addr.checked_sub(self.start).filter(|at| *at < self.code.len() as u64) else { return 0 };
        let rest = &self.code[at as usize..];
        let len = buf.len().min(rest.len());
        buf[..len].copy_from_slice(&rest[..len]);
        len
    }
}

/// Everything `objdump` finds in the test programs and in the C library, which has far more code.
fn real_code() -> Vec<(String, Bits, Vec<Run>)> {
    let mut files: Vec<(String, Bits)> = programs().into_iter().map(|(p, b)| (p.to_owned(), b)).collect();
    for (libc, bits) in [
        ("/usr/lib/libc.so.6", Bits::B64),
        ("/lib/x86_64-linux-gnu/libc.so.6", Bits::B64),
        ("/usr/lib32/libc.so.6", Bits::B32),
    ] {
        if std::path::Path::new(libc).exists() {
            files.push((libc.to_owned(), bits));
        }
    }
    let read = |(file, bits): (String, Bits)| {
        let runs = objdump(&file)?.into_iter().map(|known| Run {
            start: known[0].addr,
            code: known.iter().flat_map(|k| k.bytes.clone()).collect(),
            known,
        });
        Some((file, bits, runs.collect()))
    };
    files.into_iter().filter_map(read).collect()
}

/// Names that differ only by habit.
fn same_name(ours: &str, theirs: &str) -> bool {
    let last = ours.rsplit(' ').next().unwrap_or(ours);
    let plain = |name: &str| {
        let name = name.strip_suffix(".s").unwrap_or(name);
        match name {
            "movabs" => "mov".to_owned(),
            "xchg" | "pause" => "nop".into(),
            "jz" => "je".into(),
            "jnz" => "jne".into(),
            other => other.to_owned(),
        }
    };
    // Prefixes such as "rep" or "lock" are the first word there.
    plain(last) == plain(theirs) || ours.starts_with(theirs) || theirs.starts_with(last)
}

#[test]
fn agrees_with_objdump() {
    let all = real_code();
    if all.is_empty() {
        eprintln!("skipped: objdump is missing");
        return;
    }
    for (file, bits, runs) in all {
        let (mut count, mut other_names) = (0, BTreeMap::new());
        let (mut other_borders, mut backwards, mut wrong_before) = (Vec::new(), 0, 0);
        for run in &runs {
            let lines = disassemble(&run.code, run.start, bits, usize::MAX);
            assert_eq!(lines.iter().map(|l| l.len).sum::<usize>(), run.code.len());
            let ours: BTreeMap<u64, _> = lines.iter().map(|l| (l.addr, l)).collect();
            for (i, known) in run.known.iter().enumerate() {
                // The program they mark as unknown is the end of a table or of the code.
                if known.mnemonic.contains("bad") {
                    continue;
                }
                count += 1;
                let Some(line) = ours.get(&known.addr).filter(|l| l.len == known.bytes.len()) else {
                    other_borders.push(known.addr);
                    continue;
                };
                if !same_name(&line.mnemonic, &known.mnemonic) {
                    *other_names.entry((line.mnemonic.clone(), known.mnemonic.clone())).or_insert(0) += 1;
                }
                if let (Some(target), true) = (known.target, line.flow != Flow::Next) {
                    assert_eq!(line.target, Some(target), "{file} {:x}", known.addr);
                }
                // The way back, from the last kilobyte before each instruction.
                if i > 0 && i % 7 == 0 {
                    let end = (known.addr - run.start) as usize;
                    let code = &run.code[end.saturating_sub(needed(5))..end];
                    let expected = &run.known[i.saturating_sub(5)..i];
                    let starts = starts_before(code, known.addr, bits, 5);
                    backwards += 1;
                    wrong_before += usize::from(starts.last() != expected.last().map(|k| &k.addr));
                }
            }
        }
        let named: usize = other_names.values().sum();
        let name = file.rsplit('/').next().unwrap();
        println!(
            "{name} {bits:?}: {count} instructions, {} other borders, {named} other names, {wrong_before} of \
             {backwards} wrong backwards",
            other_borders.len(),
        );
        println!("{other_names:?}");
        assert!(count > 300);
        assert!(other_borders.len() * 2000 <= count, "{other_borders:x?}");
        assert!(named * 200 <= count, "{other_names:?}");
        assert!(wrong_before * 200 <= backwards, "{wrong_before} of {backwards}");
    }
}

/// Random registers for each instruction that touches memory; the one found must be the right one.
#[test]
fn finds_the_instruction_that_touched_memory() {
    let mut random = Random(7);
    for (file, bits, runs) in real_code() {
        let (mut tried, mut likely, mut wrong_likely, mut missed) = (0, 0, 0, 0);
        for run in &runs {
            let number = if bits == Bits::B64 { 64 } else { 32 };
            for known in run.known.iter().skip(20).step_by(3) {
                let mut decoder = Decoder::with_ip(number, &known.bytes, known.addr, DecoderOptions::NONE);
                let instruction = decoder.decode();
                if instruction.is_invalid() || !instruction.op_kinds().any(|k| k == OpKind::Memory) {
                    continue;
                }
                let mut general = [0; 16];
                general.fill_with(|| random.next() >> if bits == Bits::B64 { 17 } else { 33 });
                let mut factory = InstructionInfoFactory::new();
                let info = factory.info(&instruction);
                let register = |r: Register| (r.full_register() as usize).wrapping_sub(Register::RAX as usize);
                let changes = |a: OpAccess| !matches!(a, OpAccess::Read | OpAccess::CondRead);
                let overwrites =
                    info.used_registers().iter().any(|r| changes(r.access()) && register(r.register()) < 16);
                let Some(memory) = info.used_memory().first() else { continue };
                let writes = matches!(memory.access(), OpAccess::Write | OpAccess::ReadWrite);
                if !writes && memory.access() != OpAccess::Read || memory.memory_size().size() == 0 {
                    continue;
                }
                let get = |r: Register, _: usize, _: usize| match r {
                    Register::DS | Register::SS | Register::ES | Register::CS => Some(0),
                    r => general.get(register(r)).copied(),
                };
                let Some(addr) = memory.virtual_address(0, get) else { continue };
                tried += 1;
                general[4] = general[4].wrapping_add_signed(instruction.stack_pointer_increment().into());
                let registers = Registers { general, flags: 0 };
                let next = known.addr + known.bytes.len() as u64;
                let moment = Moment { next, registers: &registers, stack: &[], addr, len: 1, writes };
                match accessor(run, &moment, bits) {
                    Some(found) if found.sure == Sure::Yes => {
                        assert_eq!(found.addr, known.addr, "{file} {} {overwrites}", instruction);
                    }
                    Some(found) => {
                        likely += 1;
                        wrong_likely += usize::from(found.addr != known.addr);
                    }
                    None => missed += 1,
                }
            }
        }
        let name = file.rsplit('/').next().unwrap();
        println!("{name}: {tried} accesses, {likely} not certain ({wrong_likely} of them wrong), {missed} not found");
        assert!(tried > 40 && likely * 20 <= tried && missed * 100 <= tried, "{tried} {likely} {missed}");
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

/// A megabyte of nonsense: every byte belongs to exactly one line, and nothing panics or loops.
#[test]
fn random_bytes() {
    let mut random = Random(1);
    for round in 0..256u64 {
        let code: Vec<u8> = (0..512).flat_map(|_| random.next().to_le_bytes()).collect();
        for bits in [Bits::B64, Bits::B32] {
            // Also across the end of the address space.
            for addr in [0, 0x1_4000_0000, u64::MAX - 100, 0xffff_ffc0] {
                let lines = disassemble(&code, addr, bits, usize::MAX);
                let mut at = 0;
                for line in &lines {
                    assert_eq!(line.addr, addr.wrapping_add(at));
                    assert!((1..=15).contains(&line.len) && !line.mnemonic.is_empty());
                    at += line.len as u64;
                }
                assert_eq!(at, code.len() as u64);
            }
            let end = 0x1_4000_0000 + round;
            let starts = starts_before(&code, end, bits, 40);
            assert!(starts.len() == 40 && starts.is_sorted_by(|a, b| a < b) && starts[39] < end, "{starts:x?}");
            let mut general = [0; 16];
            general.fill_with(|| end + random.next() % 64);
            let registers = Registers { general, flags: random.next() };
            let code = Run { start: 0x1000, code: code.clone(), known: Vec::new() };
            for at in 0..64 {
                let (next, stack) = (0x1000 + at * 61, [0x1000 + random.next() % 5000]);
                let moment =
                    Moment { next, registers: &registers, stack: &stack, addr: end, len: 8, writes: at % 2 == 0 };
                if let Some(found) = accessor(&code, &moment, bits) {
                    assert!(found.reads || found.writes);
                }
            }
        }
    }
}

/// Only numbers, no names.
struct Plain(Bits);

impl Game for Plain {
    fn bits(&self) -> Bits {
        self.0
    }

    fn name(&self, _: &str) -> Option<u64> {
        None
    }

    fn read(&self, _: u64, _: usize) -> Option<Vec<u8>> {
        None
    }

    fn is_code(&self, _: u64) -> bool {
        false
    }

    fn scan(&self, _: &Area, _: &Pattern) -> Result<Vec<u64>, String> {
        Ok(Vec::new())
    }
}

/// Text of `objdump` as a script would have it, or `None` for what only `objdump` writes.
fn as_script(theirs: &str) -> Option<String> {
    let text = theirs.split(['#', '<']).next().unwrap_or_default().trim();
    let words = [
        "rip", "BCST", "{", "FWORD", "ds:", "cs:", "ss:", "es:", "*1", "eiz", "riz", ".s", "PTR 0x", "data16", "rex",
        "notrack", "addr32", "addr16", "movs ", "stos ", "scas ", "lods ", "cmps ", "bnd",
    ];
    (!words.iter().any(|w| text.contains(w))).then(|| text.to_owned())
}

/// Each instruction is translated from its text again, from ours and from that of `objdump`. The result has to do
/// the same, even where there are more ways to write it as bytes.
#[test]
fn text_becomes_the_same_instruction() {
    let texts = |file: &str| -> BTreeMap<u64, String> {
        let out = Command::new("objdump").args(["-d", "-w", "-M", "intel", "--no-show-raw-insn", file]).output();
        let out = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let line = |l: &str| {
            let (addr, text) = l.split_once(":\t")?;
            Some((u64::from_str_radix(addr.trim(), 16).ok()?, text.trim().to_owned()))
        };
        out.lines().filter_map(line).collect()
    };
    let check = |file: &str, bits: Bits, runs: &[Run]| {
        let (game, theirs) = (Plain(bits), texts(file));
        let (mut seen, mut count, mut same_length, mut from_theirs) = (HashSet::new(), 0, 0, 0);
        let mut failed: BTreeMap<String, String> = BTreeMap::new();
        let (mut unsupported, mut lines_of) = (0, 0);
        for run in runs {
            for line in disassemble(&run.code, run.start, bits, usize::MAX) {
                let at = (line.addr - run.start) as usize;
                let bytes = &run.code[at..at + line.len];
                if line.flow == Flow::Invalid || !seen.insert(bytes) {
                    continue;
                }
                // AVX-512 and marks for jumps are not supported.
                lines_of += 1;
                let evex = bytes.contains(&0x62) && line.mnemonic.starts_with('v')
                    || line.mnemonic.starts_with('k')
                    || line.mnemonic.starts_with("notrack");
                if evex {
                    unsupported += 1;
                    continue;
                }
                let show = |line: &stopar_asm::Line| line.text(|a| format!("{a:X}"));
                let text = show(&line);
                let mut attempt = |source: &str| {
                    let result = assemble(source, line.addr, &game).map_err(|p| p[0].text.clone());
                    let again = result.as_ref().map(|b| show(&disassemble(b, line.addr, bits, 1)[0]));
                    // Both orders of an exchange are the same.
                    let sorted = |text: &str| {
                        let mut parts: Vec<_> = text.strip_prefix("xchg ")?.split(", ").map(str::to_owned).collect();
                        parts.sort();
                        Some(parts)
                    };
                    if again.as_ref().is_ok_and(|again| {
                        *again == text || sorted(again).is_some_and(|again| Some(again) == sorted(&text))
                    }) {
                        return result.is_ok_and(|b| b.len() <= bytes.len());
                    }
                    failed.entry(line.mnemonic.clone()).or_insert(format!("{source} -> {again:?}, was {text}"));
                    false
                };
                count += 1;
                same_length += usize::from(attempt(&text));
                if let Some(source) = theirs.get(&line.addr).and_then(|t| as_script(t)) {
                    from_theirs += 1;
                    attempt(&source);
                }
            }
        }
        let name = file.rsplit('/').next().unwrap_or(file);
        println!(
            "{name} {bits:?}: {count} different instructions, {from_theirs} also from objdump, {same_length} not \
             longer, {unsupported} of {lines_of} are AVX-512 or marked jumps, {} kinds failed: {failed:#?}",
            failed.len()
        );
        assert!(failed.is_empty(), "{failed:#?}");
    };
    let all = real_code();
    thread::scope(|scope| {
        for (file, bits, runs) in &all {
            scope.spawn(move || check(file, *bits, runs));
        }
    });
}
