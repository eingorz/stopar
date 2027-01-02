//! Lua from tables on a running program: what it reads and writes, scripts it turns on, consent, stopping it in the
//! middle, and `kill -9` of its process and of Stopar.

use crate::{
    checks::{
        Outcome, code, code_unchanged, ensure, hp_falls, kill, next_line, runs, site_is_original, spawn_role,
        wait_until,
    },
    rig::{HELPER, Kind, Options, Platform, Rig, Via, tmp},
    table::config,
};
use libtest_mimic::Failed;
use std::{
    collections::HashSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::channel,
    },
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{
    Ability, Command, Config, Error, Key, Keyboard, LineKind, Live, LuaInfo, LuaQuestion, LuaState, Origin, Reply,
    SharedKeyboard, SpeedState, Status, TableInfo, Worker,
};
use stopar_target::process;

/// Why Lua cannot run here.
pub fn missing() -> Option<String> {
    match stopar_lua::client::Process::start(&lua()) {
        Err(stopar_lua::client::Error::NoSandbox(why)) => Some(format!("no sandbox for Lua: {why}")),
        _ => None,
    }
}

/// Built together with the helper, because all programs of the workspace are.
pub fn lua() -> PathBuf {
    let path = Path::new(HELPER).with_file_name("stopar-lua");
    assert!(path.is_file(), "{} is missing, build it with cargo build --workspace", path.display());
    path
}

fn lua_config(id: &str) -> Config {
    Config { lua: lua(), ..config(id) }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A value entry, or a script when there is one.
struct Item<'a> {
    name: &'a str,
    address: String,
    kind: &'a str,
    script: Option<String>,
}

fn value<'a>(name: &'a str, address: u64, kind: &'a str) -> Item<'a> {
    Item { name, address: format!("{address:X}"), kind, script: None }
}

fn script(name: &str, text: impl Into<String>) -> Item<'_> {
    Item { name, address: String::new(), kind: "", script: Some(text.into()) }
}

fn table(lua: &str, items: &[Item]) -> String {
    let entries: String = items
        .iter()
        .enumerate()
        .map(|(id, item)| {
            let inside = match &item.script {
                Some(text) => format!(
                    "<VariableType>Auto Assembler Script</VariableType><AssemblerScript>{}</AssemblerScript>",
                    escape(text)
                ),
                None => {
                    format!("<VariableType>{}</VariableType><Address>{}</Address>", item.kind, item.address)
                }
            };
            format!("<CheatEntry><ID>{id}</ID><Description>\"{}\"</Description>{inside}</CheatEntry>\n", item.name)
        })
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<CheatTable>\n<CheatEntries>\n{entries}</CheatEntries>\n\
         <LuaScript>{}</LuaScript>\n</CheatTable>\n",
        escape(lua)
    )
}

struct Player {
    rig: Rig,
    worker: Worker,
    file: PathBuf,
}

impl Player {
    fn start(kind: Kind, options: Options) -> Result<Self, Failed> {
        let via = if kind.platform == Platform::Proton { Via::Test } else { Via::Namespace };
        let rig = Rig::start(kind, via, options);
        let worker = Worker::start(lua_config(&rig.id));
        let file = tmp().join(&rig.id).join("table.CT");
        let player = Self { rig, worker, file };
        player.run(Command::Attach { pid: player.rig.pid })?;
        Ok(player)
    }

    fn ask(&self, command: Command) -> Result<Reply, Error> {
        ask(&self.worker, command)
    }

    fn run(&self, command: Command) -> Outcome {
        let what = format!("{command:?}");
        self.ask(command).map(drop).map_err(|e| format!("{what}: {e}").into())
    }

    fn addr(&self, name: &str) -> u64 {
        self.rig.addr(name)
    }

    fn open(&self, lua: &str, items: &[Item]) -> Outcome {
        fs::write(&self.file, table(lua, items))?;
        self.run(Command::OpenTable { path: self.file.clone() })
    }

    fn question(&self) -> Result<LuaQuestion, Failed> {
        match self.ask(Command::LuaQuestion)? {
            Reply::Question(question) => Ok(*question),
            other => Err(format!("{other:?}").into()),
        }
    }

    fn allow(&self) -> Outcome {
        let question = self.question()?;
        self.run(Command::RunLua { mark: question.mark, seen: Box::new(question.uses), remember: false })
    }

    /// Opens a table with this script and lets it run up to `done`.
    fn play(&self, lua: &str, items: &[Item]) -> Result<Vec<String>, Failed> {
        self.open(&format!("{lua}\nprint('done')"), items)?;
        self.allow()?;
        self.printed("done")
    }

    fn info(&self) -> Result<LuaInfo, Failed> {
        match self.ask(Command::LuaInfo)? {
            Reply::Lua(info) => Ok(info),
            other => Err(format!("{other:?}").into()),
        }
    }

    /// Waits for a line and returns all before it. An error in a script ends the wait.
    fn printed(&self, last: &str) -> Result<Vec<String>, Failed> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let info = self.info()?;
            let bad = info.lines.iter().find(|l| l.kind == LineKind::Error);
            ensure!(bad.is_none(), "{:?}", info.lines);
            if let Some(at) = info.lines.iter().position(|l| l.text == last) {
                return Ok(info.lines[..at].iter().map(|l| l.text.clone()).collect());
            }
            ensure!(Instant::now() < deadline, "{last} did not come: {:?}", info.lines);
            sleep(Duration::from_millis(5));
        }
    }

    /// Waits for an error that contains the text.
    fn fails_with(&self, text: &str) -> Outcome {
        let found = || {
            let lines = self.info().map(|i| i.lines).unwrap_or_default();
            lines.iter().any(|l| l.kind == LineKind::Error && l.text.contains(text))
        };
        wait_until(text, found).map_err(|_| format!("{text} did not come: {:?}", self.info().map(|i| i.lines)).into())
    }

    fn table(&self) -> Result<TableInfo, Failed> {
        match self.ask(Command::TableInfo)? {
            Reply::Table(info) => Ok(info),
            other => Err(format!("{other:?}").into()),
        }
    }

    fn key(&self, name: &str) -> Result<Key, Failed> {
        let table = self.table()?;
        Ok(table.entries.iter().find(|e| e.description == name).ok_or(format!("no entry {name}"))?.key)
    }

    fn live(&self, name: &str) -> Result<(Live, bool), Failed> {
        match self.ask(Command::EntryValues { keys: vec![self.key(name)?] })? {
            Reply::Values(mut all) => all.pop().map(|v| (v.live, v.frozen)).ok_or_else(|| "no value".into()),
            other => Err(format!("{other:?}").into()),
        }
    }

    fn hp(&self) -> Result<u32, Failed> {
        Ok(self.rig.mem.read_u32(self.addr("hp"))?)
    }

    fn hp_stays(&self) -> Outcome {
        self.ticks(3)?;
        let before = self.hp()?;
        self.ticks(12)?;
        ensure!(self.hp()? == before, "HP still falls");
        Ok(())
    }

    fn ticks(&self, count: u64) -> Outcome {
        let ticks = || self.rig.mem.read_u64(self.addr("ticks"));
        let now = ticks()?;
        wait_until("ticks", || ticks().is_ok_and(|n| n > now + count))
    }
}

fn ask(worker: &Worker, command: Command) -> Result<Reply, Error> {
    let (sender, receiver) = channel();
    worker.send(Origin::User, command, move |reply| drop(sender.send(reply)));
    receiver.recv_timeout(Duration::from_secs(60)).unwrap_or(Err(Error::Internal))
}

