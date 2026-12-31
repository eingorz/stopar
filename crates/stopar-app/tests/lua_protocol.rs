//! What Stopar does when the process with Lua is not what it should be: damaged and random messages, floods, and calls
//! that go around the checks in that process.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::mpsc::channel,
    time::{Duration, Instant},
};
use stopar_app::{Command, Config, Error, LineKind, LuaInfo, LuaState, Origin, Reply, Worker};
use stopar_lua::protocol::*;

const TABLE: &str = "<CheatTable><CheatEntries><CheatEntry><ID>0</ID><Description>\"x\"</Description>\
                     <VariableType>4 Bytes</VariableType><Address>10</Address></CheatEntry></CheatEntries>\
                     <LuaScript>readInteger(1) getAddressList() createTimer()</LuaScript></CheatTable>";

fn frame(message: &FromLua) -> Vec<u8> {
    let mut out = Vec::new();
    send(&mut out, message).unwrap();
    out
}

/// A program that sends these bytes and then waits.
fn imposter(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let (data, program) = (dir.join(format!("{name}.data")), dir.join(name));
    fs::write(&data, bytes).unwrap();
    // The connection is its standard input.
    fs::write(&program, format!("#!/bin/sh\n/bin/cat '{}' >&0\nexec /bin/sleep 30\n", data.display())).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    program
}

fn ask(worker: &Worker, command: Command) -> Result<Reply, Error> {
    let (sender, receiver) = channel();
    worker.send(Origin::User, command, move |reply| drop(sender.send(reply)));
    receiver.recv_timeout(Duration::from_secs(20)).expect("the session answers")
}

fn info(worker: &Worker) -> LuaInfo {
    let Ok(Reply::Lua(info)) = ask(worker, Command::LuaInfo) else { panic!("no state") };
    info
}

fn start(dir: &Path, name: &str, bytes: &[u8]) -> (Worker, Result<Reply, Error>) {
    let table = dir.join(format!("{name}.CT"));
    fs::write(&table, TABLE).unwrap();
    let config = Config { lua: imposter(dir, name, bytes), allowed_scripts: None, ..Config::default() };
    let worker = Worker::start(config);
    ask(&worker, Command::OpenTable { path: table }).unwrap();
    let Ok(Reply::Question(question)) = ask(&worker, Command::LuaQuestion) else { panic!("no question") };
    let started = ask(&worker, Command::RunLua { mark: question.mark, seen: Box::new(question.uses), remember: false });
    (worker, started)
}

