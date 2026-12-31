//! "Find what writes" and "find what accesses": which instructions work with an address, how often, and
//! with what registers. Each search has a thread of its own that collects hits; the game never waits for it.

use crate::{
    Error,
    memory::{CodeLine, Mapped, Notes, asm_bits},
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use stopar_asm::{Accessor, Code, Line, Moment, Registers, Sure, accessor, disassemble};
use stopar_target::{
    Bits, Memory,
    watch::{self, Access, Hit, Refused, SLOTS, Totals, Watchpoint},
};

/// How often hits are collected when there are few. A search ends at most this long after it is stopped.
const COLLECT: Duration = Duration::from_millis(40);
const LOOK_FOR_END: Duration = Duration::from_millis(200);
/// Most instructions of one search; nobody reads more.
const MAX_ROWS: usize = 1000;
/// Most different ways into them that are remembered.
const MAX_WAYS: usize = 20_000;
/// Longer values are recognized by their start.
const MAX_LEN: usize = 8;

/// Positions in [`watch::REGS`] in the order of the processor: ax, cx, dx, bx, sp, bp, si, di, r8 to r15.
const ORDER: [usize; 16] = [0, 2, 3, 1, 7, 6, 4, 5, 12, 13, 14, 15, 16, 17, 18, 19];
const IP: usize = 8;
const FLAGS: usize = 9;
const NAMES: [&str; 16] =
    ["ax", "cx", "dx", "bx", "sp", "bp", "si", "di", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];
/// How registers are listed, as positions in `NAMES`.
const SHOWN: [usize; 16] = [0, 3, 1, 2, 6, 7, 5, 4, 8, 9, 10, 11, 12, 13, 14, 15];
const SP: usize = 4;
const BP: usize = 5;
/// Code of 32-bit programs.
const CS32: u64 = 0x23;
/// A base this near to the top of the stack is the stack.
const STACK: u64 = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchState {
    Running,
    /// By the user. What was found stays.
    Stopped,
    /// The game has ended.
    Ended,
}

/// The value lies `offset` behind the address in a register, so a pointer path to it ends with this offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastOffset {
    pub register: String,
    pub object: u64,
    pub offset: i32,
}

/// An instruction that works with the watched memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchRow {
    /// `None` when the instruction before `next` does not explain the access. Then it is not known.
    pub addr: Option<u64>,
    /// Others would fit as well.
    pub uncertain: bool,
    /// The instruction after it, which is what the processor reports.
    pub next: u64,
    /// The instruction, or the one after it where it is not known.
    pub line: CodeLine,
    pub reads: bool,
    pub writes: bool,
    pub count: u64,
    /// The thread of the last hit, and its registers after the access.
    pub thread: u32,
    pub registers: Vec<(String, u64)>,
    /// `Err` says why the instruction does not help to find pointers.
    pub last: Result<LastOffset, &'static str>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WatchInfo {
    pub id: u32,
    pub name: String,
    pub addr: u64,
    /// How many bytes from `addr` are watched.
    pub len: usize,
    pub access: Access,
    pub state: WatchState,
    pub hits: u64,
    /// There were too many hits to count all, so that the game keeps its speed.
    pub incomplete: bool,
    /// Part of the time in which hits were counted.
    pub share: f32,
    /// The most frequent first.
    pub rows: Vec<WatchRow>,
    /// Instructions beyond the most that are kept.
    pub others: u64,
}

struct Row {
    found: Option<Accessor>,
    next: u64,
    bits: stopar_asm::Bits,
    /// Read when the instruction was found; the game may change its code later.
    line: Line,
    bytes: Vec<u8>,
    count: u64,
    hit: Hit,
}

#[derive(Clone, Copy)]
enum Way {
    Row(usize),
    /// Calls lead to the same place from many others.
    ByStack,
    Full,
}

struct State {
    rows: Vec<Row>,
    ways: HashMap<(u64, u64, u64), Way>,
    hits: u64,
    others: u64,
    totals: Totals,
    state: WatchState,
}

struct Shared {
    state: Mutex<State>,
    stop: AtomicBool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

struct Search {
    id: u32,
    name: String,
    addr: u64,
    len: usize,
    access: Access,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Search {
    fn stop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    fn running(&self) -> bool {
        self.shared.state().state == WatchState::Running
    }

    fn slots(&self) -> usize {
        watch::parts(self.addr, self.len as u64).len()
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Source<'a>(&'a Memory);

impl Code for Source<'_> {
    fn read(&self, addr: u64, buf: &mut [u8]) -> usize {
        self.0.read_partial(addr, buf)
    }
}

fn registers(hit: &Hit) -> Registers {
    let mut general = [0; 16];
    for (to, from) in general.iter_mut().zip(ORDER) {
        *to = hit.regs[from];
    }
    Registers { general, flags: hit.regs[FLAGS] }
}

/// The top of the stack as addresses.
fn stack(hit: &Hit, bits: Bits) -> Vec<u64> {
    match bits {
        Bits::B64 => hit.stack.as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)).collect(),
        Bits::B32 => hit.stack.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b).into()).collect(),
    }
}

