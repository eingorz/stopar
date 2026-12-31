//! Lua in its real process, with a small imitation of Stopar on the other end.

use libtest_mimic::{Arguments, Trial};
use seccompiler::{BpfProgram, SeccompAction, SeccompFilter};
use std::{
    collections::HashMap,
    io::Write,
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use stopar_lua::{
    client::{Error, Process},
    protocol::*,
};

const LUA: &str = env!("CARGO_BIN_EXE_stopar-lua");

struct Host {
    lua: Process,
    printed: Vec<String>,
    problems: Vec<Failure>,
    calls: Vec<Call>,
    memory: HashMap<u64, u8>,
    next: u32,
}

type Outcome = Result<Value, String>;

fn table(text: &str) -> Activation {
    Activation::Chunk { name: "Table script".into(), line: 1, text: text.into(), check: None, entry: None }
}

impl Host {
    fn start() -> Self {
        let mut lua = Process::start(Path::new(LUA)).expect("Lua starts");
        let opened = Some(Opened { pid: 77, name: "game.exe".into(), wide: true });
        lua.send(&ToLua::Start { forms: vec!["UDF1".into()], opened }).unwrap();
        let memory = HashMap::new();
        Self { lua, printed: Vec::new(), problems: Vec::new(), calls: Vec::new(), memory, next: 0 }
    }

    fn answer(&mut self, seq: u32, call: &Call) -> Result<Reply, Failure> {
        let address = |at: &At| match at {
            At::Number(n) => Some(*n),
            At::Text(text) => u64::from_str_radix(text.trim_start_matches("game.exe+"), 16).ok(),
        };
        Ok(match call {
            Call::Read { at, extent } => {
                let Some(start) = address(at) else { return Ok(Reply::Failed("nowhere is not loaded".into())) };
                let byte = |i: u32| self.memory.get(&(start + u64::from(i))).copied();
                let bytes: Vec<u8> = match extent {
                    Extent::Exact(len) => match (0..*len).map(byte).collect() {
                        Some(bytes) => bytes,
                        None => return Ok(Reply::Nothing),
                    },
                    Extent::Text { most, wide: false } => (0..*most).map_while(byte).take_while(|b| *b != 0).collect(),
                    Extent::Text { most, wide: true } => {
                        let all: Vec<u8> = (0..*most).map_while(byte).collect();
                        all.chunks(2).take_while(|c| *c != [0, 0]).flatten().copied().collect()
                    }
                };
                Reply::Bytes(Bytes(bytes))
            }
            Call::Write { at, bytes } => {
                let Some(start) = address(at) else { return Ok(Reply::Failed("nowhere is not loaded".into())) };
                self.memory.extend(bytes.0.iter().zip(start..).map(|(b, a)| (a, *b)));
                Reply::Bool(true)
            }
            Call::Resolve { text } => {
                address(&At::Text(text.clone())).map_or(Reply::Failed(format!("{text} is not loaded")), Reply::Number)
            }
            Call::Assemble { text } if text == "refuse" => Reply::Failed("line 1: no".into()),
            Call::Assemble { text } if text == "nested" => {
                let run = Activation::Chunk {
                    name: "Block".into(),
                    line: 3,
                    text: "return shared .. tostring(syntaxcheck)".into(),
                    check: Some(true),
                    entry: None,
                };
                let result = self.run_within(Some(seq), run);
                Reply::Failed(format!("{result:?}"))
            }
            Call::Assemble { text } if text == "deeper" => {
                let result = self.run_within(Some(seq), table("local ok, why = autoAssemble('deeper') return why"));
                Reply::Failed(match result {
                    Ok(Value::Text(text)) => text.text(),
                    other => format!("{other:?}"),
                })
            }
            Call::Assemble { .. } => Reply::Number(5),
            Call::Scan { .. } => Reply::Numbers(vec![0x401000, 0x402000]),
            Call::Message { .. } => Reply::Number(0),
            Call::KeyState { key } => Reply::Bool(*key == 112),
            Call::Games => Reply::Programs(vec![(77, "game.exe".into())]),
            Call::SetSpeed { .. } => return Err(Failure::new("the user has not allowed that")),
            Call::EntryById { id } => Reply::Number(*id as u64),
            Call::Entry { entry } => Reply::Entry(Box::new(EntryInfo {
                id: (*entry).into(),
                index: 0,
                description: format!("Entry {entry}"),
                address: "game.exe+10".into(),
                offsets: vec!["10".into(), "-8".into()],
                current: Some(0x1234),
                kind: Type { number: 4, len: 0, start: 0 },
                value: Some("87.5".into()),
                active: false,
                parent: None,
                children: 0,
                hex: false,
                signed: false,
            })),
            _ => Reply::Nothing,
        })
    }

    fn run_within(&mut self, within: Option<u32>, what: Activation) -> Outcome {
        self.next += 1;
        let id = self.next;
        self.lua.send(&ToLua::Run { id, within, what }).map_err(|e| e.to_string())?;
        loop {
            if let Some(result) = self.step(id)? {
                return result;
            }
        }
    }

    /// Handles one message; the result when it is that of `id`.
    fn step(&mut self, id: u32) -> Result<Option<Outcome>, String> {
        match self.lua.receive().map_err(|e| format!("ended: {e}"))? {
            FromLua::Call { seq, call } => {
                let result = self.answer(seq, &call);
                self.calls.push(call);
                self.lua.send(&ToLua::Reply { seq, result }).map_err(|e| e.to_string())?;
            }
            FromLua::Print { text } => self.printed.push(text.text()),
            FromLua::Problem(failure) => self.problems.push(failure),
            FromLua::Finished { id: done, result } if done == id => {
                return Ok(Some(result.map_err(|e| e.to_string())));
            }
            other => panic!("{other:?}"),
        }
        Ok(None)
    }

    fn run(&mut self, text: &str) -> Outcome {
        self.run_within(None, table(text))
    }

    /// Runs a text and returns what it printed.
    fn prints(&mut self, text: &str) -> String {
        self.printed.clear();
        self.run(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        self.printed.join("\n")
    }

    fn error(&mut self, text: &str) -> String {
        self.run(text).expect_err(text)
    }
}

fn numbers_and_texts_as_in_cheat_engine() {
    let mut host = Host::start();
    let checks = [
        ("writeInteger(0x100, -2) print(readInteger(0x100), readInteger(0x100, true))", "4294967294\t-2"),
        ("writeInteger(0x100, 4294967295) print(readInteger('100', true))", "-1"),
        ("writeSmallInteger(0x100, 65535) print(readSmallInteger(0x100), readSmallInteger(0x100, true))", "65535\t-1"),
        ("writeByte(0x100, 200) print(readByte(0x100), readByte(0x100, true))", "200\t-56"),
        ("writeQword(0x100, -5) print(readQword(0x100), readPointer(0x100))", "-5\t-5"),
        ("writeQword(0x100, 0x7fffffffffffffff) print(math.type(readQword(0x100)))", "integer"),
        ("writeFloat(0x100, 87.5) print(readFloat(0x100))", "87.5"),
        ("writeDouble('game.exe+100', 0.1) print(readDouble('game.exe+100'))", "0.1"),
        ("print(writeInteger(0x100, 7.9), readInteger(0x100.0p0))", "true\t7"),
        ("print(writeInteger(0x100, '12'), readInteger(0x100))", "true\t12"),
        ("writeBytes(0x100, 1, 2, 0xff) print(readBytes(0x100, 3))", "1\t2\t255"),
        ("writeBytes(0x100, {9, 8}) local t = readBytes(0x100, 3, true) print(#t, t[1], t[3])", "3\t9\t255"),
        ("writeString(0x200, 'ab\\0') print(readString(0x200, 10), #readString(0x200, 1))", "ab\t1"),
        ("writeString(0x200, 'h\u{e9}\u{1f600}\\0', true) print(readString(0x200, 20, true))", "h\u{e9}\u{1f600}"),
        ("print(readInteger(0x999999), readString(0x999999, 5) == '')", "nil\ttrue"),
        ("print(byteTableToDword(dwordToByteTable(-3), true), byteTableToFloat(floatToByteTable(1.5)))", "-3\t1.5"),
        ("print(bOr(1, 6), bAnd(7, 2), bXor(3, 1), bShl(1, 4), bShr(16, 4), bNot(0), signExtend(255, 7))", {
            "7\t2\t2\t16\t1\t-1\t-1"
        }),
        ("local l = AOBScan('90 90') print(l.Count, l[0], l.getString(1))", "2\t00401000\t00402000"),
        ("print(AOBScanUnique('90 90'), process, getOpenedProcessID(), targetIs64Bit())", {
            "4198400\tgame.exe\t77\ttrue"
        }),
        ("print(getProcessIDFromProcessName('GAME.exe'), getProcessIDFromProcessName('x'))", "77\tnil"),
        ("print(messageDialog('Sure?', mtConfirmation, mbYes, mbNo) == mrYes)", "true"),
        ("print(getAddress('game.exe+10'), getAddressSafe('nowhere'), getAddress(5))", "16\tnil\t5"),
    ];
    for (text, expected) in checks {
        assert_eq!(host.prints(text), expected, "{text}");
    }
}

fn lookups_fail_as_the_script_wants() {
    let mut host = Host::start();
    assert_eq!(host.error("\ngetAddress('nowhere')"), "Table script, line 2: nowhere is not loaded");
    let quiet = "print(errorOnLookupFailure(false), getAddress('nowhere'), readInteger('nowhere'), \
                 writeInteger('nowhere', 1)) errorOnLookupFailure(true)";
    assert_eq!(host.prints(quiet), "true\t0\tnil\tfalse");
    assert!(host.error("readInteger('nowhere')").contains("not loaded"));
    // An error can be caught, and it is a text.
    let caught = "local ok, why = pcall(getAddress, 'nowhere') print(ok, type(why), why:match('nowhere') ~= nil)";
    assert_eq!(host.prints(caught), "false\tstring\ttrue");
}

fn objects_lists_and_older_names() {
    let mut host = Host::start();
    let checks = [
        (
            "local r = getAddressList().getMemoryRecordByID(3) print(r.Description, r.description, r:getDescription(), \
             r.Value, r.CurrentAddress, r.Type == vtSingle, r.Offset[1])",
            "Entry 3\tEntry 3\tEntry 3\t87.5\t4660\ttrue\t-8",
        ),
        (
            "local l = getAddressList() print(l:getMemoryRecordByID(3) == addresslist_getMemoryRecordByID(l, 3), \
             memoryrecord_getDescription(l.getMemoryRecordByID(4)))",
            "true\tEntry 4",
        ),
        (
            "local s = createStringlist() s.add('b') s:add('a') strings_add(s, 'c') s.sort() \
             print(s.Count, #s, s[0], s.indexOf('C'), s.String[1], stringlist_getString(s, 2)) s.destroy()",
            "3\t3\ta\t2\tb\tc",
        ),
        ("local s = createStringlist() s.Text = 'x\\r\\ny' print(s.Count, s[1])", "2\ty"),
        ("local s = createStringlist() getProcesslist(s) print(s[0])", "0000004D-game.exe"),
        ("local t = createTimer(nil, false) print(t.Interval, t.Enabled) object_destroy(t)", "1000\tfalse"),
    ];
    for (text, expected) in checks {
        assert_eq!(host.prints(text), expected, "{text}");
    }
    host.run("getAddressList().getMemoryRecordByID(3).Value = 100.0").unwrap();
    assert_eq!(host.calls.last(), Some(&Call::Set { entry: 3, change: Change::Value("100".into()) }));
    host.run("local r = getAddressList().getMemoryRecordByID(3) r.Active = true r.Offset[0] = 0x20").unwrap();
    let offsets = Change::Offsets(vec!["20".into(), "-8".into()]);
    assert_eq!(host.calls.last(), Some(&Call::Set { entry: 3, change: offsets }));
}

fn what_is_missing_says_so() {
    let mut host = Host::start();
    for (text, expected) in [
        ("\n\ngetApplication()", {
            "Table script, line 3: getApplication: a script cannot change the window of Stopar, only add items to its own menu"
        }),
        (
            "local f = createForm() f.show()",
            "Table script, line 1: createForm: Stopar does not show windows from Lua yet",
        ),
        ("UDF1.show()", "Table script, line 1: UDF1: Stopar does not show windows from Lua yet"),
        ("form_show(UDF1)", "Table script, line 1: form_show: Stopar does not show windows from Lua yet"),
        ("mono_findClass('a', 'b')", "Table script, line 1: mono_findClass: Stopar has no Mono functions"),
        ("runCommand('x')", "Table script, line 1: runCommand: scripts have no access to the system and the network"),
        ("io.open('/etc/passwd')", "Table script, line 1: io: scripts have no access to files"),
        ("getMainForm().close()", {
            "Table script, line 1: getMainForm().close: a script cannot change the window of Stopar, only add items to its own menu"
        }),
        ("getAddressList().getMemoryRecordByID(1).OnGetDisplayValue = print", {
            "Table script, line 1: MemoryRecord.OnGetDisplayValue: Stopar does not support it"
        }),
        ("speedhack_setSpeed(2)", "Table script, line 1: the user has not allowed that"),
        ("nobodyKnows()", "Table script, line 1: attempt to call a nil value (global 'nobodyKnows')"),
        ("x = = 1", "Table script, line 1: unexpected symbol near '='"),
    ] {
        assert_eq!(host.error(text), expected, "{text}");
    }
    // Only that script has stopped.
    assert_eq!(host.prints("print(type(createForm), notThere)"), "table\tnil");
}

fn dangerous_parts_of_lua_are_missing() {
    let mut host = Host::start();
    let checks = [
        (
            "print(rawget(_G, 'io'), rawget(_G, 'debug'), rawget(_G, 'package'), rawget(_G, 'require'))",
            "nil\tnil\tnil\tnil",
        ),
        ("print(rawget(_G, 'dofile'), rawget(_G, 'loadfile'), string.dump)", "nil\tnil\tnil"),
        (
            "local n = 0 for k in pairs(os) do n = n + 1 end print(n, os.clock ~= nil, pcall(function() os.execute('x') end))",
            "3\ttrue\tfalse\tTable script:1: os.execute: scripts have no access to the system",
        ),
        ("print(os.date('!%Y', 0), type(os.date()), type(os.time()))", "1970\tstring\tnumber"),
        ("print(load('return 1 + 1')(), loadstring('return 3')())", "2\t3"),
        // The start of bytecode, whatever mode the script asks for.
        ("print(load('\\27Lua', 'x', 'b'))", "nil\tattempt to load a binary chunk (mode is 't')"),
        ("print(load(function() return nil end, 'x', 'b') ~= nil)", "true"),
        (
            "print(getmetatable(_G), pcall(setmetatable, _G, {}))",
            "false\tfalse\tTable script:1: cannot change a protected metatable",
        ),
        ("print(getmetatable(getAddressList()))", "false"),
        ("print(pcall(setmetatable, {}, { __gc = function() end }))", "false\tTable script:1: __gc does not work here"),
        (
            "local m = {} setmetatable({}, m) m.__gc = function() print('collected') end m = nil collectgarbage() print(1)",
            "1",
        ),
    ];
    for (text, expected) in checks {
        assert_eq!(host.prints(text), expected, "{text}");
    }
}

fn scripts_share_what_they_define_and_nothing_with_another_table() {
    let mut host = Host::start();
    host.run("shared = 'x' function helper() return shared end getmetatable('').__index.twice = function(s) return s .. s end")
        .unwrap();
    assert_eq!(host.prints("print(helper(), ('ab'):twice())"), "x\tabab");
    assert_eq!(host.prints("local ok, why = autoAssemble('nested') print(ok, why)"), "false\tOk(Text(\"xtrue\"))");
    let mut other = Host::start();
    assert_eq!(other.prints("print(shared, helper, ('').twice)"), "nil\tnil\tnil");
}

fn events_of_timers() {
    let mut host = Host::start();
    let start = Instant::now();
    host.run(
        "n = 0 t = createTimer() t.Interval = 20 function tick(timer) n = n + 1 print('tick', timer == t) \
         if n == 5 then t.destroy() error('enough') end end timer_onTimer(t, 'tick') \
         createTimer(30, function(a, b) print('once', a, b) end, 1, 2)",
    )
    .unwrap();
    while host.problems.is_empty() {
        host.step(0).unwrap();
        assert!(start.elapsed() < Duration::from_secs(10));
    }
    assert!(start.elapsed() >= Duration::from_millis(100));
    assert_eq!(host.printed.iter().filter(|l| *l == "tick\ttrue").count(), 5);
    assert_eq!(host.printed.iter().filter(|l| *l == "once\t1\t2").count(), 1);
    assert_eq!(host.problems[0].to_string(), "Table script, line 1: enough");
    assert!(host.error("for i = 1, 1000 do createTimer() end").contains("at most 200 timers"));
    let mut host = Host::start();
    // The name of a built-in function would hide what the script does.
    host.run("t = createTimer() t.Interval = 10 t.OnTimer = 'autoAssemble'").unwrap();
    while host.problems.is_empty() {
        host.step(0).unwrap();
    }
    assert!(host.problems[0].text.contains("not a function of this script"), "{:?}", host.problems);
}

fn hotkeys_and_entries_call_back() {
    let mut host = Host::start();
    host.run("k = createHotkey(function(h) print('key', h == k) end, VK_CONTROL, VK_F1)").unwrap();
    assert_eq!(host.calls.last(), Some(&Call::AddHotkey { id: 1, keys: vec![17, 112] }));
    host.lua.send(&ToLua::Hotkey { id: 1 }).unwrap();
    host.printed.clear();
    while host.printed.is_empty() {
        host.step(0).unwrap();
    }
    assert_eq!(host.printed, ["key\ttrue"]);
    host.run(
        "local r = getAddressList().getMemoryRecordByID(9) r.OnActivate = function(m, before, now) \
         print(m.ID, before, now) return not before end",
    )
    .unwrap();
    assert_eq!(host.calls.last(), Some(&Call::WatchEntry { entry: 9, on: true, off: false }));
    host.printed.clear();
    let toggle = |on, before| Activation::Toggle { entry: 9, on, before };
    assert_eq!(host.run_within(None, toggle(true, true)), Ok(Value::Bool(false)));
    assert_eq!(host.run_within(None, toggle(true, false)), Ok(Value::Bool(true)));
    assert_eq!(host.run_within(None, toggle(false, true)), Ok(Value::Bool(true)));
    assert_eq!(host.printed, ["9\ttrue\tfalse", "9\tfalse\ttrue"]);
}

fn a_menu_of_the_script() {
    let mut host = Host::start();
    // As tables write it, down to the panels of Cheat Engine that they hide.
    host.run(
        "local parent = getMainForm().Menu.Items\n\
         item = createMenuItem(parent) parent.add(item) item.Caption = 'Compact'\n\
         sub = createMenuItem(item) sub.Caption = '&Sub' sub.ShortCut = textToShortCut('Ctrl+Shift+F1') item.add(sub)\n\
         item.OnClick = function(sender) print('chosen', sender == item, item.Caption)\n\
           getMainForm().Panel4.Visible = false getMainForm().Panel4.Visible = true item.Checked = not item.Checked end\n\
         sub.OnClick = function() print('sub') end alone = createMenuItem(parent) alone.Caption = 'Nowhere'",
    )
    .unwrap();
    let last = |host: &Host| match host.calls.iter().rev().find(|c| matches!(c, Call::Menu { .. })) {
        Some(Call::Menu { items }) => items.clone(),
        _ => panic!("no menu"),
    };
    let items = last(&host);
    let short: Vec<_> = items.iter().map(|i| (i.depth, i.caption.as_str(), i.keys.clone(), i.checked)).collect();
    assert_eq!(short, [(0, "Compact", vec![], false), (1, "&Sub", vec![17, 16, 112], false)]);
    host.printed.clear();
    host.lua.send(&ToLua::MenuItem { id: items[0].id }).unwrap();
    host.lua.send(&ToLua::MenuItem { id: items[1].id }).unwrap();
    // One that was never shown does nothing.
    host.lua.send(&ToLua::MenuItem { id: 999 }).unwrap();
    while !host.printed.iter().any(|l| l == "sub") {
        host.step(0).unwrap();
    }
    let note = "getMainForm().Panel4.Visible is left out, a script does not change the window of Stopar";
    assert_eq!(host.printed, ["chosen\ttrue\tCompact", note, "sub"]);
    assert!(last(&host)[0].checked && host.problems.is_empty(), "{:?}", host.problems);
    host.run("item.Enabled = false item.destroy()").unwrap();
    assert!(last(&host).is_empty());

    assert_eq!(host.prints("print(getMainForm().Caption, MainForm.Panel5.Visible, parent)"), "Stopar\ttrue\tnil");
    for (text, expected) in [
        ("item.Caption = string.rep('x', 101)", "at most 100 characters"),
        ("item.add(item)", "only items from createMenuItem"),
        ("sub.add(item)", "inside of itself"),
        ("local m = getMainForm().Menu.Items for i = 1, 200 do m.add(createMenuItem(m)) end", "at most 100 items"),
        (
            "local m = getMainForm().Menu.Items m.clear() for i = 1, 9 do local n = createMenuItem(m) m.add(n) m = n end",
            { "too deep" },
        ),
        ("return getMainForm().Menu.Items[7]", "only holds what scripts have added"),
        ("getMainForm().Visible = false", "cannot change the window of Stopar"),
        ("getMainForm().Menu.Items = nil", "cannot change the window of Stopar"),
        ("getMainForm().OnClose = print", "cannot change the window of Stopar"),
        ("getMainForm().btnMemoryView.doClick()", "cannot change the window of Stopar"),
    ] {
        let why = host.error(text);
        assert!(why.contains(expected), "{text}: {why}");
    }
}

fn keys_and_pages_are_only_asked_for() {
    let mut host = Host::start();
    assert_eq!(host.prints("print(isKeyPressed(VK_F1), isKeyPressed(0x57))"), "true\tfalse");
    for text in ["isKeyPressed(0)", "isKeyPressed(255)", "isKeyPressed('x')", "isKeyPressed()"] {
        assert!(host.error(text).contains("key"), "{text}");
    }
    host.run("shellExecute('https://example.org/') ShellExecute('https://example.org/', '', nil)").unwrap();
    let link = Call::OpenLink { address: "https://example.org/".into() };
    assert_eq!(host.calls.iter().filter(|c| **c == link).count(), 2);
    let before = host.calls.len();
    for text in ["shellExecute('https://example.org/', '--new')", "shellExecute('cmd', '/c dir', 'C:')"] {
        assert!(host.error(text).contains("cannot start programs"), "{text}");
    }
    assert_eq!(host.calls.len(), before, "Stopar was asked");
}

/// Memory of the process, in bytes.
fn memory_of(pid: i32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:")).unwrap();
    line.trim().trim_end_matches(" kB").parse::<u64>().unwrap() << 10
}

fn memory_has_a_limit() {
    let mut host = Host::start();
    let pid = host.lua.killer().pid();
    for text in [
        "local t = {} while true do t[#t + 1] = {} end",
        "local s = 'x' while true do s = s .. s end",
        "string.rep('x', 1 << 40)",
        "string.rep('x', 1 << 29)",
        "local t = {} for i = 1, 1e9 do t[i] = string.rep('x', 1000) .. i end",
        "return table.concat(setmetatable({}, { __index = function() return string.rep('x', 1e6) end }), '', 1, 1e6)",
    ] {
        let why = host.error(text);
        assert!(
            ["memory", "too large", "long", "number", "invalid value"].iter().any(|w| why.contains(w)),
            "{text}: {why}"
        );
        assert!(memory_of(pid) < 768 << 20, "{text}: {} MB", memory_of(pid) >> 20);
        assert_eq!(host.prints("collectgarbage() print(1)"), "1");
    }
}

fn deep_recursion_is_an_error() {
    let mut host = Host::start();
    for text in [
        "local function f() return 1 + f() end f()",
        "local t = setmetatable({}, {}) getmetatable(t).__index = function(t, k) return t[k + 1] end return t[1]",
        "local f f = function() return pcall(f) end local ok = f() error('stack overflow')",
        "local s = string.rep('(', 1e5) assert(load('return ' .. s))",
        "string.rep('x', 1e5):gsub('.', function() return ('x'):gsub('.', error) end)",
        "local co = coroutine.wrap(function(f) return f(f) end) \
         local function f(g) return coroutine.wrap(function() return g(g) end)() end co(f)",
    ] {
        let why = host.error(text);
        assert!(!why.starts_with("ended"), "{text}: {why}");
        assert_eq!(host.prints("print(1)"), "1");
    }
    assert_eq!(host.prints("print(select(2, autoAssemble('deeper')))"), {
        "Err(\"scripts start each other too many times\")"
    });
}

/// The longest a script may resist: its time, the reserve, and a slow machine.
const PATIENCE: Duration = Duration::from_secs(40);

fn endless_loops_end() {
    let texts = [
        // Interrupted by Lua, so the process goes on.
        ("while true do end", true),
        ("coroutine.wrap(function() while true do end end)()", true),
        // It resists, so the process has to end.
        ("while true do pcall(function() while true do end end) end", false),
        ("string.find(string.rep('a', 1e5), string.rep('a-', 20) .. 'b')", false),
        ("string.find(string.rep('a', 1e6), '.-.-.-.-b')", false),
    ];
    thread::scope(|scope| {
        for (text, survives) in texts {
            scope.spawn(move || {
                let mut host = Host::start();
                let start = Instant::now();
                let why = host.error(text);
                assert!(why.contains("computed for too long"), "{text}: {why}");
                assert_eq!(!why.starts_with("ended"), survives, "{text}: {why}");
                assert!(start.elapsed() < PATIENCE);
                if survives {
                    assert_eq!(host.prints("print(1)"), "1");
                }
            });
        }
    });
}

fn one_call_of_c_code_can_be_ended_from_outside() {
    for text in [
        "string.find(string.rep('a', 1e6), '.-.-.-.-b')",
        "while true do string.format('%99.99f', 1e300) end",
        "while true do string.rep('x', 1e7) end",
        "sleep(1e9)",
    ] {
        let mut host = Host::start();
        let killer = host.lua.killer();
        let stop = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            let start = Instant::now();
            killer.kill();
            start.elapsed()
        });
        assert_eq!(host.error(text), "ended: Lua was ended", "{text}");
        assert!(stop.join().unwrap() < Duration::from_secs(1));
    }
}