pub fn reads_writes_and_finds(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let hex = |name: &str| format!("0x{:X}", p.addr(name));
    let text = |name: &str| format!("'{:X}'", p.addr(name));
    let module = p.rig.mem.pid();
    let script = [
        // Values the program has from the start, by numbers and by texts.
        format!("print(readByte({}), readSmallInteger({}), readSmallInteger({}, true))", hex("byte"), hex("short"), hex("short")),
        format!("print(string.format('%X', readQword({})), readDouble({}))", hex("long"), text("double")),
        format!("print(readInteger({}), readFloat({}))", hex("health_int"), text("health")),
        format!("print(readString({}, 100), readString({}, 6), readString({}, 100, true))", hex("name"), hex("name"), hex("wide_name")),
        format!("print(string.format('%X %X %X', readBytes({}, 3)), #readBytes({}, 8, true))", hex("bytes"), hex("bytes")),
        // Writes.
        format!("print(writeInteger({0}, 55), readInteger({0}), writeFloat({1}, 12.5), readFloat({1}))", hex("health_int"), hex("health")),
        format!("print(writeByte({0}, 7), readByte({0}), writeSmallInteger({1}, -2), readSmallInteger({1}, true))", hex("byte"), hex("short")),
        format!("print(writeQword({0}, -9), readQword({0}), writeDouble({1}, 0.25), readDouble({1}))", hex("long"), hex("double")),
        format!("print(writeString({0}, 'Lua\\0'), readString({0}, 4), writeBytes({1}, 1, 2, 3), readByte({1}))", hex("name"), hex("bytes")),
        // Names, modules and patterns.
        format!("registerSymbol('health', {}) print(readInteger('health'), getAddress('health') == {0}, getNameFromAddress({0}))", hex("health_int")),
        "unregisterSymbol('health') print(getAddressSafe('health'), process ~= nil, readBytes(process, 2) == readBytes(getAddress(process), 2))".into(),
        format!("local n = getNameFromAddress({0}) print(n:find('+', 1, true) ~= nil, getAddress(n) == {0}, inModule({0}))", hex("hook_site")),
        format!("local l = AOBScan('8B 01 29 D0 89 01', '+X') local found = false for i = 0, l.Count - 1 do found = found or tonumber(l[i], 16) == {} end print(found)", hex("hook_site")),
        "print(AOBScanModuleUnique(process, '8B 01 29 D0 89 01 ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? FE FE FE') == nil, AOBScan('FE ED FA CE 13 37 13 37 99 98 97 96') == nil)".into(),
        // What is not there.
        "print(readInteger(16), readString(16, 5), writeInteger(16, 1), readPointer(16))".into(),
        format!("print(getOpenedProcessID() == {module}, targetIs64Bit())"),
    ];
    let lines = p.play(&script.join("\n"), &[])?;
    let wide = kind.bits == 64;
    let expected = [
        "200\t53191\t-12345".into(),
        "123456789ABCDEF\t1234.5".into(),
        "100\t100.0".into(),
        "Stopar Test Player\tStopar\tStopar Wide".into(),
        "DE C0 57\t8".into(),
        "true\t55\ttrue\t12.5".into(),
        "true\t7\ttrue\t-2".into(),
        "true\t-9\ttrue\t0.25".into(),
        "true\tLua\ttrue\t1".into(),
        "55\ttrue\thealth".into(),
        "nil\ttrue\ttrue".into(),
        "true\ttrue\ttrue".into(),
        "true".into(),
        "true\ttrue".into(),
        "nil\tnil\tfalse\tnil".into(),
        format!("true\t{wide}"),
    ];
    for (line, expected) in lines.iter().zip(&expected) {
        ensure!(line == expected, "{line:?} instead of {expected:?}");
    }
    ensure!(lines.len() == expected.len(), "{lines:?}");
    ensure!(p.rig.mem.read_u32(p.addr("health_int"))? == 55, "nothing was written");
    // Undo leaves out what Lua writes while it runs, and takes it back afterwards.
    ensure!(matches!(p.ask(Command::Undo), Err(Error::NothingToUndo)), "undo took a write of Lua");
    p.run(Command::StopLua)?;
    p.run(Command::Undo)?;
    runs(&p.rig)
}

pub fn works_with_the_table(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let items = [
        value("Health", p.addr("health_int"), "4 Bytes"),
        value("Shield", p.addr("health"), "Float"),
        value("HP", p.addr("hp"), "4 Bytes"),
    ];
    let lines = p.play(
        "local list = getAddressList()\n\
         local health = list.getMemoryRecordByDescription('Health')\n\
         print(list.Count, health.ID, health.Value, health.Type == vtDword, list[1].Description)\n\
         health.Value = 77 health.Active = true print(health.Active, health.Value)\n\
         local new = list.createMemoryRecord() new.Description = 'From Lua' new.Address = health.Address\n\
         new.Type = vtWord new.Value = '78' print(new.Value, new.CurrentAddress == health.CurrentAddress, list.Count)\n\
         memoryrecord_unfreeze(health) print(memoryrecord_isActive(health), addresslist_getMemoryRecordByID(list, 1).Value)\n\
         -- Holds the value, although the program takes from it all the time.\n\
         hp = list.getMemoryRecordByDescription('HP')\n\
         t = createTimer() t.Interval = 10 t.OnTimer = function() hp.Value = 500000 end",
        &items,
    )?;
    let expected = ["3\t0\t100\ttrue\tShield", "true\t77", "78\ttrue\t4", "false\t100"];
    ensure!(lines == expected, "{lines:?}");
    wait_until("the timer", || p.hp().is_ok_and(|hp| hp <= 500_000))?;
    for _ in 0..20 {
        ensure!((499_000..=500_000).contains(&p.hp()?), "the timer does not hold {}", p.hp()?);
        sleep(Duration::from_millis(20));
    }
    // One entry from Lua is one step back for the user, whatever the script did with it.
    ensure!(p.table()?.entries.len() == 4 && p.table()?.modified, "the entry is missing");
    // `Health` stays frozen by the script until it is stopped.
    p.run(Command::StopLua)?;
    hp_falls(&p.rig)?;
    ensure!(p.info()?.state == LuaState::Off, "it still runs");
    // The program has changed the value since, so undo asks before it writes the first one back.
    ensure!(matches!(p.ask(Command::Undo), Err(Error::Changed { .. })), "undo did not notice");
    p.run(Command::UndoAnyway)?;
    ensure!(p.hp()? > 600_000, "the value from before Lua is not back");
    runs(&p.rig)
}

/// Replaces the instruction that takes from the health, for both kinds of code.
const NO_DAMAGE: &str = "aobscanmodule(hit,$process,8B 01 29 D0 89 01)\nhit+2:\n  db 90 90";
const DAMAGE: &str = "hit+2:\n  db 29 D0\nunregistersymbol(hit)";

pub fn turns_scripts_on(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let before = code(&p.rig)?;
    let site = p.addr("hook_site");
    // `autoAssemble` with `[DISABLE]`, and without it, where the script puts the bytes back itself.
    let lines = p.play(
        &format!(
            "text = [[\n[ENABLE]\n{NO_DAMAGE}\nregistersymbol(hit)\n[DISABLE]\n{DAMAGE}\n]]\n\
             ok, info = autoAssemble(text) print(ok, type(info), readBytes({}, 1))\n\
             print(autoAssemble(text, info), readBytes({}, 1))\n\
             print(autoAssemble('{site:X}+2:\\ndb 90 90'), readBytes({}, 1))\n\
             print(autoAssemble('{site:X}+2:\\ndb 29 D0'), readBytes({}, 1))\n\
             print(autoAssemble('{site:X}+2:\\nnonsense'))\n\
             print(autoAssembleCheck('{site:X}+2:\\nnop'))",
            site + 2,
            site + 2,
            site + 2,
            site + 2
        ),
        &[],
    )?;
    ensure!(lines.len() == 6, "{lines:?}");
    ensure!(lines[0] == "true\ttable\t144" && lines[1] == "true\t41", "{lines:?}");
    ensure!(lines[2] == "true\t144" && lines[3] == "true\t41", "{lines:?}");
    ensure!(lines[4].starts_with("false\tline 2:") && lines[5] == "true", "{lines:?}");
    code_unchanged(&p.rig, &before)?;
    hp_falls(&p.rig)?;

    // Entries with Lua inside, turned on by the user.
    let block = "{$lua}\nprint('block', syntaxcheck, memrec.Description, shared)\n{$asm}\n[ENABLE]\n\
                 {$lua}\nif syntaxcheck then return end\nreturn 'label(unused)'\n{$asm}\n"
        .to_owned()
        + NO_DAMAGE
        + "\nregistersymbol(hit)\nluacall(print('called'))\nSayHello(there)\n[DISABLE]\n{$lua}\n\
           return [[hit+2:\n  db 29 D0]]\n{$asm}\nunregistersymbol(hit)\n";
    let items = [script("No damage", block), script("Plain", format!("[ENABLE]\n{NO_DAMAGE}\n[DISABLE]\n"))];
    p.play(
        "shared = 'from the table'\n\
         registerAutoAssemblerCommand('SayHello', function(inside, check) print('hello', inside, check) return '' end)\n\
         local r = getAddressList().getMemoryRecordByDescription('No damage')\n\
         r.OnActivate = function(m, before, now) print('on', before, now) return allowed end\n\
         r.OnDeactivate = function(m, before, now) print('off', before, now) return true end\n\
         createTimer(300, function() allowed = true print('ready') end)",
        &items,
    )?;
    let key = p.key("No damage")?;
    ensure!(matches!(p.ask(Command::EnableScript { key }), Err(Error::LuaRefused)), "OnActivate was not asked");
    p.printed("ready")?;
    p.run(Command::ClearLuaOutput)?;
    p.run(Command::EnableScript { key })?;
    ensure!(p.live("No damage")?.0 == Live::Enabled, "it is not on");
    p.hp_stays()?;
    let first = p.printed("on\tfalse\ttrue")?;
    let expected = [
        "on\ttrue\tfalse",
        "block\ttrue\tNo damage\tfrom the table",
        "hello\tthere\ttrue",
        "block\tfalse\tNo damage\tfrom the table",
        "called",
        "hello\tthere\tfalse",
    ];
    ensure!(first == expected, "{first:?}");
    match p.ask(Command::DisableScript { key })? {
        Reply::Disabled(notes) => ensure!(notes.is_empty(), "{notes:?}"),
        other => return Err(format!("{other:?}").into()),
    }
    ensure!(site_is_original(&p.rig), "the bytes are not back");
    hp_falls(&p.rig)?;

    // One that Lua turned on goes off when Lua is stopped, one of the user stays.
    let items = [
        script("By Lua", format!("[ENABLE]\n{NO_DAMAGE}\n[DISABLE]\n")),
        script(
            "Marker",
            "[ENABLE]\nalloc(mem,64)\nregistersymbol(mem)\nmem:\n  dd 5\n[DISABLE]\nunregistersymbol(mem)\ndealloc(mem)\n",
        ),
    ];
    p.play("getAddressList().getMemoryRecordByDescription('By Lua').Active = true", &items)?;
    ensure!(p.live("By Lua")?.0 == Live::Enabled, "Lua did not turn it on");
    p.hp_stays()?;
    let marker = p.key("Marker")?;
    let text = match p.ask(Command::Script { key: marker })? {
        Reply::Script(info) => info.text,
        other => return Err(format!("{other:?}").into()),
    };
    // The permission for Lua is not one for the user's own click on another script.
    ensure!(matches!(p.ask(Command::EnableScript { key: marker }), Err(Error::NotAllowed)), "it did not ask");
    p.run(Command::AllowScript { key: marker, text, remember: false })?;
    p.run(Command::EnableScript { key: marker })?;
    p.run(Command::StopLua)?;
    ensure!(p.live("By Lua")?.0 == Live::Nothing && p.live("Marker")?.0 == Live::Enabled, "wrong scripts were ended");
    code_unchanged(&p.rig, &before)?;
    hp_falls(&p.rig)?;
    p.run(Command::NewTable)?;
    runs(&p.rig)
}

