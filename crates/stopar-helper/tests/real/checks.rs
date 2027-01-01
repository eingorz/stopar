//! The individual checks. Each one starts its own test program.

use crate::{
    rig::{self, HELPER, Kind, Options, Platform, Prefix, Rig, Via, tmp},
    root, scan, script, speed, table, watch,
};
use libtest_mimic::Failed;
use std::{
    env,
    io::{BufRead, BufReader},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{Command as AppCommand, Config, Effect, Error as AppError, Origin, Reply, Session};
use stopar_helper::{Client, Error, protocol::FailKind};
use stopar_target::{
    Bits, Memory, ModuleKind, maps, modules,
    process::{self, Pick},
    watch::{Access, Watchpoint},
};

use stopar_testprogs::run::SHARED;

pub type Outcome = Result<(), Failed>;

/// Bytes at `hook_site`, see `target.c`.
const SITE: [u8; 14] = [0x8b, 0x01, 0x29, 0xd0, 0x89, 0x01, 0x0f, 0x1f, 0x84, 0, 0, 0, 0, 0];

macro_rules! ensure {
    ($cond:expr, $($why:tt)+) => {
        if !$cond {
            return Err(format!($($why)+).into());
        }
    };
}
pub(crate) use ensure;

pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) -> Outcome {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        ensure!(Instant::now() < deadline, "did not happen in time: {what}");
        sleep(Duration::from_millis(2));
    }
    Ok(())
}

/// The program keeps counting on all threads and no interrupted Sleep ended early.
pub fn runs(rig: &Rig) -> Outcome {
    let mut counters = vec![("ticks", 50), ("sleeps", 5)];
    if rig.mem.read_u64(rig.addr("hot_ticks"))? > 0 {
        counters.push(("hot_ticks", 1000));
    }
    let start: Vec<u64> = counters.iter().map(|(n, _)| rig.mem.read_u64(rig.addr(n))).collect::<Result<_, _>>()?;
    for ((name, step), start) in counters.iter().zip(start) {
        wait_until(name, || rig.mem.read_u64(rig.addr(name)).is_ok_and(|now| now >= start + step))?;
    }
    let early = rig.mem.read_u64(rig.addr("early_sleeps"))?;
    ensure!(early == 0, "{early} Sleep calls ended early");
    Ok(())
}

/// The check in [`runs`] has to see a wait of the program that was broken off. Here this is done on purpose: the main
/// thread is stopped in the middle of its wait, and the system call returns as if its time were over.
pub fn interrupted_sleep(kind: Kind) -> Outcome {
    const TRIES: u64 = 40;
    let rig = Rig::start(kind, Via::Test, Options { args: &[], ..Default::default() });
    let early = || rig.mem.read_u64(rig.addr("early_sleeps"));
    let none = std::ptr::null_mut::<libc::c_void>();
    let pid = rig.pid;
    let call = |request, data: *mut libc::c_void| -> Outcome {
        // SAFETY: the program is a child of this test, and `data` is null or points to registers that live on.
        let result = unsafe { libc::ptrace(request, pid, none, data) };
        ensure!(result != -1, "ptrace {request}: {}", std::io::Error::last_os_error());
        Ok(())
    };
    let before = early()?;
    let mut broken = 0;
    for i in 0..TRIES {
        // At another moment of the wait each time.
        sleep(Duration::from_micros(20_000 + i * 1_370));
        call(libc::PTRACE_SEIZE, none.cast())?;
        call(libc::PTRACE_INTERRUPT, none.cast())?;
        let mut status = 0;
        // SAFETY: the thread is being stopped, and `status` outlives the call.
        let stopped = unsafe { libc::waitpid(pid, &raw mut status, libc::__WALL) };
        ensure!(stopped == pid && libc::WIFSTOPPED(status), "the thread did not stop: {status:#x}");
        // SAFETY: zeros are valid registers, and the kernel overwrites them.
        let mut regs: libc::user_regs_struct = unsafe { std::mem::zeroed() };
        call(libc::PTRACE_GETREGS, (&raw mut regs).cast())?;
        // The kernel would begin the call again, which is how a wait goes on after a stop.
        if regs.orig_rax as i64 >= 0 && (-516..=-512).contains(&(regs.rax as i64)) {
            (regs.orig_rax, regs.rax) = (u64::MAX, 0);
            call(libc::PTRACE_SETREGS, (&raw mut regs).cast())?;
            broken += 1;
        }
        call(libc::PTRACE_DETACH, none.cast())?;
    }
    let noticed = early()? - before;
    eprintln!("{}: {noticed} of {broken} interrupted waits noticed", kind.name());
    ensure!(broken >= TRIES / 2, "only {broken} waits were interrupted");
    // The tolerance hides a fifth of them, when they are interrupted at any moment.
    ensure!(noticed * 10 >= broken * 6, "{noticed} of {broken} interrupted waits were noticed");
    Ok(())
}