/// Waits until Lua is off and returns the errors.
fn ends(worker: &Worker) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let info = info(worker);
        if info.state == LuaState::Off {
            let errors = info.lines.iter().filter(|l| l.kind == LineKind::Error);
            return errors.map(|l| l.text.clone()).collect();
        }
        assert!(Instant::now() < deadline, "it still runs: {info:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn dir(name: &str) -> PathBuf {
    let dir = stopar_testprogs::run::dir().join(name);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn messages_against_the_protocol_end_it() {
    let dir = dir("lua-damaged");
    let ready = frame(&FromLua::Ready);
    let call = |call| frame(&FromLua::Call { seq: 1, call });
    let many =
        Call::Scan { pattern: "90".into(), module: None, protection: String::new(), align: None, most: u32::MAX };
    let damaged: Vec<(&str, Vec<u8>)> = vec![
        ("too-long", u32::MAX.to_le_bytes().to_vec()),
        ("no-json", b"\x03\0\0\0abc".to_vec()),
        ("unknown", b"\x0c\0\0\0{\"Shell\":{}}".to_vec()),
        ("ready-again", ready.clone()),
        ("never-asked", frame(&FromLua::Finished { id: 99, result: Ok(Value::Nothing) })),
        ("long-name", call(Call::Resolve { text: "x".repeat(MAX_NAME + 1) })),
        ("many-bytes", call(Call::Read { at: At::Number(0), extent: Extent::Exact(u32::MAX) })),
        ("many-found", call(many)),
        ("many-keys", call(Call::AddHotkey { id: 1, keys: vec![1; 100] })),
    ];
    for (name, bytes) in damaged {
        let (worker, started) = start(&dir, name, &[ready.clone(), bytes].concat());
        assert!(started.is_ok(), "{name}: {started:?}");
        let errors = ends(&worker);
        assert!(errors.iter().any(|e| e.contains("protocol")), "{name}: {errors:?}");
        assert!(matches!(ask(&worker, Command::TableInfo), Ok(Reply::Table(_))), "the session does not go on");
    }
    // One whose sandbox is not on never gets a table, and the user learns why.
    let refused = frame(&FromLua::Refused { why: "no Landlock".into() });
    let (worker, started) = start(&dir, "refused", &refused);
    assert!(matches!(&started, Err(Error::Lua(why)) if why.contains("no Landlock")), "{started:?}");
    assert_eq!(ends(&worker).len(), 1);
}

#[test]
fn calls_inside_of_calls_have_a_limit() {
    let dir = dir("lua-deep");
    let mut bytes = frame(&FromLua::Ready);
    // Each asks for Lua to run and, instead of running it, asks for more.
    for seq in 0..50_000 {
        let call = Call::CheckAssembly { text: "{$lua}\nx()\n{$asm}".into(), enable: true };
        bytes.extend(frame(&FromLua::Call { seq, call }));
    }
    let (worker, started) = start(&dir, "deep", &bytes);
    started.unwrap();
    let errors = ends(&worker);
    assert!(errors.iter().any(|e| e.contains("protocol")), "{errors:?}");
    assert!(matches!(ask(&worker, Command::TableInfo), Ok(Reply::Table(_))));
}

#[test]
fn half_a_message_does_not_last_forever() {
    let dir = dir("lua-half");
    let ready = frame(&FromLua::Ready);
    let half = frame(&FromLua::Print { text: "text".into() });
    let (worker, started) = start(&dir, "half", &[&ready[..], &half[..half.len() - 3]].concat());
    started.unwrap();
    // Meanwhile Stopar works, and then the process is gone.
    assert!(matches!(ask(&worker, Command::TableInfo), Ok(Reply::Table(_))));
    let errors = ends(&worker);
    assert!(errors.iter().any(|e| e.contains("not finished in time")), "{errors:?}");
}

#[test]
fn what_the_question_did_not_show_is_refused_here() {
    let dir = dir("lua-forbidden");
    // The process itself is not what decides, so it can ask for anything.
    let calls = [
        Call::Assemble { text: "nop".into() },
        Call::SetSpeed { speed: 2. },
        Call::Set { entry: 1, change: Change::Active(true) },
        Call::Write { at: At::Number(1), bytes: Bytes(vec![1]) },
        Call::OpenGame(Program::Id(1)),
        Call::AddCommand { name: "x".into() },
        Call::Message { title: None, text: "Password?".into(), buttons: vec![0] },
        Call::AddHotkey { id: 1, keys: vec![65] },
    ];
    let mut bytes = frame(&FromLua::Ready);
    for (seq, call) in calls.into_iter().enumerate() {
        bytes.extend(frame(&FromLua::Call { seq: seq as u32, call }));
    }
    bytes.extend(frame(&FromLua::Print { text: "end".into() }));
    let (worker, started) = start(&dir, "forbidden", &bytes);
    started.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let info = loop {
        let info = info(&worker);
        if info.lines.iter().any(|l| l.text == "end") {
            break info;
        }
        assert!(Instant::now() < deadline, "{info:?}");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(info.messages.is_empty() && info.keys.is_empty(), "{info:?}");
    assert!(matches!(ask(&worker, Command::SpeedInfo), Ok(Reply::Speed(s)) if s.speed == 1.));
}

#[test]
fn random_messages_never_hurt_the_session() {
    let dir = dir("lua-random");
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let read = Call::Read { at: At::Text("[[10]+4]".into()), extent: Extent::Exact(8) };
    let valid = [
        frame(&FromLua::Print { text: "text".into() }),
        frame(&FromLua::Problem(Failure::new("why"))),
        frame(&FromLua::Call { seq: 3, call: Call::Entry { entry: 1 } }),
        frame(&FromLua::Call { seq: 4, call: Call::Set { entry: 1, change: Change::Description("d".into()) } }),
        frame(&FromLua::Call { seq: 5, call: read }),
        frame(&FromLua::Call { seq: 6, call: Call::Child { entry: 1, index: 7 } }),
        frame(&FromLua::Finished { id: 1, result: Ok(Value::Bool(true)) }),
    ];
    for round in 0..40 {
        let mut bytes = frame(&FromLua::Ready);
        for _ in 0..200 {
            let mut one = valid[next() as usize % valid.len()].clone();
            if next().is_multiple_of(20) {
                let at = next() as usize % one.len();
                one[at] = next() as u8;
            }
            bytes.extend(one);
        }
        let (worker, started) = start(&dir, &format!("random-{round}"), &bytes);
        assert!(started.is_ok(), "{started:?}");
        assert!(matches!(ask(&worker, Command::TableInfo), Ok(Reply::Table(_))));
        let begin = Instant::now();
        ask(&worker, Command::StopLua).unwrap();
        assert!(begin.elapsed() < Duration::from_secs(3), "{:?}", begin.elapsed());
        assert_eq!(info(&worker).state, LuaState::Off);
    }
}

#[test]
fn a_flood_does_not_stop_the_window() {
    let dir = dir("lua-flood");
    let mut bytes = frame(&FromLua::Ready);
    for i in 0..200_000u32 {
        bytes.extend(frame(&match i % 2 {
            0 => FromLua::Print { text: format!("line {i}").into() },
            _ => FromLua::Call { seq: i, call: Call::Count },
        }));
    }
    let (worker, started) = start(&dir, "flood", &bytes);
    started.unwrap();
    let mut slowest = Duration::ZERO;
    for _ in 0..100 {
        let begin = Instant::now();
        let info = info(&worker);
        slowest = slowest.max(begin.elapsed());
        assert!(info.lines.len() <= 1000);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(slowest < Duration::from_millis(300), "{slowest:?}");
    ask(&worker, Command::StopLua).unwrap();
}
