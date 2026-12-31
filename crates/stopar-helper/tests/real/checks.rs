//! Jednotlivá ověření. Každé si spustí vlastní testovací program.

use crate::rig::{self, HELPER, Kind, Options, Platform, Rig, Via, tmp};
use libtest_mimic::Failed;
use std::{
    env,
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{Command as AppCommand, Effect, Origin, Reply, Session};
use stopar_helper::{Client, Error, protocol::FailKind};
use stopar_target::{
    Bits, Memory, ModuleKind, maps, modules,
    process::{self, Pick},
    watch::{Access, Watchpoint},
};

type Outcome = Result<(), Failed>;

/// Bajty na `hook_site`, viz `target.c`.
const SITE: [u8; 14] = [0x8b, 0x01, 0x29, 0xd0, 0x89, 0x01, 0x0f, 0x1f, 0x84, 0, 0, 0, 0, 0];

macro_rules! ensure {
    ($cond:expr, $($why:tt)+) => {
        if !$cond {
            return Err(format!($($why)+).into());
        }
    };
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) -> Outcome {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        ensure!(Instant::now() < deadline, "nedočkali jsme se: {what}");
        sleep(Duration::from_millis(2));
    }
    Ok(())
}

/// Program dál počítá na všech vláknech a žádný přerušený Sleep neskončil předčasně.
fn runs(rig: &Rig) -> Outcome {
    let mut counters = vec![("ticks", 50), ("sleeps", 5)];
    if rig.mem.read_u64(rig.addr("hot_ticks"))? > 0 {
        counters.push(("hot_ticks", 1000));
    }
    let start: Vec<u64> = counters.iter().map(|(n, _)| rig.mem.read_u64(rig.addr(n))).collect::<Result<_, _>>()?;
    for ((name, step), start) in counters.iter().zip(start) {
        wait_until(name, || rig.mem.read_u64(rig.addr(name)).is_ok_and(|now| now >= start + step))?;
    }
    let early = rig.mem.read_u64(rig.addr("early_sleeps"))?;
    ensure!(early == 0, "{early} Sleep skončilo předčasně");
    Ok(())
}

fn hp(rig: &Rig) -> Result<i32, Failed> {
    Ok(rig.mem.read_u32(rig.addr("hp"))? as i32)
}

fn hp_falls(rig: &Rig) -> Outcome {
    let start = hp(rig)?;
    wait_until("HP klesá", || hp(rig).is_ok_and(|now| now < start - 10))
}

/// Otisk všeho kódu ze souborů, aby bylo vidět, že po nás nic nezůstalo.
fn code(rig: &Rig) -> Result<Vec<(u64, String, Vec<u8>)>, Failed> {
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

fn code_unchanged(rig: &Rig, before: &[(u64, String, Vec<u8>)]) -> Outcome {
    let now = code(rig)?;
    for (start, path, bytes) in before {
        if let Some((.., current)) = now.iter().find(|(s, p, _)| s == start && p == path) {
            let diff = bytes.iter().zip(current).position(|(a, b)| a != b);
            ensure!(diff.is_none(), "změněný kód v {path} na {:#x}", start + diff.unwrap() as u64);
        }
    }
    Ok(())
}

struct Hook {
    patch: u32,
    counter: u64,
}

fn alloc_code(client: &mut Client, site: u64, far: bool) -> Result<u64, Error> {
    client.alloc((!far).then_some(site), 4096)
}

/// God mode: přeskočí odečtení HP a počítá průchody. `far` použije absolutní skok.
fn install(client: &mut Client, mem: &Memory, site: u64, bits: u32, far: bool) -> Result<Hook, Error> {
    let code = alloc_code(client, site, far)?;
    install_at(client, mem, code, site, bits, far)
}

fn install_at(client: &mut Client, mem: &Memory, code: u64, site: u64, bits: u32, far: bool) -> Result<Hook, Error> {
    let counter = code + 0x800;
    let rel = |from: u64, to: u64| (to.wrapping_sub(from + 4) as u32).to_le_bytes();
    let absolute = |to: u64| [&[0xff, 0x25, 0, 0, 0, 0][..], &to.to_le_bytes()].concat();

    // lock inc dword [counter]; mov eax,[rcx]; mov [rcx],eax; jmp zpět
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

fn hook_works(rig: &Rig, hook: &Hook) -> Outcome {
    let count = || rig.mem.read_u32(hook.counter).unwrap_or(0);
    let start = count();
    wait_until("hook počítá", || count() > start.wrapping_add(20))?;
    let (before, ticks) = (hp(rig)?, rig.mem.read_u64(rig.addr("ticks"))?);
    wait_until("ticks", || rig.mem.read_u64(rig.addr("ticks")).is_ok_and(|now| now > ticks + 10))?;
    ensure!(hp(rig)? == before, "HP s hookem dál klesá");
    Ok(())
}

fn site_is_original(rig: &Rig) -> bool {
    rig.mem.read_array::<14>(rig.addr("hook_site")).is_ok_and(|b| b == SITE)
}

pub fn access_as_ancestor(kind: Kind) -> Outcome {
    // Rig::start otevře paměť z procesu testů, který je předkem.
    let mut rig = Rig::start(kind, kind.via(), Options::default());
    if kind.via() == Via::Helper {
        let mem = rig.take_client("").open(rig.pid)?;
        ensure!(mem.read_u64(rig.addr("scratch"))? == 0x1122334455667788, "helper čte jinou hodnotu");
    }
    runs(&rig)
}

/// Helper spuštěný vedle cíle není jeho předkem. Projde jen tam, kde cíl běží v user namespace
/// založeném stejným uživatelem.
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
            ensure!(mem.read_u64(rig.addr("scratch"))? == 0x1122334455667788, "čte jinou hodnotu");
            client.alloc(None, 4096)?;
        }
        Err(e) if !allowed && e.is(FailKind::Permission) => {}
        Ok(_) => return Err("kernel přístup nečekaně povolil".into()),
        Err(e) => return Err(e.into()),
    }
    drop(client);
    runs(rig)
}