fn it_ends_when_the_other_side_does() {
    let host = Host::start();
    let pid = host.lua.killer().pid();
    drop(host);
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
}

/// A process with our end of its connection, without the client.
fn raw(prepare: impl Fn(&mut Command)) -> (UnixStream, std::process::Child) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    ours.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut command = Command::new(LUA);
    command.arg(std::process::id().to_string()).stdin(Stdio::from(OwnedFd::from(theirs)));
    command.stdout(Stdio::null()).stderr(Stdio::null());
    prepare(&mut command);
    (ours, command.spawn().unwrap())
}

fn damaged_messages_end_it() {
    let start = ToLua::Start { forms: Vec::new(), opened: None };
    let long = ((MAX_MESSAGE + 1) as u32).to_le_bytes().to_vec();
    let mut wrong = Vec::new();
    send(&mut wrong, &ToLua::Reply { seq: 5, result: Ok(Reply::Nothing) }).unwrap();
    let mut foreign = Vec::new();
    let what = table("print(1)");
    send(&mut foreign, &ToLua::Run { id: 1, within: Some(9), what }).unwrap();
    for bytes in [long, b"\x02\0\0\0{}".to_vec(), b"\x04\0\0\0\xff\xfe\0\0".to_vec(), foreign] {
        let (mut socket, mut child) = raw(|_| {});
        assert_eq!(receive::<FromLua>(&mut socket).unwrap(), FromLua::Ready);
        send(&mut socket, &start).unwrap();
        let _ = socket.write_all(&bytes);
        assert_eq!(child.wait().unwrap().code(), Some(EXIT_PROTOCOL));
    }
    // Something else than the start.
    let (mut socket, mut child) = raw(|_| {});
    receive::<FromLua>(&mut socket).unwrap();
    socket.write_all(&wrong).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(EXIT_PROTOCOL));
}

