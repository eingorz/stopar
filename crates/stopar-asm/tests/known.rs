//! Instructions with known texts, and which one touched memory.

use stopar_asm::{
    Accessor, Base, Bits, Code, Flow, Line, Moment, Registers, Sure, accessor, disassemble, starts_before,
};

fn text(line: &Line) -> String {
    line.text(|addr| format!("<{addr:X}>"))
}

fn one(bytes: &[u8], bits: Bits) -> Line {
    let lines = disassemble(bytes, 0x1_4000_1000, bits, 10);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].len, bytes.len());
    lines[0].clone()
}

#[test]
fn texts_of_64_bit_code() {
    for (bytes, expected) in [
        (&[0x48, 0x89, 0x5c, 0x24, 0x08][..], "mov [rsp+8], rbx"),
        (&[0x48, 0x83, 0xec, 0x30], "sub rsp, 30"),
        (&[0x0f, 0x28, 0xf1], "movaps xmm6, xmm1"),
        (&[0x80, 0xb9, 0xb4, 0x01, 0, 0, 0], "cmp byte [rcx+1B4], 0"),
        (&[0xff, 0x90, 0xb0, 0x07, 0, 0], "call qword [rax+7B0]"),
        (&[0xf3, 0x0f, 0x11, 0x87, 0xa0, 0x01, 0, 0], "movss [rdi+1A0], xmm0"),
        (&[0xc7, 0x87, 0xa0, 0x01, 0, 0, 0, 0, 0, 0], "mov dword [rdi+1A0], 0"),
        (&[0x74, 0x55], "je <140001057>"),
        (&[0xe8, 0xd5, 0x09, 0, 0], "call <1400019DA>"),
        (&[0x8b, 0x05, 0x10, 0, 0, 0], "mov eax, [<140001016>]"),
        (&[0x48, 0x8d, 0x0d, 0xf9, 0xff, 0xff, 0xff], "lea rcx, [<140001000>]"),
        (&[0x65, 0x48, 0x8b, 0x04, 0x25, 0x30, 0, 0, 0], "mov rax, [gs:30]"),
        (&[0xf3, 0xa4], "rep movsb"),
        (&[0xf0, 0x0f, 0xb1, 0x11], "lock cmpxchg [rcx], edx"),
        (&[0x8b, 0x44, 0x88, 0xfc], "mov eax, [rax+rcx*4-4]"),
        (&[0xc3], "ret"),
        (&[0xc5, 0xfc, 0x10, 0x01], "vmovups ymm0, [rcx]"),
    ] {
        assert_eq!(text(&one(bytes, Bits::B64)), expected);
    }
    let jump = one(&[0x74, 0x55], Bits::B64);
    assert_eq!((jump.flow, jump.target), (Flow::Branch, Some(0x1_4000_1057)));
    let load = one(&[0x8b, 0x05, 0x10, 0, 0, 0], Bits::B64);
    assert_eq!((load.flow, load.memory, load.target), (Flow::Next, Some(0x1_4000_1016), None));
    assert_eq!(one(&[0xff, 0x90, 0xb0, 0x07, 0, 0], Bits::B64).flow, Flow::Call);
    assert_eq!(one(&[0xc3], Bits::B64).flow, Flow::Return);
}

#[test]
fn texts_of_32_bit_code() {
    for (bytes, expected) in [
        // The first two are other instructions than in 64-bit code.
        (&[0x40][..], "inc eax"),
        (&[0xa1, 0x44, 0x40, 0x40, 0], "mov eax, [<404044>]"),
        (&[0x8b, 0x4c, 0x24, 0x04], "mov ecx, [esp+4]"),
        (&[0xd9, 0x98, 0x9c, 0x01, 0, 0], "fstp dword [eax+19C]"),
        (&[0x64, 0xa1, 0x18, 0, 0, 0], "mov eax, [fs:18]"),
        (&[0xff, 0x15, 0x10, 0x20, 0x40, 0], "call dword [<402010>]"),
    ] {
        assert_eq!(text(&one(bytes, Bits::B32)), expected);
    }
    // The address space ends at 4 GB and jumps go around.
    let line = &disassemble(&[0xeb, 0x10], 0xffff_fff0, Bits::B32, 1)[0];
    assert_eq!(line.target, Some(2));
}

#[test]
fn what_is_no_instruction_is_shown_byte_by_byte() {
    // `06` exists only in 32-bit code; the last instruction is cut off.
    let lines = disassemble(&[0x06, 0x90, 0x48, 0x8b], 0x10, Bits::B64, 10);
    assert_eq!(lines.iter().map(text).collect::<Vec<_>>(), ["db 06", "nop", "db 48", "db 8B"]);
    assert_eq!((lines[0].flow, lines[0].len), (Flow::Invalid, 1));
    assert_eq!(text(&disassemble(&[0x06], 0, Bits::B32, 1)[0]), "push es");
}