fn hp(rig: &Rig) -> Result<i32, Failed> {
    Ok(rig.mem.read_u32(rig.addr("hp"))? as i32)
}

pub fn hp_falls(rig: &Rig) -> Outcome {
    let start = hp(rig)?;
    wait_until("HP falls", || hp(rig).is_ok_and(|now| now < start - 10))
}

/// A copy of all code from files, to show that nothing of ours remained.
pub fn code(rig: &Rig) -> Result<Vec<(u64, String, Vec<u8>)>, Failed> {
    let exec = maps::read(rig.pid)?.into_iter().filter(|m| m.exec && m.read && m.is_file());
    Ok(exec
        .map(|m| {
            let mut bytes = vec![0; m.len() as usize];
            let got = rig.mem.read_partial(m.start, &mut bytes);
            bytes.truncate(got);
            (m.start, m.path, bytes)
        })
        .collect())
}

pub fn code_unchanged(rig: &Rig, before: &[(u64, String, Vec<u8>)]) -> Outcome {
    let now = code(rig)?;
    for (start, path, bytes) in before {
        if let Some((.., current)) = now.iter().find(|(s, p, _)| s == start && p == path) {
            let diff = bytes.iter().zip(current).position(|(a, b)| a != b);
            ensure!(diff.is_none(), "changed code in {path} at {:#x}", start + diff.unwrap() as u64);
        }
    }
    Ok(())
}

/// Each helper needs a bit of memory of its own in some programs, and there has to be enough for many of them.
pub fn many_helpers(kind: Kind) -> Outcome {
    let via = if kind.platform == Platform::Proton { Via::Test } else { Via::Namespace };
    let mut rig = Rig::start(kind, via, Options::default());
    let site = rig.addr("hook_site");
    for round in 0..24 {
        let mut client = rig.take_client("");
        let mem = client.open(rig.pid)?;
        if round % 2 == 0 {
            let hook = install(&mut client, &mem, site, kind.bits, false)?;
            hook_works(&rig, &hook)?;
        } else {
            let addr = client.alloc(Some(site), 0x1000)?;
            client.free(addr)?;
        }
    }
    ensure!(site_is_original(&rig), "the hook is still there");
    hp_falls(&rig)?;
    runs(&rig)
}

/// Here all threads wait in Wine nearly all the time, as in a game in the background.
pub fn sleeping_program(kind: Kind) -> Outcome {
    let mut rig = Rig::start(kind, kind.via(), Options { args: &[], ..Default::default() });
    let mut client = rig.take_client("");
    let mem = client.open(rig.pid)?;
    let started = Instant::now();
    for i in 0..10u8 {
        let addr = client.alloc(Some(rig.addr("hook_site")), 0x10_0000)?;
        mem.write(addr, &[i; 0x1000])?;
        ensure!(mem.read_vec(addr, 0x1000)? == [i; 0x1000], "it is no memory");
    }
    println!("{}: 1 MB ten times in {:?}", kind.name(), started.elapsed());
    hp_falls(&rig)?;
    runs(&rig)
}

pub struct Hook {
    pub patch: u32,
    counter: u64,
}

fn alloc_code(client: &mut Client, site: u64, far: bool) -> Result<u64, Error> {
    client.alloc((!far).then_some(site), 4096)
}

