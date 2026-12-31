//! Auto Assembler scripts: what they are translated to, and what is refused.

use std::collections::HashMap;
use stopar_asm::{Area, Bits, Game, Known, Linked, Pattern, Problem, Script, assemble, disassemble};

/// A game with a bit of memory.
struct Fake {
    bits: Bits,
    memory: Vec<(u64, Vec<u8>, bool)>,
    names: HashMap<&'static str, u64>,
}

impl Game for Fake {
    fn bits(&self) -> Bits {
        self.bits
    }

    fn name(&self, name: &str) -> Option<u64> {
        self.names.get(name.to_ascii_lowercase().as_str()).copied()
    }

    fn read(&self, addr: u64, len: usize) -> Option<Vec<u8>> {
        self.memory.iter().find_map(|(start, bytes, _)| {
            let at = usize::try_from(addr.checked_sub(*start)?).ok()?;
            bytes.get(at..at.checked_add(len)?).map(<[u8]>::to_vec)
        })
    }

    fn is_code(&self, addr: u64) -> bool {
        self.memory.iter().any(|(start, bytes, code)| *code && (*start..start + bytes.len() as u64).contains(&addr))
    }

    fn scan(&self, area: &Area, pattern: &Pattern) -> Result<Vec<u64>, String> {
        if let Area::Module(name) = area
            && self.name(name).is_none()
        {
            return Err(format!("{name} is not loaded"));
        }
        let fits = |w: &[u8]| pattern.iter().zip(w).all(|((byte, mask), b)| b & mask == *byte);
        let all = self.memory.iter().flat_map(|(start, bytes, _)| {
            bytes.windows(pattern.len()).enumerate().filter(|(_, w)| fits(w)).map(|(i, _)| *start + i as u64)
        });
        let inside = |at: &u64| match area {
            Area::Between(from, to) => (*from..*to).contains(at),
            _ => true,
        };
        Ok(all.filter(inside).collect())
    }
}

const CODE64: u64 = 0x1_4000_1000;

fn game64() -> Fake {
    let mut code = vec![0x90; 0x40];
    // subss xmm0, xmm6; movss [rdi+1A0], xmm0; mov rcx, rdi; ret
    code.extend([0xf3, 0x0f, 0x5c, 0xc6, 0xf3, 0x0f, 0x11, 0x87, 0xa0, 1, 0, 0, 0x48, 0x89, 0xf9, 0xc3]);
    code.extend([0xcc; 0x40]);
    let names = HashMap::from([("$process", 0x1_4000_0000), ("game.exe", 0x1_4000_0000), ("health", 0x2000_0000)]);
    Fake { bits: Bits::B64, memory: vec![(CODE64, code, true), (0x2000_0000, vec![0; 64], false)], names }
}

fn game32() -> Fake {
    let code = [&[0x8b, 0x01, 0x29, 0xd0, 0x89, 0x01, 0xc3][..], &[0xcc; 64]].concat();
    let names = HashMap::from([("$process", 0x40_0000), ("game.exe", 0x40_0000)]);
    Fake { bits: Bits::B32, memory: vec![(0x40_1000, code, true)], names }
}

fn problems(source: &str, game: &Fake) -> Vec<Problem> {
    enable(source, game).err().unwrap_or_default()
}

fn enable(source: &str, game: &Fake) -> Result<Linked, Vec<Problem>> {
    let script = Script::parse(source)?;
    let resolved = script.resolve(true, &Known::new(), game)?;
    let mut place = if game.bits == Bits::B64 { 0x1_3fff_0000 } else { 0x100_0000 };
    let mut allocated = Known::new();
    for alloc in &resolved.allocs {
        allocated.insert(alloc.name.clone(), place);
        place += 0x1000;
    }
    resolved.link(&allocated, game)
}