#[test]
fn borders_before_an_address() {
    let code = [
        0x48, 0x89, 0xf9, // mov rcx, rdi
        0xf3, 0x0f, 0x11, 0x87, 0xa0, 0x01, 0, 0, // movss [rdi+1A0], xmm0
        0x48, 0x83, 0xc4, 0x28, // add rsp, 28
        0xc3,
    ];
    let end = 0x1000 + code.len() as u64;
    assert_eq!(starts_before(&code, end, Bits::B64, 3), [0x1003, 0x100b, 0x100f]);
    assert_eq!(starts_before(&code, end, Bits::B64, 10), [0x1000, 0x1003, 0x100b, 0x100f]);
    assert_eq!(starts_before(&[0x06, 0x06], 0x1002, Bits::B64, 5), [0x1000, 0x1001]);
    assert!(starts_before(&[], 0x1000, Bits::B64, 5).is_empty());
}

struct Bytes(u64, Vec<u8>);

impl Code for Bytes {
    fn read(&self, addr: u64, buf: &mut [u8]) -> usize {
        let Some(at) = addr.checked_sub(self.0).map(|at| at as usize).filter(|at| *at < self.1.len()) else { return 0 };
        let len = buf.len().min(self.1.len() - at);
        buf[..len].copy_from_slice(&self.1[at..at + len]);
        len
    }
}

const START: u64 = 0x40_0000;
const HEALTH: u64 = 0x7000_01a0;

/// The hit is after `before`, whose end is followed by `after`.
struct Hit {
    before: Vec<u8>,
    after: Vec<u8>,
    registers: Registers,
    stack: Vec<u64>,
    writes: bool,
    bits: Bits,
}

fn hit(before: &[u8], registers: &[(usize, u64)]) -> Hit {
    let mut all = Registers::default();
    // Elsewhere, so that nothing fits by chance.
    all.general = [0x5500_0000_0000; 16];
    registers.iter().for_each(|(i, value)| all.general[*i] = *value);
    Hit { before: before.into(), after: vec![0x90; 16], registers: all, stack: vec![], writes: true, bits: Bits::B64 }
}

impl Hit {
    fn find(&self) -> Option<Accessor> {
        let next = START + self.before.len() as u64;
        let code = Bytes(START, [&self.before[..], &self.after].concat());
        self.find_in(&code, next)
    }

    fn find_in(&self, code: &Bytes, next: u64) -> Option<Accessor> {
        let (registers, stack) = (&self.registers, &self.stack[..]);
        accessor(code, &Moment { next, registers, stack, addr: HEALTH, len: 4, writes: self.writes }, self.bits)
    }
}

const RAX: usize = 0;
const RCX: usize = 1;
const RSP: usize = 4;
const RSI: usize = 6;
const RDI: usize = 7;

#[test]
fn an_ordinary_write_is_found_with_its_base() {
    // subss xmm0, xmm6; movss [rdi+1A0], xmm0
    let code = [0xf3, 0x0f, 0x5c, 0xc6, 0xf3, 0x0f, 0x11, 0x87, 0xa0, 0x01, 0, 0];
    let found = hit(&[&[0x90; 20][..], &code].concat(), &[(RDI, 0x7000_0000)]).find().unwrap();
    assert_eq!((found.addr, found.sure), (START + 24, Sure::Yes));
    assert_eq!((found.reads, found.writes), (false, true));
    assert_eq!(found.base, Some(Base { register: RDI, value: 0x7000_0000 }));
    // The register leads elsewhere, so it was not this one.
    assert_eq!(hit(&code, &[(RDI, 0x7000_0100)]).find(), None);
}

#[test]
fn a_read_that_overwrites_its_base_is_found_without_it() {
    // mov rax, [rax+1A0]
    let code = [&[0x90; 20][..], &[0x48, 0x8b, 0x80, 0xa0, 0x01, 0, 0]].concat();
    let read = Hit { writes: false, ..hit(&code, &[(RAX, 5)]) };
    let found = read.find().unwrap();
    assert_eq!((found.addr, found.sure, found.base), (START + 20, Sure::Yes, None));
    assert!(found.reads && !found.writes);
    // It could not have been a write.
    assert_eq!(Hit { writes: true, ..read }.find(), None);
}

#[test]
fn reads_and_writes_in_one_instruction() {
    // sub dword [rcx], 5
    let found = hit(&[0x90, 0x90, 0x90, 0x83, 0x29, 0x05], &[(RCX, HEALTH)]).find().unwrap();
    assert!(found.addr == START + 3 && found.reads && found.writes);
}