/// God mode: skips the subtraction of HP and counts passes. `far` uses an absolute jump.
pub fn install(client: &mut Client, mem: &Memory, site: u64, bits: u32, far: bool) -> Result<Hook, Error> {
    let code = alloc_code(client, site, far)?;
    install_at(client, mem, code, site, bits, far)
}

fn install_at(client: &mut Client, mem: &Memory, code: u64, site: u64, bits: u32, far: bool) -> Result<Hook, Error> {
    let counter = code + 0x800;
    let rel = |from: u64, to: u64| (to.wrapping_sub(from + 4) as u32).to_le_bytes();
    let absolute = |to: u64| [&[0xff, 0x25, 0, 0, 0, 0][..], &to.to_le_bytes()].concat();

    // lock inc dword [counter]; mov eax,[rcx]; mov [rcx],eax; jmp back
    let mut body = vec![0xf0, 0xff, 0x05];
    body.extend(if bits == 64 { rel(code + 3, counter) } else { (counter as u32).to_le_bytes() });
    body.extend([0x8b, 0x01, 0x89, 0x01]);
    let (store, back) = (code + 9, code + 11);
    let (new, moves) = if far {
        body.extend(absolute(site + 14));
        (absolute(code), vec![(site + 2, store), (site + 4, store), (site + 6, back)])
    } else {
        body.push(0xe9);
        body.extend(rel(back + 1, site + 6));
        let jump = [&[0xe9][..], &rel(site + 1, code), &[0x90]].concat();
        (jump, vec![(site + 2, store), (site + 4, store)])
    };
    mem.write(code, &body).map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
    let patch = client.patch(site, &SITE[..new.len()], &new, &moves)?;
    Ok(Hook { patch, counter })
}

pub fn hook_works(rig: &Rig, hook: &Hook) -> Outcome {
    let count = || rig.mem.read_u32(hook.counter).unwrap_or(0);
    let start = count();
    wait_until("the hook counts", || count() > start.wrapping_add(20))?;
    let (before, ticks) = (hp(rig)?, rig.mem.read_u64(rig.addr("ticks"))?);
    wait_until("ticks", || rig.mem.read_u64(rig.addr("ticks")).is_ok_and(|now| now > ticks + 10))?;
    ensure!(hp(rig)? == before, "HP still falls with the hook");
    Ok(())
}

pub fn site_is_original(rig: &Rig) -> bool {
    rig.mem.read_array::<14>(rig.addr("hook_site")).is_ok_and(|b| b == SITE)
}

pub fn access_as_ancestor(kind: Kind) -> Outcome {
    // Rig::start opens memory from the test process, which is an ancestor.
    let mut rig = Rig::start(kind, kind.via(), Options::default());
    if kind.via() == Via::Helper {
        let mem = rig.take_client("").open(rig.pid)?;
        ensure!(mem.read_u64(rig.addr("scratch"))? == 0x1122334455667788, "the helper reads another value");
    }
    runs(&rig)
}

/// A helper started beside the target is not its ancestor. It succeeds only where the target runs
/// in a user namespace created by the same user.
pub fn access_as_foreign_process(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options::default());
    foreign(&rig, kind.platform == Platform::Proton)
}

pub fn access_in_user_namespace(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Namespace, Options::default());
    foreign(&rig, true)
}

fn foreign(rig: &Rig, allowed: bool) -> Outcome {
    let mut client = Client::start(stopar_helper::direct(Path::new(HELPER)))?;
    match client.open(rig.pid) {
        Ok(mem) if allowed => {
            ensure!(mem.read_u64(rig.addr("scratch"))? == 0x1122334455667788, "reads another value");
            client.alloc(None, 4096)?;
        }
        Err(e) if !allowed && e.is(FailKind::Permission) => {}
        Ok(_) => return Err("the kernel unexpectedly allowed access".into()),
        Err(e) => return Err(e.into()),
    }
    drop(client);
    let mut session = Session::new(Config { helper: HELPER.into(), ..Config::default() });
    match session.execute(Origin::User, AppCommand::AttachWithHelper { pid: rig.pid, privileged: false }) {
        Ok(Reply::Attached { .. }) if allowed => {}
        Err(AppError::NeedsHelper) if !allowed => {}
        other => return Err(format!("session: {other:?}").into()),
    }
    runs(rig)
}