/// Values that scripts keep in their own memory: Lua may change them while the script is on, and nothing else that
/// can run.
pub fn writes_to_memory_of_scripts(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let before = code(&p.rig)?;
    // Code of the speed, and what Stopar needs in Wine, is there before any script.
    p.run(Command::SetSpeed { speed: 2. })?;
    let maps = stopar_target::maps::read(p.rig.pid)?;
    let mut closed: Vec<u64> = maps.iter().filter(|m| m.exec && m.write).map(|m| m.start).take(40).collect();
    closed.extend(maps.iter().filter(|m| m.exec && !m.write).map(|m| m.end - 8).take(40));
    closed.push(p.addr("hook_site"));
    let closed: Vec<String> = closed.iter().map(|a| format!("0x{a:X}")).collect();
    let flag = "[ENABLE]\nalloc(flags,64)\nalloc(more,64)\nregistersymbol(flags)\nregistersymbol(more)\n\
                flags:\n  dd 5\nmore:\n  dd 6\n[DISABLE]\n";
    let entry =
        |name: &'static str, address: &str| Item { name, address: address.into(), kind: "4 Bytes", script: None };
    let scratch = p.addr("scratch");
    let pointer = Item { address: format!("[{scratch:X}]"), ..entry("Pointer", "") };
    let items = [script("Flag", flag), entry("Value", "flags"), pointer];
    let lua = format!(
        "local list = getAddressList()\n\
         createHotkey(function()\n\
           print(writeInteger('flags', 7), readInteger('flags'), writeBytes('flags+3C', 1, 2, 3, 4))\n\
           print(pcall(writeBytes, 'flags+3D', 1, 2, 3, 4))\n\
           print(pcall(writeInteger, 'flags-1', 1))\n\
           list.getMemoryRecordByDescription('Value').Value = 8 print(readInteger('flags'))\n\
           for _, addr in ipairs {{ {} }} do\n\
             if pcall(writeByte, addr, readByte(addr) or 0) then print('written', string.format('%X', addr)) end\n\
           end\n\
           print('checked')\n\
         end, VK_F1)\n\
         createHotkey(function()\n\
           list.getMemoryRecordByDescription('Value').Active = true\n\
           list.getMemoryRecordByDescription('Pointer').Active = true print('frozen')\n\
         end, VK_F2)\n\
         createHotkey(function() print(pcall(writeInteger, addr, 9)) print('later') end, VK_F3)\n\
         createHotkey(function() addr = getAddress('flags') print('kept') end, VK_F4)\n",
        closed.join(", ")
    );
    p.play(&lua, &items)?;
    let key = p.key("Flag")?;
    let text = match p.ask(Command::Script { key })? {
        Reply::Script(info) => info.text,
        other => return Err(format!("{other:?}").into()),
    };
    p.run(Command::AllowScript { key, text, remember: false })?;
    p.run(Command::EnableScript { key })?;
    let press = |number: usize, last: &str| -> Result<Vec<String>, Failed> {
        p.run(Command::ClearLuaOutput)?;
        let id = p.info()?.keys[number].id;
        p.run(Command::PressHotkey { id })?;
        p.printed(last)
    };
    let lines = press(0, "checked")?;
    ensure!(lines.len() == 4 && lines[0] == "true\t7\ttrue" && lines[3] == "8", "{lines:?}");
    ensure!(lines[1].starts_with("false") && lines[2].starts_with("false"), "{lines:?}");
    ensure!(lines[1].contains("only change that with autoAssemble"), "{lines:?}");

    // Frozen values are decided each time: a pointer may move, and the script may go off.
    let resolve = |text: &str| match p.ask(Command::Resolve { text: text.into() }) {
        Ok(Reply::Evaluated(addr, _)) => Ok(addr),
        other => Err(Failed::from(format!("{other:?}"))),
    };
    let (flags, more) = (resolve("flags")?, resolve("more")?);
    let point = |to: u64| p.rig.mem.write(scratch, &to.to_le_bytes());
    let value = |addr: u64| p.rig.mem.read_u32(addr);
    point(more)?;
    press(1, "frozen")?;
    let held = |addr: u64, value_: u32| wait_until("the frozen value", || value(addr).is_ok_and(|v| v == value_));
    p.rig.mem.write(flags, &1u32.to_le_bytes())?;
    p.rig.mem.write(more, &1u32.to_le_bytes())?;
    held(flags, 8)?;
    held(more, 6)?;
    // From one allocation to another, and into code of the program.
    let site = p.addr("hook_site");
    point(site)?;
    sleep(Duration::from_millis(200));
    ensure!(site_is_original(&p.rig), "a frozen pointer has overwritten code");
    point(flags + 32)?;
    held(flags + 32, 6)?;
    press(3, "kept")?;
    p.run(Command::DisableScript { key })?;
    // Its memory was not freed, but nothing of Lua goes there any more.
    p.rig.mem.write(flags, &3u32.to_le_bytes())?;
    p.rig.mem.write(flags + 32, &3u32.to_le_bytes())?;
    sleep(Duration::from_millis(200));
    ensure!(value(flags)? == 3 && value(flags + 32)? == 3, "a value is still held in the script");
    let lines = press(2, "later")?;
    ensure!(lines.len() == 1 && lines[0].starts_with("false"), "{lines:?}");
    ensure!(value(flags)? == 3, "it was written");
    p.run(Command::StopLua)?;

    // The question did not say that Lua adds code, because the table had no script then.
    let lua = "createHotkey(function() print(pcall(writeInteger, 'flags', 9)) print('checked') end, VK_F1)";
    p.play(lua, &[])?;
    ensure!(!p.question()?.uses.may(Ability::Code), "{:?}", p.question()?.uses);
    let own = Command::AddScript { parent: None, description: "Own".into(), text: flag.into() };
    let Reply::Added(keys) = p.ask(own)? else { return Err("not added".into()) };
    p.run(Command::EnableScript { key: keys[0] })?;
    let press = p.info()?.keys[0].id;
    p.run(Command::PressHotkey { id: press })?;
    let lines = p.printed("checked")?;
    ensure!(lines.last().is_some_and(|l| l.starts_with("false")), "{lines:?}");
    p.run(Command::NewTable)?;
    p.run(Command::StopSpeed)?;
    wait_until(
        "the real time",
        || matches!(p.ask(Command::SpeedInfo), Ok(Reply::Speed(info)) if info.state == SpeedState::Off),
    )?;
    code_unchanged(&p.rig, &before)?;
    runs(&p.rig)
}