#[test]
fn the_stack_moves_before_the_registers_are_known() {
    // push rax: the pointer to the stack is already lower. Before it, `add rsp, 8` ends with 08.
    let found = hit(&[0x90, 0x90, 0x90, 0x90, 0x50], &[(RSP, HEALTH)]).find().unwrap();
    assert_eq!((found.addr, found.sure), (START + 4, Sure::Yes));
    // pop [rcx]
    let found = hit(&[0x90, 0x90, 0x90, 0x90, 0x8f, 0x01], &[(RCX, HEALTH)]).find().unwrap();
    assert_eq!(found.addr, START + 4);
}

#[test]
fn a_prefix_is_not_left_out() {
    // `mov [rcx], rax` contains `mov [rcx], eax`, which would lead to the same address.
    for (code, len) in [(&[0x48, 0x89, 0x01][..], 3), (&[0x66, 0x89, 0x01], 3), (&[0xf0, 0x48, 0x0f, 0xc1, 0x01], 5)] {
        let found = hit(&[&[0x90; 16][..], code].concat(), &[(RCX, HEALTH)]).find().unwrap();
        assert_eq!((found.addr, len), (START + 16, code.len()));
    }
}

#[test]
fn no_certainty_where_two_instructions_fit() {
    // Without anything before, both `mov [rcx], rax` and the one without its prefix start as well as the other.
    let found = hit(&[0x48, 0x89, 0x01], &[(RCX, HEALTH)]).find().unwrap();
    assert_eq!((found.addr, found.sure), (START, Sure::Likely));
}

#[test]
fn copies_of_blocks() {
    // rep movsb that goes on: the processor would run it again. The registers are one step behind.
    let mut running = hit(&[0x90; 20], &[(RDI, HEALTH + 1), (RSI, 0x6000_0001), (RCX, 100)]);
    running.after = [&[0xf3, 0xa4][..], &[0x90; 16]].concat();
    let found = running.find().unwrap();
    assert_eq!((found.addr, found.base), (START + 20, None));
    assert!(found.writes);
    // The last step.
    let done = hit(&[&[0x90; 20][..], &[0xf3, 0xa4]].concat(), &[(RDI, HEALTH + 4), (RSI, 0x6000_0004), (RCX, 0)]);
    assert_eq!(done.find().unwrap().addr, START + 20);
    // Backwards.
    let mut back = hit(&[&[0x90; 20][..], &[0xfd, 0xa5]].concat(), &[(RDI, HEALTH - 4)]);
    back.registers.flags = 1 << 10;
    assert_eq!(back.find().unwrap().addr, START + 21);
    // The source of the copy.
    let mut source = hit(&[&[0x90; 20][..], &[0xf3, 0xa4]].concat(), &[(RSI, HEALTH + 4), (RDI, 0x6000_0004)]);
    assert_eq!(source.find(), None);
    source.writes = false;
    assert!(source.find().unwrap().reads);
}

#[test]
fn calls_are_found_through_the_address_to_return_to() {
    // call [rcx+10] reads the target from memory and goes on there.
    let mut code = vec![0x90; 0x400];
    code[0x100..0x103].copy_from_slice(&[0xff, 0x51, 0x10]);
    // call START+200 writes the address behind it to the stack.
    code[0x180..0x185].copy_from_slice(&[0xe8, 0x7b, 0, 0, 0]);
    let code = Bytes(START, code);
    let mut read = hit(&[], &[(RCX, HEALTH - 0x10)]);
    (read.writes, read.stack) = (false, vec![START + 0x103]);
    let found = read.find_in(&code, START + 0x300).unwrap();
    assert_eq!((found.addr, found.reads, found.base.map(|b| b.register)), (START + 0x100, true, Some(RCX)));
    let mut write = hit(&[], &[(RSP, HEALTH)]);
    write.stack = vec![START + 0x185];
    assert_eq!(write.find_in(&code, START + 0x200).unwrap().addr, START + 0x180);
    // A call that leads elsewhere was not it.
    assert_eq!(write.find_in(&code, START + 0x201), None);
}

#[test]
fn addresses_of_32_bit_code_have_32_bits() {
    // mov [ecx+1A0], eax with garbage in the upper half, as the kernel may report it
    let code = [&[0x90; 20][..], &[0x89, 0x81, 0xa0, 0x01, 0, 0]].concat();
    let found = Hit { bits: Bits::B32, ..hit(&code, &[(RCX, 0xdead_0000_7000_0000)]) }.find().unwrap();
    assert_eq!((found.addr, found.base), (START + 20, Some(Base { register: RCX, value: 0x7000_0000 })));
}

#[test]
fn code_that_cannot_be_read() {
    let moment = hit(&[], &[]);
    assert_eq!(moment.find_in(&Bytes(0, vec![]), START), None);
    for next in [0, 1, 5, u64::MAX] {
        assert_eq!(moment.find_in(&Bytes(0, vec![0x90; 3]), next), None);
    }
}