pub fn session(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options::default());
    let mut session = Session::default();
    let mut run = |command| session.execute(Origin::User, command);
    let Reply::AntiCheat(None) = run(AppCommand::DetectAntiCheat { pid: rig.pid })? else {
        return Err("false anti-cheat".into());
    };
    let Reply::Attached { bits } = run(AppCommand::Attach { pid: rig.pid })? else {
        return Err("unexpected reply".into());
    };
    let expected = if kind.bits == 32 { Bits::B32 } else { Bits::B64 };
    ensure!(bits == expected, "bitness {bits:?}");

    let Reply::Modules(list) = run(AppCommand::ListModules)? else { return Err("unexpected reply".into()) };
    let exe = Path::new(kind.program()?).file_name().unwrap().to_str().unwrap();
    let (module_kind, library) = if kind.platform == Platform::Native {
        (ModuleKind::Elf, "libc.so.6")
    } else {
        (ModuleKind::Pe, "kernel32.dll")
    };
    for name in [exe, library] {
        let module = modules::find(&list, name).ok_or(format!("module {name} is missing"))?;
        ensure!(module.kind == module_kind && module.bits == expected, "{module:?}");
        ensure!(module.in_loader == (module_kind == ModuleKind::Pe), "{name} is not in the loader list");
    }
    let exe = modules::find(&list, exe).unwrap();
    for name in ["hp", "hook_site", "early_sleeps"] {
        let inside = (exe.base..exe.base + exe.size).contains(&rig.addr(name));
        ensure!(inside, "{name} lies outside {exe:?}");
    }

    let mut read = |addr, len| match run(AppCommand::ReadMemory { addr, len }) {
        Ok(Reply::Bytes(bytes)) => Ok(bytes),
        other => Err(Failed::from(format!("reading {addr:#x}: {other:?}"))),
    };
    let number = |bytes: Vec<u8>| bytes.iter().rev().fold(0u64, |value, b| value << 8 | u64::from(*b));
    let pointer = kind.bits as usize / 8;
    let outer = number(read(rig.addr("chain"), pointer)?);
    let inner = number(read(outer + 0x18, pointer)?);
    ensure!(number(read(inner + 0x2c, 4)?) == 4242, "the pointer chain does not match");
    let float = f32::from_bits(number(read(rig.addr("hp_float"), 4)?) as u32);
    ensure!(float <= 1000.0 && float.fract().abs() % 0.5 == 0.0, "float HP is {float}");

    let scratch = rig.addr("scratch");
    let write = AppCommand::WriteMemory { addr: scratch, bytes: vec![0xaa; 8] };
    ensure!(write.effect() == Effect::Write, "a write is reported as a read");
    run(write)?;
    ensure!(rig.mem.read_u64(scratch)? == 0xaaaa_aaaa_aaaa_aaaa, "the write had no effect");
    run(AppCommand::Undo)?;
    ensure!(rig.mem.read_u64(scratch)? == 0x1122334455667788, "undo did not restore the value");
    run(AppCommand::WriteMemory { addr: rig.addr("hp"), bytes: 5_000_000i32.to_le_bytes().to_vec() })?;
    wait_until("the program uses the new HP", || hp(&rig).is_ok_and(|now| now < 5_000_000 && now > 4_000_000))?;
    ensure!(session.history().len() == 1, "the history has {} writes", session.history().len());
    runs(&rig)
}

/// A watchpoint from a process that may not access the target's memory, and its `kill -9`.
pub fn watchpoint(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options::default());
    let expected_ip = rig.addr("hook_site") + 6;
    let expected_cs = if kind.bits == 32 { 0x23 } else { 0x33 };
    // Twice, to show that the debug registers are free again after kill -9.
    for _ in 0..2 {
        let hp = rig.addr("hp").to_string();
        let (mut child, mut lines) = spawn_role(&["watch", &rig.pid.to_string(), &hp], &rig.id);
        let memory = next_line(&mut lines)?;
        let may_open = kind.platform == Platform::Proton;
        ensure!(memory == format!("memory {may_open}"), "unrelated process: {memory}");
        for _ in 0..20 {
            let hit = next_line(&mut lines)?;
            ensure!(
                hit == format!("hit {expected_ip:x} {expected_cs:x}"),
                "{hit}, expected {expected_ip:x} {expected_cs:x}"
            );
        }
        hp_falls(&rig)?;
        child.kill()?;
        child.wait()?;
        runs(&rig)?;
    }
    hp_falls(&rig)
}