pub fn session(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options::default());
    let mut session = Session::default();
    let mut run = |command| session.execute(Origin::User, command);
    let Reply::AntiCheat(None) = run(AppCommand::DetectAntiCheat { pid: rig.pid })? else {
        return Err("falešný anti-cheat".into());
    };
    let Reply::Attached { bits } = run(AppCommand::Attach { pid: rig.pid })? else {
        return Err("nečekaná odpověď".into());
    };
    let expected = if kind.bits == 32 { Bits::B32 } else { Bits::B64 };
    ensure!(bits == expected, "bitovost {bits:?}");

    let Reply::Modules(list) = run(AppCommand::ListModules)? else { return Err("nečekaná odpověď".into()) };
    let exe = Path::new(kind.program()?).file_name().unwrap().to_str().unwrap();
    let (module_kind, library) = if kind.platform == Platform::Native {
        (ModuleKind::Elf, "libc.so.6")
    } else {
        (ModuleKind::Pe, "kernel32.dll")
    };
    for name in [exe, library] {
        let module = modules::find(&list, name).ok_or(format!("chybí modul {name}"))?;
        ensure!(module.kind == module_kind && module.bits == expected, "{module:?}");
        ensure!(module.in_loader == (module_kind == ModuleKind::Pe), "{name} není v seznamu loaderu");
    }
    let exe = modules::find(&list, exe).unwrap();
    for name in ["hp", "hook_site", "early_sleeps"] {
        let inside = (exe.base..exe.base + exe.size).contains(&rig.addr(name));
        ensure!(inside, "{name} leží mimo {exe:?}");
    }

    let mut read = |addr, len| match run(AppCommand::ReadMemory { addr, len }) {
        Ok(Reply::Bytes(bytes)) => Ok(bytes),
        other => Err(Failed::from(format!("čtení {addr:#x}: {other:?}"))),
    };
    let number = |bytes: Vec<u8>| bytes.iter().rev().fold(0u64, |value, b| value << 8 | u64::from(*b));
    let pointer = kind.bits as usize / 8;
    let outer = number(read(rig.addr("chain"), pointer)?);
    let inner = number(read(outer + 0x18, pointer)?);
    ensure!(number(read(inner + 0x2c, 4)?) == 4242, "pointer chain nesedí");
    let float = f32::from_bits(number(read(rig.addr("hp_float"), 4)?) as u32);
    ensure!(float <= 1000.0 && float.fract().abs() % 0.5 == 0.0, "float HP je {float}");

    let scratch = rig.addr("scratch");
    let write = AppCommand::WriteMemory { addr: scratch, bytes: vec![0xaa; 8] };
    ensure!(write.effect() == Effect::Write, "zápis se hlásí jako čtení");
    run(write)?;
    ensure!(rig.mem.read_u64(scratch)? == 0xaaaa_aaaa_aaaa_aaaa, "zápis se neprojevil");
    run(AppCommand::Undo)?;
    ensure!(rig.mem.read_u64(scratch)? == 0x1122334455667788, "undo nevrátilo hodnotu");
    run(AppCommand::WriteMemory { addr: rig.addr("hp"), bytes: 5_000_000i32.to_le_bytes().to_vec() })?;
    wait_until("program počítá s novým HP", || hp(&rig).is_ok_and(|now| now < 5_000_000 && now > 4_000_000))?;
    ensure!(session.history().len() == 1, "historie má {} zápisů", session.history().len());
    runs(&rig)
}