fn bits_of(hit: &Hit) -> Bits {
    if hit.cs == CS32 { Bits::B32 } else { Bits::B64 }
}

/// What is watched.
#[derive(Clone, Copy)]
struct Watched {
    addr: u64,
    len: u64,
    writes: bool,
}

impl State {
    fn add(&mut self, hit: Hit, memory: &Memory, watched: Watched) {
        self.hits += 1;
        let bits = bits_of(&hit);
        let stack = stack(&hit, bits);
        let (plain, by_stack) = ((hit.next_ip, hit.cs, 0), (hit.next_ip, hit.cs, stack[0]));
        let known = match self.ways.get(&plain) {
            Some(Way::ByStack) => self.ways.get(&by_stack),
            other => other,
        };
        match known {
            Some(Way::Row(at)) => {
                let row = &mut self.rows[*at];
                row.count += 1;
                row.hit = hit;
                return;
            }
            Some(Way::Full) => {
                self.others += 1;
                return;
            }
            _ => {}
        }
        let registers = registers(&hit);
        let moment = Moment {
            next: hit.next_ip,
            registers: &registers,
            stack: &stack,
            addr: watched.addr,
            len: watched.len,
            writes: watched.writes,
        };
        let found = accessor(&Source(memory), &moment, asm_bits(bits));
        let addr = found.map_or(hit.next_ip, |f| f.addr);
        // The same instruction can be reported from more places: a repeated one, or a call.
        let same = |r: &Row| match (r.found, found) {
            (Some(a), Some(b)) => a.addr == b.addr,
            (None, None) => r.next == hit.next_ip,
            _ => false,
        };
        let way = match self.rows.iter().position(same) {
            Some(at) => {
                self.rows[at].count += 1;
                self.rows[at].hit = hit.clone();
                Way::Row(at)
            }
            None if self.rows.len() == MAX_ROWS => {
                self.others += 1;
                Way::Full
            }
            None => {
                let mut bytes = vec![0; stopar_asm::MAX_LEN];
                let got = memory.read_partial(addr, &mut bytes);
                bytes.truncate(got);
                let line = disassemble(&bytes, addr, asm_bits(bits), 1).pop();
                let line = line.unwrap_or_else(|| stopar_asm::raw(0, addr));
                bytes.truncate(line.len);
                self.rows.push(Row {
                    found,
                    next: hit.next_ip,
                    bits: asm_bits(bits),
                    line,
                    bytes,
                    count: 1,
                    hit: hit.clone(),
                });
                Way::Row(self.rows.len() - 1)
            }
        };
        if self.ways.len() < MAX_WAYS {
            let line = |at: usize| self.rows[at].line.len as u64;
            let ordinary = match way {
                Way::Row(at) => found.is_none() || addr == hit.next_ip || addr.wrapping_add(line(at)) == hit.next_ip,
                _ => true,
            };
            if ordinary {
                self.ways.insert(plain, way);
            } else {
                self.ways.insert(plain, Way::ByStack);
                self.ways.insert(by_stack, way);
            }
        }
    }
}

fn collect(shared: &Shared, mut point: Watchpoint, memory: &Memory, watched: Watched) {
    let mut looked = Instant::now();
    let end = loop {
        if shared.stop.load(Relaxed) {
            break WatchState::Stopped;
        }
        let hits = point.poll(COLLECT);
        let mut state = shared.state();
        state.totals = point.totals();
        let hits = match hits {
            Ok(hits) => hits,
            Err(_) => break WatchState::Ended,
        };
        for hit in hits {
            state.add(hit, memory, watched);
        }
        drop(state);
        if looked.elapsed() > LOOK_FOR_END {
            looked = Instant::now();
            if !memory.is_alive() {
                break WatchState::Ended;
            }
        }
    };
    // The watchpoint is gone from the game before anybody is told so.
    drop(point);
    shared.state().state = end;
}