pub fn hook_and_revert(kind: Kind) -> Outcome {
    hook(kind, false)
}

pub fn hook_far(kind: Kind) -> Outcome {
    hook(kind, true)
}

fn hook(kind: Kind, far: bool) -> Outcome {
    let mut rig = Rig::start(kind, kind.via(), Options::default());
    let before = code(&rig)?;
    let mut client = rig.take_client("");
    let mem = client.open(rig.pid)?;
    // The hot thread is often inside the patched bytes; repetition tests that.
    let site = rig.addr("hook_site");
    let code = alloc_code(&mut client, site, far)?;
    // Each allocation interrupts the main thread in the middle of Sleep; `runs` then checks that it slept on.
    for _ in 0..6 {
        match alloc_code(&mut client, site, far) {
            // Wine32 has room for only a few pages.
            Err(e) if e.is(FailKind::NoSpace) => break,
            other => drop(other?),
        }
    }
    runs(&rig)?;
    for round in 0..20 {
        let hook = install_at(&mut client, &mem, code, site, kind.bits, far)?;
        if round == 0 {
            let distance = hook.counter.abs_diff(rig.addr("hook_site"));
            ensure!(far || kind.bits == 32 || distance < 1 << 31, "the code is {distance:#x} away");
        }
        hook_works(&rig, &hook)?;
        client.revert(hook.patch)?;
        ensure!(site_is_original(&rig), "the bytes were not restored");
        hp_falls(&rig)?;
    }
    // Closing the connection also reverts what was not reverted by hand.
    install_at(&mut client, &mem, code, site, kind.bits, far)?;
    ensure!(!site_is_original(&rig), "the hook was not written");
    drop(client);
    code_unchanged(&rig, &before)?;
    hp_falls(&rig)?;
    runs(&rig)
}

/// Points at which the helper can kill itself with SIGKILL in a debug build.
pub const STAGES: [&str; 8] = [
    "open-stopped",
    "stopped",
    "hijacked",
    "syscall-entry",
    "syscall-exit",
    "patch-before-write",
    "patch-halfway",
    "patch-after-write",
];
/// The same while Wine is asked for memory, only in 32-bit programs in Wine.
pub const WINE_STAGES: [&str; 2] = ["wine-before-call", "wine-called"];

/// Enough memory for large scripts, which stays ours whatever the program allocates, and is free again later.
pub fn allocations(kind: Kind) -> Outcome {
    let mut rig = Rig::start(kind, kind.via(), Options::default());
    let before = code(&rig)?;
    let mut client = rig.take_client("");
    let mem = client.open(rig.pid)?;
    let site = rig.addr("hook_site");
    let mut blocks = Vec::new();
    for (i, size) in [0x1000, 0x10_0000, 0x3000, 0x1_0000, 0x8_0000].into_iter().cycle().take(20).enumerate() {
        let addr = client.alloc(Some(site), size)?;
        ensure!(kind.bits == 64 || addr + u64::from(size) <= 1 << 32, "{addr:#x} is out of reach");
        let fill: Vec<u8> = (0..size).map(|at| (at / 7 + i as u32) as u8).collect();
        ensure!(mem.read_vec(addr, fill.len())?.iter().all(|b| *b == 0), "the memory is not empty");
        mem.write(addr, &fill)?;
        blocks.push((addr, fill));
    }
    let actions = rig.mem.read_u32(rig.addr("actions"))?;
    rig.act(6);
    wait_until("the program used up its memory", || {
        rig.mem.read_u32(rig.addr("actions")).is_ok_and(|now| now > actions)
    })?;
    for (addr, fill) in &blocks {
        ensure!(mem.read_vec(*addr, fill.len())? == *fill, "somebody has overwritten {addr:#x}");
        client.free(*addr)?;
        ensure!(client.free(*addr).is_err_and(|e| e.is(FailKind::Invalid)), "{addr:#x} was freed twice");
    }
    ensure!(client.free(site).is_err_and(|e| e.is(FailKind::Invalid)), "memory of the program was freed");
    // The hook goes through the memory all the time, so it cannot be freed until the hook is gone.
    let hook = install(&mut client, &mem, site, kind.bits, false)?;
    hook_works(&rig, &hook)?;
    client.revert(hook.patch)?;
    client.free(hook.counter - 0x800)?;
    code_unchanged(&rig, &before)?;
    hp_falls(&rig)?;
    runs(&rig)
}