/// Watchpoint z procesu, který k paměti cíle nesmí, a jeho `kill -9`.
pub fn watchpoint(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options::default());
    let expected_ip = rig.addr("hook_site") + 6;
    let expected_cs = if kind.bits == 32 { 0x23 } else { 0x33 };
    // Podruhé, aby bylo vidět, že po kill -9 zůstaly debug registry volné.
    for _ in 0..2 {
        let hp = rig.addr("hp").to_string();
        let (mut child, mut lines) = spawn_role(&["watch", &rig.pid.to_string(), &hp], &rig.id);
        let memory = next_line(&mut lines)?;
        let may_open = kind.platform == Platform::Proton;
        ensure!(memory == format!("memory {may_open}"), "cizí proces: {memory}");
        for _ in 0..20 {
            let hit = next_line(&mut lines)?;
            ensure!(
                hit == format!("hit {expected_ip:x} {expected_cs:x}"),
                "{hit}, čekáno {expected_ip:x} {expected_cs:x}"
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
    // Horké vlákno stojí v přepisovaných bajtech často, opakování to prověří.
    let site = rig.addr("hook_site");
    let code = alloc_code(&mut client, site, far)?;
    // Každá alokace přeruší hlavní vlákno uprostřed Sleep; `runs` pak ověří, že dospalo.
    for _ in 0..6 {
        match alloc_code(&mut client, site, far) {
            // U Wine32 je místa jen pár stránek.
            Err(e) if e.is(FailKind::NoSpace) => break,
            other => drop(other?),
        }
    }
    runs(&rig)?;
    for round in 0..20 {
        let hook = install_at(&mut client, &mem, code, site, kind.bits, far)?;
        if round == 0 {
            let distance = hook.counter.abs_diff(rig.addr("hook_site"));
            ensure!(far || kind.bits == 32 || distance < 1 << 31, "kód je {distance:#x} daleko");
        }
        hook_works(&rig, &hook)?;
        client.revert(hook.patch)?;
        ensure!(site_is_original(&rig), "bajty se nevrátily");
        hp_falls(&rig)?;
    }
    // Zavření spojení vrátí i to, co se nevrátilo ručně.
    install_at(&mut client, &mem, code, site, kind.bits, far)?;
    ensure!(!site_is_original(&rig), "hook se nezapsal");
    drop(client);
    code_unchanged(&rig, &before)?;
    hp_falls(&rig)?;
    runs(&rig)
}

/// Místa, kde se helper v debug buildu umí sám zabít přes SIGKILL.
pub const STAGES: [&str; 6] =
    ["stopped", "hijacked", "syscall-entry", "syscall-exit", "patch-before-write", "patch-after-write"];

pub fn kill_during(kind: Kind, stage: &str) -> Outcome {
    let mut rig = Rig::start(kind, kind.via(), Options { fault: stage, ..Default::default() });
    let before = code(&rig)?;
    let mut client = rig.take_client(stage);
    let mem = client.open(rig.pid)?;
    match install(&mut client, &mem, rig.addr("hook_site"), kind.bits, false) {
        Err(Error::HelperDied { problems, .. }) if problems.is_empty() => {}
        Err(e) => return Err(format!("{stage}: {e:?}").into()),
        Ok(_) => return Err(format!("{stage}: helper nespadl").into()),
    }
    code_unchanged(&rig, &before)?;
    hp_falls(&rig)?;
    runs(&rig)
}

fn kill(pid: i32, signal: i32) {
    // SAFETY: jen procesy, které test sám spustil.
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
        e => return Err(format!("hlídací proces: {e:?}").into()),
    }
    code_unchanged(&rig, &before)?;
    hp_falls(&rig)?;
    runs(&rig)
}

/// Pád obou procesů helperu: změny už nemá kdo vrátit, hook ale zůstává celý a program běží.
pub fn kill_both(kind: Kind) -> Outcome {
    let mut rig = Rig::start(kind, kind.via(), Options::default());
    let mut client = rig.take_client("");
    let mem = client.open(rig.pid)?;
    let hook = install(&mut client, &mem, rig.addr("hook_site"), kind.bits, false)?;
    // Pozastavený pracovní proces nestihne na konec hlídacího zareagovat.
    kill(client.worker, libc::SIGSTOP);
    kill(client.helper_pid(), libc::SIGKILL);
    kill(client.worker, libc::SIGKILL);
    drop(client);
    ensure!(!site_is_original(&rig), "bajty někdo vrátil");
    hook_works(&rig, &hook)?;
    runs(&rig)
}

pub fn kill_ui(kind: Kind) -> Outcome {
    let id = format!("ui-{}", kind.name());
    rig::prepare(kind);
    let (mut child, mut lines) = spawn_role(&["ui", &kind.name(), &id], &id);
    let line = next_line(&mut lines)?;
    let fields: Vec<&str> = line.split(' ').collect();
    ensure!(fields[0] == "hooked", "{line}");
    let pid = fields[1].parse()?;
    let addresses =
        fields[2..].iter().filter_map(|f| f.split_once('=')).map(|(k, v)| (k.to_owned(), v.parse().unwrap())).collect();
    let rig = Rig { id, pid, root: pid, addresses, mem: Memory::open(pid)?, client: None };
    ensure!(!site_is_original(&rig), "hook není zapsaný");
    child.kill()?;
    child.wait()?;
    wait_until("helper vrátil bajty", || site_is_original(&rig))?;
    hp_falls(&rig)?;
    runs(&rig)
}

pub fn finds_game(kind: Kind) -> Outcome {
    let launcher = Rig::start(kind, Via::Test, Options { launcher: true, ..Default::default() });
    let all = launcher.processes();
    let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
    ensure!(names.contains(&"GameLauncher.exe") && names.contains(&"services.exe"), "chybí launcher: {names:?}");
    let exe = Path::new(kind.program()?).file_name().unwrap().to_str().unwrap();
    let game = process::Process::read(launcher.pid).ok_or("hra skončila")?;
    ensure!(game.name == exe, "vybral se {}", game.name);
    ensure!(process::pick_game(&all) == Pick::Game(launcher.pid), "výběr není stabilní");
    if kind.platform == Platform::Proton {
        // V Protonu drží celý strom pohromadě kontejner, takže stačí znát proces launcheru.
        let tree = process::tree(&process::list(), launcher.root);
        ensure!(process::pick_game(&tree) == Pick::Game(launcher.pid), "strom od launcheru hru neobsahuje");
    }
    runs(&launcher)
}

/// Helper přes `pkexec` na cizím procesu, ke kterému přímý přístup neprojde.
pub fn privileged(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options::default());
    let before = code(&rig)?;
    let mut client = Client::start(stopar_helper::privileged(Path::new(HELPER)))?;
    let mem = client.open(rig.pid)?;
    let hook = install(&mut client, &mem, rig.addr("hook_site"), kind.bits, false)?;
    hook_works(&rig, &hook)?;
    drop(client);
    code_unchanged(&rig, &before)?;
    hp_falls(&rig)?;
    runs(&rig)
}

fn spawn_role(args: &[&str], id: &str) -> (Child, impl Iterator<Item = std::io::Result<String>> + use<>) {
    let mut child = Command::new(env::current_exe().unwrap())
        .arg("--role")
        .args(args)
        .env("STOPAR_TEST_TMP", tmp())
        .env("STOPAR_TEST_RIG", id)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    (child, lines)
}

fn next_line(lines: &mut impl Iterator<Item = std::io::Result<String>>) -> Result<String, Failed> {
    Ok(lines.next().ok_or("pomocný proces skončil")??)
}

/// Pomocné procesy, které test zabíjí přes SIGKILL.
pub fn role(args: &[String]) {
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
            // SAFETY: mění jen to, komu připadnou osiřelí potomci.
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
        other => panic!("neznámá role {other}"),
    }
}