/// Tries to write one number to each place with Lua. Returns for each whether it was written, or what Lua was told.
fn written(p: &Player, places: &[u64]) -> Result<Vec<Result<(), String>>, Failed> {
    let list: Vec<String> = places.iter().map(|a| format!("0x{a:X}")).collect();
    let lua = format!(
        "for i, a in ipairs({{ {} }}) do\n  local before = readInteger(a)\n  local ok, why = pcall(writeInteger, a, 77)\n\
         \x20 if ok and why and readInteger(a) == 77 then writeInteger(a, before) print(i .. ' written') else print(i .. ' ' .. tostring(why)) \
         end\nend",
        list.join(", ")
    );
    let lines = p.play(&lua, &[])?;
    ensure!(lines.len() == places.len(), "{lines:?}");
    // Each line begins with a number, because Stopar joins lines that are the same.
    Ok(lines.into_iter().map(|line| if line.ends_with(" written") { Ok(()) } else { Err(line) }).collect())
}

/// Where the program has values, and where it has code: its own, that of a library and that of the system.
fn values_and_code(p: &Player, kind: Kind) -> Result<([u64; 5], Vec<u64>), Failed> {
    let [late_value, late_code] = p.rig.late(9);
    let chain = p.addr("chain");
    let pointer = |at: u64| match kind.bits {
        64 => p.rig.mem.read_u64(at),
        _ => p.rig.mem.read_u32(at).map(u64::from),
    };
    let heap = pointer(pointer(chain)? + 0x18)? + 0x2c;
    ensure!(p.rig.mem.read_u32(heap)? == 4242, "the value on the heap is not there");
    let values = [p.addr("health_int"), late_value, heap, p.addr("arena") + 64, p.addr("arena") + 4096 + 64];
    let maps = stopar_target::maps::read(p.rig.pid)?;
    let mut code = vec![p.addr("hook_site"), late_code];
    for module in stopar_target::modules::list(&p.rig.mem, &maps) {
        for section in stopar_target::modules::sections(&p.rig.mem, &module) {
            if section.name == ".text" && ["ntdll.dll", "kernel32.dll"].contains(&&*module.name.to_lowercase()) {
                code.push(module.base + section.offset + 0x10);
            }
        }
    }
    ensure!(code.len() >= 4, "{code:X?}");
    Ok((values, code))
}

fn start_old(args: &[&str], kind: Kind) -> Result<Player, Failed> {
    let p = Player::start(kind, Options { args, old: true, ..Default::default() })?;
    let maps = stopar_target::maps::read(p.rig.pid)?;
    let can_run = |addr: u64| maps.iter().any(|m| m.contains(addr) && m.write && m.exec);
    ensure!(can_run(p.addr("health_int")) && can_run(p.addr("arena")), "the values of this program cannot run");
    Ok(p)
}

/// The code of all modules, by what their files say. The rights say nothing about it in such a program.
fn code_of_modules(p: &Player) -> Result<Vec<(String, Vec<u8>)>, Failed> {
    let maps = stopar_target::maps::read(p.rig.pid)?;
    let modules = stopar_target::modules::list(&p.rig.mem, &maps);
    let read = |m: &stopar_target::Module| {
        let all = stopar_target::modules::sections(&p.rig.mem, m);
        let text = all.iter().find(|s| s.name == ".text")?;
        Some((m.name.clone(), p.rig.mem.read_vec(m.base + text.offset, text.size as usize).ok()?))
    };
    Ok(modules.iter().filter_map(read).collect())
}

/// A program that keeps its values apart from its code: nothing but the rights count.
pub fn writes_values_but_no_code(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options { args: &[], ..Default::default() })?;
    ensure!(!p.question()?.values_run, "the question warns for nothing");
    let (values, code) = values_and_code(&p, kind)?;
    let done = written(&p, &values)?;
    ensure!(done.iter().all(Result::is_ok), "{done:?}");
    for refused in written(&p, &code)? {
        ensure!(refused.as_ref().is_err_and(|e| e.contains("only change that with autoAssemble")), "{refused:?}");
        ensure!(refused.as_ref().is_err_and(|e| e.contains("memory that can run")), "{refused:?}");
    }
    ensure!(site_is_original(&p.rig), "code was written");
    runs(&p.rig)
}

/// All memory of an old 32-bit program can run, so its values are told from code in another way.
pub fn writes_values_of_an_old_game(kind: Kind) -> Outcome {
    let p = start_old(&[], kind)?;
    ensure!(p.question()?.values_run, "the question does not say that values can run");
    let (values, code) = values_and_code(&p, kind)?;
    // Now that all modules are there.
    let before = code_of_modules(&p)?;
    let [_, late, heap, page, next_page] = values;
    let done = written(&p, &values)?;
    ensure!(done.iter().all(Result::is_ok), "{done:?}");
    // Code that the game itself has made writable is still code.
    let [_, late_code] = p.rig.late(13);
    let opened = stopar_target::maps::read(p.rig.pid)?;
    ensure!(opened.iter().any(|m| m.contains(late_code) && m.write && m.exec), "the code cannot be written");
    let told = written(&p, &[late_code])?;
    ensure!(told[0].as_ref().is_err_and(|e| e.contains("late32.dll .text")), "{told:?}");
    // Right at the border of what is for values: the headers, the constants and the end of the module.
    let maps = stopar_target::maps::read(p.rig.pid)?;
    let modules = stopar_target::modules::list(&p.rig.mem, &maps);
    let own = modules.iter().find(|m| (m.base..m.base + m.size).contains(&late)).ok_or("no library")?;
    let sections = stopar_target::modules::sections(&p.rig.mem, own);
    let data = sections.iter().find(|s| s.name == ".data").ok_or("no values")?;
    let borders =
        [own.base + 0x40, own.base + data.offset - 2, own.base + data.offset + data.size - 2, own.base + own.size];
    for (place, refused) in code.iter().chain(&borders).zip(written(&p, &[&code[..], &borders].concat())?) {
        ensure!(refused.as_ref().is_err_and(|e| !e.is_empty()), "{place:X}: {refused:?}");
    }
    let told = written(&p, &[p.addr("hook_site")])?;
    ensure!(
        told[0].as_ref().is_err_and(|e| e.contains(".text") && e.contains("only change that with autoAssemble")),
        "{told:?}"
    );

    // What the user has changed by hand as code. Around it there may be more, also once it is back.
    let all = |addrs: &[u64]| written(&p, addrs);
    p.run(Command::WriteMemory { addr: page, bytes: vec![0x90; 2] })?;
    let by_hand = all(&[page, page + 0x100, next_page, heap])?;
    ensure!(by_hand.iter().map(Result::is_ok).eq([false, false, true, true]), "{by_hand:?}");
    p.run(Command::NewTable)?;
    p.run(Command::Undo)?;
    ensure!(all(&[page, next_page])?.iter().map(Result::is_ok).eq([false, true]), "it may be code");

    // Memory of Stopar and of scripts, and what they have put into the game.
    p.run(Command::SetSpeed { speed: 2. })?;
    let text = format!(
        "[ENABLE]\nalloc(mine,64)\nregistersymbol(mine)\nmine:\n  dd 5\n{heap:X}:\n  dd #4243\n{late:X}:\n  dd #1001\n\
         [DISABLE]\n{heap:X}:\n  dd #4242\n"
    );
    let own = |text: String| -> Result<Key, Failed> {
        match p.ask(Command::AddScript { parent: None, description: "Own".into(), text })? {
            Reply::Added(keys) => Ok(keys[0]),
            other => Err(format!("{other:?}").into()),
        }
    };
    // Each time another table would turn the script off, so this Lua waits for a key.
    let lua = format!(
        "createHotkey(function()\n  for i, a in ipairs({{'mine', 'mine+200', 0x{heap:X}, 0x{late:X}, 0x{next_page:X}}}) do\n\
         \x20   print(i, (pcall(writeInteger, a, 88)))\n  end\n  print('checked')\nend, VK_F1)"
    );
    p.play(&lua, &[])?;
    let key = own(text)?;
    p.run(Command::EnableScript { key })?;
    let mine = match p.ask(Command::Resolve { text: "mine".into() })? {
        Reply::Evaluated(addr, _) => addr,
        other => return Err(format!("{other:?}").into()),
    };
    let press = || -> Result<Vec<bool>, Failed> {
        p.run(Command::ClearLuaOutput)?;
        p.run(Command::PressHotkey { id: p.info()?.keys[0].id })?;
        let lines = p.printed("checked")?;
        Ok(lines.iter().map(|line| line.ends_with("true")).collect())
    };
    let lines = press()?;
    ensure!(lines == [false, false, false, false, true], "{lines:?}");
    p.run(Command::DisableScript { key })?;
    ensure!(p.rig.mem.read_u32(heap)? == 4242, "the value from before is not back");
    // Its numbers are values of the game again. Its memory stays in the game and is not for values, if it is there.
    let after = press()?;
    ensure!(after[2..] == [true, true, true], "{after:?}");
    if stopar_target::maps::read(p.rig.pid)?.iter().any(|m| m.contains(mine) && m.exec) {
        let refused = written(&p, &[mine, mine + 0x200])?;
        ensure!(refused.iter().all(Result::is_err), "{refused:?}");
    }
    p.run(Command::NewTable)?;
    p.run(Command::StopSpeed)?;
    wait_until(
        "the real time",
        || matches!(p.ask(Command::SpeedInfo), Ok(Reply::Speed(info)) if info.state == SpeedState::Off),
    )?;
    let after = code_of_modules(&p)?;
    let other: Vec<_> = before.iter().zip(&after).filter(|(b, a)| b != a).map(|(b, _)| &b.0).collect();
    ensure!(other.is_empty() && before.len() == after.len(), "code of {other:?} is not the original one");
    runs(&p.rig)
}