pub fn kill_during(kind: Kind, stage: &str) -> Outcome {
    kill_during_with(kind, stage, &["--hot"])
}

/// The same when all threads wait in Wine, one of them forever.
pub fn kill_during_sleep(kind: Kind, stage: &str) -> Outcome {
    kill_during_with(kind, stage, &["--forever"])
}

fn kill_during_with(kind: Kind, stage: &str, args: &[&str]) -> Outcome {
    // Where another helper has to go on after the crash, it needs access as well.
    let another = WINE_STAGES.contains(&stage);
    let via = if another { Via::Namespace } else { kind.via() };
    let mut rig = Rig::start(kind, via, Options { args, fault: stage, ..Default::default() });
    let before = code(&rig)?;
    let mut client = rig.take_client(stage);
    let opened = client.open(rig.pid);
    match opened.and_then(|mem| install(&mut client, &mem, rig.addr("hook_site"), kind.bits, false)) {
        Err(Error::HelperDied { problems, .. }) if problems.is_empty() => {}
        Err(e) => return Err(format!("{stage}: {e:?}").into()),
        Ok(_) => return Err(format!("{stage}: the helper did not crash").into()),
    }
    code_unchanged(&rig, &before)?;
    // The next helper must not be held up by what the first one has left in threads that wait.
    let mut next = Client::start(stopar_helper::direct(Path::new(HELPER)))?;
    match next.open(rig.pid) {
        Ok(mem) => {
            let hook = install(&mut next, &mem, rig.addr("hook_site"), kind.bits, false)?;
            hook_works(&rig, &hook)?;
            next.revert(hook.patch)?;
        }
        Err(e) if !another && e.is(FailKind::Permission) => {}
        Err(e) => return Err(format!("the next helper: {e}").into()),
    }
    hp_falls(&rig)?;
    runs(&rig)
}

pub fn kill(pid: i32, signal: i32) {
    // SAFETY: only processes that the test itself started.
    unsafe { libc::kill(pid, signal) };
}

pub fn kill_worker(kind: Kind) -> Outcome {
    let mut rig = Rig::start(kind, kind.via(), Options::default());
    let before = code(&rig)?;
    let mut client = rig.take_client("");
    let mem = client.open(rig.pid)?;
    let hook = install(&mut client, &mem, rig.addr("hook_site"), kind.bits, false)?;
    hook_works(&rig, &hook)?;
    kill(client.worker, libc::SIGKILL);
    match client.wait_for_crash() {
        Error::HelperDied { restored: 1, problems } if problems.is_empty() => {}
        e => return Err(format!("watchdog: {e:?}").into()),
    }
    code_unchanged(&rig, &before)?;
    hp_falls(&rig)?;
    runs(&rig)
}

/// Crash of both helper processes: nobody is left to revert the changes, but the hook stays whole and the program runs.
pub fn kill_both(kind: Kind) -> Outcome {
    let mut rig = Rig::start(kind, kind.via(), Options::default());
    let mut client = rig.take_client("");
    let mem = client.open(rig.pid)?;
    let hook = install(&mut client, &mem, rig.addr("hook_site"), kind.bits, false)?;
    // A suspended worker has no time to react to the end of the watchdog.
    kill(client.worker, libc::SIGSTOP);
    kill(client.helper_pid(), libc::SIGKILL);
    kill(client.worker, libc::SIGKILL);
    drop(client);
    ensure!(!site_is_original(&rig), "somebody restored the bytes");
    hook_works(&rig, &hook)?;
    runs(&rig)
}