/// Bytes of one line at the address of the first allocation.
fn line(text: &str, bits: Bits) -> Result<Vec<u8>, String> {
    let game = if bits == Bits::B64 { game64() } else { game32() };
    let linked = enable(&format!("alloc(mem,4096)\nmem:\n{text}\n"), &game).map_err(|p| p[0].text.clone())?;
    Ok(linked.chunks.into_iter().flat_map(|c| c.bytes).collect())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

/// Bytes from the manuals and from GNU `as`.
#[test]
fn known_instructions() {
    let both = [
        ("nop", "90"),
        ("nop 3", "90 90 90"),
        ("nop, 2", "90 90"),
        ("add, eax,3e8", "05 E8 03 00 00"),
        ("cmp [esi+68] 1", "83 7E 68 01"),
        ("cmp dword ptr [esi+68] 1", "83 7E 68 01"),
        ("ret", "C3"),
        ("ret 4", "C2 04 00"),
        ("int 3", "CC"),
        ("mov eax,1", "B8 01 00 00 00"),
        ("mov eax,ebx", "8B C3"),
        ("xor eax,eax", "33 C0"),
        ("add esp,4", "83 C4 04"),
        ("add eax,3e8", "05 E8 03 00 00"),
        ("sub esp, 80", "81 EC 80 00 00 00"),
        ("cmp byte ptr [eax+32],(int)102", "80 78 32 66"),
        ("mov dword ptr [ecx+00000164],(float)5.0", "C7 81 64 01 00 00 00 00 A0 40"),
        ("mov [ebx+08],ecx", "89 4B 08"),
        ("mov [eax],10", "C7 00 10 00 00 00"),
        ("mov byte ptr [eax+00000696], c8", "C6 80 96 06 00 00 C8"),
        ("mov [esi+08],ax", "66 89 46 08"),
        ("mov al,[esi+20]", "8A 46 20"),
        ("movzx eax,byte ptr [ebx+19]", "0F B6 43 19"),
        ("movsx eax,word ptr [ecx+eax*2+0A]", "0F BF 44 41 0A"),
        ("lea eax,[eax+ecx*4]", "8D 04 88"),
        ("imul ebx, 2", "6B DB 02"),
        ("sete al", "0F 94 C0"),
        ("test al,al", "84 C0"),
        ("fld dword ptr [ebp-28]", "D9 45 D8"),
        ("fstp st(0)", "DD D8"),
        ("fstp st", "DD D8"),
        ("fstp dword ptr [esi+20]", "D9 5E 20"),
        ("faddp", "DE C1"),
        ("fcomip st(0),st(1)", "DF F1"),
        ("movss xmm0,[esi+40]", "F3 0F 10 46 40"),
        ("movss [esi+34],xmm0", "F3 0F 11 46 34"),
        ("movsd [esi+00000088],xmm0", "F2 0F 11 86 88 00 00 00"),
        ("xorps xmm6, xmm6", "0F 57 F6"),
        ("cvtsi2ss xmm0,[esi+8]", "F3 0F 2A 46 08"),
        ("vaddps ymm0,ymm1,ymm2", "C5 F4 58 C2"),
        ("lock add dword ptr [ecx],1", "F0 83 01 01"),
        ("rep movsb", "F3 A4"),
        ("repne scasb", "F2 AE"),
        ("shl eax,1", "D1 E0"),
        ("sar edx,1f", "C1 FA 1F"),
        ("cmovge eax, ecx", "0F 4D C1"),
        ("jmp eax", "FF E0"),
        ("push -1", "6A FF"),
        ("db 48 8B 05, 'AB',0", "48 8B 05 41 42 00"),
        ("dw 1234 #10", "34 12 0A 00"),
        ("dd (float)1.5, #100", "00 00 C0 3F 64 00 00 00"),
        ("dq (double)1.0", "00 00 00 00 00 00 F0 3F"),
        ("resb 3", "00 00 00"),
        ("db 1\nalign 4 cc", "01 CC CC CC"),
        ("@@:\njmp @b", "EB FE"),
        ("jmp @f\nnop 2\n@@:\nret", "EB 02 90 90 C3"),
        ("jmp short @f\n@@:", "EB 00"),
        ("jz @f\nnop\n@@:", "74 01 90"),
    ];
    for (text, expected) in both {
        for bits in [Bits::B32, Bits::B64] {
            // Registers of 32 bits in an address need a prefix there.
            let half = text.contains('[') && bits == Bits::B64;
            if half || text.contains("jmp eax") && bits == Bits::B64 {
                continue;
            }
            assert_eq!(line(text, bits).map(|b| hex(&b)).as_deref(), Ok(expected), "{text} {bits:?}");
        }
    }
    for (text, expected) in [
        ("inc eax", "40"),
        ("push eax", "50"),
        ("pushad", "60"),
        ("push [esi+3C]", "FF 76 3C"),
        ("push mem", "68 00 00 00 01"),
        ("mov eax,mem", "B8 00 00 00 01"),
        ("mov eax,[game.exe+10]", "A1 10 00 40 00"),
        ("mov [game.exe+10],ecx", "89 0D 10 00 40 00"),
        ("mov [eax+game.exe+605160],cx", "66 89 88 60 51 A0 00"),
        ("fld dword ptr [mem+20]", "D9 05 20 00 00 01"),
        ("call game.exe", "E8 FB FF 3F FF"),
        ("mov eax,fs:[18]", "64 A1 18 00 00 00"),
        ("mov ecx,[esp]", "8B 0C 24"),
        ("jecxz @f\n@@:", "E3 00"),
        ("mov [eax],FFFFFFFF", "C7 00 FF FF FF FF"),
        ("dec dword ptr [ecx+00000204]", "FF 89 04 02 00 00"),
    ] {
        assert_eq!(line(text, Bits::B32).map(|b| hex(&b)).as_deref(), Ok(expected), "{text}");
    }
    for (text, expected) in [
        ("push r12", "41 54"),
        ("push #100", "6A 64"),
        ("push 1234", "68 34 12 00 00"),
        ("mov [rcx+20],eax", "89 41 20"),
        ("mov [rcx+00000108], (float)100.0", "C7 81 08 01 00 00 00 00 C8 42"),
        ("movss [rdi+1A0], xmm0", "F3 0F 11 87 A0 01 00 00"),
        ("mov rax,mem", "48 B8 00 00 FF 3F 01 00 00 00"),
        ("mov rax,1", "48 C7 C0 01 00 00 00"),
        ("mov rcx,rdi", "48 8B CF"),
        ("mov [mem+100], rax", "48 89 05 F9 00 00 00"),
        ("cmp dword ptr [mem+100],0", "83 3D F9 00 00 00 00"),
        ("inc dword ptr [mem+8]", "FF 05 02 00 00 00"),
        ("movzx eax,byte ptr [r9+58]", "41 0F B6 41 58"),
        ("add rsp,28", "48 83 C4 28"),
        ("add dword ptr [rbp+r14+08], 1", "42 83 44 35 08 01"),
        ("mov [rax+rcx*8],rbx", "48 89 1C C8"),
        ("mov rax,[rsp+rax]", "48 8B 04 04"),
        ("movsxd rax,dword ptr [rax+38]", "48 63 40 38"),
        ("call qword ptr [rax+250]", "FF 90 50 02 00 00"),
        ("call [rax]", "FF 10"),
        ("jmp rax", "FF E0"),
        ("mov rax,gs:[60]", "65 48 8B 04 25 60 00 00 00"),
        ("cvtsi2ss xmm0,rax", "F3 48 0F 2A C0"),
        ("movdqu [rsp+10],xmm1", "F3 0F 7F 4C 24 10"),
        ("lea r8, [rsp+18]", "4C 8D 44 24 18"),
        ("mov byte ptr [r8+1],sil", "41 88 70 01"),
        ("cmp rax,-1", "48 83 F8 FF"),
        ("mov eax,[ebx]", "67 8B 03"),
        // Too far for a jump with a distance.
        ("jmp 7FF000001000", "FF 25 00 00 00 00 00 10 00 00 F0 7F 00 00"),
        ("call 7FF000001000", "FF 15 02 00 00 00 EB 08 00 10 00 00 F0 7F 00 00"),
        ("je 7FF000001000", "75 0E FF 25 00 00 00 00 00 10 00 00 F0 7F 00 00"),
        ("mov rax,[7FF000001000]", "48 A1 00 10 00 00 F0 7F 00 00"),
    ] {
        assert_eq!(line(text, Bits::B64).map(|b| hex(&b)).as_deref(), Ok(expected), "{text}");
    }
}

/// Everything besides ordinary jumps that has a distance in it, there and back between text and bytes.
#[test]
fn distances_in_all_instructions() {
    use Bits::{B32, B64};
    let there = 0x1010;
    for (bits, text, bytes) in [
        (B32, "xbegin 1010", &[0xc7, 0xf8, 0x0a, 0, 0, 0][..]),
        (B64, "xbegin 1010", &[0xc7, 0xf8, 0x0a, 0, 0, 0]),
        (B32, "jecxz 1010", &[0xe3, 0x0e]),
        (B32, "jcxz 1010", &[0x67, 0xe3, 0x0d]),
        (B64, "jrcxz 1010", &[0xe3, 0x0e]),
        (B64, "jecxz 1010", &[0x67, 0xe3, 0x0d]),
        (B32, "loop 1010", &[0xe2, 0x0e]),
        (B32, "loope 1010", &[0xe1, 0x0e]),
        (B32, "loopne 1010", &[0xe0, 0x0e]),
        (B32, "loop 1010, cx", &[0x67, 0xe2, 0x0d]),
        (B32, "loope 1010, cx", &[0x67, 0xe1, 0x0d]),
        (B32, "loopne 1010, cx", &[0x67, 0xe0, 0x0d]),
        (B64, "loop 1010", &[0xe2, 0x0e]),
        (B64, "loope 1010", &[0xe1, 0x0e]),
        (B64, "loopne 1010", &[0xe0, 0x0e]),
        (B64, "loop 1010, ecx", &[0x67, 0xe2, 0x0d]),
        (B64, "loope 1010, ecx", &[0x67, 0xe1, 0x0d]),
        (B64, "loopne 1010, ecx", &[0x67, 0xe0, 0x0d]),
    ] {
        let game = if bits == B64 { game64() } else { game32() };
        assert_eq!(assemble(text, 0x1000, &game).as_deref(), Ok(bytes), "{text} {bits:?}");
        let lines = disassemble(bytes, 0x1000, bits, 2);
        assert_eq!((lines.len(), lines[0].target), (1, Some(there)), "{text} {bits:?}");
        assert_eq!(lines[0].text(|a| format!("{a:X}")), text, "{bits:?}");
    }
    // The usual counter may be written too, and `xbegin` also reaches back.
    for (bits, text, expected) in [
        (B32, "loop @f,ecx\n@@:", "E2 00"),
        (B64, "loop @f,rcx\n@@:", "E2 00"),
        (B32, "@@:\nxbegin @b", "C7 F8 FA FF FF FF"),
        (B64, "@@:\nxbegin @b", "C7 F8 FA FF FF FF"),
    ] {
        assert_eq!(line(text, bits).map(|b| hex(&b)).as_deref(), Ok(expected), "{text} {bits:?}");
    }
    for (bits, text, expected) in [
        (B32, "loop @f,eax\n@@:", "the instruction loop cannot have these operands"),
        (B64, "loop @f,cx\n@@:", "the instruction loop cannot have these operands"),
        (B32, "loop @f,rcx\n@@:", "the instruction loop cannot have these operands"),
        (B32, "jrcxz @f\n@@:", "there is no jrcxz in 32-bit code"),
        (B64, "jcxz @f\n@@:", "there is no jcxz in 64-bit code"),
        (B64, "xbegin 7FF000001000", "7FF000001000 is too far for this jump"),
        (B64, "loop 7FF000001000", "7FF000001000 is too far for this jump"),
    ] {
        assert_eq!(line(text, bits), Err(expected.into()), "{text} {bits:?}");
    }
}

/// `loop` keeps the register in which it counts.
#[test]
fn moved_loops_and_transactions_do_the_same() {
    for mut game in [game64(), game32()] {
        // loop +10, counting in half of the register; xbegin +10
        game.memory[0].1[..9].copy_from_slice(&[0x67, 0xe2, 0x10, 0xc7, 0xf8, 0x10, 0, 0, 0]);
        let source = "game.exe+1020:\nreassemble(game.exe+1000)\nreassemble(game.exe+1003)";
        let linked = enable(source, &game).unwrap();
        // 20 bytes further, so the distances are 20 less.
        assert_eq!(hex(&linked.chunks[0].bytes), "67 E2 F0 C7 F8 F0 FF FF FF", "{:?}", game.bits);
    }
}

#[test]
fn wrong_instructions_say_why() {
    for (text, expected) in [
        ("mvo eax,1", "there is no instruction mvo"),
        ("mov eax", "the instruction mov cannot have these operands"),
        ("mov eax,[1+", "a bracket is not closed"),
        ("mov [eax],[ebx]", "the instruction mov cannot have these operands"),
        ("mov al,100", "the instruction mov cannot have these operands"),
        ("movzx eax,[ebx]", "write the size of the value, for example byte ptr"),
        ("cmp [eax+68] 1 2", "the instruction cmp cannot have these operands"),
        ("db 100", "100 does not fit into 1 byte(s)"),
        ("db 48 8B ?", "the name ? is not known"),
        ("mov eax,[nothing.dll+4]", "the name nothing.dll is not known"),
        ("lock mov eax,1", "this instruction cannot have the prefix lock"),
        ("rax", "there is no instruction rax"),
        ("mov eax,ebx+", "the line is not complete"),
        ("jmp @f", "there is no @@: below"),
        ("jmp @b", "there is no @@: above"),
        ("align 3", "write align and a power of two"),
        ("dd 1,,2", "a value is missing between two commas"),
    ] {
        assert_eq!(line(text, Bits::B32), Err(expected.into()), "{text}");
    }
    assert_eq!(line("push rax", Bits::B32), Err("the instruction push cannot have these operands".into()));
    assert_eq!(line("pushad", Bits::B64), Err("there is no pushad in 64-bit code".into()));
    assert_eq!(line("lock\nmov eax,1", Bits::B32), Err("there is no instruction ".into()));
}

const NO_DAMAGE: &str = "{ Game: Test }
[ENABLE]
aobscanmodule(hit,$process,F3 0F 5C C6 F3 0F 11 87) // should be unique
alloc(mem,$1000,hit)
label(code)
label(return)
registersymbol(hit)

mem:

code:
  xorps xmm6, xmm6
  subss xmm0,xmm6
  movss [rdi+000001A0],xmm0
  jmp return

hit:
  jmp mem
  nop 7
return:

[DISABLE]
hit:
  db F3 0F 5C C6 F3 0F 11 87 A0 01 00 00

unregistersymbol(hit)
dealloc(mem)
/*
// ORIGINAL CODE
*/";

#[test]
fn a_usual_script() {
    let game = game64();
    let linked = enable(NO_DAMAGE, &game).unwrap();
    let hit = CODE64 + 0x40;
    let [mem, hook] = linked.chunks.as_slice() else { panic!("{linked:?}") };
    assert_eq!((mem.addr, hook.addr), (0x1_3fff_0000, hit));
    assert_eq!(hex(&hook.bytes), "E9 BB EF FE FF 90 90 90 90 90 90 90");
    let text: Vec<String> =
        disassemble(&mem.bytes, mem.addr, Bits::B64, 99).iter().map(|l| l.text(|a| format!("{a:X}"))).collect();
    assert_eq!(text, ["xorps xmm6, xmm6", "subss xmm0, xmm6", "movss [rdi+1A0], xmm0", "jmp 14000104C"]);
    assert_eq!(linked.registered, [("hit".to_owned(), hit)]);
    assert!(!linked.has_calls);

    let script = Script::parse(NO_DAMAGE).unwrap();
    let off = script.resolve(false, &linked.known, &game).unwrap().link(&Known::new(), &game).unwrap();
    assert_eq!(off.chunks[0].bytes, game.read(hit, 12).unwrap());
    assert_eq!((off.unregistered, off.deallocated), (vec![Some("hit".into())], vec![Some("mem".into())]));
    assert_eq!(script.check(Bits::B64), Ok(()));
    let uses = script.uses();
    assert_eq!((uses.changed, uses.allocated), (vec!["hit".to_owned()], vec!["mem".to_owned()]));
    let places = "game.exe+10*2:\ndb 1\nalloc(m,4)\nm+4:\ndb 1\nx:\n[health+8]-4:\ndb 1\n";
    assert_eq!(Script::parse(places).unwrap().uses().changed, ["game.exe+10*2", "m+4", "[health+8]-4"]);
}

#[test]
fn a_hook_must_end_with_an_instruction() {
    let game = game64();
    let short = NO_DAMAGE.replace("nop 7", "nop 6");
    let found = problems(&short, &game);
    assert_eq!(found[0].line, 15);
    assert!(found[0].text.contains("replace 1 more byte(s)"), "{found:?}");
    // Nothing falls through here, so the end does not matter, but the way back does.
    let back =
        NO_DAMAGE.replace("  nop 7\nreturn:\n", "").replace("jmp return", "jmp hit+C").replace("label(return)\n", "");
    assert_eq!(problems(&back, &game), []);
    let wrong = back.replace("jmp hit+C", "jmp hit+B");
    assert!(problems(&wrong, &game)[0].text.starts_with("this jumps into the middle"));
    let falls = "game.exe+1044:\nxor eax,eax";
    assert!(problems(falls, &game)[0].text.starts_with("the code continues in the middle"));
}

#[test]
fn problems_have_lines() {
    let game = game64();
    for (source, line, text) in [
        ("[ENABLE]\n{$lua}\nx = 1\n{$asm}\nnop", 2, "Lua is not supported yet"),
        ("{$c}\nint x;", 1, "C code is not supported"),
        (
            "[ENABLE]\n\ncreatethread(x)",
            3,
            "the command createthread is not supported: a crash of the new thread would end the game",
        ),
        ("[ENABLE]\nAAShowText(hello)", 2, "the command aashowtext is not supported"),
        ("luacall(x())", 1, "Lua is not supported yet"),
        ("nop", 1, "an address is missing before this line, for example the name of the memory and a colon"),
        ("aobscan(a,12 34 56 78)", 1, "the pattern was not found"),
        ("aobscan(a,CC CC CC)", 1, "the pattern is in more places, so it is not clear which one is meant"),
        ("aobscan(a,?? ??)", 1, "the pattern needs at least one known byte"),
        ("aobscanmodule(a,other.exe,90)", 1, "other.exe is not loaded"),
        ("assert(health,01)", 1, "the bytes at 20000000 are different"),
        ("alloc(a,0)", 1, "the size has to be from 1 to 1048576"),
        ("alloc(a,8)\nalloc(a,8)", 2, "the name a is there twice"),
        ("alloc(a,8)\na:\nx:\nx:", 4, "the label x is there twice"),
        ("alloc(a,2)\na:\ndd 1", 3, "the memory a has 2 bytes, but 4 are needed"),
        ("alloc(a,8)\na:\nmov eax,1\na+2:\ndd 1", 5, "this writes over the bytes from line 3"),
        ("registersymbol(a)", 1, "the name a has no address"),
        ("hp_flag:\ndb 1", 1, "the name hp_flag is not known, another script may have to be turned on first"),
        ("health:\n/* open", 2, "the comment is not closed"),
        ("[DISABLE]\nalloc(a,8)", 2, "memory cannot be allocated in [DISABLE]"),
        ("[ENABLE]\n[DISABLE", 2, "there is no instruction [disable"),
        ("health:\nreadmem(1,4)", 2, "nothing can be read at 1"),
        ("nothing.dll+5:\nnop\nbad bad", 3, "there is no instruction bad"),
    ] {
        assert_eq!(problems(source, &game).first(), Some(&Problem { line, text: text.into() }), "{source}");
    }
}

#[test]
fn the_rest_of_the_dialect() {
    let game = game64();
    let source = "define(where,health+4)\ndefine(bytes,01 02)\nglobalalloc(shared,4)\nalloc(mem,64,game.exe)
        where:\ndb bytes\nmem:\nreassemble(game.exe+1044)\nreadmem(game.exe+104C,3)\n\"game.exe\"+2000:
        dq mem, mem + 8 health\naobscanregion(x,game.exe+1000,game.exe+1100,48 8? F9)\nassert(x,48 * F9)\nregistersymbol(x mem)";
    let linked = enable(source, &game).unwrap();
    let bytes: Vec<String> = linked.chunks.iter().map(|c| format!("{:X}: {}", c.addr, hex(&c.bytes))).collect();
    assert_eq!(
        bytes,
        [
            "20000004: 01 02",
            "13FFF1000: F3 0F 11 87 A0 01 00 00 48 89 F9",
            "140002000: 00 10 FF 3F 01 00 00 00 08 10 FF 3F 01 00 00 00 00 00 00 20 00 00 00 00"
        ]
    );
    assert_eq!(linked.registered, [("x".to_owned(), CODE64 + 0x4c), ("mem".to_owned(), 0x1_3fff_1000)]);
    // Values written twice: the later ones win, wherever they start.
    let twice = enable("health:\ndb 1 2 3 4\nhealth+3:\ndb 5 6\nhealth+2:\ndb 7", &game).unwrap();
    assert_eq!((twice.chunks.len(), hex(&twice.chunks[0].bytes).as_str()), (1, "01 02 07 05 06"));
    // The part before [ENABLE] belongs to both.
    let both = Script::parse("define(x,health)\n[ENABLE]\nx:\ndb 1\n[DISABLE]\nx:\ndb 0").unwrap();
    let off = both.resolve(false, &Known::new(), &game).unwrap().link(&Known::new(), &game).unwrap();
    assert_eq!((off.chunks[0].addr, off.chunks[0].bytes[0]), (0x2000_0000, 0));
}

#[test]
fn moved_instructions_do_the_same() {
    let mut game = game64();
    // je +10; mov rax, [rip+20]; call -20
    game.memory[0].1[..14].copy_from_slice(&[0x74, 0x10, 0x48, 0x8b, 5, 0x20, 0, 0, 0, 0xe8, 0xe0, 0xff, 0xff, 0xff]);
    let source =
        "alloc(mem,64,game.exe)\nmem:\nreassemble(game.exe+1000)\nreassemble(game.exe+1002)\nreassemble(game.exe+1009)";
    let linked = enable(source, &game).unwrap();
    let text = |bytes: &[u8], at| {
        disassemble(bytes, at, Bits::B64, 3).iter().map(|l| l.text(|a| format!("{a:X}"))).collect::<Vec<_>>()
    };
    assert_eq!(text(&linked.chunks[0].bytes, 0x1_3fff_0000), text(&game.memory[0].1, CODE64));
}

#[test]
fn jumps_get_only_as_long_as_needed() {
    // Every jump over the next one, at the border of the short form, so that one longer jump makes others long.
    let mut source = "alloc(mem,100000)\nmem:\n".to_owned();
    for i in 0..400 {
        source += &format!("l{i}:\njmp l{}\nnop\n", (i + 42).min(400));
    }
    source += "l400:\nret";
    for game in [game64(), game32()] {
        let linked = enable(&source, &game).unwrap();
        let lines = disassemble(&linked.chunks[0].bytes, linked.chunks[0].addr, game.bits, usize::MAX);
        let ends = linked.known["l400"];
        for i in 0..400u64 {
            let at = linked.known[&format!("l{i}")];
            let jump = lines.iter().find(|l| l.addr == at).unwrap();
            assert_eq!(jump.target, Some(linked.known[&format!("l{}", (i + 42).min(400))]));
        }
        assert!(ends > linked.chunks[0].addr);
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % end
    }
}

#[test]
fn damaged_scripts_never_panic() {
    let games = [game64(), game32()];
    let pieces = [
        "[ENABLE]",
        "[DISABLE]",
        "\n",
        ":",
        ",",
        "(",
        ")",
        "[",
        "]",
        "{",
        "}",
        "{$lua}",
        "{$asm}",
        "/*",
        "*/",
        "//",
        "'",
        "\"",
        "mov ",
        "eax",
        "rsp*8",
        "+",
        "-",
        "*",
        "#",
        "$",
        "@@:",
        "@f",
        "alloc(",
        "define(a,a a)",
        "a",
        "aobscan(",
        "?",
        "ptr",
        "dq ",
        "st(",
        "(float)",
        "FFFFFFFFFFFFFFFFF",
        "\u{0}",
        "ž",
        "jmp ",
        "mem:",
        " ",
        "reassemble(",
        "readmem(health,",
        "align ",
        "nop ",
        "lock ",
        "health:",
        "game.exe",
    ];
    let mut random = Random(0x5eed);
    for round in 0..60_000 {
        let mut text = String::new();
        if round % 2 == 0 {
            for _ in 0..random.below(30) {
                text += pieces[random.below(pieces.len())];
            }
        } else {
            // A good script with a few changed places.
            text = NO_DAMAGE.to_owned();
            for _ in 0..=random.below(4) {
                let at = random.below(text.len());
                if text.is_char_boundary(at) {
                    text.insert_str(at, pieces[random.below(pieces.len())]);
                }
                if let Some(end) = at.checked_add(random.below(6)).filter(|e| text.is_char_boundary(*e))
                    && text.is_char_boundary(at)
                    && end <= text.len()
                {
                    text.replace_range(at..end, "");
                }
            }
        }
        for game in &games {
            for problem in problems(&text, game) {
                assert!(problem.line >= 1 && problem.line <= text.lines().count().max(1), "{text:?}");
            }
        }
        if let Ok(script) = Script::parse(&text) {
            let _ = script.check(Bits::B64);
        }
    }
}

/// Memory this process has taken at most so far, in MB.
fn peak() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:")).unwrap();
    line.trim().trim_end_matches(" kB").parse::<usize>().unwrap() / 1024
}

