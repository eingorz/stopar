//! The speed of time in a running program: how fast it really is, that time never goes back, and what happens
//! when Stopar or its helper is killed.

use crate::{
    checks::{
        Outcome, code, code_unchanged, ensure, hp_falls, kill, next_line, runs, site_is_original, spawn_role,
        wait_until,
    },
    rig::{Kind, Options, Platform, Rig},
    script::{is_running, start_with, without_damage},
    table::{User, ask, config},
};
use libtest_mimic::Failed;
use std::{
    sync::mpsc::channel,
    thread::{self, sleep},
    time::{Duration, Instant},
};
use stopar_app::{Command, Error, Heard, Origin, Reply, Session, SpeedInfo, SpeedState, Worker};
use stopar_target::process;

/// Ways to ask for the time that are fine enough to measure, in the order of `ask` in `target.c`.
fn ways(kind: Kind) -> &'static [&'static str] {
    if kind.platform == Platform::Native {
        &["MONOTONIC", "RAW", "BOOTTIME", "REALTIME", "COARSE", "gettimeofday"]
    } else {
        &["QueryPerformanceCounter", "GetTickCount64", "GetTickCount", "timeGetTime"]
    }
}

fn start(kind: Kind) -> Result<User, Failed> {
    start_with(kind, Options { args: &["--time", "--hot"], ..Default::default() })
}

fn value(rig: &Rig, name: &str) -> Result<u64, Failed> {
    Ok(rig.mem.read_u64(rig.addr(name))?)
}

fn never_back(rig: &Rig) -> Outcome {
    let back = value(rig, "backwards")?;
    ensure!(back == 0, "time went back {back} times");
    Ok(())
}

/// How fast each way goes, measured over `time`.
fn measure(rig: &Rig, ways: usize, time: Duration) -> Result<Vec<f64>, Failed> {
    let read = || -> Result<Vec<(Instant, u64)>, Failed> {
        (0..ways as u64).map(|i| Ok((Instant::now(), rig.mem.read_u64(rig.addr("time") + i * 8)?))).collect()
    };
    let before = read()?;
    sleep(time);
    let after = read()?;
    let speed = |(a, b): (&(Instant, u64), &(Instant, u64))| (b.1 - a.1) as f64 / (b.0 - a.0).as_micros() as f64;
    Ok(before.iter().zip(&after).map(speed).collect())
}

impl User {
    fn speed(&mut self) -> Result<SpeedInfo, Failed> {
        ask!(self, Command::SpeedInfo, Reply::Speed(info) => {
            ensure!(info.problem.is_none(), "{:?}", info.problem);
            Ok(info)
        })
    }

    fn set(&mut self, speed: f64) -> Outcome {
        self.run(Command::SetSpeed { speed })?;
        let info = self.speed()?;
        ensure!(info.speed == speed && info.state == SpeedState::On, "{info:?}");
        Ok(())
    }

    /// Turns it off and waits for the original code.
    fn stop(&mut self) -> Outcome {
        self.run(Command::StopSpeed)?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            match self.speed()? {
                SpeedInfo { state: SpeedState::Off, .. } => return Ok(()),
                info => ensure!(Instant::now() < deadline, "the time does not return: {info:?}"),
            }
            sleep(Duration::from_millis(20));
        }
    }
}