/// A browser inside of an old game changes nothing. A runtime that has code of the game itself closes everything outside of
/// modules, also when there is a browser as well.
pub fn modules_that_make_code(kind: Kind) -> Outcome {
    let folder = crate::rig::tmp().join(format!("runtimes-{}", kind.name()));
    std::fs::create_dir_all(&folder)?;
    let library = |name: &str| -> Result<String, Failed> {
        let to = folder.join(name);
        std::fs::copy(kind.late()?, &to)?;
        Ok(format!("--also=Z:{}", to.display()))
    };
    let (browser, mono) = (library("libcef.dll")?, library("mono-2.0-bdwgc.dll")?);
    for (args, is_open) in [(vec![&*browser], true), (vec![&*mono], false), (vec![&*browser, &*mono], false)] {
        let p = start_old(&args, kind)?;
        let (values, code) = values_and_code(&p, kind)?;
        let done = written(&p, &values)?;
        let expected = [true, true, is_open, is_open, is_open];
        ensure!(done.iter().map(Result::is_ok).eq(expected), "{args:?}: {done:?}");
        if !is_open {
            ensure!(done[2].as_ref().is_err_and(|e| e.contains("mono-2.0-bdwgc.dll")), "{done:?}");
        }
        ensure!(written(&p, &code)?.iter().all(Result::is_err), "{args:?}: code was written");
        runs(&p.rig)?;
    }
    Ok(())
}

/// What a running script changes in the table gives it nothing that the question did not show, and it cannot keep the
/// user from turning things off.
pub fn keeps_to_the_question(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let quiet = "[ENABLE]\n{$lua}\nprint('A is on')\n{$asm}\n[DISABLE]\n";
    let hp = p.addr("hp");
    let scratch = p.addr("scratch");
    let items = [
        script("A", quiet),
        script("B", "[ENABLE]\n{$lua}\nlocal x = 1\n{$asm}\n[DISABLE]\n"),
        value("HP", hp, "4 Bytes"),
    ];
    let lua = format!(
        "local list = getAddressList()\n\
         list.getMemoryRecordByDescription('B').Script = '[ENABLE]\\n{{$lua}}\\nisKeyPressed(VK_F5) speedhack_setSpeed(2)\\n{{$asm}}\\n[DISABLE]\\n'\n\
         list.getMemoryRecordByDescription('HP').OnDeactivate = function() return false end\n\
         createHotkey(function()\n\
           print(pcall(getAddress, ('x[{scratch:X}]'):sub(2)))\n\
           print(list.getMemoryRecordByDescription('HP')['Val' .. 'ue'])\n\
           print('tried')\n\
         end, VK_F1)\n\
         createHotkey(function() print('busy') while true do end end, VK_F2)"
    );
    p.open(&lua, &items)?;
    let shown = p.question()?.uses;
    for ability in [Ability::Speed, Ability::KeyState, Ability::Read] {
        ensure!(!shown.may(ability), "{ability:?} is in the question");
    }
    p.allow()?;
    wait_until("the end of the script", || p.info().is_ok_and(|i| i.keys.len() == 2))?;
    // The entry is one that the user has seen. The other one, which Lua has rewritten, must not count with it.
    let key = p.key("A")?;
    p.run(Command::EnableScript { key })?;
    p.printed("A is on")?;
    ensure!(p.info()?.seen_keys.is_empty(), "Lua got what the user has not seen: {:?}", p.info()?.seen_keys);
    let refused = p.ask(Command::EnableScript { key: p.key("B")? });
    ensure!(
        matches!(refused, Err(Error::LuaNotAllowed)),
        "a text from Lua was taken for one the user has seen: {refused:?}"
    );
    p.run(Command::ClearLuaOutput)?;
    let ids: Vec<u32> = p.info()?.keys.iter().map(|k| k.id).collect();
    p.run(Command::PressHotkey { id: ids[0] })?;
    let lines = p.printed("tried")?;
    ensure!(lines[0].starts_with("false") && lines[0].contains("did not say that they read memory"), "{lines:?}");
    ensure!(lines[1] == "??", "{lines:?}");

    // There is a limit to what it can wait for, and it cannot wait for what does not exist.
    let other = Worker::start(lua_config(&format!("{}-many", p.rig.id)));
    let file = tmp().join(&p.rig.id).join("many.CT");
    let many: Vec<Item> = (0..1001).map(|_| value("x", scratch, "4 Bytes")).collect();
    let wait = "local list = getAddressList() local one = list[1000] local ok, why\n\
                for i = 0, 1000 do ok, why = pcall(function() list[i].OnActivate = print end) if not ok then print(i, why) break end end\n\
                one.destroy() print(pcall(function() one.OnActivate = print end)) print('done')";
    fs::write(&file, table(wait, &many))?;
    let q = Player { worker: other, rig: p.rig, file };
    q.run(Command::OpenTable { path: q.file.clone() })?;
    q.allow()?;
    let lines = q.printed("done")?;
    ensure!(lines[0].starts_with("1000\t") && lines[0].contains("cannot wait for more"), "{lines:?}");
    ensure!(lines[1].contains("no longer exists"), "{lines:?}");
    let p = Player { worker: p.worker, rig: q.rig, file: p.file };

    // The script does not want it, and later it does not even answer.
    let hp = p.key("HP")?;
    for busy in [false, true] {
        p.run(Command::Freeze { key: hp, on: true })?;
        ensure!(p.live("HP")?.1, "it is not frozen");
        if busy {
            p.run(Command::PressHotkey { id: ids[1] })?;
            p.printed("busy")?;
        }
        let begin = Instant::now();
        p.run(Command::Freeze { key: hp, on: false })?;
        ensure!(!p.live("HP")?.1 && begin.elapsed() < Duration::from_secs(4), "it is still frozen");
        if busy {
            let key = p.key("A")?;
            p.run(Command::DisableScript { key })?;
            ensure!(p.live("A")?.0 == Live::Nothing, "it is still on");
        }
    }
    runs(&p.rig)
}

/// A search that takes minutes keeps neither the user from turning something off nor Lua from being stopped.
pub fn searches_do_not_hold_the_user(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options { args: &["--hot", "--fill=64"], ..Default::default() })?;
    let scratch = p.addr("scratch");
    // Almost fits wherever there are zeros, and each place costs thousands of comparisons.
    let pattern = format!("{}?1", "0? ".repeat(4000));
    let aob = format!("[ENABLE]\naobscan(never,{pattern})\n[DISABLE]\n");
    let items = [value("Held", scratch, "4 Bytes"), value("Slow", scratch, "4 Bytes")];
    let lua = format!(
        "local list = getAddressList() local pattern = string.rep('0? ', 4000) .. '?1'\n\
         list.getMemoryRecordByDescription('Held').OnDeactivate = function() return true end\n\
         list.getMemoryRecordByDescription('Slow').OnDeactivate = function() print('slow') AOBScan(pattern) return true end\n\
         createHotkey(function() print('scan') AOBScan(pattern) print('found') end, VK_F1)\n\
         createHotkey(function() print('assemble') autoAssemble([[{aob}]]) print('found') end, VK_F2)"
    );
    // In a search by itself, in one for a script, and in the script that is asked about this very entry.
    for (key, line, name) in [(Some(0), "scan", "Held"), (Some(1), "assemble", "Held"), (None, "", "Slow")] {
        p.play(&lua, &items)?;
        let entry = p.key(name)?;
        p.run(Command::Freeze { key: entry, on: true })?;
        ensure!(p.live(name)?.1, "it is not frozen");
        if let Some(key) = key {
            let id = p.info()?.keys[key].id;
            p.run(Command::PressHotkey { id })?;
            p.printed(line)?;
            sleep(Duration::from_millis(200));
        }
        let begin = Instant::now();
        p.run(Command::Freeze { key: entry, on: false })?;
        ensure!(begin.elapsed() < Duration::from_secs(5), "{line} {name}: it took {:?}", begin.elapsed());
        ensure!(!p.live(name)?.1, "it is still frozen");
        ensure!(!p.info()?.lines.iter().any(|l| l.text == "found"), "the search was too short to test anything");
        let begin = Instant::now();
        p.run(Command::StopLua)?;
        ensure!(begin.elapsed() < Duration::from_secs(1), "Stop took {:?}", begin.elapsed());
    }
    runs(&p.rig)
}

