//! Auto Assembler scripts in a running program: on, off, more of them at once, mistakes, and `kill -9`.

use crate::{
    checks::{
        Outcome, code, code_unchanged, ensure, hp_falls, kill, next_line, runs, site_is_original, spawn_role,
        wait_until,
    },
    rig::{Kind, Options, Platform, Rig, Via, tmp},
    table::{User, ask, config},
};
use libtest_mimic::Failed;
use std::{
    fs,
    sync::mpsc::channel,
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{
    Command, Effect, Error, Fields, Key, Live, Origin, Reply, ScriptInfo, Session, ValueKind, Worker,
    core::Kind as Number,
};
use stopar_target::{maps, process};

fn start(kind: Kind) -> Result<User, Failed> {
    start_with(kind, Options::default())
}

/// The user attaches to a program that a helper may change.
pub fn start_with(kind: Kind, options: Options) -> Result<User, Failed> {
    let via = if kind.platform == Platform::Proton { Via::Test } else { Via::Namespace };
    let rig = Rig::start(kind, via, options);
    let mut session = Session::new(config(&rig.id));
    session.execute(Origin::User, Command::Attach { pid: rig.pid })?;
    Ok(User { rig, session })
}

impl User {
    /// The script that Stopar offers for the instruction, with `edit` in its text.
    pub fn create(&mut self, addr: u64, name: &str, edit: impl Fn(&str) -> String) -> Result<Key, Failed> {
        let create = Command::CreateScript { addr, description: name.into() };
        let key = ask!(self, create, Reply::Added(keys) => keys[0]);
        let text = edit(&self.script(key)?.text);
        self.run(Command::SetScript { key, text })?;
        Ok(key)
    }

    fn script(&mut self, key: Key) -> Result<ScriptInfo, Failed> {
        ask!(self, Command::Script { key }, Reply::Script(info) => Ok(*info))
    }

    pub fn add_script(&mut self, name: &str, text: &str) -> Result<Key, Failed> {
        let add = Command::AddScript { parent: None, description: name.into(), text: text.into() };
        ask!(self, add, Reply::Added(keys) => Ok(keys[0]))
    }

    pub fn on(&mut self, key: Key) -> Outcome {
        self.run(Command::EnableScript { key })?;
        let value = self.value(key)?;
        ensure!(value.live == Live::Enabled && value.frozen, "{value:?}");
        Ok(())
    }

    /// Turns it off and expects nothing unusual.
    pub fn off(&mut self, key: Key) -> Outcome {
        let notes = self.off_with_notes(key)?;
        ensure!(notes.is_empty(), "{notes:?}");
        Ok(())
    }

    fn off_with_notes(&mut self, key: Key) -> Result<Vec<String>, Failed> {
        let notes = ask!(self, Command::DisableScript { key }, Reply::Disabled(notes) => notes);
        ensure!(self.value(key)?.live == Live::Nothing, "it still looks like on");
        Ok(notes)
    }

    pub fn refused(&mut self, command: Command) -> Result<Error, Failed> {
        match self.session.execute(Origin::User, command.clone()) {
            Err(e) => Ok(e),
            Ok(reply) => Err(format!("{command:?} was not refused: {reply:?}").into()),
        }
    }

    fn hp(&self) -> Result<u32, Failed> {
        Ok(self.rig.mem.read_u32(self.rig.addr("hp"))?)
    }

    fn ticks(&self, count: u64) -> Outcome {
        let ticks = || self.rig.mem.read_u64(self.rig.addr("ticks"));
        let now = ticks()?;
        wait_until("ticks", || ticks().is_ok_and(|n| n > now + count))
    }

    pub fn hp_stays(&self) -> Outcome {
        self.ticks(3)?;
        let before = self.hp()?;
        self.ticks(12)?;
        ensure!(self.hp()? == before, "HP still falls");
        Ok(())
    }

    fn passes(&mut self, key: Key) -> Result<u32, Failed> {
        Ok(self.text(key)?.parse()?)
    }
}

pub fn without_damage(text: &str) -> String {
    text.lines().filter(|l| !l.contains("sub eax")).map(|l| format!("{l}\n")).collect()
}

/// Counts how many times the code was run, under a name for the address table.
fn counting(text: &str) -> String {
    text.replace("label(return)", "label(return)\nlabel(passes)\nregistersymbol(passes)")
        .replace("  jmp return\n", "  lock inc dword ptr [passes]\n  jmp return\n\nalign 4\npasses:\n  dd 0\n")
}

/// Mappings of code that belong to no file: memory of scripts.
fn memory_of_scripts(rig: &Rig) -> Result<usize, Failed> {
    let maps = maps::read(rig.pid)?;
    Ok(maps.iter().filter(|m| m.read && m.write && m.exec && !m.is_file()).count())
}

pub fn from_an_instruction(kind: Kind) -> Outcome {
    let mut u = start(kind)?;
    let before = code(&u.rig)?;
    let site = u.rig.addr("hook_site");
    let no_damage = u.create(site, "No damage", without_damage)?;
    let info = u.script(no_damage)?;
    ensure!(info.problems.is_empty() && info.allowed && !info.on, "{info:?}");
    ensure!(info.text.contains("aobscanmodule(hit,$process,8B 01 29 D0 89 01"), "{}", info.text);
    // The hot thread is inside the replaced code most of the time.
    let empty = memory_of_scripts(&u.rig)?;
    for _ in 0..10 {
        u.on(no_damage)?;
        ensure!(!site_is_original(&u.rig), "nothing was replaced");
        u.hp_stays()?;
        u.off(no_damage)?;
        ensure!(site_is_original(&u.rig), "the bytes are not back");
        hp_falls(&u.rig)?;
    }
    if kind.bits == 64 {
        ensure!(memory_of_scripts(&u.rig)? == empty, "the memory was not freed");
    }

    // Two at once, right behind each other.
    let count = u.create(site + 6, "Count", counting)?;
    let kind_of = ValueKind::Number(Number::Bytes4);
    let fields = Fields { description: "Passes".into(), address: "passes".into(), offsets: vec![], kind: kind_of };
    let passes = ask!(u, Command::AddEntry { parent: None, fields }, Reply::Added(keys) => keys[0]);
    ensure!(matches!(u.value(passes)?.live, Live::Problem(_)), "the symbol exists too early");
    for first_off in [no_damage, count] {
        u.on(no_damage)?;
        u.on(count)?;
        u.hp_stays()?;
        let start = u.passes(passes)?;
        wait_until("the script counts", || u.passes(passes).is_ok_and(|now| now > start.wrapping_add(1000)))?;
        u.off(first_off)?;
        if first_off == count {
            ensure!(matches!(u.value(passes)?.live, Live::Problem(_)), "the symbol stays");
            u.hp_stays()?;
        } else {
            let start = u.passes(passes)?;
            hp_falls(&u.rig)?;
            ensure!(u.passes(passes)? > start, "the other script has stopped");
        }
        u.off(if first_off == count { no_damage } else { count })?;
        ensure!(site_is_original(&u.rig), "the bytes are not back");
    }
    // Text changed while the script is on: what was turned on is turned off.
    u.on(no_damage)?;
    u.run(Command::SetScript { key: no_damage, text: "nonsense".into() })?;
    ensure!(u.script(no_damage)?.changed, "the change is not reported");
    u.off(no_damage)?;
    // An entry that disappears takes its changes along, also when it does with undo. So only the user may do it.
    u.on(count)?;
    let text = u.script(count)?.text;
    let pid = u.rig.pid;
    for command in [Command::RemoveEntry { key: count }, Command::DisableScript { key: count }, Command::Attach { pid }]
    {
        ensure!(u.session.effect(&command) == Effect::Inject, "{command:?} is said to do less");
        let refused = u.session.execute(Origin::Lua, command.clone());
        ensure!(matches!(refused, Err(Error::UserOnly)), "{command:?}: {refused:?}");
    }
    let late = u.create(site, "Late", without_damage)?;
    u.on(late)?;
    // Back to before it was there.
    for command in [Command::UndoLast, Command::UndoLast] {
        let lua = u.session.execute(Origin::Lua, command.clone());
        if matches!(lua, Err(Error::UserOnly)) {
            break;
        }
    }
    ensure!(!site_is_original(&u.rig) && u.value(late)?.live == Live::Enabled, "Lua has turned it off with undo");
    u.run(Command::RemoveEntry { key: late })?;
    ensure!(u.script(count)?.text == text && u.script(count)?.on, "the other script is off");
    u.run(Command::RemoveEntry { key: count })?;
    ensure!(site_is_original(&u.rig), "the removed script is still on");
    let again = u.create(site, "Again", without_damage)?;
    u.on(again)?;
    u.run(Command::UndoLast)?;
    u.run(Command::UndoLast)?;
    ensure!(site_is_original(&u.rig), "the script that was undone is still on");
    code_unchanged(&u.rig, &before)?;
    hp_falls(&u.rig)?;
    runs(&u.rig)
}

pub fn all_or_nothing(kind: Kind) -> Outcome {
    let mut u = start(kind)?;
    let before = code(&u.rig)?;
    let (site, scratch) = (u.rig.addr("hook_site"), u.rig.addr("scratch"));
    let pointer = if kind.bits == 64 { "rcx" } else { "ecx" };
    let good = format!(
        "[ENABLE]\nalloc(mem,4096,{site:X})\nlabel(back)\n0{scratch:X}:\ndd 5\n\nmem:\nmov eax,[{pointer}]\n\
         mov [{pointer}],eax\njmp back\n\n0{site:X}:\njmp mem\nnop\nback:\n[DISABLE]\n0{scratch:X}:\ndd 6\ndealloc(mem)\n"
    );
    // Each of them has a part that would work.
    for (bad, expected) in [
        (good.replace("nop\nback", "back"), "replace 1 more byte"),
        (good.replace("jmp back", "jmp back2"), "back2 is not known"),
        (good.replace("[ENABLE]", "[ENABLE]\n{$lua}\n{$asm}"), "Lua does not run"),
        (good.replace("[ENABLE]", "[ENABLE]\naobscanmodule(x,$process,12 34 56 78 9A BC DE F0 11)"), "was not found"),
        (good.replace("[ENABLE]", "[ENABLE]\naobscanmodule(x,$process,00 00)"), "in more places"),
        (good.replace("[ENABLE]", &format!("[ENABLE]\nassert(0{site:X},8B 02)")), "are different"),
        (good.replace("dd 5", "dd 5\n10:\ndb 1"), "nothing can be read at 10"),
        (good.replace("alloc(mem,4096", "alloc(mem,8"), "mem has 8 bytes"),
        (good.clone() + "xyz", "no instruction xyz"),
    ] {
        let key = u.add_script("Bad", &bad)?;
        let e = u.refused(Command::EnableScript { key })?.to_string();
        ensure!(e.contains(expected), "{e}, not {expected}");
        ensure!(matches!(u.value(key)?.live, Live::Problem(_)), "the reason is not in the table");
        ensure!(site_is_original(&u.rig), "a part of the bad script is on: {expected}");
        ensure!(u.rig.mem.read_u32(scratch)? == 0x55667788, "a value was written: {expected}");
        u.run(Command::RemoveEntry { key })?;
    }
    let key = u.add_script("Good", &good)?;
    u.on(key)?;
    u.hp_stays()?;
    ensure!(u.rig.mem.read_u32(scratch)? == 5, "the value was not written");
    // Whatever is over it does not turn on, and what is on stays.
    for text in [
        format!("[ENABLE]\n0{:X}:\ndb 90 90\n[DISABLE]\n", site + 2),
        good.clone(),
        format!("[ENABLE]\n0{:X}:\ndb 90 90\n0{:X}:\ndb 90\n[DISABLE]\n", site + 7, site + 5),
    ] {
        let over = u.add_script("Over", &text)?;
        let e = u.refused(Command::EnableScript { key: over })?;
        ensure!(matches!(e, Error::ScriptOverlaps), "{e}");
        u.hp_stays()?;
    }
    let by_hand = u.refused(Command::WriteMemory { addr: site + 2, bytes: vec![0x90; 2] })?;
    ensure!(matches!(by_hand, Error::AlreadyPatched { .. }), "{by_hand}");
    let bytes = u.rig.mem.read_vec(site + 6, 8)?;
    ensure!(bytes == [0x0f, 0x1f, 0x84, 0, 0, 0, 0, 0], "a part of a script that was refused is there");
    // More than the helper takes at once is refused before it gets there, and nothing else is turned off.
    let arena = u.rig.addr("arena");
    let large = u.add_script("Large", &format!("[ENABLE]\n0{arena:X}:\nresb 2001\n[DISABLE]\n"))?;
    let many: String = (0..600).map(|i| format!("0{:X}:\ndb 1\n", arena + i * 4)).collect();
    let many = u.add_script("Many", &format!("[ENABLE]\n{many}[DISABLE]\n"))?;
    for (key, expected) in [(large, "at most 8192 bytes"), (many, "at most 512 places")] {
        let e = u.refused(Command::EnableScript { key })?;
        ensure!(matches!(&e, Error::Script(p) if p[0].text.contains(expected)), "{e}");
        u.hp_stays()?;
    }
    // The script says what the value is to be afterwards.
    u.off(key)?;
    ensure!(u.rig.mem.read_u32(scratch)? == 6, "[DISABLE] was not carried out");
    hp_falls(&u.rig)?;

    // [DISABLE] that would leave other code behind.
    let wrong = good.replace("[DISABLE]", &format!("[DISABLE]\n0{site:X}:\ndb 90 90"));
    let broken = good.replace("[DISABLE]", "[DISABLE]\nnothing.dll+5:\nnop");
    for (text, expected) in [(wrong, "other bytes than the game had"), (broken, "could not be carried out")] {
        let key = u.add_script("Wrong end", &text)?;
        u.on(key)?;
        let notes = u.off_with_notes(key)?;
        ensure!(notes.len() == 1 && notes[0].contains(expected), "{notes:?}");
        ensure!(site_is_original(&u.rig), "the original bytes are not back");
    }
    // Code of a script that calls a function of the game may still be needed there, so it stays.
    let calls = good.replace("mov eax,[", &format!("push {pointer}\ncall 0{:X}\npop {pointer}\nmov eax,[", site + 14));
    let key = u.add_script("Calls", &calls)?;
    for _ in 0..5 {
        u.on(key)?;
        u.hp_stays()?;
        u.off(key)?;
    }
    code_unchanged(&u.rig, &before)?;
    hp_falls(&u.rig)?;

    // The end of the session, here on a thread as in the window, puts everything back.
    let worker = Worker::start(config(&u.rig.id));
    let ask = |command| {
        let (sender, receiver) = channel();
        worker.send(Origin::User, command, move |reply| drop(sender.send(reply)));
        receiver.recv_timeout(Duration::from_secs(60)).map_err(|e| Failed::from(e.to_string()))
    };
    ask(Command::Attach { pid: u.rig.pid })??;
    let add = Command::AddScript { parent: None, description: "Good".into(), text: good };
    let Reply::Added(keys) = ask(add)?? else { return Err("not added".into()) };
    ask(Command::EnableScript { key: keys[0] })??;
    u.hp_stays()?;
    drop(worker);
    wait_until("the end of the session", || site_is_original(&u.rig))?;
    hp_falls(&u.rig)?;
    runs(&u.rig)
}

/// Somebody else changes a byte that a script has written. The jump then stays, and so must the code behind it.
pub fn half_taken_back(kind: Kind) -> Outcome {
    let mut u = start(kind)?;
    let site = u.rig.addr("hook_site");
    let key = u.create(site, "No damage", without_damage)?;
    let before = memory_of_scripts(&u.rig)?;
    u.on(key)?;
    let during = memory_of_scripts(&u.rig)?;
    ensure!(u.rig.mem.read_array::<6>(site)?[5] == 0x90, "no filling behind the jump");
    // Never run, because the jump lies before it.
    u.rig.mem.write(site + 5, &[0xcc])?;
    let notes = u.off_with_notes(key)?;
    ensure!(notes.first().is_some_and(|n| n.contains("Somebody else")), "{notes:?}");
    ensure!(memory_of_scripts(&u.rig)? == during, "memory was freed that the game jumps to, {before} before");
    u.hp_stays()?;
    runs(&u.rig)
}

/// A script from a file: it needs a permission for exactly its text, and works again after a restart.
pub fn from_a_table(kind: Kind) -> Outcome {
    let mut u = start(kind)?;
    let site = u.rig.addr("hook_site");
    let key = u.create(site, "No damage", without_damage)?;
    let text = u.script(key)?.text;
    let path = tmp().join(&u.rig.id).join("table.CT");
    u.run(Command::SaveTable { path: Some(path.clone()), overwrite: false })?;
    let saved = fs::read(&path)?;

    for run in 0..3 {
        if run != 1 {
            let id = u.rig.id.clone();
            drop(u);
            u = start(kind)?;
            // Another user who gets the file; only the last one has allowed the script before.
            let known = if run == 2 { id } else { u.rig.id.clone() };
            u.session = Session::new(config(&known));
            u.run(Command::Attach { pid: u.rig.pid })?;
        }
        u.run(Command::OpenTable { path: path.clone() })?;
        let key = u.entry("No damage")?.key;
        if run == 0 {
            ensure!(!u.script(key)?.allowed, "a script from a file is allowed");
            let e = u.refused(Command::EnableScript { key })?;
            ensure!(matches!(e, Error::NotAllowed), "{e}");
            let other = Command::AllowScript { key, text: format!("{text} "), remember: true };
            let e = u.refused(other)?;
            ensure!(matches!(e, Error::ScriptChanged), "{e}");
            u.run(Command::AllowScript { key, text: text.clone(), remember: true })?;
        }
        u.on(key)?;
        u.hp_stays()?;
        u.off(key)?;
        hp_falls(&u.rig)?;
        ensure!(fs::read(&path)? == saved, "the file has changed");
        ask!(u, Command::TableInfo, Reply::Table(info) => ensure!(!info.modified, "the table has changed"));
    }
    // Even a small change of what somebody else wrote needs a new permission.
    u.session = Session::new(config("nobody"));
    u.run(Command::Attach { pid: u.rig.pid })?;
    u.run(Command::OpenTable { path: path.clone() })?;
    let key = u.entry("No damage")?.key;
    u.run(Command::SetScript { key, text: text.clone() + "// mine\n" })?;
    let e = u.refused(Command::EnableScript { key })?;
    ensure!(matches!(e, Error::NotAllowed), "{e}");
    u.run(Command::SaveTable { path: None, overwrite: false })?;
    let changed = String::from_utf8(fs::read(&path)?)?;
    ensure!(changed.replace("// mine\n", "") == String::from_utf8(saved)?, "more than the script has changed");
    runs(&u.rig)
}

/// Orphans are left to the tests, which collect them only here.
pub fn is_running(pid: i32) -> bool {
    // SAFETY: only collects our own ended child, if it is one.
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    stat.rsplit(") ").next().is_some_and(|rest| !rest.is_empty() && !rest.starts_with('Z'))
}

/// `kill -9` of Stopar or of its helper while two scripts are being turned on and off.
pub fn killed_at_any_moment(kind: Kind) -> Outcome {
    let u = start(kind)?;
    let before = code(&u.rig)?;
    let site = u.rig.addr("hook_site").to_string();
    let mut state = std::process::id() ^ kind.bits;
    let mut random = |end: u64| {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        u64::from(state >> 16) % end
    };
    let started = Instant::now();
    for round in 0.. {
        // Enough different moments, but not too long.
        if round >= 6 && started.elapsed() > Duration::from_secs(8) || round >= 24 {
            break;
        }
        let id = format!("script-{}-{round}", u.rig.id);
        let (mut child, mut lines) = spawn_role(&["script", &u.rig.pid.to_string(), &site, &id], &u.rig.id);
        let ready = next_line(&mut lines)?;
        ensure!(ready == "ready", "{ready}");
        sleep(Duration::from_micros(random(120_000)));
        let helpers_of = |pid| -> Vec<i32> {
            let tree = process::tree(&process::list(), pid).into_iter();
            tree.filter(|p| p.name == "stopar-helper").map(|p| p.pid).collect()
        };
        let mut helpers = helpers_of(child.id() as i32);
        ensure!(helpers.len() == 2, "{} processes of the helper", helpers.len());
        // The one that works is a child of the one that watches it.
        if round % 2 == 0 {
            child.kill()?;
        } else {
            let worker = *helpers.iter().max().ok_or("no helper")?;
            kill(worker, libc::SIGKILL);
            // Stopar goes on with a new helper.
            let deadline = Instant::now() + Duration::from_secs(20);
            let again = loop {
                let line = next_line(&mut lines)?;
                if line.starts_with("again") || Instant::now() > deadline {
                    break line;
                }
            };
            ensure!(again == "again", "after a crash of the helper: {again}");
            helpers.extend(helpers_of(child.id() as i32));
            child.kill()?;
        }
        child.wait()?;
        wait_until("the end of the helper", || !helpers.iter().any(|pid| is_running(*pid)))?;
        ensure!(site_is_original(&u.rig), "the original bytes are not back");
        code_unchanged(&u.rig, &before)?;
        hp_falls(&u.rig)?;
        runs(&u.rig)?;
    }
    Ok(())
}

/// The process that gets killed.
pub fn toggle_forever(args: &[String]) {
    let (pid, site): (i32, u64) = (args[0].parse().unwrap(), args[1].parse().unwrap());
    let mut session = Session::new(config(&args[2]));
    let mut run = |command| session.execute(Origin::User, command);
    run(Command::Attach { pid }).unwrap();
    let mut keys = Vec::new();
    for (addr, edit) in [(site, without_damage as fn(&str) -> String), (site + 6, counting)] {
        let create = Command::CreateScript { addr, description: "x".into() };
        let Reply::Added(key) = run(create).unwrap() else { panic!() };
        let Reply::Script(info) = run(Command::Script { key: key[0] }).unwrap() else { panic!() };
        run(Command::SetScript { key: key[0], text: edit(&info.text) }).unwrap();
        keys.push(key[0]);
    }
    // The helper starts with the first one.
    run(Command::EnableScript { key: keys[0] }).unwrap();
    println!("ready");
    let mut crashed = false;
    loop {
        for enable in [false, true] {
            for &key in &keys {
                let command = if enable { Command::EnableScript { key } } else { Command::DisableScript { key } };
                match run(command) {
                    Ok(_) if crashed && enable && key == keys[1] => {
                        println!("again");
                        crashed = false;
                    }
                    Ok(_) | Err(Error::CodeInUse) => {}
                    Err(Error::Helper(stopar_helper::Error::HelperDied { problems, .. })) if problems.is_empty() => {
                        crashed = true;
                    }
                    Err(e) => println!("again, but {e}"),
                }
            }
        }
    }
}