impl Row {
    fn last(&self, watched: u64) -> Result<LastOffset, &'static str> {
        let found = self.found.ok_or("The instruction is not known for sure.")?;
        let base = found.base.ok_or(
            "The address does not come from one register, or the instruction has overwritten it. Try another one.",
        )?;
        let top = self.hit.regs[ORDER[SP]];
        if base.register == SP || base.register == BP && base.value.abs_diff(top) < STACK {
            return Err("The value is on the stack, where no pointer leads.");
        }
        let distance = watched.wrapping_sub(base.value) as i64;
        let offset = i32::try_from(distance).map_err(|_| "The value is too far from the address in the register.")?;
        Ok(LastOffset { register: self.name(base.register), object: base.value, offset })
    }

    fn name(&self, register: usize) -> String {
        match (register, self.bits) {
            (8.., _) => NAMES[register].into(),
            (_, stopar_asm::Bits::B32) => format!("e{}", NAMES[register]),
            (_, stopar_asm::Bits::B64) => format!("r{}", NAMES[register]),
        }
    }

    fn show(&self, mapped: &Mapped, notes: &Notes, watched: u64) -> WatchRow {
        let wide = self.bits == stopar_asm::Bits::B64;
        let shown = SHOWN.into_iter().filter(|r| wide || *r < 8);
        let mask = if wide { u64::MAX } else { u32::MAX.into() };
        let mut registers: Vec<(String, u64)> = shown.map(|r| (self.name(r), self.hit.regs[ORDER[r]] & mask)).collect();
        registers.push((if wide { "rip" } else { "eip" }.into(), self.hit.regs[IP] & mask));
        WatchRow {
            addr: self.found.map(|f| f.addr),
            uncertain: self.found.is_some_and(|f| f.sure == Sure::Likely),
            next: self.next,
            line: mapped.line(self.line.clone(), self.bytes.clone(), notes),
            reads: self.found.is_some_and(|f| f.reads),
            writes: self.found.is_some_and(|f| f.writes),
            count: self.count,
            thread: self.hit.tid,
            registers,
            last: self.last(watched),
        }
    }
}

/// All searches of the attached game.
#[derive(Default)]
pub(crate) struct Watches {
    list: Vec<Search>,
    next: u32,
    /// Watchpoints were tried on this computer and work.
    works: bool,
}

impl Watches {
    pub fn start(
        &mut self,
        memory: &Arc<Memory>,
        addr: u64,
        len: usize,
        access: Access,
        name: String,
    ) -> Result<u32, Error> {
        let len = len.clamp(1, MAX_LEN);
        if !memory.is_alive() {
            return Err(Refused::Gone.into());
        }
        // The same search again starts from zero.
        self.list.retain(|s| (s.addr, s.len, s.access) != (addr, len, access));
        let wanted = watch::parts(addr, len as u64).len();
        let used: usize = self.list.iter().filter(|s| s.running()).map(Search::slots).sum();
        if used + wanted > SLOTS {
            return Err(Error::NoWatchpoint { used, wanted });
        }
        if !self.works {
            watch::check()?;
            self.works = true;
        }
        let point = Watchpoint::open(memory.pid(), addr, len as u64, access)?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                rows: Vec::new(),
                ways: HashMap::new(),
                hits: 0,
                others: 0,
                totals: Totals::default(),
                state: WatchState::Running,
            }),
            stop: AtomicBool::new(false),
        });
        let (own, memory) = (shared.clone(), memory.clone());
        let watched = Watched { addr, len: len as u64, writes: access == Access::Write };
        let run = move || collect(&own, point, &memory, watched);
        let thread =
            thread::Builder::new().name("watch".into()).spawn(run).map_err(|e| Error::Watch(Refused::Io(e)))?;
        self.next += 1;
        self.list.push(Search { id: self.next, name, addr, len, access, shared, thread: Some(thread) });
        Ok(self.next)
    }

    pub fn stop(&mut self, id: u32) {
        if let Some(search) = self.list.iter_mut().find(|s| s.id == id) {
            search.stop();
        }
    }

    pub fn forget(&mut self, id: u32) {
        self.list.retain(|s| s.id != id);
    }

    pub fn clear(&mut self) {
        // All at once, not one after another.
        self.list.iter().for_each(|s| s.shared.stop.store(true, Relaxed));
        self.list.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// What to write next to instructions that were found.
    pub fn notes(&self) -> HashMap<u64, String> {
        let mut out: HashMap<u64, String> = HashMap::new();
        for search in &self.list {
            for row in &search.shared.state().rows {
                let Some(found) = row.found else { continue };
                let does = match (found.reads, found.writes) {
                    (true, true) => "changes",
                    (false, true) => "writes",
                    _ => "reads",
                };
                let text = format!("{does} {}", search.name);
                out.entry(found.addr)
                    .and_modify(|old| {
                        if !old.split(", ").any(|part| part == text) {
                            old.push_str(&format!(", {text}"));
                        }
                    })
                    .or_insert(text);
            }
        }
        out
    }

    pub fn info(&self, mapped: &Mapped, notes: &Notes) -> Vec<WatchInfo> {
        let show = |search: &Search| {
            let state = search.shared.state();
            let mut rows: Vec<WatchRow> = state.rows.iter().map(|r| r.show(mapped, notes, search.addr)).collect();
            rows.sort_by_key(|r| (std::cmp::Reverse(r.count), r.next));
            let Totals { incomplete, watched, elapsed } = state.totals;
            let share =
                if !incomplete || elapsed.is_zero() { 1. } else { watched.as_secs_f32() / elapsed.as_secs_f32() };
            WatchInfo {
                id: search.id,
                name: search.name.clone(),
                addr: search.addr,
                len: search.len,
                access: search.access,
                state: state.state,
                hits: state.hits,
                incomplete,
                share: share.min(1.),
                rows,
                others: state.others,
            }
        };
        self.list.iter().map(show).collect()
    }
}