/// Names from scripts that Lua turns on follow the same rules as those it registers itself.
pub fn leaves_names_alone(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let flag = |name: &str| {
        format!(
            "[ENABLE]\nalloc({name},16)\nregistersymbol({name})\n{name}:\n  dd 5\n[DISABLE]\nunregistersymbol({name})\ndealloc({name})\n"
        )
    };
    let items = [script("User", flag("flags")), script("Lua", flag("other")), script("Clash", flag("flags"))];
    let lua = "createHotkey(function()\n\
                 print(autoAssemble('alloc(flags,16)\\nregistersymbol(flags)'))\n\
                 print(autoAssemble('alloc(face,16)\\nregistersymbol(face)'))\n\
                 print(autoAssemble('globalalloc(beef,16)'))\n\
                 print(autoAssemble('globalalloc(flags,16)'))\n\
                 local list = getAddressList()\n\
                 for _, name in ipairs { 'Lua', 'Clash' } do\n\
                   local one = list.getMemoryRecordByDescription(name) one.Active = true print(name, one.Active)\n\
                 end\n\
                 print(autoAssemble('globalalloc(mine,16)\\nregistersymbol(mine)'), getAddressSafe('mine') ~= nil)\n\
                 print('tried')\n\
               end, VK_F1)";
    p.play(lua, &items)?;
    let key = p.key("User")?;
    let text = flag("flags");
    p.run(Command::AllowScript { key, text, remember: false })?;
    p.run(Command::EnableScript { key })?;
    let resolve = |text: &str| match p.ask(Command::Resolve { text: text.into() }) {
        Ok(Reply::Evaluated(addr, _)) => Ok(addr),
        other => Err(Failed::from(format!("{text}: {other:?}"))),
    };
    let before = resolve("flags")?;
    p.run(Command::ClearLuaOutput)?;
    let id = p.info()?.keys[0].id;
    p.run(Command::PressHotkey { id })?;
    wait_until("the end of the script", || p.info().is_ok_and(|i| i.lines.iter().any(|l| l.text == "tried")))?;
    let info = p.info()?;
    let lines: Vec<&str> = info.lines.iter().filter(|l| l.kind == LineKind::Print).map(|l| l.text.as_str()).collect();
    ensure!(lines[..4].iter().all(|l| l.starts_with("false")), "{lines:?}");
    ensure!(lines[4..6] == ["Lua\ttrue", "Clash\tfalse"] && lines[6].starts_with("true"), "{lines:?}");
    ensure!(
        resolve("flags")? == before && resolve("face")? == 0xface && resolve("beef")? == 0xbeef,
        "a name leads elsewhere"
    );
    p.run(Command::StopLua)?;
    runs(&p.rig)
}

/// A keyboard for tests. It notes what it was asked about.
#[derive(Default)]
struct Keys {
    down: Mutex<HashSet<u8>>,
    asked: Mutex<Vec<u8>>,
    free: AtomicBool,
}

impl Keyboard for Keys {
    fn is_down(&self, key: u8) -> Option<bool> {
        self.asked.lock().unwrap().push(key);
        // A key this keyboard does not have.
        (key != 0x87).then(|| self.down.lock().unwrap().contains(&key))
    }

    fn is_free_in_stopar(&self) -> bool {
        self.free.load(Ordering::Relaxed)
    }
}

/// The script's own menu, keys that are held down, and web pages, each with what is refused.
pub fn has_a_menu_keys_and_links(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let keys = Arc::new(Keys::default());
    // Instead of the browser of whoever runs the tests.
    let (opener, opened) = (tmp().join(&p.rig.id).join("opener"), tmp().join(&p.rig.id).join("opened"));
    fs::write(&opener, format!("#!/bin/sh\nprintf '%s|%s\\n' \"$#\" \"$*\" >> '{}'\n", opened.display()))?;
    fs::set_permissions(&opener, fs::Permissions::from_mode(0o700))?;
    let config =
        |id: &str| Config { keyboard: SharedKeyboard(Some(keys.clone())), opener: opener.clone(), ..lua_config(id) };
    let id = format!("{}-keys", p.rig.id);
    let Player { rig, worker, file } = p;
    drop(worker);
    let p = Player { worker: Worker::start(config(&id)), rig, file };
    p.run(Command::Attach { pid: p.rig.pid })?;

    // An item of the menu changes a value in the game.
    let health = p.addr("health_int");
    let lua = format!(
        "local menu = getMainForm().Menu.Items\n\
         local top = createMenuItem(menu) top.Caption = 'Cheats' menu.add(top)\n\
         local item = createMenuItem(top) item.Caption = 'Full health' top.add(item)\n\
         item.OnClick = function() writeInteger(0x{health:X}, 555) item.Checked = true print('healed') end\n\
         local off = createMenuItem(top) off.Caption = 'Off' off.Enabled = false off.OnClick = function() print('bad') end\n\
         top.add(off)"
    );
    p.play(&lua, &[])?;
    let menu = p.info()?.menu;
    let short: Vec<_> = menu.iter().map(|i| (i.depth, i.caption.as_str(), i.enabled, i.checked)).collect();
    ensure!(
        short == [(0, "Cheats", true, false), (1, "Full health", true, false), (1, "Off", false, false)],
        "{menu:?}"
    );
    for item in [&menu[2], &menu[1]] {
        p.run(Command::ChooseLuaItem { id: item.id })?;
    }
    let lines = p.printed("healed")?;
    ensure!(!lines.iter().any(|l| l == "bad") && p.rig.mem.read_u32(health)? == 555, "{lines:?}");
    ensure!(p.info()?.menu[1].checked, "{:?}", p.info()?.menu);
    p.run(Command::StopLua)?;
    ensure!(p.info()?.menu.is_empty(), "the menu is still there");

    // Keys: only those from the question, and letters only where they are not part of writing.
    let press = |all: &[u8]| *keys.down.lock().unwrap() = all.iter().copied().collect();
    let asked = || std::mem::take(&mut *keys.asked.lock().unwrap());
    let lua = "createHotkey(function() print(isKeyPressed(VK_F1), isKeyPressed(VK_W), isKeyPressed(VK_SHIFT)) end, VK_F2)\n\
               createHotkey(function() local k = 0x5A print(pcall(isKeyPressed, k)) end, VK_F3)\n\
               createHotkey(function() print(pcall(isKeyPressed, VK_F24)) end, VK_F4)";
    p.play(lua, &[])?;
    let uses = p.question()?.uses;
    ensure!(uses.other_keys && uses.keys.contains(&0x57) && !uses.keys.contains(&0x5a), "{uses:?}");
    let ids: Vec<u32> = p.info()?.keys.iter().map(|k| k.id).collect();
    let answer = |hotkey: usize| -> Result<String, Failed> {
        p.run(Command::ClearLuaOutput)?;
        p.run(Command::PressHotkey { id: ids[hotkey] })?;
        wait_until("the answer", || p.info().is_ok_and(|i| !i.lines.is_empty()))?;
        Ok(p.info()?.lines[0].text.clone())
    };
    press(&[0x70, 0x57, 0x10, 0x5a]);
    asked();
    ensure!(answer(0)? == "true\tfalse\tfalse", "{:?}", p.info()?.lines);
    let looked = asked();
    ensure!(!looked.contains(&0x57) && !looked.contains(&0x10), "it looked at a key of writing: {looked:?}");
    press(&[0x70, 0x57, 0x11]);
    ensure!(answer(0)? == "true\ttrue\tfalse", "with Ctrl: {:?}", p.info()?.lines);
    press(&[0x57, 0xa5]);
    ensure!(answer(0)? == "false\tfalse\tfalse", "the right Alt writes letters: {:?}", p.info()?.lines);
    keys.free.store(true, Ordering::Relaxed);
    press(&[0x57, 0x10]);
    ensure!(answer(0)? == "false\ttrue\ttrue", "in Stopar: {:?}", p.info()?.lines);
    asked();
    ensure!(answer(1)?.contains("did not show the key Z"), "{:?}", p.info()?.lines);
    ensure!(asked().is_empty() && p.info()?.other_keys == [0x5a], "{:?}", p.info()?.other_keys);
    ensure!(answer(2)?.contains("cannot be seen here"), "{:?}", p.info()?.lines);
    // The next question shows the key, also when the table was allowed for good before.
    let mark = p.question()?.mark;
    ensure!(p.question()?.uses.keys.contains(&0x5a), "the question does not show it");
    p.run(Command::RunLua { mark, seen: Box::new(p.question()?.uses), remember: true })?;
    p.printed("done")?;
    ensure!(p.question()?.remembered, "it was allowed with this key");
    press(&[0x5a]);
    let id = p.info()?.keys[1].id;
    p.run(Command::PressHotkey { id })?;
    p.printed("true\ttrue")?;

    // Pages: one at a time, opened by Stopar only after the user agrees, and never after a refusal.
    let page = "https://example.org/a?b=c&d=$(x)#e";
    let lua = format!(
        "createHotkey(function() shellExecute('{page}') shellExecute('https://example.org/second') print('asked') end, VK_F2)\n\
         createHotkey(function()\n\
           for _, bad in ipairs {{ 'notepad.exe', 'file:///etc/passwd', 'https://a.example@b.example/' }} do\n\
             print(pcall(shellExecute, bad))\n\
           end\n\
         end, VK_F3)"
    );
    let lua = lua.replace("$(x)", "x");
    let page = page.replace("$(x)", "x");
    p.play(&lua, &[])?;
    let ids: Vec<u32> = p.info()?.keys.iter().map(|k| k.id).collect();
    let ask_for = |hotkey: usize| -> Outcome {
        p.run(Command::ClearLuaOutput)?;
        p.run(Command::PressHotkey { id: ids[hotkey] })
    };
    ask_for(1)?;
    wait_until("three refusals", || p.info().is_ok_and(|i| i.lines.len() == 3))?;
    ensure!(
        p.info()?.lines.iter().all(|l| l.text.starts_with("false")) && p.info()?.link.is_none(),
        "{:?}",
        p.info()?.lines
    );
    ask_for(0)?;
    p.printed("asked")?;
    let link = p.info()?.link.ok_or("no question about the page")?;
    ensure!(link.address == page, "{link:?}");
    ensure!(!opened.exists(), "it was opened without asking");
    // An answer to another question does nothing.
    p.run(Command::AnswerLuaLink { id: link.id + 1, open: true })?;
    ensure!(p.info()?.link.is_some() && !opened.exists(), "a wrong answer was taken");
    p.run(Command::AnswerLuaLink { id: link.id, open: true })?;
    wait_until("the page", || opened.exists())?;
    ask_for(0)?;
    p.printed("asked")?;
    let link = p.info()?.link.ok_or("it may ask again after a yes")?;
    p.run(Command::AnswerLuaLink { id: link.id, open: false })?;
    ask_for(0)?;
    p.printed("asked")?;
    ensure!(p.info()?.link.is_none(), "it asked again after a refusal");
    sleep(Duration::from_millis(100));
    let opened = fs::read_to_string(&opened)?;
    ensure!(opened == format!("1|{page}\n"), "{opened:?}");
    p.run(Command::StopLua)?;
    // The same script again: its question is another one, so what was meant for the first one does nothing.
    p.play(&lua, &[])?;
    let id = p.info()?.keys[0].id;
    p.run(Command::PressHotkey { id })?;
    p.printed("asked")?;
    let again = p.info()?.link.ok_or("another run may ask")?;
    ensure!(again.id != link.id, "the number was used before");
    p.run(Command::AnswerLuaLink { id: link.id, open: true })?;
    ensure!(p.info()?.link.as_ref() == Some(&again), "an old answer was taken");
    p.run(Command::StopLua)?;
    // Nobody but the user answers.
    for command in [Command::AnswerLuaLink { id: 1, open: true }, Command::ChooseLuaItem { id: 1 }] {
        ensure!(command.effect() == stopar_app::Effect::Inject, "{command:?}");
    }
    // Without a keyboard to look at, the script learns why.
    let other = Worker::start(Config { keyboard: SharedKeyboard::default(), ..config(&format!("{id}-none")) });
    let p = Player { worker: other, rig: p.rig, file: p.file };
    p.open("isKeyPressed(VK_F1)", &[])?;
    p.allow()?;
    p.fails_with("that needs X11 or XWayland")?;
    runs(&p.rig)
}