/// A short text that asks for a lot of bytes: these 850 kB once took 50 GB.
#[test]
fn space_is_not_taken_before_its_limit_is_checked() {
    let game = game64();
    for unit in ["resb FFFFF", "resq 1FFFF", "nop FFFFF"] {
        let source = "health:\n".to_owned() + &format!("{unit}\n").repeat(50_000);
        assert_eq!(problems(&source, &game)[0].text, "the script writes too much", "{unit}");
        let half = &source[..source.len() / 3 + 1];
        let half = &half[..half.rfind('\n').unwrap() + 1];
        let both = format!("[ENABLE]\n{half}[DISABLE]\n{half}");
        assert!(Script::parse(&both).unwrap().check(Bits::B64).is_err());
    }
    let reads = "health:\n".to_owned() + &"readmem(health,32)\n".repeat(20_000);
    assert_eq!(enable(&reads, &game).unwrap().chunks[0].bytes.len(), 640_000);
    assert!(peak() < 1500, "{} MB", peak());
}

#[test]
fn everything_has_a_limit() {
    let game = game64();
    let first = |source: String| problems(&source, &game).first().map(|p| p.text.clone()).unwrap_or_default();
    let many = |line: &str, count: usize| (0..count).map(|i| line.replace('#', &i.to_string())).collect::<String>();
    for (source, expected) in [
        ("x".repeat((1 << 20) + 1), "the script is longer than 1024 kB"),
        (many("alloc(m#,16)\n", 257), "too many allocations"),
        (many("aobscan(p#,90)\n", 513), "too many patterns"),
        (many("registersymbol(p#)\n", 4097), "too many symbols"),
        (many("health+#0:\nnop\n", 5000), "the script writes to too many places"),
        ("health:\nresb 100001".into(), "this is not a size"),
        ("health:\nnop 100001".into(), "too many bytes"),
        ("alloc(a,1048577)".into(), "the size has to be from 1 to 1048576"),
        (format!("aobscan(a,{})", "90 ".repeat(5000)), "the pattern is too long"),
        (format!("health:\ndd {}", "1+".repeat(3000)), "this is too long"),
        (format!("health:\ndd {}1", "[".repeat(200)), "too many brackets"),
        ("FFFFFFFFFFFFFFFE:\ndb 1 2 3 4".into(), "FFFFFFFFFFFFFFFE is at the end of all addresses"),
    ] {
        assert_eq!(first(source), expected);
    }
    let long = format!("define(a,{})\n", "1 ".repeat(8000)) + "health:\n" + &"db a a a a\n".repeat(100);
    assert_eq!(first(long), "define makes the script too long");
}

