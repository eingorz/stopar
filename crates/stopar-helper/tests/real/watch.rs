//! What writes to an address and what reads it, code on the screen, and changes of code.

use crate::{
    checks::{Outcome, code, code_unchanged, ensure, hp_falls, next_line, runs, spawn_role, wait_until},
    rig::{Kind, Options, Platform, Rig, Via},
    table::{FLOAT, User, ask, config},
};
use libtest_mimic::Failed;
use std::{
    collections::BTreeSet,
    sync::{Condvar, Mutex, PoisonError},
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{
    BytesView, CodeView, Command, Effect, Error, Fields, JobState, Origin, PathModules, PathOptions, PathRow, Reply,
    Session, ValueKind, WatchInfo, WatchRow, WatchState, Watching, core::Kind as Number,
};
use stopar_target::watch::Refused;

const INT: ValueKind = ValueKind::Number(Number::Bytes4);
/// Numbers from `target.c`: each of these threads runs each instruction so many times.
const THREADS: u64 = 4;
const WRITES: u64 = 30 * THREADS;
const READS: u64 = 20 * THREADS;
const ADDS: u64 = 10 * THREADS;
const COPIES: u64 = 3 * THREADS;
const POKE: u32 = 5;

/// Buffers for hits are locked memory, of which all programs of one user have little together.
static TURNS: (Mutex<usize>, Condvar) = (Mutex::new(2), Condvar::new());

struct Turn;

impl Turn {
    fn take() -> Self {
        let free = TURNS.0.lock().unwrap_or_else(PoisonError::into_inner);
        *TURNS.1.wait_while(free, |free| *free == 0).unwrap_or_else(PoisonError::into_inner) -= 1;
        Self
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *TURNS.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        TURNS.1.notify_one();
    }
}

impl User {
    fn watch(&mut self, addr: u64, len: usize, access: Watching) -> Result<u32, Failed> {
        let command = Command::Watch { addr, len, access, name: "Value".into() };
        ensure!(command.effect() == Effect::Read, "watching does not change the game");
        ask!(self, command, Reply::Watching(id) => Ok(id))
    }

    fn watched(&mut self, id: u32) -> Result<WatchInfo, Failed> {
        let all = ask!(self, Command::Watches, Reply::Watches(all) => all);
        Ok(all.into_iter().find(|w| w.id == id).ok_or("no such search")?)
    }

    fn poke(&mut self) -> Outcome {
        let (mem, pokers) = (&self.rig.mem, self.rig.addr("pokers"));
        let before = mem.read_u32(pokers)?;
        self.rig.act(POKE);
        wait_until("all threads are done", || mem.read_u32(pokers).is_ok_and(|now| now == before + 3))?;
        // What is still in the buffers.
        sleep(Duration::from_millis(150));
        Ok(())
    }

    fn code(&mut self, addr: u64, before: usize, after: usize) -> Result<CodeView, Failed> {
        ask!(self, Command::Disassemble { addr, before, after }, Reply::Code(view) => Ok(view))
    }

    fn bytes(&mut self, addr: u64, len: usize) -> Result<BytesView, Failed> {
        ask!(self, Command::ViewMemory { addr, len }, Reply::Memory(view) => Ok(view))
    }

    fn refuses(&mut self, command: Command) -> Result<Error, Failed> {
        let what = format!("{command:?}");
        match self.session.execute(Origin::User, command) {
            Err(e) => Ok(e),
            Ok(reply) => Err(format!("{what} was not refused: {reply:?}").into()),
        }
    }
}

fn row(info: &WatchInfo, addr: u64) -> Result<&WatchRow, Failed> {
    let found = info.rows.iter().find(|r| r.addr == Some(addr));
    Ok(found.ok_or_else(|| format!("nothing at {addr:x}: {info:#x?}"))?)
}

/// All instructions with exact counts, also of threads that started after the search and lived for a moment.
pub fn finds_instructions(kind: Kind) -> Outcome {
    let _turn = Turn::take();
    let mut u = User::start_with(kind, &[], None)?;
    let [store, load, add, copy, call] =
        ["poke_write", "poke_read", "poke_add", "poke_copy", "poke_call"].map(|name| u.rig.addr(name));
    let (value, pointer) = (u.rig.addr("poked"), u.rig.addr("call"));
    let writes = u.watch(value, 4, Watching::Write)?;
    let uses = u.watch(value, 4, Watching::ReadWrite)?;
    let calls = u.watch(pointer, kind.bits as usize / 8, Watching::ReadWrite)?;

    // Three of four are taken, and this value needs two because of where it lies.
    let command = |addr| Command::Watch { addr, len: 4, access: Watching::Write, name: String::new() };
    let refused = u.refuses(command(value + 2))?;
    ensure!(matches!(refused, Error::NoWatchpoint { used: 3, wanted: 2 }), "{refused}");

    u.poke()?;
    let info = u.watched(writes)?;
    ensure!(info.state == WatchState::Running && !info.incomplete && info.share == 1., "{info:?}");
    ensure!(info.rows.len() == 3 && info.rows.iter().all(|r| !r.uncertain && r.writes), "{info:#x?}");
    ensure!(row(&info, store)?.count == WRITES, "{:?}", row(&info, store)?);
    ensure!(row(&info, add)?.count == ADDS && row(&info, add)?.reads, "{:?}", row(&info, add)?);
    ensure!(row(&info, copy)?.count >= COPIES, "{:?}", row(&info, copy)?);
    ensure!(info.hits == info.rows.iter().map(|r| r.count).sum::<u64>(), "{info:?}");
    ensure!(info.rows.is_sorted_by_key(|r| std::cmp::Reverse(r.count)), "the most frequent comes first");
    let stored = row(&info, store)?;
    ensure!(stored.line.text().starts_with("mov ["), "{:?}", stored.line);
    let last = stored.last.as_ref()?;
    ensure!((last.object, last.offset) == (value, 0), "{last:x?}");
    let (name, _) = stored.registers.iter().find(|(_, v)| *v == value).ok_or("the address is in no register")?;
    ensure!(*name == last.register, "{last:?} {name}");
    ensure!(stored.registers.len() == if kind.bits == 64 { 17 } else { 9 }, "{:?}", stored.registers);

    let info = u.watched(uses)?;
    ensure!(info.rows.len() == 4 && !info.incomplete, "{info:#x?}");
    let counts = [store, load, add].map(|addr| row(&info, addr).map(|r| r.count).unwrap_or(0));
    ensure!(counts == [WRITES, READS, ADDS], "{counts:?}");
    ensure!(row(&info, load)?.reads && !row(&info, load)?.writes, "{:?}", row(&info, load)?);

    // The call reads its target and goes on there, far from the instruction itself.
    let info = u.watched(calls)?;
    ensure!((info.rows.len(), row(&info, call)?.count) == (1, 1), "{info:#x?}");

    // The disassembly says what was found.
    let view = u.code(store, 2, 2)?;
    ensure!(view.lines[view.at].comment.as_deref() == Some("writes Value"), "{:?}", view.lines[view.at]);

    u.run(Command::StopWatch { id: uses })?;
    u.poke()?;
    let (stopped, running) = (u.watched(uses)?, u.watched(writes)?);
    ensure!(stopped.state == WatchState::Stopped && row(&stopped, store)?.count == WRITES, "{stopped:?}");
    ensure!(row(&running, store)?.count == 2 * WRITES, "{running:?}");
    u.run(Command::ForgetWatch { id: writes })?;
    ensure!(u.watched(writes).is_err(), "still there");

    // These three bytes need two watchpoints. An instruction that writes all four is reported by both, but
    // it is one access.
    let split = u.watch(value + 1, 3, Watching::Write)?;
    u.poke()?;
    let info = u.watched(split)?;
    ensure!(row(&info, store)?.count == WRITES, "{info:?}");
    hp_falls(&u.rig)?;
    runs(&u.rig)
}

/// Games have hundreds of threads. All watchpoints at once must still open quickly and miss nothing.
pub fn many_threads(kind: Kind) -> Outcome {
    let _turn = Turn::take();
    let mut u = User::start_with(kind, &["--crowd=300"], None)?;
    let threads = std::fs::read_dir(format!("/proc/{}/task", u.rig.pid))?.count();
    ensure!(threads > 300, "{threads} threads");
    let value = u.rig.addr("poked");
    let started = Instant::now();
    let id = u.watch(value, 4, Watching::Write)?;
    for i in 1..4 {
        u.watch(value + 4 * i, 4, Watching::Write)?;
    }
    let opened = started.elapsed();
    u.poke()?;
    let info = u.watched(id)?;
    let store = u.rig.addr("poke_write");
    ensure!(row(&info, store)?.count == WRITES && !info.incomplete, "{info:?}");
    let started = Instant::now();
    u.run(Command::NewTable)?;
    u.session = Session::new(config(&format!("many-{}", u.rig.id)));
    let closed = started.elapsed();
    eprintln!("{threads} threads: 4 watchpoints opened in {opened:.0?}, closed in {closed:.0?}");
    ensure!(opened < Duration::from_secs(5) && closed < Duration::from_secs(5), "{opened:?}, {closed:?}");
    runs(&u.rig)
}

/// Rounds of the busy thread in a second.
fn speed(rig: &Rig) -> Result<f64, Failed> {
    let (start, before) = (Instant::now(), rig.mem.read_u64(rig.addr("hot_ticks"))?);
    sleep(Duration::from_millis(400));
    Ok((rig.mem.read_u64(rig.addr("hot_ticks"))? - before) as f64 / start.elapsed().as_secs_f64())
}

/// Millions of accesses a second must slow down neither the game nor Stopar.
pub fn survives_a_flood(kind: Kind) -> Outcome {
    let _turn = Turn::take();
    let mut u = User::start_with(kind, &["--hot"], None)?;
    let before = speed(&u.rig)?;
    let id = u.watch(u.rig.addr("hot_hp"), 4, Watching::Write)?;
    sleep(Duration::from_millis(300));
    let during = speed(&u.rig)?;
    let asked = Instant::now();
    let info = u.watched(id)?;
    let answered = asked.elapsed();
    ensure!(answered < Duration::from_millis(100), "the answer took {answered:?}");
    ensure!(info.incomplete && info.share < 0.5 && info.hits > 100, "{info:?}");
    let site = u.rig.addr("hook_site") + 4;
    ensure!(info.rows.len() == 1 && row(&info, site)?.count == info.hits, "{info:#x?}");
    u.run(Command::StopWatch { id })?;
    let after = speed(&u.rig)?;
    let part = |now: f64| 100. * now / before;
    eprintln!("{}: {:.0} % of the speed while watched, {:.0} % after", kind.name(), part(during), part(after));
    // Other tests run at the same time, so this only finds a game that hardly moves.
    let (fast, free) = (during > before * 0.4, after > before * 0.6);
    ensure!(fast && free, "{:.0} % of the speed, {:.0} % after the end", part(during), part(after));
    runs(&u.rig)
}

/// The watchpoints of a killed Stopar are free again, and the game goes on.
pub fn killed_leaves_nothing(kind: Kind) -> Outcome {
    let _turn = Turn::take();
    let mut u = User::start_with(kind, &[], None)?;
    let (pid, hp) = (u.rig.pid.to_string(), u.rig.addr("poked"));
    let all = |u: &mut User| -> Outcome {
        for i in 0..4 {
            u.watch(hp + i * 4, 4, Watching::Write)?;
        }
        Ok(())
    };
    let (mut child, mut lines) = spawn_role(&["watch-all", &pid, &hp.to_string()], &u.rig.id);
    let line = next_line(&mut lines)?;
    ensure!(line == "watching", "{line}");
    // Somebody else has them all.
    let command = Command::Watch { addr: hp, len: 4, access: Watching::Write, name: String::new() };
    let refused = u.refuses(command)?;
    ensure!(matches!(refused, Error::Watch(Refused::Occupied)), "{refused:?}");
    u.poke()?;
    child.kill()?;
    child.wait()?;
    u.poke()?;
    all(&mut u)?;
    // Another session of the same process gets them once this one is gone.
    let scratch = config(&format!("watch-{}", u.rig.id));
    u.session = Session::new(scratch);
    u.run(Command::Attach { pid: u.rig.pid })?;
    all(&mut u)?;
    u.poke()?;
    hp_falls(&u.rig)?;
    runs(&u.rig)
}

/// Runs until it is killed.
pub fn role(args: &[String]) {
    let mut session = Session::new(config(&format!("watch-role-{}", args[0])));
    let addr: u64 = args[1].parse().unwrap();
    // The memory itself may be out of reach for this process, watchpoints are not.
    let pid = args[0].parse().unwrap();
    let mut points = Vec::new();
    if session.execute(Origin::User, Command::Attach { pid }).is_ok() {
        for i in 0..4 {
            let access = Watching::Write;
            let watch = Command::Watch { addr: addr + i * 4, len: 4, access, name: String::new() };
            session.execute(Origin::User, watch).unwrap();
        }
    } else {
        for i in 0..4 {
            points.push(stopar_target::watch::Watchpoint::open(pid, addr + i * 4, 4, Watching::Write).unwrap());
        }
    }
    println!("watching");
    loop {
        sleep(Duration::from_secs(1));
    }
}

pub fn ends_with_the_game(kind: Kind) -> Outcome {
    let _turn = Turn::take();
    let mut u = User::start_with(kind, &[], None)?;
    let addr = u.rig.addr("hp");
    let id = u.watch(addr, 4, Watching::Write)?;
    wait_until("hits", || u.watched(id).is_ok_and(|w| w.hits > 5))?;
    // SAFETY: we started the process.
    unsafe { libc::kill(u.rig.pid, libc::SIGKILL) };
    wait_until("the end is noticed", || u.watched(id).is_ok_and(|w| w.state == WatchState::Ended))?;
    let info = u.watched(id)?;
    ensure!(row(&info, u.rig.addr("hook_site") + 4)?.count == info.hits, "{info:?}");
    let command = Command::Watch { addr, len: 4, access: Watching::Write, name: String::new() };
    let refused = u.refuses(command)?;
    ensure!(matches!(refused, Error::Watch(Refused::Gone)), "{refused:?}");
    Ok(())
}

/// The whole way to a base address: the value, what writes it, the last offset, and paths that end with it.
pub fn narrows_the_pointer_scan(kind: Kind) -> Outcome {
    let _turn = Turn::take();
    let mut u = User::start_with(kind, &["--world"], None)?;
    let health = u.rig.addr("player_health");
    let last = if kind.bits == 64 { 0x1a0 } else { 0x19c };
    let id = u.watch(health, 4, Watching::Write)?;
    u.hit()?;
    sleep(Duration::from_millis(150));
    let info = u.watched(id)?;
    ensure!(info.hits == 1 && info.rows.len() == 1, "{info:#x?}");
    let found = info.rows[0].last.as_ref()?;
    ensure!((found.offset, found.object) == (last, health - last as u64), "{:#x?}", info.rows[0]);

    let mut find = |last| -> Result<(Vec<PathRow>, PathOptions), Failed> {
        u.run(Command::FindPaths { addr: health, kind: FLOAT, name: "Health".into(), options: None, last })?;
        let wait = Command::WaitJob { time: Duration::from_secs(60) };
        ask!(u, wait, Reply::Job(JobState::Finished(s)) => ensure!(s.paths, "{s:?}"));
        let info = ask!(u, Command::PathsInfo, Reply::Paths(info) => info.ok_or("no paths")?);
        ask!(u, Command::Paths { offset: 0, limit: usize::MAX }, Reply::PathRows(rows) => Ok((rows, info.options)))
    };
    let ((all, first), (exact, second)) = (find(None)?, find(Some(last))?);
    // The microseconds since the start of the program pass through the addresses of its heap. When a search meets them
    // there, paths begin with them that lead elsewhere a moment later. All the others have to hold.
    let clock = u.rig.addr("elapsed_us");
    let wrong =
        |r: &&PathRow| r.offsets.last() != Some(&last) || r.through.first() != Some(&clock) && r.end() != Some(health);
    let wrong: Vec<&PathRow> = exact.iter().filter(wrong).take(5).collect();
    ensure!(wrong.is_empty(), "{wrong:?}");
    let way = [0x38, 0x2b0, last];
    ensure!(exact.iter().any(|r| r.offsets == way), "the path that always works is missing");
    // The automatic search tries longer paths and offsets until it has enough of them, so the second one may go
    // further. Within what both of them have tried, it finds exactly those paths of the first that end this way.
    let exe = std::path::Path::new(kind.program()?).file_name().unwrap().to_str().unwrap();
    let tried = |r: &PathRow, o: &PathOptions| {
        let reach = if o.negative { -i64::from(o.max_offset) } else { 0 }..=i64::from(o.max_offset);
        let near = r.offsets.iter().all(|offset| reach.contains(&i64::from(*offset)));
        near && r.offsets.len() <= o.depth && (o.modules != PathModules::Main || *r.module == *exe)
    };
    // The clock starts a path in one search and not in the other, and so may other counters.
    let bases: BTreeSet<u64> = all.iter().chain(&exact).map(|r| r.through[0]).collect();
    let rig = &u.rig;
    let values = || bases.iter().map(|base| rig.mem.read_u64(*base).ok()).collect::<Vec<_>>();
    let before = values();
    sleep(Duration::from_millis(100));
    let moving = bases.iter().zip(before.into_iter().zip(values()));
    let moving: BTreeSet<u64> = moving.filter(|(_, (before, now))| before != now).map(|(base, _)| *base).collect();
    let common = |rows: &[PathRow]| -> BTreeSet<(String, u64, Vec<i32>)> {
        let ours = rows.iter().filter(|r| r.offsets.last() == Some(&last) && tried(r, &first) && tried(r, &second));
        let ours = ours.filter(|r| r.through[0] != clock && !moving.contains(&r.through[0]));
        ours.map(|r| (r.module.to_string(), r.offset, r.offsets.clone())).collect()
    };
    let (of_all, of_exact) = (common(&all), common(&exact));
    ensure!(!of_exact.is_empty() && of_exact == of_all, "{} and {} paths differ", of_exact.len(), of_all.len());
    let info = ask!(u, Command::PathsInfo, Reply::Paths(info) => info.ok_or("no paths")?);
    ensure!(info.automatic && info.options.last == Some(last), "{info:?}");
    runs(&u.rig)
}

pub fn shows_memory(kind: Kind) -> Outcome {
    let mut u = User::start_with(kind, &[], None)?;
    let site = u.rig.addr("hook_site");
    let view = u.code(site, 3, 4)?;
    let texts: Vec<String> = view.lines.iter().map(|l| l.text()).collect();
    let register = if kind.bits == 64 { "rcx" } else { "ecx" };
    let expected = [format!("mov eax, [{register}]"), "sub eax, edx".into(), format!("mov [{register}], eax")];
    ensure!(view.at == 3 && texts[3..6] == expected, "{texts:?}");
    ensure!(texts[7] == "ret" && view.lines[3].bytes == [0x8b, 0x01], "{texts:?}");
    let exe = std::path::Path::new(kind.program()?).file_name().unwrap().to_str().unwrap();
    let (module, _) = view.lines[3].module.as_ref().ok_or("not in a module")?;
    ensure!(**module == *exe, "{module}");
    // Up line by line gives the same borders as at once.
    let mut at = site;
    for line in view.lines[..3].iter().rev() {
        let up = u.code(at, 1, 0)?;
        ensure!(up.lines[0].addr == line.addr, "{:x} and {:x}", up.lines[0].addr, line.addr);
        at = line.addr;
    }

    // An entry of the table gives its address a name.
    let fields = Fields { description: "Damage".into(), address: format!("{site:X}"), offsets: Vec::new(), kind: INT };
    ask!(u, Command::AddEntry { parent: None, fields }, Reply::Added(_) => ());
    let view = u.code(site, 0, 0)?;
    ensure!(view.lines[0].comment.as_deref() == Some("Damage"), "{:?}", view.lines[0]);

    // Places where nothing is, down to both ends of the address space.
    for addr in [0, 0x10, 0x7fff_ffff_ffff, u64::MAX, u64::MAX - 5, 0xffff_ffff] {
        let view = u.code(addr, 5, 5)?;
        ensure!(!view.lines.is_empty() && view.at < view.lines.len(), "{addr:x}: {view:?}");
        ensure!(view.lines.windows(2).all(|w| w[0].end() == w[1].addr), "{addr:x}: {view:x?}");
        u.bytes(addr, 64)?;
    }

    // Two pages with an address that is gone after them.
    let doomed = u.rig.addr("doomed");
    ensure!(u.bytes(doomed, 32)?.bytes[16..20] == 0x5afe1234u32.to_le_bytes().map(Some), "bytes");
    let actions = u.rig.mem.read_u32(u.rig.addr("actions"))?;
    u.rig.act(2);
    wait_until("the memory is freed", || u.rig.mem.read_u32(u.rig.addr("actions")).is_ok_and(|n| n > actions))?;
    sleep(Duration::from_millis(300));
    let view = u.bytes(doomed, 32)?;
    ensure!(view.bytes.iter().all(Option::is_none), "{view:?}");
    let view = u.code(doomed, 1, 1)?;
    ensure!(!view.lines[view.at].readable(), "{view:?}");

    // Bytes that change are marked.
    let ticks = u.rig.addr("ticks");
    let first = u.bytes(ticks, 16)?;
    ensure!(first.changed.iter().all(|c| !c) && first.access == "read/write", "{first:?}");
    sleep(Duration::from_millis(100));
    let second = u.bytes(ticks, 16)?;
    ensure!(second.changed[0] && !second.changed[7], "{second:?}");
    ensure!(second.place.module.is_some(), "{second:?}");
    runs(&u.rig)
}

/// Code is changed only through the helper, and goes back with undo and with the end of the session.
pub fn changes_code(kind: Kind) -> Outcome {
    let via = if kind.platform == Platform::Proton { Via::Test } else { Via::Namespace };
    let rig = Rig::start(kind, via, Options::default());
    let mut session = Session::new(config(&rig.id));
    session.execute(Origin::User, Command::Attach { pid: rig.pid })?;
    let before = code(&rig)?;
    let mut u = User { rig, session };
    let site = u.rig.addr("hook_site");
    // `sub eax, edx` becomes two instructions that do nothing, so nothing takes health any more.
    let nops = || Command::WriteMemory { addr: site + 2, bytes: vec![0x90; 2] };
    let preview = Command::PreviewCode { addr: site + 2, bytes: vec![0x90; 2] };
    ask!(u, preview, Reply::Code(view) => ensure!(view.lines.len() == 2, "{view:?}"));
    let refused = u.session.execute(Origin::Lua, nops());
    ensure!(matches!(refused, Err(Error::UserOnly)), "{refused:?}");
    let hp = |u: &User| u.rig.mem.read_u32(u.rig.addr("hp"));
    let ticks = |u: &User| -> Outcome {
        let now = u.rig.mem.read_u64(u.rig.addr("ticks"))?;
        wait_until("ticks", || u.rig.mem.read_u64(u.rig.addr("ticks")).is_ok_and(|n| n > now + 5))
    };
    for _ in 0..5 {
        u.run(nops())?;
        ticks(&u)?;
        let kept = hp(&u)?;
        ticks(&u)?;
        ensure!(hp(&u)? == kept, "the health still falls");
        let view = u.code(site, 0, 2)?;
        ensure!(!view.lines[0].patched && view.lines[1].patched && view.lines[2].patched, "{view:?}");
        let refused = u.refuses(Command::WriteMemory { addr: site + 3, bytes: vec![0xc3] })?;
        ensure!(matches!(refused, Error::AlreadyPatched { .. }), "{refused}");
        u.run(Command::Undo)?;
        code_unchanged(&u.rig, &before)?;
        hp_falls(&u.rig)?;
    }
    let refused = u.refuses(Command::WriteMemory { addr: site, bytes: vec![0x90; 33] })?;
    ensure!(matches!(refused, Error::TooMuchCode), "{refused}");
    // An entry of the table that lies in code goes the same way, and cannot be frozen.
    let fields = Fields {
        description: "Code".into(),
        address: format!("{:X}", site + 2),
        offsets: Vec::new(),
        kind: ValueKind::Bytes(2),
    };
    let key = ask!(u, Command::AddEntry { parent: None, fields }, Reply::Added(keys) => keys[0]);
    let refused = u.refuses(Command::Freeze { key, on: true })?;
    ensure!(matches!(refused, Error::FrozenCode), "{refused}");
    u.run(Command::SetEntryValue { key, text: "90 90".into() })?;
    ensure!(u.session.history().last().is_some_and(|h| h.patch.is_some()), "not through the helper");
    // The end of the session takes the change back.
    u.session = Session::new(config(&u.rig.id));
    code_unchanged(&u.rig, &before)?;
    hp_falls(&u.rig)?;
    runs(&u.rig)
}