pub fn kill_ui(kind: Kind) -> Outcome {
    let id = format!("ui-{}", kind.name());
    let prefix = Prefix::take(kind.platform);
    let (mut child, mut lines) = spawn_role_in(prefix.as_ref(), &["ui", &kind.name(), &id], &id);
    let line = next_line(&mut lines)?;
    let fields: Vec<&str> = line.split(' ').collect();
    ensure!(fields[0] == "hooked", "{line}");
    let pid = fields[1].parse()?;
    let addresses =
        fields[2..].iter().filter_map(|f| f.split_once('=')).map(|(k, v)| (k.to_owned(), v.parse().unwrap())).collect();
    let rig = Rig { id, pid, root: pid, addresses, mem: Memory::open(pid)?, client: None, prefix };
    ensure!(!site_is_original(&rig), "the hook is not written");
    child.kill()?;
    child.wait()?;
    wait_until("the helper restored the bytes", || site_is_original(&rig))?;
    hp_falls(&rig)?;
    runs(&rig)
}

/// After `exec` the same process is another program; the helper must keep its hands off it.
pub fn restart_with_active_hook(kind: Kind) -> Outcome {
    let mut rig = Rig::start(kind, kind.via(), Options::default());
    let mut client = rig.take_client("");
    let mem = client.open(rig.pid)?;
    let hook = install(&mut client, &mem, rig.addr("hook_site"), kind.bits, false)?;
    hook_works(&rig, &hook)?;
    rig.restart();
    let before = code(&rig)?;
    match client.alloc(None, 4096) {
        Err(e) if e.is(FailKind::Gone) => {}
        other => return Err(format!("allocation in the new program: {other:?}").into()),
    }
    kill(client.worker, libc::SIGKILL);
    match client.wait_for_crash() {
        Error::HelperDied { restored: 0, problems } if problems.is_empty() => {}
        e => return Err(format!("watchdog: {e:?}").into()),
    }
    code_unchanged(&rig, &before)?;
    hp_falls(&rig)?;
    runs(&rig)
}

/// A process that disabled dumps is refused, and before the helper touches it with ptrace.
pub fn refuses_disabled_dumps(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options::default());
    let actions = rig.mem.read_u32(rig.addr("actions"))?;
    // While we trace it, any attempt of the helper would end as `Busy`.
    // SAFETY: attaches to our own test program without stopping it; ends with this thread.
    let traced = unsafe { libc::ptrace(libc::PTRACE_SEIZE, rig.pid, 0, 0) };
    ensure!(traced == 0, "cannot trace the test program");
    rig.act(4);
    wait_until("dumps are disabled", || rig.mem.read_u32(rig.addr("actions")).is_ok_and(|now| now > actions))?;
    let mut client = Client::start(stopar_helper::direct(Path::new(HELPER)))?;
    match client.open(rig.pid) {
        Err(e) if e.is(FailKind::NotOwned) => {}
        other => return Err(format!("protected process: {other:?}").into()),
    }
    runs(&rig)
}

/// Replaces code that a busy thread runs all the time with one-byte instructions. Restoring the longer
/// original ones under a thread in the middle would crash the program.
pub fn revert_under_a_busy_thread(kind: Kind) -> Outcome {
    let mut rig = Rig::start(kind, kind.via(), Options::default());
    let mut client = rig.take_client("");
    client.open(rig.pid)?;
    let site = rig.addr("hook_site");
    let stay = [(site + 2, site + 2), (site + 4, site + 4), (site + 6, site + 6)];
    for _ in 0..300 {
        let patch = client.patch(site, &SITE, &[0x90; SITE.len()], &stay)?;
        client.revert(patch)?;
        ensure!(site_is_original(&rig), "the bytes were not restored");
    }
    hp_falls(&rig)?;
    runs(&rig)
}

/// If the parent ignores SIGCHLD, the kernel does not tell the watchdog how the worker ended.
pub fn crash_with_ignored_sigchld(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Namespace, Options::default());
    let mut command = stopar_helper::direct(Path::new(HELPER));
    // SAFETY: `signal` may be called between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
            Ok(())
        });
    }
    let mut client = Client::start(command)?;
    let mem = client.open(rig.pid)?;
    install(&mut client, &mem, rig.addr("hook_site"), kind.bits, false)?;
    kill(client.worker, libc::SIGKILL);
    match client.wait_for_crash() {
        Error::HelperDied { restored: 1, problems } if problems.is_empty() => {}
        e => return Err(format!("watchdog: {e:?}").into()),
    }
    ensure!(site_is_original(&rig), "the bytes were not restored");
    runs(&rig)
}