/// Four times as much text may take about four times as long. With the square of it, it would be sixteen times.
#[test]
fn work_grows_with_the_length() {
    let game = game64();
    let shapes: [(&str, &dyn Fn(usize) -> String); 9] = [
        ("defines", &|n| (0..n / 20).map(|i| format!("define(n{i},{i})\n")).collect::<String>() + "health:\ndb n1"),
        ("uses", &|n| format!("define(a,1)\nhealth:\ndb {}", "a ".repeat(n / 2))),
        ("labels", &|n| {
            "health:\n".to_owned() + &(0..n / 14).map(|i| format!("l{i}:\njmp l{i}\n")).collect::<String>()
        }),
        ("anonymous", &|n| "health:\n".to_owned() + &"@@:\njmp @f\n".repeat(n / 11) + "@@:"),
        ("hooks", &|n| "game.exe+1000:\n".to_owned() + &"jmp game.exe+1000\n".repeat(n / 18)),
        ("open braces", &|n| "{$a\n".repeat(n / 4)),
        ("one line", &|n| "{$a ".repeat(n / 4)),
        ("quotes", &|n| "'a ".repeat(n / 3)),
        ("spaces", &|n| "mov eax ".repeat(n / 8)),
    ];
    for (name, shape) in shapes {
        let time = |n: usize| {
            let source = shape(n);
            // The shortest one is disturbed the least by other tests.
            let run = || {
                let start = std::time::Instant::now();
                let _ = enable(&source, &game);
                let parsed = stopar_asm::paint(&source).len();
                std::hint::black_box(parsed);
                start.elapsed().as_secs_f64()
            };
            (0..3).map(|_| run()).fold(f64::MAX, f64::min)
        };
        let (small, large) = (time(100_000), time(400_000));
        println!("{name}: {:.0} ms, {:.0} ms", small * 1e3, large * 1e3);
        assert!(large < 9. * small + 0.1, "{name}: {small:.3} s and {large:.3} s");
    }
}

#[test]
fn huge_scripts_end_soon() {
    let start = std::time::Instant::now();
    let game = game64();
    let doubling: String = (0..60).map(|i| format!("define(a{},a{i} a{i})\n", i + 1)).collect();
    let many = "define(a,b)\n".repeat(60_000);
    for source in [
        format!("define(a0,nop nop nop)\n{doubling}db a60\n"),
        "x".repeat(2 << 20),
        "[".repeat(1 << 20),
        "health:\ndb ".to_owned() + &"1 ".repeat(500_000),
        "health:\n".to_owned() + &"mov eax,[rbx+rcx*4+100]\n".repeat(40_000),
        "health:\n".to_owned() + &"@@:\njmp @f\n".repeat(80_000),
        many,
        "{".repeat(1 << 20),
        "mov eax,".to_owned() + &"1+".repeat(500_000),
        "health:\nresb FFFFF\n".repeat(50_000),
    ] {
        let _ = enable(&source, &game);
    }
    let limit = if cfg!(debug_assertions) { 60 } else { 20 };
    assert!(start.elapsed().as_secs() < limit, "{:?}", start.elapsed());
}
