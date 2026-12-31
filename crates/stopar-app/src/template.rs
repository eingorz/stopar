//! A script that changes one instruction: a pattern that finds it again, memory for new code, a jump there and
//! back, and the original bytes.

use crate::{
    memory::CodeLine,
    script::{MANY, View},
};
use stopar_asm::{Area, Pattern, assemble, lasting_bytes};
use stopar_target::Bits;

/// A jump to memory near the game.
const JUMP: usize = 5;
/// Longest pattern that is offered. A longer one would hardly be more unique.
const MAX_PATTERN: usize = 80;

/// The code around the instruction, starting with it.
pub(crate) struct Around<'a> {
    pub lines: &'a [CodeLine],
    /// The lines before it.
    pub before: &'a [CodeLine],
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

fn pattern_text(pattern: &Pattern) -> String {
    let byte = |(b, mask): &(u8, u8)| if *mask == 0 { "??".into() } else { format!("{b:02X}") };
    pattern.iter().map(byte).collect::<Vec<_>>().join(" ")
}

/// Text of the script, or why there cannot be one.
pub(crate) fn template(view: &View, code: &Around) -> Result<String, String> {
    let first = &code.lines[0];
    let bits = stopar_bits(view.bits);
    let mut replaced: Vec<&CodeLine> = Vec::new();
    let mut len = 0;
    for line in code.lines {
        if len >= JUMP {
            break;
        }
        if !line.readable() || line.flow == stopar_asm::Flow::Invalid {
            return Err("there is no code for a script here".into());
        }
        if line.patched {
            return Err("the code here is already changed, take that back first".into());
        }
        len += line.bytes.len();
        replaced.push(line);
    }
    if len < JUMP {
        return Err("there is no code for a script here".into());
    }
    let is_address = |value: u64| view.places.module(value).is_some();
    let lasting = |line: &CodeLine| lasting_bytes(&line.bytes, line.addr, bits, is_address);
    let moved = |line: &CodeLine| lasting(line).is_none_or(|p| p.iter().any(|(_, mask)| *mask == 0));

    let place = match &first.module {
        Some((module, _)) if view.places.program().is_some_and(|m| m.name == **module) => Some("$process".to_owned()),
        Some((module, _)) => Some(module.to_string()),
        None => None,
    };
    let area = place.as_ref().map_or(Area::Everywhere, |module| Area::Module(module.clone()));
    let scan = |name: &str, pattern: &Pattern| match &place {
        Some(module) => format!("aobscanmodule({name},{module},{})", pattern_text(pattern)),
        None => format!("aobscan({name},{})", pattern_text(pattern)),
    };
    let (mut find, mut also) = (String::new(), String::new());
    if let Some((pattern, offset)) = unique(view, &area, code, &lasting) {
        if offset == 0 {
            find = scan("hit", &pattern);
        } else {
            // The instruction itself is not unique, so the pattern starts before it.
            also = format!("define(hit,around+{offset:X})\n\n");
            find = scan("around", &pattern);
        }
    }
    let symbol = if also.is_empty() { "hit" } else { "around" };
    if find.is_empty() {
        let Some((module, offset)) = &first.module else {
            return Err("no pattern of this code is unique, so a script could not find it again".into());
        };
        // Better than nothing, and the bytes are checked at least.
        also = format!(
            "// No pattern of this code is unique. This address works only until an update of the game.\n\
             define(hit,\"{module}\"+{offset:X})\n\n"
        );
        let bytes: Vec<u8> = replaced.iter().flat_map(|l| l.bytes.clone()).collect();
        find = format!("assert(hit,{})", hex(&bytes));
    }

    let mut body = String::new();
    let mut offset = 0;
    for line in &replaced {
        let text = line.text();
        let again = assemble(&text, line.addr, view);
        body += &match () {
            () if moved(line) => match offset {
                0 => format!("  reassemble(hit) // {text}\n"),
                _ => format!("  reassemble(hit+{offset:X}) // {text}\n"),
            },
            () if again.is_ok_and(|b| b == line.bytes) => format!("  {text}\n"),
            () => format!("  db {} // {text}\n", hex(&line.bytes)),
        };
        offset += line.bytes.len();
    }
    let interior = first.addr + 1..first.addr + len as u64;
    let jumps = code.before.iter().chain(&code.lines[replaced.len()..]);
    let warning = jumps
        .filter(|l| l.target.is_some_and(|t| interior.contains(&t)))
        .map(|l| format!("  // Careful: the jump at {} leads into the code that is replaced here.\n", address(l)));
    let warning: String = warning.take(3).collect();
    // Bytes with addresses may be different after a restart, so they are kept in the memory of the script.
    let backup = replaced.iter().any(|l| moved(l) && view.bits == Bits::B32);
    let (keep, original, symbols) = if backup {
        (format!("\nbackup:\n  readmem(hit,{len})\n"), format!("readmem(backup,{len})"), format!("{symbol} backup"))
    } else {
        let bytes: Vec<u8> = replaced.iter().flat_map(|l| l.bytes.clone()).collect();
        (String::new(), format!("db {}", hex(&bytes)), symbol.to_owned())
    };
    let labels = if backup { "label(return)\nlabel(backup)" } else { "label(return)" };
    let nops = if len > JUMP { format!("\n  nop {:X}", len - JUMP) } else { String::new() };
    let near = if also.contains("around") { "around" } else { "hit" };
    let registers: String = symbols.split(' ').map(|s| format!("registersymbol({s})\n")).collect();
    let unregisters: String = symbols.split(' ').map(|s| format!("unregistersymbol({s})\n")).collect();
    let (registers, unregisters) =
        if find.starts_with("assert") && !backup { (String::new(), String::new()) } else { (registers, unregisters) };
    Ok(format!(
        "// {}\n{also}[ENABLE]\n{find}\nalloc(mem,$1000,{near})\n{labels}\n{registers}\n\
         mem:\n  // your code goes here\n{body}  jmp return\n{keep}\nhit:\n{warning}  jmp mem{nops}\nreturn:\n\n\
         [DISABLE]\nhit:\n  {original}\n\n{unregisters}dealloc(mem)\n",
        address(first)
    ))
}