fn nothing_runs_without_the_sandbox() {
    // Systems where a part is missing: these calls return an error as on an older kernel.
    for call in [libc::SYS_landlock_create_ruleset, libc::SYS_landlock_restrict_self, libc::SYS_seccomp] {
        let error = SeccompAction::Errno(libc::ENOSYS as u32);
        let arch = std::env::consts::ARCH.try_into().unwrap();
        let filter = SeccompFilter::new([(call, Vec::new())].into(), SeccompAction::Allow, error, arch).unwrap();
        let program: BpfProgram = filter.try_into().unwrap();
        let (mut socket, mut child) = raw(|command| {
            let program = program.clone();
            // SAFETY: only system calls between `fork` and `exec`.
            unsafe {
                command
                    .pre_exec(move || seccompiler::apply_filter(&program).map_err(|_| std::io::ErrorKind::Other.into()))
            };
        });
        let first = receive::<FromLua>(&mut socket).unwrap();
        assert!(matches!(&first, FromLua::Refused { why } if !why.is_empty()), "{call}: {first:?}");
        assert_eq!(child.wait().unwrap().code(), Some(EXIT_SANDBOX));
        assert!(receive::<FromLua>(&mut socket).is_err());
    }
    assert!(matches!(Process::start(Path::new("/no/such/program")), Err(Error::Io(_))));
    assert!(matches!(Process::start(Path::new("/bin/true")), Err(Error::Ended(_))));
}