pub fn finds_game(kind: Kind) -> Outcome {
    let launcher = Rig::start(kind, Via::Test, Options { launcher: true, ..Default::default() });
    let all = launcher.processes();
    let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
    ensure!(
        names.contains(&"GameLauncher.exe") && names.contains(&"services.exe"),
        "the launcher is missing: {names:?}"
    );
    let exe = Path::new(kind.program()?).file_name().unwrap().to_str().unwrap();
    let game = process::Process::read(launcher.pid).ok_or("the game has ended")?;
    ensure!(game.name == exe, "picked {}", game.name);
    ensure!(process::pick_game(&all) == Pick::Game(launcher.pid), "the choice is not stable");
    if kind.platform == Platform::Proton {
        // In Proton a container keeps the whole tree together, so knowing the launcher process is enough.
        let tree = process::tree(&process::list(), launcher.root);
        ensure!(process::pick_game(&tree) == Pick::Game(launcher.pid), "the launcher's tree does not contain the game");
    }
    runs(&launcher)
}

pub fn spawn_role(args: &[&str], id: &str) -> (Child, impl Iterator<Item = std::io::Result<String>> + use<>) {
    spawn_role_in(None, args, id)
}

pub fn spawn_role_in(
    prefix: Option<&Prefix>,
    args: &[&str],
    id: &str,
) -> (Child, impl Iterator<Item = std::io::Result<String>> + use<>) {
    let mut child = Command::new(env::current_exe().unwrap())
        .envs(prefix.map(|p| (rig::PREFIX, &p.dir)))
        .arg("--role")
        .args(args)
        .env(SHARED, tmp())
        .env("STOPAR_TEST_RIG", id)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    (child, lines)
}

pub fn next_line(lines: &mut impl Iterator<Item = std::io::Result<String>>) -> Result<String, Failed> {
    Ok(lines.next().ok_or("the helper process ended")??)
}

/// Helper processes that a test kills with SIGKILL.
pub fn role(args: &[String]) {
    // Some of them run forever, and nobody would end them after a kill -9 of the tests.
    // SAFETY: only asks for a signal at the end of the parent.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    match args[0].as_str() {
        "watch" => {
            let (pid, addr) = (args[1].parse().unwrap(), args[2].parse().unwrap());
            println!("memory {}", Memory::open(pid).is_ok());
            let mut watch = Watchpoint::open(pid, addr, 4, Access::Write).unwrap();
            loop {
                for hit in watch.poll(Duration::from_millis(100)).unwrap() {
                    println!("hit {:x} {:x}", hit.next_ip, hit.cs);
                }
            }
        }
        "ui" => {
            // SAFETY: changes only who inherits orphaned descendants.
            unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
            let kind = Kind::parse(&args[1]);
            let mut rig = Rig::start(kind, kind.via(), Options { id: Some(args[2].clone()), ..Default::default() });
            let mut client = rig.take_client("");
            let mem = client.open(rig.pid).unwrap();
            let hook = install(&mut client, &mem, rig.addr("hook_site"), kind.bits, false).unwrap();
            hook_works(&rig, &hook).unwrap();
            let addresses: Vec<String> = rig.addresses.iter().map(|(k, v)| format!("{k}={v}")).collect();
            println!("hooked {} {}", rig.pid, addresses.join(" "));
            loop {
                sleep(Duration::from_secs(1));
            }
        }
        "speed" => speed::change_forever(&args[1..]),
        "lua" => crate::lua::role(&args[1..]),
        "agent" => crate::agent::role(&args[1..]),
        "watch-all" => watch::role(&args[1..]),
        "script" => script::toggle_forever(&args[1..]),
        "scan" => scan::scan_forever(),
        "freeze" => table::freeze_role(&args[1..]),
        "root" => root::role(&args[1..]),
        other => panic!("unknown role {other}"),
    }
}