pub fn changes_the_speed(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let before = code(&p.rig)?;
    p.play("speedhack_setSpeed(2) print(speedhack_getSpeed())", &[])?;
    let speed = |p: &Player| match p.ask(Command::SpeedInfo) {
        Ok(Reply::Speed(info)) => Ok(info),
        other => Err(Failed::from(format!("{other:?}"))),
    };
    let info = speed(&p)?;
    ensure!(info.state == SpeedState::On && info.speed == 2., "{info:?}");
    sleep(Duration::from_millis(300));
    p.run(Command::StopLua)?;
    ensure!(speed(&p)?.state != SpeedState::On, "the speed stays without the script");
    let off = || speed(&p).is_ok_and(|s| s.state == SpeedState::Off);
    wait_until("the real time", off)?;
    code_unchanged(&p.rig, &before)?;
    runs(&p.rig)
}

pub fn asks_first(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let hp = p.addr("hp");
    let site = p.addr("hook_site");
    let writes = format!("writeInteger(0x{hp:X}, 5) print('done')");
    let items = [script("With Lua", "[ENABLE]\n{$lua}\nprint('x')\n{$asm}\n[DISABLE]\n")];
    p.open(&writes, &items)?;
    // Nothing runs on its own, and an entry with Lua does not either.
    sleep(Duration::from_millis(100));
    ensure!(p.info()?.state == LuaState::Off && p.info()?.lines.is_empty(), "it ran without asking");
    let key = p.key("With Lua")?;
    ensure!(matches!(p.ask(Command::EnableScript { key }), Err(Error::LuaNotAllowed)), "no question");
    let question = p.question()?;
    ensure!(!question.remembered && question.scripts.len() == 2, "{question:?}");
    ensure!(question.uses.may(Ability::Write) && question.uses.may(Ability::Code), "{:?}", question.uses);
    // Another table than the one that was shown.
    p.run(Command::RenameEntry { key, description: "Changed".into() })?;
    let (mark, seen) = (question.mark.clone(), Box::new(question.uses.clone()));
    let stale = p.ask(Command::RunLua { mark: mark.clone(), seen: seen.clone(), remember: true });
    ensure!(matches!(stale, Err(Error::ScriptChanged)), "{stale:?}");
    p.run(Command::UndoLast)?;

    // Only for now: a new Stopar asks again. For good: it does not, until the file changes.
    for remember in [false, true] {
        p.run(Command::RunLua { mark: mark.clone(), seen: seen.clone(), remember })?;
        p.printed("done")?;
        let other = Worker::start(lua_config(&p.rig.id));
        ask(&other, Command::OpenTable { path: p.file.clone() })?;
        let Reply::Question(again) = ask(&other, Command::LuaQuestion)? else { return Err("no question".into()) };
        ensure!(again.remembered == remember, "remembered {} after {remember}", again.remembered);
        ensure!(matches!(ask(&other, Command::LuaInfo)?, Reply::Lua(i) if i.state == LuaState::Off), "it runs");
    }
    p.open(&format!("{writes} "), &items)?;
    ensure!(!p.question()?.remembered, "a changed table did not ask");
    ensure!(p.info()?.lines.is_empty(), "the output of another table is still there");

    // What the question did not show is refused, whatever the script does to hide it.
    p.play(
        &format!(
            "local t = createTimer() for name, value in pairs({{ t = t }}) do end\n\
             local r = getAddressList()[0] print(pcall(function() r['Act' .. 'ive'] = true end))\n\
             print(pcall(writeInteger, 0x{site:X}, 0))"
        ),
        &items,
    )?;
    let lines = p.info()?.lines;
    ensure!(lines[0].text.contains("did not say") && lines[0].text.starts_with("false"), "{lines:?}");
    ensure!(lines[1].text.contains("only change that with autoAssemble"), "{lines:?}");
    ensure!(site_is_original(&p.rig), "code was changed");
    // Another program than the one the user chose, and one that does not exist.
    p.play("print(pcall(openProcess, 1)) openProcess(process) openProcess(getOpenedProcessID())", &[])?;
    let lines = p.info()?.lines;
    ensure!(lines[0].text.contains("only you can open another game"), "{lines:?}");
    match p.ask(Command::Status)? {
        Reply::Status(Some(Status { process, .. })) => ensure!(process.pid == p.rig.pid, "another process is open"),
        other => return Err(format!("{other:?}").into()),
    }
    // A question of the script waits for the user and nothing else does.
    p.open("print('answer', messageDialog('Really?', mtConfirmation, mbYes, mbNo) == mrNo)", &[])?;
    p.allow()?;
    wait_until("the message", || p.info().is_ok_and(|i| !i.messages.is_empty()))?;
    let message = p.info()?.messages.remove(0);
    ensure!(message.text == "Really?" && message.buttons == [0, 1] && message.open.is_none(), "{message:?}");
    p.run(Command::AnswerLua { id: message.id, button: Some(1) })?;
    p.printed("answer\ttrue")?;
    ensure!(p.info()?.messages.is_empty(), "the message is still there");

    // Without a game, a script can ask for one, but only the user opens it. Native programs are not listed as games.
    if kind.platform != Platform::Native {
        let other = Worker::start(lua_config(&format!("{}-other", p.rig.id)));
        fs::write(
            &p.file,
            table(&format!("print(pcall(openProcess, {})) print(getOpenedProcessID())", p.rig.pid), &[]),
        )?;
        let info = || match ask(&other, Command::LuaInfo) {
            Ok(Reply::Lua(info)) => info,
            _ => LuaInfo::default(),
        };
        for open in [false, true] {
            ask(&other, Command::OpenTable { path: p.file.clone() })?;
            let Reply::Question(question) = ask(&other, Command::LuaQuestion)? else {
                return Err("no question".into());
            };
            ask(&other, Command::RunLua { mark: question.mark, seen: Box::new(question.uses), remember: false })?;
            wait_until("the question of the script", || !info().messages.is_empty())?;
            let message = info().messages.remove(0);
            ensure!(message.open == Some(p.rig.pid), "{message:?}");
            ensure!(matches!(ask(&other, Command::Status)?, Reply::Status(None)), "it opened the game itself");
            ask(&other, Command::AnswerLua { id: message.id, button: Some(u8::from(!open)) })?;
            if open {
                ask(&other, Command::Attach { pid: p.rig.pid })?;
            }
            wait_until("the end of the script", || info().lines.len() == 2)?;
            let lines = info().lines;
            let expected = if open { ("true", p.rig.pid.to_string()) } else { ("false", "0".into()) };
            ensure!(lines[0].text.starts_with(expected.0) && lines[1].text == expected.1, "{lines:?}");
        }
    }
    runs(&p.rig)
}