fn main() {
    // Only a missing sandbox is a reason to skip; any other error has to show up.
    let missing = match Process::start(Path::new(LUA)) {
        Err(Error::NoSandbox(why)) => Some(why),
        _ => None,
    };
    let tests: Vec<(&str, fn())> = vec![
        ("numbers_and_texts_as_in_cheat_engine", numbers_and_texts_as_in_cheat_engine),
        ("lookups_fail_as_the_script_wants", lookups_fail_as_the_script_wants),
        ("objects_lists_and_older_names", objects_lists_and_older_names),
        ("what_is_missing_says_so", what_is_missing_says_so),
        ("dangerous_parts_of_lua_are_missing", dangerous_parts_of_lua_are_missing),
        (
            "scripts_share_what_they_define_and_nothing_with_another_table",
            scripts_share_what_they_define_and_nothing_with_another_table,
        ),
        ("events_of_timers", events_of_timers),
        ("hotkeys_and_entries_call_back", hotkeys_and_entries_call_back),
        ("memory_has_a_limit", memory_has_a_limit),
        ("a_menu_of_the_script", a_menu_of_the_script),
        ("keys_and_pages_are_only_asked_for", keys_and_pages_are_only_asked_for),
        ("deep_recursion_is_an_error", deep_recursion_is_an_error),
        ("endless_loops_end", endless_loops_end),
        ("one_call_of_c_code_can_be_ended_from_outside", one_call_of_c_code_can_be_ended_from_outside),
        ("it_ends_when_the_other_side_does", it_ends_when_the_other_side_does),
        ("damaged_messages_end_it", damaged_messages_end_it),
        ("nothing_runs_without_the_sandbox", nothing_runs_without_the_sandbox),
    ];
    let trial = |(name, test): (&str, fn())| {
        // What happens without the sandbox can be tried everywhere.
        let reason = missing.as_ref().filter(|_| name != "nothing_runs_without_the_sandbox");
        let run = move || {
            test();
            Ok(())
        };
        let name = reason.map_or(name.to_owned(), |why| format!("{name} [{why}]"));
        Trial::test(name, run).with_ignored_flag(reason.is_some())
    };
    libtest_mimic::run(&Arguments::from_args(), tests.into_iter().map(trial).collect()).exit();
}