pub fn is_as_set(kind: Kind) -> Outcome {
    let mut u = start(kind)?;
    let before = code(&u.rig)?;
    let names = ways(kind);
    for wrong in [0., 0.01, 11., -1., f64::NAN, f64::INFINITY] {
        let e = u.refused(Command::SetSpeed { speed: wrong })?;
        ensure!(matches!(e, Error::BadSpeed), "{e}");
    }
    // Nothing is added for the real pace.
    u.run(Command::SetSpeed { speed: 1. })?;
    ensure!(u.speed()?.state == SpeedState::Off, "it is on");
    code_unchanged(&u.rig, &before)?;

    for (speed, time) in [(0.25, 500), (0.5, 500), (2., 500), (5., 300), (1., 500)] {
        u.set(speed)?;
        // `QueryPerformanceCounter` starts once Stopar has found out which clock it is.
        sleep(Duration::from_millis(400));
        let mut runs = Vec::new();
        for _ in 0..3 {
            runs.push(measure(&u.rig, names.len(), Duration::from_millis(time))?);
        }
        for (i, name) in names.iter().enumerate() {
            let mut all: Vec<f64> = runs.iter().map(|r| r[i]).collect();
            all.sort_by(f64::total_cmp);
            println!("{} {name} at {speed}: {:.3} ({:.3}-{:.3})", kind.name(), all[1], all[0], all[2]);
            // The coarse clocks move only every 4 ms or, in Wine, every 16 ms.
            let close = (all[1] / speed - 1.).abs() < 0.08;
            ensure!(close, "{name} goes at {:.3} instead of {speed}", all[1]);
        }
        never_back(&u.rig)?;
    }
    let info = u.speed()?;
    ensure!(info.heard == Heard::Yes && info.ahead.abs() > 0.1, "{info:?}");
    u.stop()?;
    code_unchanged(&u.rig, &before)?;
    never_back(&u.rig)?;
    let after = measure(&u.rig, names.len(), Duration::from_millis(500))?;
    ensure!(after.iter().all(|s| (s - 1.).abs() < 0.08), "{after:?} without the code");
    // And once more, with the code that is still in the memory.
    u.set(2.)?;
    sleep(Duration::from_millis(400));
    let again = measure(&u.rig, names.len(), Duration::from_millis(400))?;
    ensure!(again.iter().all(|s| (s / 2. - 1.).abs() < 0.1), "{again:?} for the second time");
    u.stop()?;
    code_unchanged(&u.rig, &before)?;
    never_back(&u.rig)?;
    hp_falls(&u.rig)?;
    runs(&u.rig)
}