/// The window stays quick whatever a script does, and Stop works at once.
pub fn can_be_stopped(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let before = code(&p.rig)?;
    let hp = p.addr("hp");
    // The scripts say in memory of the game how far they are. A line of their output can be gone before anybody reads it,
    // when a thousand others follow at once.
    let flag = p.addr("scratch") + 4;
    let begin = |end: &str| format!("writeInteger(0x{flag:X}, 77)\n{end}");
    let has_begun = || -> Outcome {
        wait_until("the endless part", || p.rig.mem.read_u32(flag).is_ok_and(|now| now == 77))
            .map_err(|_| format!("the script did not get there: {:?}", p.info().map(|i| i.lines)))?;
        let lines = p.info()?.lines;
        ensure!(lines.iter().all(|l| l.kind != LineKind::Error), "{lines:?}");
        Ok(())
    };
    let setup = format!(
        "getAddressList()[0].Active = true autoAssemble('{:X}+2:\\ndb 90 90')\n\
         hotkey = createHotkey(function() print('key') end, VK_F1)\n\
         t = createTimer() t.OnTimer = function() end\n",
        p.addr("hook_site")
    );
    let stuck = [
        "while true do end".to_owned(),
        "while true do pcall(function() while true do end end) end".into(),
        "string.find(string.rep('a', 1e6), '.-.-.-.-b')".into(),
        format!("while true do writeInteger(0x{:X}, 1) end", p.addr("scratch")),
        "while true do print(math.random()) end".into(),
        "while true do AOBScan('12 34 56 78 9A') end".into(),
        "while true do getAddressList()[0].Description = 'x' .. math.random() end".into(),
        "sleep(100000000)".into(),
        "showMessage('Hello')".into(),
    ];
    let items = [value("HP", hp, "4 Bytes")];
    for (round, end) in stuck.iter().enumerate() {
        p.rig.mem.write(flag, &[0; 4])?;
        p.open(&format!("{setup}{}", begin(end)), &items)?;
        p.allow()?;
        has_begun()?;
        sleep(Duration::from_millis(50));
        ensure!(p.info()?.keys.len() == 1, "no hotkey");
        let mut slowest = Duration::ZERO;
        for _ in 0..20 {
            let start = Instant::now();
            p.run(Command::TableInfo)?;
            slowest = slowest.max(start.elapsed());
            sleep(Duration::from_millis(2));
        }
        ensure!(slowest < Duration::from_millis(400), "{end}: the window would wait {slowest:?}");
        let start = Instant::now();
        // Stop, another table, and the end of Stopar do the same.
        match round % 2 {
            0 => p.run(Command::StopLua)?,
            _ => p.run(Command::NewTable)?,
        }
        ensure!(start.elapsed() < Duration::from_secs(3), "{end}: stopping took {:?}", start.elapsed());
        let info = p.info()?;
        ensure!(info.state == LuaState::Off && info.keys.is_empty() && info.messages.is_empty(), "{info:?}");
        code_unchanged(&p.rig, &before)?;
        hp_falls(&p.rig)?;
    }
    // Nothing of it is left behind.
    p.rig.mem.write(flag, &[0; 4])?;
    p.open(&format!("{setup}{}", begin("while true do end")), &items)?;
    p.allow()?;
    has_begun()?;
    let Player { rig, worker, .. } = p;
    drop(worker);
    wait_until("the original code", || site_is_original(&rig))?;
    code_unchanged(&rig, &before)?;
    hp_falls(&rig)?;
    runs(&rig)
}

/// What the processes that are killed below run.
fn killed_table(hp: u64, site: u64) -> String {
    let lua = format!(
        "getAddressList()[0].Active = true autoAssemble('{site:X}+2:\\ndb 90 90')\n\
         t = createTimer() t.Interval = 10 t.OnTimer = function() writeInteger(0x{hp:X}, 700000) end\n\
         speedhack_setSpeed(2) print('ready')"
    );
    table(&lua, &[value("HP", hp, "4 Bytes")])
}

pub fn killed_leaves_nothing(kind: Kind) -> Outcome {
    let p = Player::start(kind, Options::default())?;
    let before = code(&p.rig)?;
    let (hp, site) = (p.addr("hp"), p.addr("hook_site"));
    // The process with Lua.
    fs::write(&p.file, killed_table(hp, site))?;
    p.run(Command::OpenTable { path: p.file.clone() })?;
    p.allow()?;
    p.printed("ready")?;
    kill(p.info()?.pid.ok_or("no process with Lua")?, libc::SIGKILL);
    wait_until("the end of Lua", || p.info().is_ok_and(|i| i.state == LuaState::Off))?;
    p.fails_with("Lua was ended")?;
    ensure!(site_is_original(&p.rig), "the code is not back");
    hp_falls(&p.rig)?;
    p.run(Command::NewTable)?;
    wait_until(
        "the real time",
        || matches!(p.ask(Command::SpeedInfo), Ok(Reply::Speed(info)) if info.state == SpeedState::Off),
    )?;
    code_unchanged(&p.rig, &before)?;

    // Stopar itself.
    let id = format!("lua-{}", p.rig.id);
    fs::create_dir_all(tmp().join(&id))?;
    let Player { rig, worker, file } = p;
    drop(worker);
    let args = ["lua", &rig.pid.to_string(), &id, &file.display().to_string()].map(str::to_owned);
    let (mut child, mut lines) = spawn_role(&args.each_ref().map(String::as_str), &rig.id);
    let ready = next_line(&mut lines)?;
    ensure!(ready == "ready", "{ready}");
    ensure!(!site_is_original(&rig), "the script did nothing");
    let left = process::tree(&process::list(), child.id() as i32);
    let lua = left.iter().find(|p| p.name == "stopar-lua").ok_or("no process with Lua")?.pid;
    child.kill()?;
    child.wait()?;
    wait_until("the end of Lua", || !Path::new(&format!("/proc/{lua}/exe")).exists() || zombie(lua))?;
    wait_until("the original code", || site_is_original(&rig))?;
    // The speed goes back to the real one by itself within three seconds.
    sleep(Duration::from_millis(3500));
    hp_falls(&rig)?;
    runs(&rig)
}

fn zombie(pid: i32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| s.contains(") Z "))
}

/// The process that gets killed.
pub fn role(args: &[String]) {
    let worker = Worker::start(lua_config(&args[1]));
    ask(&worker, Command::Attach { pid: args[0].parse().unwrap() }).unwrap();
    ask(&worker, Command::OpenTable { path: args[2].clone().into() }).unwrap();
    let Reply::Question(question) = ask(&worker, Command::LuaQuestion).unwrap() else { panic!() };
    ask(&worker, Command::RunLua { mark: question.mark, seen: Box::new(question.uses), remember: false }).unwrap();
    loop {
        if let Ok(Reply::Lua(info)) = ask(&worker, Command::LuaInfo) {
            assert!(info.lines.iter().all(|l| l.kind != LineKind::Error), "{:?}", info.lines);
            if info.lines.iter().any(|l| l.text == "ready") {
                break;
            }
        }
        sleep(Duration::from_millis(5));
    }
    println!("ready");
    loop {
        sleep(Duration::from_secs(1));
    }
}