fn address(line: &CodeLine) -> String {
    match &line.module {
        Some((module, offset)) => format!("{module}+{offset:X}"),
        None => format!("{:X}", line.addr),
    }
}

fn stopar_bits(bits: Bits) -> stopar_asm::Bits {
    crate::memory::asm_bits(bits)
}

/// A pattern that is only at this place, and how far behind its start the instruction is. It grows instruction
/// by instruction, first behind the wanted one, then also before it.
fn unique(
    view: &View,
    area: &Area,
    code: &Around,
    lasting: &dyn Fn(&CodeLine) -> Option<Pattern>,
) -> Option<(Pattern, usize)> {
    let mut pattern = Pattern::new();
    // Places of the shorter pattern; a longer one can only be at some of them.
    let mut places: Option<Vec<u64>> = None;
    let narrow = |pattern: &Pattern, places: &mut Option<Vec<u64>>, moved: u64| {
        let known = pattern.iter().filter(|(_, mask)| *mask != 0).count();
        if known < JUMP {
            return false;
        }
        let found = match places.take() {
            Some(places) => {
                let fits = |at: &u64| {
                    let bytes = view.memory.read_vec(*at, pattern.len()).unwrap_or_default();
                    bytes.len() == pattern.len() && bytes.iter().zip(pattern).all(|(b, (p, m))| b & m == *p)
                };
                places.into_iter().filter_map(|at| at.checked_sub(moved)).filter(fits).collect()
            }
            None => view.find(area, pattern, MANY).unwrap_or_default(),
        };
        // With so many places the list is not complete.
        let done = found.len() == 1;
        if found.len() < MANY {
            *places = Some(found);
        }
        done
    };
    for line in code.lines.iter().take_while(|l| l.readable()) {
        let Some(more) = lasting(line) else { break };
        if pattern.len() + more.len() > MAX_PATTERN {
            break;
        }
        pattern.extend(more);
        if narrow(&pattern, &mut places, 0) {
            while pattern.last().is_some_and(|(_, mask)| *mask == 0) {
                pattern.pop();
            }
            return Some((pattern, 0));
        }
    }
    let mut offset = 0;
    for line in code.before.iter().rev().take_while(|l| l.readable()) {
        let more = lasting(line)?;
        if pattern.len() + more.len() > 2 * MAX_PATTERN {
            return None;
        }
        offset += more.len();
        let moved = more.len() as u64;
        pattern.splice(..0, more);
        if narrow(&pattern, &mut places, moved) {
            return Some((pattern, offset));
        }
    }
    None
}