pub fn changes_from_many_threads(kind: Kind) -> Outcome {
    let u = start(kind)?;
    let before = code(&u.rig)?;
    let worker = Worker::start(config(&format!("{}-worker", u.rig.id)));
    let ask = |command| {
        let (sender, receiver) = channel();
        worker.send(Origin::User, command, move |reply| drop(sender.send(reply)));
        receiver.recv_timeout(Duration::from_secs(60)).map_err(|e| e.to_string())?.map_err(|e| e.to_string())
    };
    ask(Command::Attach { pid: u.rig.pid })?;
    let waits = value(&u.rig, "waits")?;
    let end = Instant::now() + Duration::from_secs(4);
    let done: Result<Vec<u32>, String> = thread::scope(|scope| {
        let threads: Vec<_> = (0..4u32)
            .map(|i| {
                let ask = &ask;
                scope.spawn(move || {
                    let mut round = i;
                    while Instant::now() < end {
                        round += 1;
                        ask(match round * 7 % 10 {
                            0 => Command::StopSpeed,
                            n => {
                                Command::SetSpeed { speed: [0.1, 10., 0.5, 1., 2., 0.25, 5., 3., 0.7][n as usize - 1] }
                            }
                        })?;
                        sleep(Duration::from_millis(u64::from(round * 13 % 30)));
                    }
                    Ok(round - i)
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    println!("{}: {:?} changes", kind.name(), done?);
    never_back(&u.rig)?;
    let waited = value(&u.rig, "waits")? - waits;
    // At a tenth of the speed, one takes 0.4 s.
    ensure!(waited > 8, "only {waited} waits have ended");
    let longest = value(&u.rig, "longest_wait")?;
    ensure!(longest < 3_000_000, "a wait of 40 ms took {longest} us of the program");
    ask(Command::StopSpeed)?;
    // At the end of the session, time returns on its own and the program goes on.
    drop(worker);
    never_back(&u.rig)?;
    let mut u = User { session: Session::new(config(&u.rig.id)), rig: u.rig };
    u.run(Command::Attach { pid: u.rig.pid })?;
    u.set(0.5)?;
    u.stop()?;
    code_unchanged(&u.rig, &before)?;
    never_back(&u.rig)?;
    runs(&u.rig)
}

pub fn with_scripts(kind: Kind) -> Outcome {
    let mut u = start(kind)?;
    let before = code(&u.rig)?;
    let script = u.create(u.rig.addr("hook_site"), "No damage", without_damage)?;
    // Both ways round.
    u.on(script)?;
    u.set(2.)?;
    u.hp_stays()?;
    u.off(script)?;
    hp_falls(&u.rig)?;
    u.on(script)?;
    u.hp_stays()?;
    u.set(0.5)?;
    // The code where the speed control has put its jump.
    let changed = |rig: &Rig| -> Result<(u64, Vec<u8>), Failed> {
        let now = code(rig)?;
        for (start, path, bytes) in &before {
            let Some((.., current)) = now.iter().find(|(s, p, _)| s == start && p == path) else { continue };
            let at = bytes.iter().zip(current).position(|(a, b)| a != b);
            if let Some(at) = at.filter(|_| !path.contains("target")) {
                return Ok((start + at as u64, bytes[at..at + 5].to_vec()));
            }
        }
        Err("nothing is replaced in a library".into())
    };
    let (site, original) = match kind.platform {
        // Its libraries are copied to memory without a file, so they are not in `code`.
        Platform::Native => changed(&u.rig)?,
        _ => {
            let maps = stopar_target::maps::read(u.rig.pid)?;
            let modules = stopar_target::modules::list(&u.rig.mem, &maps);
            let bits = if kind.bits == 64 { stopar_target::Bits::B64 } else { stopar_target::Bits::B32 };
            let ours = |m: &&stopar_target::Module| m.in_loader && m.bits == bits && m.name == "ntdll.dll";
            let ntdll = modules.iter().find(ours).ok_or("no ntdll.dll")?;
            let site = stopar_target::modules::export(&u.rig.mem, ntdll, "NtQueryPerformanceCounter");
            (site.ok_or("no NtQueryPerformanceCounter")?, Vec::new())
        }
    };
    ensure!(u.rig.mem.read_array::<1>(site)? == [0xe9], "no jump at {site:X}");
    let nop = format!("[ENABLE]\n0{site:X}:\ndb 90 90 90 90 90\n[DISABLE]\n");
    let over = u.add_script("Over", &nop)?;
    let e = u.refused(Command::EnableScript { key: over })?;
    ensure!(matches!(e, Error::SpeedInTheWay), "{e}");
    let e = u.refused(Command::WriteMemory { addr: site, bytes: vec![0x90; 2] })?;
    ensure!(matches!(e, Error::SpeedInTheWay), "{e}");
    u.off(script)?;
    u.stop()?;
    ensure!(original.is_empty() || u.rig.mem.read_vec(site, 5)? == original, "the code is not back");
    ensure!(site_is_original(&u.rig), "the code of the script is not back");
    code_unchanged(&u.rig, &before)?;

    // The other way round: a script that replaces the function by an equal one, which is there first.
    let mut session = Session::new(config(&format!("{}-other", u.rig.id)));
    session.execute(Origin::User, Command::Attach { pid: u.rig.pid })?;
    u.session = session;
    let same = format!(
        "[ENABLE]\nalloc(mem,4096,0{site:X})\nlabel(back)\nmem:\nreassemble(0{site:X})\n{}jmp back\n0{site:X}:\njmp mem\n{}back:\n[DISABLE]\n0{site:X}:\ndb {}\ndealloc(mem)\n",
        moved_rest(&u.rig, site, kind)?.0,
        moved_rest(&u.rig, site, kind)?.1,
        moved_rest(&u.rig, site, kind)?.2,
    );
    let first = u.add_script("First", &same)?;
    u.on(first)?;
    let e = u.refused(Command::SetSpeed { speed: 2. })?;
    ensure!(matches!(e, Error::SpeedTaken(_)), "{e}");
    ensure!(u.speed()?.state == SpeedState::Off, "a part of it is on");
    u.off(first)?;
    u.set(2.)?;
    u.stop()?;
    code_unchanged(&u.rig, &before)?;
    never_back(&u.rig)?;
    runs(&u.rig)
}

/// For a script that moves whole instructions at `site`: the rest of them, padding, and the original bytes.
fn moved_rest(rig: &Rig, site: u64, kind: Kind) -> Result<(String, String, String), Failed> {
    let bits = if kind.bits == 64 { stopar_app::CodeBits::B64 } else { stopar_app::CodeBits::B32 };
    let bytes = rig.mem.read_vec(site, 32)?;
    let (mut len, mut rest) = (0, String::new());
    for line in stopar_asm::disassemble(&bytes, site, bits, 5) {
        if len >= 5 {
            break;
        }
        if len > 0 {
            rest += &format!("reassemble(0{:X})\n", line.addr);
        }
        len += line.len;
    }
    let original: Vec<String> = bytes[..len].iter().map(|b| format!("{b:02X}")).collect();
    let padding = if len > 5 { format!("nop {}\n", len - 5) } else { String::new() };
    Ok((rest, padding, original.join(" ")))
}

/// `kill -9` of Stopar or its helper, from the first change on.
pub fn killed_at_any_moment(kind: Kind) -> Outcome {
    let u = start(kind)?;
    let before = code(&u.rig)?;
    let names = ways(kind).len();
    let mut state = std::process::id() ^ kind.bits;
    let mut random = |end: u64| {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        u64::from(state >> 16) % end
    };
    for round in 0..10 {
        let id = format!("speed-{}-{round}", u.rig.id);
        let (mut child, mut lines) = spawn_role(&["speed", &u.rig.pid.to_string(), &id], &u.rig.id);
        let ready = next_line(&mut lines)?;
        ensure!(ready == "ready", "{ready}");
        // The first ones hit the moment when the code is added, the others when speeds change.
        sleep(Duration::from_micros(if round < 6 { random(60_000) } else { 300_000 + random(500_000) }));
        let tree = process::tree(&process::list(), child.id() as i32);
        let helpers: Vec<i32> = tree.iter().filter(|p| p.name == "stopar-helper").map(|p| p.pid).collect();
        if round % 2 == 1
            && let Some(worker) = helpers.iter().max()
        {
            // The speed goes on without the helper, and Stopar gets a new one when it needs it.
            kill(*worker, libc::SIGKILL);
            sleep(Duration::from_millis(100));
        }
        child.kill()?;
        child.wait()?;
        wait_until("the end of the helper", || !helpers.iter().any(|pid| is_running(*pid)))?;
        let waits = value(&u.rig, "waits")?;
        wait_until("waits go on", || value(&u.rig, "waits").is_ok_and(|now| now > waits + 2))?;
        never_back(&u.rig)?;
        hp_falls(&u.rig)?;
    }
    // Nobody prolongs the speed any more.
    sleep(Duration::from_millis(3100));
    let after = measure(&u.rig, names, Duration::from_millis(500))?;
    ensure!(after.iter().all(|s| (s - 1.).abs() < 0.08), "{after:?} after the crash");
    never_back(&u.rig)?;

    // A new Stopar finds what is left, and can put everything back.
    let mut u = User { session: Session::new(config(&format!("{}-new", u.rig.id))), rig: u.rig };
    u.run(Command::Attach { pid: u.rig.pid })?;
    let found = u.speed()?;
    ensure!(found.state == SpeedState::On && found.speed == 1., "{found:?}");
    let ahead = found.ahead;
    println!("{}: the program is ahead by {ahead:.3} s", kind.name());
    u.set(if ahead > 0. { 0.1 } else { 5. })?;
    sleep(Duration::from_millis(1000));
    u.stop()?;
    code_unchanged(&u.rig, &before)?;
    never_back(&u.rig)?;
    runs(&u.rig)
}

/// The process that gets killed.
pub fn change_forever(args: &[String]) {
    let mut session = Session::new(config(&args[1]));
    let mut run = |command| session.execute(Origin::User, command);
    run(Command::Attach { pid: args[0].parse().unwrap() }).unwrap();
    println!("ready");
    for i in 0.. {
        let speed = [0.1, 3., 0.5, 2.][i % 4];
        match run(Command::SetSpeed { speed }) {
            Ok(_) | Err(Error::CodeInUse | Error::Helper(_)) => {}
            Err(e) => panic!("{e}"),
        }
        sleep(Duration::from_millis(i as u64 % 40));
    }
}

/// What an earlier Stopar has left is used only when all of it is there.
pub fn left_is_checked(kind: Kind) -> Outcome {
    let mut u = start(kind)?;
    let before = code(&u.rig)?;
    u.run(Command::SetSpeed { speed: 2. })?;
    sleep(Duration::from_millis(300));
    // The page with the jumps says where the code is.
    let maps = stopar_target::maps::read(u.rig.pid)?;
    let own = maps.iter().filter(|m| m.read && m.write && m.exec && !m.is_file());
    let pages = own.flat_map(|m| (m.start..m.end).step_by(0x1000));
    let page = pages.into_iter().find(|p| u.rig.mem.read_array(*p).is_ok_and(|b: [u8; 14]| b == *b"stopar jumps v"));
    let page = page.ok_or("no page with jumps")?;
    let word = |at: u64| u.rig.mem.read_u64(at);
    let (code_at, size) = (word(page + 16)?, word(page + 48)?);
    let version = word(page + 24)?;
    let new_session = |u: User, name: &str| -> Result<User, Failed> {
        let id = u.rig.id.clone();
        let User { rig, session } = u;
        drop(session);
        let mut u = User { session: Session::new(config(&format!("{id}-{name}"))), rig };
        u.run(Command::Attach { pid: u.rig.pid })?;
        Ok(u)
    };
    // Each of them is damage that a game could do to its own memory: where, what, and what is said about it.
    let last = code_at + size - 1;
    // The jump as it is remembered for the first function; the game does not run through that.
    let jump = page + 0x1000 + 24 + 24 + 1;
    let damages: [(&str, u64, Vec<u8>, &str); 6] = [
        ("code", last, vec![0x5a], "damaged"),
        ("place", page + 16, (code_at + 0x1000).to_le_bytes().to_vec(), "damaged"),
        ("count", page + 32, vec![0; 8], "damaged"),
        ("jump", jump, vec![0x33], "damaged"),
        ("size", page + 48, vec![0xff; 8], "damaged"),
        ("version", page + 24, (version + 1).to_le_bytes().to_vec(), "another version"),
    ];
    for (name, at, bytes, expected) in damages {
        let good = u.rig.mem.read_vec(at, bytes.len())?;
        ensure!(good != bytes, "{name} is no damage");
        u.rig.mem.write(at, &bytes)?;
        u = new_session(u, name)?;
        let e = u.refused(Command::SetSpeed { speed: 3. })?;
        ensure!(matches!(&e, Error::NoSpeed(why) if why.contains(expected)), "{name}: {e}");
        u.rig.mem.write(at, &good)?;
    }
    u = new_session(u, "good")?;
    ensure!(u.speed()?.state == SpeedState::On, "what is whole is not used");
    u.stop()?;
    code_unchanged(&u.rig, &before)?;
    never_back(&u.rig)?;
    runs(&u.rig)
}

/// Waits that are unusual: over long ago, as good as endless, and cancelled in the middle.
pub fn unusual_waits(kind: Kind) -> Outcome {
    let mut u = start_with(kind, Options { args: &[], ..Default::default() })?;
    let check = |rig: &Rig| -> Result<Vec<u64>, Failed> {
        let actions = rig.mem.read_u32(rig.addr("actions"))?;
        rig.mem.write(rig.addr("checked"), &[0; 96])?;
        rig.act(7);
        wait_until("the waits are checked", || rig.mem.read_u32(rig.addr("actions")).is_ok_and(|now| now > actions))?;
        (0..8).map(|i| Ok(rig.mem.read_u64(rig.addr("checked") + i * 8)?)).collect()
    };
    // All of it is as it should be, and all three threads have cleaned up.
    let good = [1, 1, 1, 1, 1, 1, 3, 3];
    let without = check(&u.rig)?;
    ensure!(without == good, "{without:?} without the speed");
    for speed in [0.1, 1., 10.] {
        u.set(speed)?;
        sleep(Duration::from_millis(200));
        let with = check(&u.rig)?;
        ensure!(with == good, "{with:?} at {speed}");
    }
    never_back(&u.rig)?;
    runs(&u.rig)
}

pub fn of_a_silent_program(kind: Kind) -> Outcome {
    let mut u = start_with(kind, Options { args: &["--silent"], ..Default::default() })?;
    u.set(2.)?;
    ensure!(u.speed()?.heard == Heard::Waiting, "too early to say");
    sleep(Duration::from_millis(3200));
    let heard = u.speed()?.heard;
    ensure!(heard == Heard::Never, "{heard:?}");
    u.stop()?;
    let ticks = value(&u.rig, "ticks")?;
    wait_until("ticks", || value(&u.rig, "ticks").is_ok_and(|now| now > ticks + 3))
}
