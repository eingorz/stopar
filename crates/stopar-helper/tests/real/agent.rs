//! The whole way of an AI agent on a running program: a client from the official SDK starts `stopar-mcp`, which connects
//! to a session as the window has it, and the user answers its questions.

use crate::{
    checks::{
        Outcome, code, code_unchanged, ensure, hp_falls, next_line, runs, site_is_original, spawn_role, wait_until,
    },
    pointers::placeholder,
    rig::{HELPER, Kind, Options, Platform, Rig, Via, tmp},
    table::config,
};
use libtest_mimic::Failed;
use rmcp::{
    RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService, transport::TokioChildProcess,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::channel,
    },
    thread::{self, sleep},
    time::{Duration, Instant},
};
use stopar_app::{
    Ability, AgentChange, AgentInfo, Command, Config, Error, Fields, Key, LuaInfo, LuaState, Origin, Reply, SpeedState,
    ValueKind, Worker, core::Kind as Number,
};
use tokio::runtime::Runtime;

/// The MCP client of the agent.
struct Agent {
    runtime: Runtime,
    client: Option<RunningService<RoleClient, ()>>,
}

impl Agent {
    fn start(folder: &Path) -> Result<Self, Failed> {
        let program = Path::new(HELPER).with_file_name("stopar-mcp");
        ensure!(program.is_file(), "{} is missing, build it with cargo build --workspace", program.display());
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let mut command = tokio::process::Command::new(program);
        command.env("XDG_RUNTIME_DIR", folder);
        let client =
            runtime.block_on(async { ().serve(TokioChildProcess::new(command)?).await.map_err(Failed::from) })?;
        Ok(Self { runtime, client: Some(client) })
    }

    /// The answer, or the error the agent reads.
    fn call(&self, tool: &'static str, args: Value) -> Result<Result<Value, String>, Failed> {
        let Value::Object(args) = args else { return Err("no arguments".into()) };
        let client = self.client.as_ref().ok_or("the client has ended")?;
        let request = CallToolRequestParams::new(tool).with_arguments(args);
        let result = self.runtime.block_on(client.call_tool(request))?;
        let text = result.content.first().and_then(|c| c.as_text()).ok_or("no text")?.text.clone();
        Ok(if result.is_error == Some(true) { Err(text) } else { Ok(serde_json::from_str(&text)?) })
    }

    fn get(&self, tool: &'static str, args: Value) -> Result<Value, Failed> {
        let what = format!("{tool} {args}");
        self.call(tool, args)?.map_err(|e| format!("{what}: {e}").into())
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            let _ = self.runtime.block_on(client.cancel());
        }
    }
}

fn ask(worker: &Worker, command: Command) -> Result<Reply, Error> {
    let (sender, receiver) = channel();
    worker.send(Origin::User, command, move |reply| drop(sender.send(reply)));
    receiver.recv_timeout(Duration::from_secs(60)).unwrap_or(Err(Error::Internal))
}

/// A program that another test starts in this moment holds the lock of the socket for an instant.
fn allow(worker: &Worker) -> Outcome {
    let mut failed = None;
    wait_until("the access", || match ask(worker, Command::AllowAgents { on: true }) {
        Err(e) if e.to_string().contains("another window") => false,
        other => {
            failed = other.err();
            true
        }
    })?;
    failed.map_or(Ok(()), |e| Err(e.into()))
}

struct Player {
    rig: Rig,
    worker: Worker,
    agent: Agent,
}

/// For tests in which the helper changes code: it is not an ancestor of the game, so it may do that only when the game
/// has a user namespace of its own. Reading and writing values needs none, because the game is a child of the test.
fn for_the_helper(kind: Kind) -> Via {
    if kind.platform == Platform::Proton { Via::Test } else { Via::Namespace }
}

fn start_game(kind: Kind, via: Via, args: &[&str]) -> Rig {
    Rig::start(kind, via, Options { args, ..Default::default() })
}

fn agent_config(id: &str) -> Result<(Config, PathBuf), Failed> {
    let folder = tmp().join(id).join("xdg");
    fs::create_dir_all(&folder)?;
    Ok((Config { runtime: Some(folder.clone()), lua: crate::lua::lua(), ..config(id) }, folder))
}

impl Player {
    fn start(kind: Kind, via: Via, args: &[&str]) -> Result<Self, Failed> {
        Self::start_with(kind, via, args, Config::default().agent_question)
    }

    fn start_with(kind: Kind, via: Via, args: &[&str], patience: Duration) -> Result<Self, Failed> {
        let rig = start_game(kind, via, args);
        // Its folder stays when the game starts anew.
        let (config, folder) = agent_config(&format!("agent-{}", rig.id))?;
        let worker = Worker::start(Config { agent_question: patience, ..config });
        ask(&worker, Command::Attach { pid: rig.pid })?;
        allow(&worker)?;
        Ok(Self { rig, worker, agent: Agent::start(&folder)? })
    }

    fn addr(&self, name: &str) -> u64 {
        self.rig.addr(name)
    }

    /// Calls a tool that asks, and answers as the user, who sees `change` first.
    fn change(
        &self,
        tool: &'static str,
        args: Value,
        allow: bool,
        check: impl Fn(&AgentChange) -> bool + Sync,
    ) -> Result<Result<Value, String>, Failed> {
        let (sender, asked) = channel();
        let queue = self.worker.sender();
        let done = Arc::new(AtomicBool::new(false));
        let over = done.clone();
        // The user looks at the window while the agent waits.
        let user = thread::spawn(move || {
            while !over.load(Relaxed) {
                let (to, info) = channel();
                queue.send(Origin::User, Command::AgentInfo, move |reply| drop(to.send(reply)));
                if let Ok(Ok(Reply::Agents(AgentInfo { question: Some(question), .. }))) = info.recv() {
                    let _ = sender.send(question.change);
                    let reason = String::new();
                    queue.send(Origin::User, Command::AnswerAgent { id: question.id, allow, reason }, |_| {});
                }
                sleep(Duration::from_millis(10));
            }
        });
        let answer = self.agent.call(tool, args);
        done.store(true, Relaxed);
        user.join().map_err(|_| "the user has panicked")?;
        let change = asked.try_recv().map_err(|_| format!("{tool}: no question, {answer:?}"))?;
        ensure!(check(&change), "{tool}: {change:?}");
        answer
    }

    fn agree(&self, tool: &'static str, args: Value) -> Result<Value, Failed> {
        self.change(tool, args, true, |_| true)?.map_err(|e| format!("{tool}: {e}").into())
    }

    /// The player loses 13 health.
    fn hit(&self) -> Outcome {
        let done = self.rig.mem.read_u32(self.addr("actions"))?;
        self.rig.act(1);
        wait_until("the action", || self.rig.mem.read_u32(self.addr("actions")).is_ok_and(|now| now > done))
    }

    fn health(&self) -> Result<f32, Failed> {
        Ok(f32::from_le_bytes(self.rig.mem.read_array(self.addr("health"))?))
    }

    /// Finds the health as a number in the game, down to its address.
    fn find_health(&self, addr: u64, mut now: i32) -> Result<Value, Failed> {
        let agent = &self.agent;
        let mut last = agent.get("first_scan", json!({"type": "float", "compare": "exact", "value": now}))?;
        for _ in 0..3 {
            self.hit()?;
            now -= 13;
            last = agent.get("next_scan", json!({"compare": "exact", "value": now}))?;
        }
        ensure!(last["running"] == false && last["results"].as_u64().is_some_and(|n| (1..=10).contains(&n)), "{last}");
        let address = format!("{addr:X}");
        let row = last["rows"].as_array().and_then(|rows| rows.iter().find(|r| r["address"] == address.as_str()));
        Ok(row.ok_or(format!("{address} was not found: {last}"))?.clone())
    }
}

pub fn finds_and_changes_a_value(kind: Kind) -> Outcome {
    let p = Player::start(kind, Via::Test, &[])?;
    let agent = &p.agent;
    let status = agent.get("status", json!({}))?;
    ensure!(status["game"]["bits"] == kind.bits && status["game"]["running"] == true, "{status}");
    let runtime = format!("{:?}", kind.platform).to_lowercase();
    ensure!(status["game"]["runtime"] == runtime.as_str(), "{status}");
    p.find_health(p.addr("health"), 100)?;

    let address = format!("{:X}", p.addr("health"));
    let entry = agent.get("add_address", json!({"address": address, "type": "float", "description": "Health"}))?;
    let entry = entry["entry"].clone();
    // Written so that it lasts over a restart.
    let table = match ask(&p.worker, Command::TableInfo)? {
        Reply::Table(table) => table,
        other => return Err(format!("{other:?}").into()),
    };
    ensure!(table.entries[0].address.contains("target"), "{}", table.entries[0].address);
    // Refused: nothing changes, neither now nor later.
    let shown = |c: &AgentChange| match c {
        AgentChange::Value { name, addr, old, new, code, .. } => {
            name.as_deref() == Some("Health") && *addr == p.addr("health") && old == "61" && new == "250" && !code
        }
        _ => false,
    };
    let args = json!({"entry": entry, "value": 250});
    let refused = p.change("set_value", args.clone(), false, shown)?;
    ensure!(refused.as_ref().is_err_and(|e| e.contains("refused")), "{refused:?}");
    ensure!(p.health()? == 61., "{}", p.health()?);
    // The same again does not even ask. Another value does, and the user agrees.
    ensure!(agent.call("set_value", args)?.is_err(), "it was not refused again");
    p.agree("set_value", json!({"entry": entry, "value": 251}))?;
    ensure!(p.health()? == 251., "{}", p.health()?);

    p.agree("freeze", json!({"entry": entry, "on": true, "value": 300}))?;
    wait_until("the frozen value", || p.health().is_ok_and(|h| h == 300.))?;
    p.hit()?;
    wait_until("the frozen value again", || p.health().is_ok_and(|h| h == 300.))?;
    let table = agent.get("list_table", json!({}))?;
    ensure!(table["rows"][0]["frozen"] == true && table["rows"][0]["value"] == "300", "{table}");
    // The access ends, what the user has agreed to stays.
    ask(&p.worker, Command::AllowAgents { on: false })?;
    ensure!(agent.call("status", json!({}))?.is_err_and(|e| e.contains("Agents")), "it still has access");
    p.hit()?;
    wait_until("the frozen value without the agent", || p.health().is_ok_and(|h| h == 300.))?;
    allow(&p.worker)?;
    p.agree("freeze", json!({"entry": entry, "on": false}))?;
    p.hit()?;
    ensure!(p.health()? == 287., "{}", p.health()?);
    // The user takes all of it back: the release, the freezing, and the write.
    ask(&p.worker, Command::Undo)?;
    wait_until("the value is frozen again", || p.health().is_ok_and(|h| h == 300.))?;
    ask(&p.worker, Command::Undo)?;
    ensure!(p.health()? == 251., "{}", p.health()?);
    ask(&p.worker, Command::Undo)?;
    ensure!(p.health()? == 61., "{}", p.health()?);
    runs(&p.rig)
}

/// The player leads the search with two keys, and lets the agent change the value by itself.
pub fn searches_with_the_player(kind: Kind) -> Outcome {
    let p = Player::start(kind, Via::Test, &[])?;
    ask(&p.worker, Command::LetAgentChange { on: true })?;
    let queue = p.worker.sender();
    let (actions, action) = (p.addr("actions"), p.addr("action"));
    let memory = stopar_target::Memory::open(p.rig.pid)?;
    let player = thread::spawn(move || {
        let tell = |command| {
            let (to, reply) = channel();
            queue.send(Origin::User, command, move |r| drop(to.send(r)));
            reply.recv().ok()
        };
        let mut began = false;
        for round in 0..2000 {
            sleep(Duration::from_millis(10));
            let Some(Ok(Reply::Agents(info))) = tell(Command::AgentInfo) else { return };
            match info.guided {
                None if began => return,
                Some(guided) if !guided.reading && guided.results.is_some() => {
                    began = true;
                    // Every third time nothing happens.
                    let shoots = round % 3 != 2;
                    if shoots {
                        let done = memory.read_u32(actions).unwrap_or(0);
                        let _ = memory.write(action, &1u32.to_le_bytes());
                        while memory.read_u32(actions).is_ok_and(|now| now == done) {
                            sleep(Duration::from_millis(1));
                        }
                    }
                    let key = if shoots { stopar_app::PlayerKey::Changed } else { stopar_app::PlayerKey::Same };
                    tell(Command::PressAgentKey(key));
                    sleep(Duration::from_millis(1100));
                }
                _ => {}
            }
        }
    });
    let args = json!({"instruction": "Take a hit, then press Home", "change": "decreased", "until_results": 10});
    let found = p.agent.get("search_with_player", args)?;
    player.join().map_err(|_| "the player has panicked")?;
    let address = format!("{:X}", p.addr("health_int"));
    let is_there = found["rows"].as_array().is_some_and(|rows| rows.iter().any(|r| r["address"] == address.as_str()));
    ensure!(is_there, "{address}: {found}");
    ensure!(found["rounds"].as_array().is_some_and(|r| !r.is_empty() && r.len() < 15), "{found}");
    p.agent.get("set_value", json!({"address": address, "type": "4 bytes", "value": 250}))?;
    ensure!(p.rig.mem.read_u32(p.addr("health_int"))? == 250, "the value is another one");
    ask(&p.worker, Command::Undo)?;
    ensure!(p.rig.mem.read_u32(p.addr("health_int"))? < 100, "it was not taken back");
    runs(&p.rig)
}

pub fn changes_code(kind: Kind) -> Outcome {
    let p = Player::start(kind, for_the_helper(kind), &["--hot"])?;
    let before = code(&p.rig)?;
    let site = p.addr("hook_site");
    // `sub eax, edx` becomes nothing.
    let args = json!({"address": format!("{:X}", site + 2), "bytes": "90 90"});
    let shown = |c: &AgentChange| match c {
        AgentChange::Bytes { code: true, was, will_be, .. } => {
            was.len() == 1 && was[0].starts_with("sub ") && will_be.len() == 2 && will_be.iter().all(|l| l == "nop")
        }
        _ => false,
    };
    ensure!(p.change("write_bytes", args, false, shown)?.is_err(), "it was not refused");
    ensure!(site_is_original(&p.rig), "refused code was written");
    p.agree("write_bytes", json!({"address": format!("{:X}", site + 2), "bytes": "66 90"}))?;
    ensure!(!site_is_original(&p.rig), "the code is the same");
    ask(&p.worker, Command::Undo)?;
    code_unchanged(&p.rig, &before)?;
    hp_falls(&p.rig)?;

    // A script, which the user sees whole.
    let script = p.agent.get("create_script", json!({"address": format!("{site:X}"), "description": "Damage"}))?;
    let on = json!({"entry": script["entry"], "on": true});
    let text = script["text"]["untrusted"].as_str().ok_or("no text")?.to_owned();
    let whole = |c: &AgentChange| match c {
        AgentChange::Script { on: true, text: shown, name, .. } => shown.trim_end() == text && name == "Damage",
        _ => false,
    };
    p.change("toggle_script", on, true, whole)??;
    ensure!(!site_is_original(&p.rig), "the script did nothing");
    hp_falls(&p.rig)?;
    p.agree("toggle_script", json!({"entry": script["entry"], "on": false}))?;
    ensure!(site_is_original(&p.rig), "the code is not back");

    p.agree("set_speed", json!({"speed": 2}))?;
    let speed = || match ask(&p.worker, Command::SpeedInfo) {
        Ok(Reply::Speed(info)) => Some(info),
        _ => None,
    };
    ensure!(speed().is_some_and(|s| s.speed == 2. && s.state == SpeedState::On), "{:?}", speed());
    p.agree("turn_off_speed", json!({}))?;
    wait_until("the real time", || speed().is_some_and(|s| s.state == SpeedState::Off))?;
    // The original code is back, so another speed adds code once more, and the user is told so. The next one does not.
    for (value, adds) in [(3., true), (4., false)] {
        let shown = |c: &AgentChange| matches!(c, AgentChange::Speed { adds_code, .. } if *adds_code == adds);
        p.change("set_speed", json!({"speed": value}), true, shown)??;
    }
    p.agree("turn_off_speed", json!({}))?;
    wait_until("the real time again", || speed().is_some_and(|s| s.state == SpeedState::Off))?;

    // What Stopar says about turning a script off quotes the script, so it is marked and short.
    let text = format!("[ENABLE]\n{:X}:\ndb 90 90\n[DISABLE]\nnothing_{}.dll+5:\nnop\n", site + 2, "x".repeat(400));
    let script = p.agent.get("add_script", json!({"text": text.clone(), "description": "Wrong end"}))?;
    p.agree("toggle_script", json!({"entry": script["entry"], "on": true}))?;
    let off = p.agree("toggle_script", json!({"entry": script["entry"], "on": false}))?;
    let note = off["notes"][0]["untrusted"].as_str().ok_or(format!("no note: {off}"))?;
    ensure!(note.contains("could not be carried out") && note.chars().count() <= 201, "{note}");
    code_unchanged(&p.rig, &before)?;
    runs(&p.rig)
}

pub fn finds_code(kind: Kind) -> Outcome {
    let p = Player::start(kind, Via::Test, &[])?;
    let (hp, site) = (p.addr("hp"), p.addr("hook_site"));
    let args = json!({"address": format!("{hp:X}"), "type": "4 bytes", "access": "writes", "seconds": 20});
    let found = p.agent.get("find_access", args)?;
    let row = &found["rows"][0];
    // mov [rcx], eax
    ensure!(row["address"] == format!("{:X}", site + 4).as_str() && row["writes"] == true, "{found}");
    let register = if kind.bits == 64 { "rcx" } else { "ecx" };
    ensure!(row["registers"][register] == format!("{hp:X}").as_str() && row["last_offset"] == 0, "{found}");
    ensure!(row["instruction"]["untrusted"].as_str().is_some_and(|t| t.starts_with("mov")), "{found}");
    let watch = found["watch"].clone();
    let stopped = p.agent.get("stop_watch", json!({"watch": watch}))?;
    ensure!(stopped["running"].is_null() && stopped["hits"].as_u64() >= Some(1), "{stopped}");
    let code = p.agent.get("disassemble", json!({"address": format!("{site:X}"), "before": 2, "count": 5}))?;
    ensure!(code["rows"].as_array().is_some_and(|rows| rows.len() == 7), "{code}");
    // A search of an agent ends with it.
    let args = json!({"address": format!("{hp:X}"), "access": "writes", "seconds": 20});
    p.agent.get("find_access", args)?;
    let Player { agent, worker, rig } = p;
    drop(agent);
    wait_until("the end of the search", || match ask(&worker, Command::Watches) {
        Ok(Reply::Watches(all)) => all.iter().all(|w| w.state != stopar_app::WatchState::Running),
        _ => false,
    })?;
    runs(&rig)
}

pub fn keeps_pointers(kind: Kind) -> Outcome {
    let mut p = Player::start(kind, Via::Test, &["--world"])?;
    let health = format!("{:X}", p.addr("player_health"));
    let args = json!({"address": health, "type": "float", "name": "Health"});
    // Paths of the user stay until they delete them, also when no restart has checked them.
    let addr = p.addr("player_health");
    let kind_of = stopar_app::ValueKind::Number(stopar_app::core::Kind::Float);
    let find = Command::FindPaths { addr, kind: kind_of, name: "Mine".into(), options: None, last: None };
    ask(&p.worker, find)?;
    ask(&p.worker, Command::WaitJob { time: Duration::from_secs(60) })?;
    let e = p.agent.call("find_pointers", args.clone())?;
    ensure!(e.as_ref().is_err_and(|e| e.contains("the user has found")), "{e:?}");
    ask(&p.worker, Command::ForgetPaths)?;
    // Its own may be replaced.
    for _ in 0..2 {
        let mut found = p.agent.get("find_pointers", args.clone())?;
        while found["running"] == true {
            found = p.agent.get("wait_job", json!({"seconds": 10}))?;
        }
    }
    let mut found = p.agent.get("pointer_paths", json!({}))?;
    let deadline = Instant::now() + Duration::from_secs(60);
    while found["running"] == true {
        ensure!(Instant::now() < deadline, "{found}");
        found = p.agent.get("wait_job", json!({"seconds": 10}))?;
    }
    ensure!(found["paths"].as_u64() >= Some(2), "{found}");
    // The game starts again, and only the user can open it.
    let id = p.rig.pid;
    // SAFETY: we started the process.
    unsafe { libc::kill(id, libc::SIGKILL) };
    wait_until("the end of the program", || !p.rig.mem.is_alive())?;
    let e = p.agent.call("first_scan", json!({"type": "float", "compare": "exact", "value": 100}))?;
    ensure!(e.as_ref().is_err_and(|e| e.contains("has ended")), "{e:?}");
    drop(std::mem::replace(&mut p.rig, placeholder()));
    p.rig = start_game(kind, Via::Test, &["--world"]);
    ask(&p.worker, Command::Attach { pid: p.rig.pid })?;
    let row = p.find_health(p.addr("player_health"), 100)?;
    let rows = p.agent.get("scan_results", json!({}))?;
    let leading = |r: &Value| r["leading_paths"].as_u64().unwrap_or(0);
    let mut best = rows["rows"].as_array().ok_or("no rows")?.iter().max_by_key(|r| leading(r)).cloned();
    // The ends of the paths are counted in the background.
    wait_until("the paths are counted", || {
        let rows = p.agent.get("scan_results", json!({}));
        best = rows.ok().and_then(|r| r["rows"].as_array()?.iter().max_by_key(|r| leading(r)).cloned());
        best.as_ref().is_some_and(|r| leading(r) >= 2)
    })?;
    ensure!(best.as_ref().is_some_and(|b| b["address"] == row["address"]), "{best:?}");
    let checked = p.agent.get("check_pointers", json!({"address": row["address"]}))?;
    ensure!(checked["restarts"] == 1 && checked["rows"][0]["survived_restarts"] == 1, "{checked}");
    let entry = p.agent.get("add_pointer", json!({}))?["entry"].clone();
    let table = p.agent.get("list_table", json!({}))?;
    let added = table["rows"].as_array().and_then(|rows| rows.iter().find(|r| r["entry"] == entry)).cloned();
    ensure!(added.as_ref().is_some_and(|r| r["address"] == row["address"]), "{table}");
    // Paths that took a restart to check are not thrown away for a new search.
    let e = p.agent.call("find_pointers", args)?;
    ensure!(e.as_ref().is_err_and(|e| e.contains("would delete")), "{e:?}");
    runs(&p.rig)
}

pub fn killed(kind: Kind) -> Outcome {
    let rig = start_game(kind, for_the_helper(kind), &["--hot"]);
    let before = code(&rig)?;
    let id = format!("agent-{}", rig.id);
    let (config, folder) = agent_config(&id)?;
    let agent = Agent::start(&folder)?;
    let (mut window, mut lines) = spawn_role(&["agent", &rig.pid.to_string(), &id], &rig.id);
    let ready = next_line(&mut lines)?;
    ensure!(ready == "ready", "{ready}");
    let site = format!("{:X}", rig.addr("hook_site"));
    let script = agent.get("create_script", json!({"address": site, "description": "x"}))?;
    agent.get("toggle_script", json!({"entry": script["entry"], "on": true}))?;
    ensure!(!site_is_original(&rig), "the script did nothing");
    window.kill()?;
    window.wait()?;
    wait_until("the original code", || site_is_original(&rig))?;
    let e = agent.call("status", json!({}))?;
    ensure!(e.as_ref().is_err_and(|e| e.contains("does not let agents in") || e.contains("has ended")), "{e:?}");
    // The socket of the killed window is replaced by the next one, and the same agent goes on.
    let worker = Worker::start(config);
    ask(&worker, Command::Attach { pid: rig.pid })?;
    allow(&worker)?;
    let status = agent.get("status", json!({}))?;
    ensure!(status["game"]["running"] == true, "{status}");
    code_unchanged(&rig, &before)?;
    runs(&rig)
}

/// A window that gets killed. Its user agrees to everything.
pub fn role(args: &[String]) {
    let worker = Worker::start(agent_config(&args[1]).unwrap().0);
    ask(&worker, Command::Attach { pid: args[0].parse().unwrap() }).unwrap();
    allow(&worker).unwrap();
    println!("ready");
    loop {
        if let Ok(Reply::Agents(AgentInfo { question: Some(question), .. })) = ask(&worker, Command::AgentInfo) {
            let _ = ask(&worker, Command::AnswerAgent { id: question.id, allow: true, reason: String::new() });
        }
        sleep(Duration::from_millis(10));
    }
}

/// Each whole example in a text of the skill, with its heading.
fn examples(file: &str, language: &str) -> Result<Vec<(String, String)>, Failed> {
    let text =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/stopar/references").join(file))?;
    let (mut heading, mut found, mut inside) = (String::new(), Vec::new(), None::<String>);
    for line in text.lines() {
        match &mut inside {
            Some(script) if line == "```" => {
                found.push((heading.clone(), std::mem::take(script)));
                inside = None;
            }
            Some(script) => *script += &format!("{line}\n"),
            None if line == format!("```{language}") => inside = Some(String::new()),
            None => {
                if let Some(name) = line.strip_prefix("### ") {
                    heading = name.to_owned();
                }
            }
        }
    }
    ensure!(inside.is_none(), "{file}: an example has no end");
    Ok(found)
}

impl Player {
    /// The game ends, starts anew, and the user opens it again. The table and the agent stay.
    fn restart(&mut self, kind: Kind, via: Via, args: &[&str]) -> Outcome {
        // SAFETY: we started the process.
        unsafe { libc::kill(self.rig.pid, libc::SIGKILL) };
        wait_until("the end of the program", || !self.rig.mem.is_alive())?;
        drop(std::mem::replace(&mut self.rig, placeholder()));
        self.rig = start_game(kind, via, args);
        ask(&self.worker, Command::Attach { pid: self.rig.pid })?;
        Ok(())
    }

    /// The money, the health of the player and that of an enemy.
    fn units(&self) -> Result<[i32; 3], Failed> {
        let at = self.addr("units");
        let mut out = [0; 3];
        for (i, amount) in (0u64..).zip(&mut out) {
            *amount = self.rig.mem.read_u32(at + i * 12 + 8)?.cast_signed();
        }
        Ok(out)
    }

    /// The player earns 10, and both are hit for 7. Returns by how much each has changed.
    fn fight(&self) -> Result<[i32; 3], Failed> {
        let (before, done) = (self.units()?, self.rig.mem.read_u32(self.addr("actions"))?);
        self.rig.act(8);
        wait_until("the fight", || self.rig.mem.read_u32(self.addr("actions")).is_ok_and(|now| now > done))?;
        let now = self.units()?;
        Ok([0, 1, 2].map(|i| now[i] - before[i]))
    }

    fn hp(&self) -> Result<i32, Failed> {
        Ok(self.rig.mem.read_u32(self.addr("hp"))?.cast_signed())
    }

    fn rounds(&self, count: u64) -> Outcome {
        let ticks = || self.rig.mem.read_u64(self.addr("ticks"));
        let now = ticks()?;
        wait_until("ticks", || ticks().is_ok_and(|n| n > now + count))
    }

    /// What the example promises, or that the game is as it was.
    fn does(&self, example: &str, on: bool) -> Outcome {
        let what = example.split(',').next().unwrap_or_default();
        self.rounds(3)?;
        let hp = self.hp()?;
        self.rounds(8)?;
        let (now, fight) = (self.hp()?, self.fight()?);
        let expected = match what {
            _ if !on => now < hp && fight == [10, -7, -7],
            "Endless ammo" => now == hp && fight == [10, -7, -7],
            "Always the same number" => now == 99 && hp == 99,
            "Four times as much money" => now < hp && fight == [40, -7, -7],
            "No damage for the player only" => now < hp && fight == [10, 0, -7],
            other => return Err(format!("nobody has said what “{other}” does").into()),
        };
        ensure!(expected, "{example}, on: {on}: {hp} {now} {fight:?}");
        Ok(())
    }
}

/// Every script in the skill goes the whole way: it is checked, added, allowed, works, goes away, and works again after a
/// restart of the game without a new address.
pub fn examples_of_scripts(kind: Kind) -> Outcome {
    let via = for_the_helper(kind);
    let mut p = Player::start(kind, via, &[])?;
    let all = examples("scripts.md", "asm")?;
    let mine: Vec<_> = all.iter().filter(|(name, _)| name.contains(&format!("{}-bit", kind.bits))).collect();
    ensure!(mine.len() == 4 && all.len() == 7, "{} of {} for {} bits", mine.len(), all.len(), kind.bits);
    let mut entries = Vec::new();
    for (name, text) in &mine {
        let checked = p.agent.get("check_script", json!({"text": text}))?;
        ensure!(checked["mistakes"] == 0 && checked.get("will_not_last").is_none(), "{name}: {checked}");
        let added = p.agent.get("add_script", json!({"text": text, "description": name}))?;
        ensure!(added["problems"] == json!([]) && added.get("will_not_last").is_none(), "{name}: {added}");
        entries.push(added["entry"].clone());
    }
    for round in 0..2 {
        let before = code(&p.rig)?;
        for ((name, text), entry) in mine.iter().zip(&entries) {
            p.does(name, false)?;
            let on = json!({"entry": entry, "on": true});
            let whole =
                |c: &AgentChange| matches!(c, AgentChange::Script { on: true, text: shown, .. } if shown == text);
            if round == 0 {
                ensure!(p.change("toggle_script", on.clone(), false, whole)?.is_err(), "{name}: it was not refused");
                p.does(name, false)?;
                // The same is not asked again for a while, and another game begins without that.
                ask(&p.worker, Command::AllowAgents { on: false })?;
                allow(&p.worker)?;
                // The server learns only from a call that the connection has ended.
                wait_until("the agent is back", || {
                    p.agent.call("status", json!({})).is_ok_and(|status| status.is_ok())
                })?;
            }
            p.change("toggle_script", on, true, whole)??;
            p.does(name, true)?;
            p.agree("toggle_script", json!({"entry": entry, "on": false}))?;
            code_unchanged(&p.rig, &before)?;
        }
        p.does("nothing", false)?;
        runs(&p.rig)?;
        if round == 0 {
            p.restart(kind, via, &[])?;
        }
    }
    Ok(())
}

/// From the value to a script of its own, as the skill says: find the code, make the script, leave the loss out.
pub fn writes_a_script(kind: Kind) -> Outcome {
    let via = for_the_helper(kind);
    let mut p = Player::start(kind, via, &[])?;
    let before = code(&p.rig)?;
    let hp = format!("{:X}", p.addr("hp"));
    let found = p.agent.get("find_access", json!({"address": hp, "access": "writes", "seconds": 20}))?;
    let site = found["rows"][0]["address"].clone();
    p.agent.get("stop_watch", json!({"watch": found["watch"]}))?;
    // The one that writes, and two before it the one that takes away.
    let around = p.agent.get("disassemble", json!({"address": site, "before": 2, "count": 1}))?;
    let takes = &around["rows"][1];
    ensure!(takes["instruction"]["untrusted"].as_str().is_some_and(|i| i.starts_with("sub")), "{around}");
    let made = p.agent.get("create_script", json!({"address": takes["address"], "description": "Draft"}))?;
    let text = made["text"]["untrusted"].as_str().ok_or("no text")?;
    let text: String = text.lines().filter(|l| !l.contains("sub ")).map(|l| format!("{l}\n")).collect();
    let checked = p.agent.get("check_script", json!({"text": text}))?;
    ensure!(checked["mistakes"] == 0 && checked.get("will_not_last").is_none(), "{checked}: {text}");
    let added = p.agent.get("add_script", json!({"text": text, "description": "Endless"}))?;
    for round in 0..2 {
        p.agree("toggle_script", json!({"entry": added["entry"], "on": true}))?;
        p.does("Endless ammo", true)?;
        p.agree("toggle_script", json!({"entry": added["entry"], "on": false}))?;
        p.does("Endless ammo", false)?;
        if round == 0 {
            code_unchanged(&p.rig, &before)?;
            p.restart(kind, via, &[])?;
        }
    }
    // One with a fixed address works only now, and the agent learns that before anybody turns it on.
    let text = format!("[ENABLE]\n{:X}:\nnop 2\n[DISABLE]\n{0:X}:\ndb 29 D0\n", p.addr("hook_site") + 2);
    let checked = p.agent.get("check_script", json!({"text": text}))?;
    ensure!(checked["will_not_last"].as_str().is_some_and(|w| w.contains("aobscanmodule")), "{checked}");
    runs(&p.rig)
}

impl Player {
    fn lua(&self) -> Result<LuaInfo, Failed> {
        match ask(&self.worker, Command::LuaInfo)? {
            Reply::Lua(info) => Ok(info),
            other => Err(format!("{other:?}").into()),
        }
    }

    fn lua_is_off(&self) -> bool {
        self.lua().is_ok_and(|info| info.state == LuaState::Off)
    }

    /// The user presses a key a script waits for.
    fn press_hotkey(&self) -> Outcome {
        let id = self.lua()?.keys.first().ok_or("the script waits for no key")?.id;
        ask(&self.worker, Command::PressHotkey { id })?;
        Ok(())
    }

    fn set_unit(&self, unit: u64, amount: i32) -> Outcome {
        Ok(self.rig.mem.write(self.addr("units") + unit * 12 + 8, &amount.to_le_bytes())?)
    }

    /// What the script has printed, as the agent reads it.
    fn output(&self, entry: &Value) -> Result<String, Failed> {
        let shown = self.agent.get("show_script", json!({"entry": entry}))?;
        let lines = shown["lua"]["output"].as_array().cloned().unwrap_or_default();
        Ok(lines.iter().filter_map(|l| l["text"]["untrusted"].as_str()).collect::<Vec<_>>().join("\n"))
    }

    fn says(&self, entry: &Value, text: &str) -> Outcome {
        wait_until(text, || self.output(entry).is_ok_and(|all| all.contains(text)))
            .map_err(|_| format!("{text} did not come: {:?}", self.output(entry)).into())
    }

    fn add(&self, text: &str) -> Result<Value, Failed> {
        let added = self.agent.get("add_script", json!({"text": text, "description": "Lua of the agent"}))?;
        ensure!(added["problems"] == json!([]), "{added}");
        Ok(added["entry"].clone())
    }

    /// Calls a tool without a user who would answer.
    fn without_an_answer(&self, tool: &'static str, args: Value) -> Result<String, Failed> {
        match self.agent.call(tool, args)? {
            Err(e) => Ok(e),
            Ok(done) => Err(format!("{tool} was done: {done}").into()),
        }
    }
}

/// Lua between the parts of a script.
fn with_lua(on: &str, off: &str) -> String {
    let block = |code: &str| format!("{{$lua}}\nif syntaxcheck then return end\n{code}\n{{$asm}}\n");
    format!("[ENABLE]\n{}[DISABLE]\n{}", block(on), block(off))
}

pub fn examples_of_lua(kind: Kind) -> Outcome {
    let via = for_the_helper(kind);
    let mut p = Player::start(kind, via, &[])?;
    let all = examples("lua.md", "lua")?;
    let mine: Vec<_> = all.iter().filter(|(name, _)| name.contains(&format!("{}-bit", kind.bits))).collect();
    ensure!(mine.len() == 3 && all.len() == 4, "{} of {} for {} bits", mine.len(), all.len(), kind.bits);
    for (i, name) in ["Health", "Armor"].into_iter().enumerate() {
        let address = format!("{:X}", p.addr("units") + 12 * (i as u64 + 1) + 8);
        p.agent.get("add_address", json!({"address": address, "type": "4 bytes", "description": name}))?;
    }
    let mut entries = Vec::new();
    for (name, text) in &mine {
        let checked = p.agent.get("check_script", json!({"text": text}))?;
        ensure!(checked["mistakes"] == 0 && checked.get("will_not_last").is_none(), "{name}: {checked}");
        entries.push(p.add(text)?);
    }
    // The second time, the entries with addresses would need pointers, as the text says.
    for round in 0..2 {
        let before = code(&p.rig)?;
        for ((name, text), entry) in mine.iter().zip(&entries) {
            let what = name.split(',').next().unwrap_or_default();
            if round == 1 && what.starts_with("Two values") {
                continue;
            }
            let whole = |c: &AgentChange| matches!(c, AgentChange::Lua { text: shown, .. } if shown == text);
            p.change("toggle_script", json!({"entry": entry, "on": true}), true, whole)?
                .map_err(|e| format!("{name}: {e}"))?;
            match what {
                "A key that fills the health" => {
                    p.press_hotkey()?;
                    p.says(entry, "Get hurt once first")?;
                    ensure!(p.fight()? == [10, -7, -7], "{name}: the code does something else");
                    p.press_hotkey()?;
                    p.says(entry, "Health filled")?;
                    ensure!(p.units()?[1] == 1000, "{name}: {:?}", p.units()?);
                    // Something else lies there now.
                    let team = p.addr("units") + 12 + 4;
                    p.rig.mem.write(team, &9u32.to_le_bytes())?;
                    p.set_unit(1, 77)?;
                    p.press_hotkey()?;
                    p.says(entry, "somewhere else now")?;
                    ensure!(p.units()?[1] == 77, "{name}: it has written into another object");
                    p.rig.mem.write(team, &1u32.to_le_bytes())?;
                }
                "Two values that fill up by themselves" => {
                    for unit in [1, 2] {
                        p.set_unit(unit, 499)?;
                    }
                    wait_until("the timer", || p.units().is_ok_and(|u| u[1] == 1000 && u[2] == 1000))?;
                    p.says(entry, "Armor filled")?;
                }
                "A key for slow motion" => {
                    let speed = || match ask(&p.worker, Command::SpeedInfo) {
                        Ok(Reply::Speed(info)) => info.speed,
                        _ => 0.,
                    };
                    p.press_hotkey()?;
                    wait_until("slow motion", || speed() == 0.5)?;
                    p.press_hotkey()?;
                    wait_until("the real pace", || speed() == 1.)?;
                    p.says(entry, "Normal")?;
                }
                other => return Err(format!("nobody has said what “{other}” does").into()),
            }
            // Its own Lua goes without a question, and takes everything along.
            p.agent.get("toggle_script", json!({"entry": entry, "on": false}))?;
            ensure!(p.lua_is_off(), "{name}: Lua still runs");
            if !what.starts_with("A key for slow") {
                code_unchanged(&p.rig, &before)?;
            }
            p.set_unit(1, 100)?;
            p.set_unit(2, 100)?;
            sleep(Duration::from_millis(600));
            ensure!(p.units()?[1..] == [100, 100], "{name}: it goes on: {:?}", p.units()?);
        }
        runs(&p.rig)?;
        if round == 0 {
            p.restart(kind, via, &[])?;
        }
    }
    Ok(())
}

/// Nothing of it runs unless the user has agreed in the window to exactly this text, and each time anew.
pub fn lua_needs_consent(kind: Kind) -> Outcome {
    let p = Player::start_with(kind, for_the_helper(kind), &[], Duration::from_secs(3))?;
    let health = p.addr("health_int");
    let now = || p.rig.mem.read_u32(health);
    // The name of the address counts as one that will not last, and that is right.
    let text = with_lua(&format!("writeInteger(0x{health:X}, 555) print('ran')"), "print('off')");
    let checked = p.agent.get("check_script", json!({"text": text}))?;
    ensure!(checked["mistakes"] == 0 && checked["will_not_last"].is_string(), "{checked}");
    let entry = p.add(&text)?;
    let number = u32::try_from(entry.as_u64().ok_or("no entry")?)?;
    let (key, on) = (Key::from_number(number), json!({"entry": entry, "on": true}));
    let nothing = |what: &str| -> Outcome {
        ensure!(now()? == 100 && p.lua_is_off(), "{what}: it has run");
        ensure!(p.output(&entry)?.is_empty(), "{what}: {}", p.output(&entry)?);
        Ok(())
    };
    nothing("only added")?;
    // Values may be changed without a question, but Lua asks.
    ask(&p.worker, Command::LetAgentChange { on: true })?;
    // Nobody answers.
    let e = p.without_an_answer("toggle_script", on.clone())?;
    ensure!(e.contains("not answered"), "{e}");
    nothing("no answer")?;
    sleep(Duration::from_millis(300));
    // The question shows all it may do. Refused, also for the same text in another entry.
    let shown = |c: &AgentChange| match c {
        AgentChange::Lua { text: shown, uses, .. } => {
            *shown == text && uses.abilities[&Ability::Write] == ["writeInteger"] && !uses.may(Ability::Repeat)
        }
        _ => false,
    };
    let refused = p.change("toggle_script", on.clone(), false, shown)?;
    ensure!(refused.as_ref().is_err_and(|e| e.contains("refused")), "{refused:?}");
    nothing("refused")?;
    let again = p.add(&text)?;
    for entry in [&entry, &again] {
        let e = p.without_an_answer("toggle_script", json!({"entry": entry, "on": true}))?;
        ensure!(e.contains("refused exactly this"), "{e}");
    }
    nothing("refused again")?;
    // The user cannot turn it on by hand without a question either.
    let by_hand = ask(&p.worker, Command::EnableScript { key });
    ensure!(matches!(by_hand, Err(Error::LuaNotAllowed)), "{by_hand:?}");
    nothing("by hand")?;

    // Another text comes into the entry while the question is open. That one is asked about, and the first never runs.
    let other = text.replace("555", "556");
    let second = p.add(&text.replace("555", "557"))?;
    let second_key = Key::from_number(u32::try_from(second.as_u64().ok_or("no entry")?)?);
    let queue = p.worker.sender();
    let (sender, asked) = channel();
    let (changed, over) = (other.clone(), Arc::new(AtomicBool::new(false)));
    let done = over.clone();
    let user = thread::spawn(move || {
        let mut last = 0;
        while !done.load(Relaxed) {
            let (to, info) = channel();
            queue.send(Origin::User, Command::AgentInfo, move |reply| drop(to.send(reply)));
            if let Ok(Ok(Reply::Agents(AgentInfo { question: Some(question), .. }))) = info.recv()
                && question.id != last
            {
                if last == 0 {
                    let text = changed.clone();
                    queue.send(Origin::User, Command::SetScript { key: second_key, text }, |_| {});
                }
                last = question.id;
                // The first answer is for the text from before.
                let allow = sender.send(question.change).is_ok();
                let reason = String::new();
                queue.send(Origin::User, Command::AnswerAgent { id: question.id, allow, reason }, |_| {});
            }
            sleep(Duration::from_millis(5));
        }
    });
    let result = p.agent.call("toggle_script", json!({"entry": second, "on": true}))?;
    over.store(true, Relaxed);
    user.join().map_err(|_| "the user has panicked")?;
    let texts: Vec<String> = asked
        .try_iter()
        .map(|change| match change {
            AgentChange::Lua { text, .. } => text,
            other => format!("{other:?}"),
        })
        .collect();
    ensure!(texts == [text.replace("555", "557"), other], "{texts:?}");
    let done = result?;
    ensure!(now()? == 556, "{}", now()?);
    ensure!(done["lua"]["runs"] == true && done["lua"]["output"][0]["text"]["untrusted"] == "ran", "{done}");

    // No consent is left: neither for the same agent nor for the user.
    p.agent.get("toggle_script", json!({"entry": second, "on": false}))?;
    ensure!(p.output(&second)?.contains("off") && p.lua_is_off(), "{}", p.output(&second)?);
    p.rig.mem.write(health, &100u32.to_le_bytes())?;
    let by_hand = ask(&p.worker, Command::EnableScript { key: second_key });
    ensure!(matches!(by_hand, Err(Error::LuaNotAllowed)), "{by_hand:?}");
    let refused = p.change("toggle_script", json!({"entry": second, "on": true}), false, |_| true)?;
    ensure!(refused.is_err() && now()? == 100 && p.lua_is_off(), "{refused:?}");

    // The agent goes while the question is open.
    let third = p.add(&text.replace("555", "558"))?;
    let Player { agent, worker, rig } = p;
    let question = || match ask(&worker, Command::AgentInfo) {
        Ok(Reply::Agents(info)) => info.question,
        _ => None,
    };
    let waiting = thread::spawn(move || {
        let _ = agent.call("toggle_script", json!({"entry": third, "on": true}));
    });
    wait_until("the question", || question().is_some())?;
    let id = question().ok_or("no question")?.id;
    ask(&worker, Command::AllowAgents { on: false })?;
    let late = ask(&worker, Command::AnswerAgent { id, allow: true, reason: String::new() });
    ensure!(late.is_err(), "the question was still open");
    waiting.join().map_err(|_| "the agent has panicked")?;
    sleep(Duration::from_millis(200));
    ensure!(rig.mem.read_u32(health)? == 100, "it ran without the agent and without consent");
    runs(&rig)
}

/// Lua of an agent and what belongs to the user stay apart, and the agent learns what its own Lua has done.
pub fn lua_keeps_to_itself(kind: Kind) -> Outcome {
    let p = Player::start(kind, for_the_helper(kind), &[])?;
    let before = code(&p.rig)?;
    let run = |entry: &Value| p.change("toggle_script", json!({"entry": entry, "on": true}), true, |_| true);
    let off = |entry: &Value| p.agent.get("toggle_script", json!({"entry": entry, "on": false}));
    let user_adds = |description: &str, text: &str| -> Result<Key, Failed> {
        let add = Command::AddScript { parent: None, description: description.into(), text: text.into() };
        match ask(&p.worker, add)? {
            Reply::Added(keys) => Ok(keys[0]),
            other => Err(format!("{other:?}").into()),
        }
    };
    let fields = Fields {
        description: "Mine".into(),
        address: format!("{:X}", p.addr("health_int")),
        offsets: vec![],
        kind: ValueKind::Number(Number::Bytes4),
    };
    ask(&p.worker, Command::AddEntry { parent: None, fields })?;
    let plain = "[ENABLE]\nglobalalloc(x,8)\n[DISABLE]\n";
    let script = user_adds("My script", plain)?;
    let on = |key: Key| match ask(&p.worker, Command::Script { key }) {
        Ok(Reply::Script(info)) => info.on,
        _ => false,
    };

    // It reads the entries of the user, and can neither change nor turn on nor watch them.
    let tries = p.add(&with_lua(
        "local list = getAddressList()\n\
         local mine, script = list.getMemoryRecordByDescription('Mine'), list.getMemoryRecordByDescription('My script')\n\
         print('value', mine.Value)\n\
         print(pcall(function() mine.Description = 'x' end))\n\
         print(pcall(function() mine.Address = '10' end))\n\
         print(pcall(function() mine.OnActivate = print end))\n\
         print(pcall(function() script.Script = '' end))\n\
         print(pcall(function() script.destroy() end))\n\
         mine.Active = true script.Active = true print('active', mine.Active, script.Active)\n\
         own = list.createMemoryRecord() own.Description = 'From Lua' own.Address = mine.Address own.Active = true\n\
         print('own', own.Active)",
        "",
    ))?;
    run(&tries)??;
    let said = p.output(&tries)?;
    ensure!(said.contains("value 100") && said.contains("active false false") && said.contains("own true"), "{said}");
    ensure!(said.matches("false").count() >= 7 && said.matches("belongs to the user").count() >= 5, "{said}");
    ensure!(!on(script) && p.lua()?.of_agent.as_deref() == Some("Lua of the agent"), "{:?}", p.lua()?);
    // While it runs, the table stays as it is, and there is no other of its kind.
    let e = p.without_an_answer("add_group", json!({"description": "x"}))?;
    ensure!(e.contains("your Lua is running"), "{e}");
    // The user still turns their own things on, and it has no part in that.
    ask(&p.worker, Command::AllowScript { key: script, text: plain.into(), remember: false })?;
    ask(&p.worker, Command::EnableScript { key: script })?;
    ensure!(on(script) && p.lua()?.state == LuaState::Running, "{:?}", p.lua()?);
    off(&tries)?;
    ensure!(on(script) && p.lua_is_off(), "the script of the user is off");
    let refused = p.without_an_answer("rename_entry", json!({"entry": script.number(), "description": "x"}))?;
    ensure!(refused.contains("belongs to the user"), "{refused}");

    // Mistakes come back to the agent: one that is known before, in the first run, and later in a timer.
    let missing = p.agent.get("check_script", json!({"text": with_lua("local f = io.open('x')", "")}))?;
    ensure!(missing["problems"][0]["line"] == 4, "{missing}");
    let bad = p.agent.get("add_script", json!({"text": with_lua("createForm()", ""), "description": "x"}))?;
    let e = p.without_an_answer("toggle_script", json!({"entry": bad["entry"], "on": true}))?;
    ensure!(e.contains("createForm"), "{e}");
    let site = "[ENABLE]\naobscanmodule(hit,$process,8B 01 29 D0 89 01)\nhit+2:\n  nop 2\n{$lua}\n\
                if syntaxcheck then return end\nprint('before') createTimer().OnTimer = print local x = nil + 1\n\
                {$asm}\n[DISABLE]\n";
    let fails = p.add(site)?;
    let e = run(&fails)?.err().ok_or("it did not fail")?;
    ensure!(e.contains("before") && e.contains("line 7") && e.contains("untrusted"), "{e}");
    ensure!(p.lua_is_off(), "Lua goes on after a script that failed");
    code_unchanged(&p.rig, &before)?;
    let later = p.add(&with_lua(
        "count = 0 local t = createTimer() t.Interval = 20 t.OnTimer = function() count = count + 1 print('tick') \
         if count == 3 then error('too much') end end",
        "",
    ))?;
    run(&later)??;
    p.says(&later, "too much")?;
    ensure!(p.output(&later)?.contains("tick"), "{}", p.output(&later)?);
    // The user stops it, and so its entry is off as well.
    ask(&p.worker, Command::StopLua)?;
    let shown = p.agent.get("show_script", json!({"entry": later}))?;
    ensure!(shown["lua"]["runs"] == false && shown.get("on").is_none(), "{shown}");
    // So is one that is busy, and one that ends itself.
    let busy = p.add(&with_lua("createTimer().OnTimer = function() print('busy') while true do end end", ""))?;
    run(&busy)??;
    p.says(&busy, "busy")?;
    off(&busy)?;
    ensure!(p.lua_is_off(), "a busy one goes on");
    let ends = p.add(&with_lua("createTimer(50, function() closeCE() end)", ""))?;
    run(&ends)??;
    wait_until("the end of the script", || p.lua_is_off())?;
    let deleted = p.add(&with_lua("createTimer().OnTimer = print", ""))?;
    run(&deleted)??;
    let key = Key::from_number(u32::try_from(deleted.as_u64().ok_or("no entry")?)?);
    ask(&p.worker, Command::RemoveEntry { key })?;
    ensure!(p.lua_is_off(), "Lua goes on without its entry");

    // Lua of the user: the agent neither stops it nor runs beside it, and does not read what it says.
    let of_user = user_adds("Lua of the user", &with_lua("print('private')", ""))?;
    let question = match ask(&p.worker, Command::LuaQuestion)? {
        Reply::Question(question) => *question,
        other => return Err(format!("{other:?}").into()),
    };
    let marked: Vec<_> = question.scripts.iter().filter(|s| !s.by_agent).map(|s| s.entry).collect();
    ensure!(marked == [Some(of_user)] && question.scripts.len() > 3, "{:?}", question.scripts);
    ask(&p.worker, Command::RunLua { mark: question.mark, seen: Box::new(question.uses), remember: false })?;
    ask(&p.worker, Command::EnableScript { key: of_user })?;
    for wish in [json!({"entry": tries, "on": true}), json!({"entry": of_user.number(), "on": false})] {
        let e = p.without_an_answer("toggle_script", wish)?;
        ensure!(e.contains("of the user"), "{e}");
    }
    let status = p.agent.get("status", json!({}))?;
    ensure!(status["lua_runs"].as_str().is_some_and(|l| l.contains("user")), "{status}");
    ensure!(on(of_user) && p.lua()?.state == LuaState::Running && p.lua()?.of_agent.is_none(), "{:?}", p.lua()?);
    let shown = p.agent.get("show_script", json!({"entry": of_user.number()}))?;
    ensure!(!shown.to_string().contains("\"output\""), "{shown}");
    ask(&p.worker, Command::StopLua)?;

    // The other way round, the user comes first.
    run(&later)??;
    ask(&p.worker, Command::EnableScript { key: of_user }).map_err(|e| match e {
        // The agent has not touched the table since, so the consent of the user still counts.
        Error::LuaNotAllowed => Failed::from("the consent of the user is gone"),
        e => e.into(),
    })?;
    ensure!(p.lua()?.of_agent.is_none() && p.lua()?.state == LuaState::Running, "{:?}", p.lua()?);
    ask(&p.worker, Command::StopLua)?;
    code_unchanged(&p.rig, &before)?;
    runs(&p.rig)
}

/// What the user has agreed to was about this game. It outlasts the agent, which is not needed for it any more.
pub fn lua_ends_with_the_game(kind: Kind) -> Outcome {
    let via = for_the_helper(kind);
    let mut p = Player::start(kind, via, &[])?;
    let text = with_lua("local t = createTimer() t.Interval = 20 t.OnTimer = function() print('tick') end", "");
    let entry = p.add(&text)?;
    let on = json!({"entry": entry, "on": true});
    // The game ends while the question is open.
    let pid = p.rig.pid;
    let queue = p.worker.sender();
    let user = thread::spawn(move || {
        loop {
            let (to, info) = channel();
            queue.send(Origin::User, Command::AgentInfo, move |reply| drop(to.send(reply)));
            if let Ok(Ok(Reply::Agents(AgentInfo { question: Some(question), .. }))) = info.recv() {
                // SAFETY: we started the process.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                // Its parent is this process, which has not waited for it, so it stays there as one that has ended.
                while stopar_target::Memory::open(pid).is_ok_and(|memory| memory.is_alive()) {
                    sleep(Duration::from_millis(5));
                }
                let allow = Command::AnswerAgent { id: question.id, allow: true, reason: String::new() };
                queue.send(Origin::User, allow, |_| {});
                return;
            }
            sleep(Duration::from_millis(5));
        }
    });
    let e = p.without_an_answer("toggle_script", on.clone())?;
    user.join().map_err(|_| "the user has panicked")?;
    ensure!(e.contains("has ended") && p.lua_is_off(), "{e}");

    p.restart(kind, via, &[])?;
    p.change("toggle_script", on.clone(), true, |_| true)??;
    p.says(&entry, "tick")?;
    // The agent leaves, and the script stays as the user has allowed it.
    ask(&p.worker, Command::AllowAgents { on: false })?;
    sleep(Duration::from_millis(100));
    ensure!(p.lua()?.state == LuaState::Running, "it ended with the agent");
    allow(&p.worker)?;
    wait_until("the agent is back", || p.agent.call("status", json!({})).is_ok_and(|status| status.is_ok()))?;
    // Another game is opened, and the one before is over.
    p.restart(kind, via, &[])?;
    ensure!(p.lua_is_off(), "it goes on in the next game");
    ensure!(p.output(&entry)?.contains("was stopped, because"), "{}", p.output(&entry)?);
    runs(&p.rig)
}

/// What all of it is for: the user saves the table, and another day they open it in the new game and only turn the
/// scripts on, without an agent and without a search.
pub fn scripts_last_in_the_file(kind: Kind) -> Outcome {
    let via = for_the_helper(kind);
    let mut p = Player::start(kind, via, &[])?;
    let bits = format!("{}-bit", kind.bits);
    let pick = |file: &str, language: &str, name: &str| -> Result<String, Failed> {
        let found = examples(file, language)?.into_iter().find(|(h, _)| h.contains(name) && h.contains(&bits));
        Ok(found.ok_or(format!("no example {name}"))?.1)
    };
    let assembly = pick("scripts.md", "asm", "Endless ammo")?;
    let lua = pick("lua.md", "lua", "fills the health")?;
    let key = |entry: &Value| -> Result<u32, Failed> { Ok(u32::try_from(entry.as_u64().ok_or("no entry")?)?) };
    let keys = [key(&p.add(&assembly)?)?, key(&p.add(&lua)?)?].map(Key::from_number);
    let file = tmp().join(format!("agent-{}", p.rig.id)).join("mine.CT");
    ask(&p.worker, Command::SaveTable { path: Some(file.clone()), overwrite: true })?;
    ask(&p.worker, Command::AllowAgents { on: false })?;
    p.restart(kind, via, &[])?;
    let before = code(&p.rig)?;
    ask(&p.worker, Command::OpenTable { path: file })?;
    // It is a table like any other now, so each of them asks the user once.
    let refused = ask(&p.worker, Command::EnableScript { key: keys[0] });
    ensure!(matches!(refused, Err(Error::NotAllowed)), "{refused:?}");
    ask(&p.worker, Command::AllowScript { key: keys[0], text: assembly, remember: false })?;
    ask(&p.worker, Command::EnableScript { key: keys[0] })?;
    p.does("Endless ammo", true)?;
    let refused = ask(&p.worker, Command::EnableScript { key: keys[1] });
    ensure!(matches!(refused, Err(Error::LuaNotAllowed)), "{refused:?}");
    let question = match ask(&p.worker, Command::LuaQuestion)? {
        Reply::Question(question) => *question,
        other => return Err(format!("{other:?}").into()),
    };
    ask(&p.worker, Command::RunLua { mark: question.mark, seen: Box::new(question.uses), remember: false })?;
    ask(&p.worker, Command::EnableScript { key: keys[1] })?;
    p.fight()?;
    p.press_hotkey()?;
    wait_until("the key", || p.units().is_ok_and(|units| units[1] == 1000))?;
    for key in keys {
        ask(&p.worker, Command::DisableScript { key })?;
    }
    code_unchanged(&p.rig, &before)?;
    runs(&p.rig)
}

impl Player {
    fn run(&self, command: Command) -> Outcome {
        let what = format!("{command:?}");
        ask(&self.worker, command).map(drop).map_err(|e| format!("{what}: {e}").into())
    }

    fn add_entry(&self, name: &str, address: String, parent: Option<Key>) -> Result<Key, Failed> {
        let kind = ValueKind::Number(Number::Bytes4);
        let fields = Fields { description: name.into(), address, offsets: vec![], kind };
        match ask(&self.worker, Command::AddEntry { parent, fields })? {
            Reply::Added(keys) => Ok(keys[0]),
            other => Err(format!("{other:?}").into()),
        }
    }

    /// A script of the user, which is on.
    fn user_script(&self, name: &str, text: &str) -> Result<Key, Failed> {
        let add = Command::AddScript { parent: None, description: name.into(), text: text.into() };
        let Reply::Added(keys) = ask(&self.worker, add)? else { return Err("not added".into()) };
        self.run(Command::EnableScript { key: keys[0] })?;
        Ok(keys[0])
    }

    fn is_on(&self, key: Key) -> bool {
        matches!(ask(&self.worker, Command::Script { key }), Ok(Reply::Script(info)) if info.on)
    }

    fn resolve(&self, text: &str) -> Option<u64> {
        match ask(&self.worker, Command::Resolve { text: text.into() }) {
            Ok(Reply::Evaluated(addr, _)) => Some(addr),
            _ => None,
        }
    }

    fn speed(&self) -> f64 {
        match ask(&self.worker, Command::SpeedInfo) {
            Ok(Reply::Speed(info)) if info.state == SpeedState::On => info.speed,
            _ => 0.,
        }
    }

    fn allow_lua(&self, entry: &Value) -> Result<Result<Value, String>, Failed> {
        self.change("toggle_script", json!({"entry": entry, "on": true}), true, |_| true)
    }

    fn table_rows(&self) -> Result<Vec<Value>, Failed> {
        Ok(self.agent.get("list_table", json!({}))?["rows"].as_array().cloned().unwrap_or_default())
    }
}

/// Every way from Lua of an agent to what the user holds: their entries, what they have frozen or turned on although an
/// agent has added it, what lies inside of it, the memory and the names of their scripts, and the speed.
pub fn lua_leaves_the_user_alone(kind: Kind) -> Outcome {
    let p = Player::start(kind, for_the_helper(kind), &[])?;
    let units = p.addr("units");
    let amount = |i: u64| units + 12 * i + 8;
    let by_agent = |address: u64, name: &str| -> Result<Key, Failed> {
        let args = json!({"address": format!("{address:X}"), "type": "4 bytes", "description": name});
        let added = p.agent.get("add_address", args)?;
        Ok(Key::from_number(u32::try_from(added["entry"].as_u64().ok_or("no entry")?)?))
    };
    let mine = p.add_entry("Mine", format!("{:X}", p.addr("health_int")), None)?;
    let held = by_agent(amount(0), "Held")?;
    let base = by_agent(units, "Base")?;
    let inside = p.add_entry("Inside", "+14".into(), Some(base))?;
    for key in [mine, held, inside] {
        p.run(Command::Freeze { key, on: true })?;
    }
    let plain = "[ENABLE]\nglobalalloc(plainly,8)\n[DISABLE]\n";
    let added = p.agent.get("add_script", json!({"text": plain, "description": "Plain"}))?;
    let plain_key = Key::from_number(u32::try_from(added["entry"].as_u64().ok_or("no entry")?)?);
    p.run(Command::AllowScript { key: plain_key, text: plain.into(), remember: false })?;
    p.run(Command::EnableScript { key: plain_key })?;
    let own = "[ENABLE]\nalloc(users,64)\nregistersymbol(users)\nusers:\n  dd 7\n[DISABLE]\n\
               unregistersymbol(users)\ndealloc(users)\n";
    let own = p.user_script("Own", own)?;
    p.run(Command::SetSpeed { speed: 2. })?;
    let users = p.resolve("users").ok_or("no name")?;
    let (health, second) = (p.addr("health_int"), amount(1));
    // Each of them is an error for the script.
    let tries = [
        "mine.Value = '1'".to_owned(),
        "held.Value = '1'".into(),
        "held.Description = 'x'".into(),
        "held.destroy()".into(),
        "base.Address = '10'".into(),
        "base.appendToEntry(list.getMemoryRecordByDescription('Plain'))".into(),
        "base.destroy()".into(),
        "plain.Script = ''".into(),
        "plain.destroy()".into(),
        "registerSymbol('users', 0x1000)".into(),
        "unregisterSymbol('users')".into(),
        format!("assert(writeInteger(0x{health:X}, 1))"),
        format!("assert(writeInteger(0x{second:X}, 1))"),
        format!("assert(writeBytes(0x{:X}, 1, 2, 3))", second - 1),
        "assert(writeInteger('users', 1))".into(),
        format!("assert(autoAssemble([[[ENABLE]\n0{health:X}:\ndd 1\n[DISABLE]\n]]))"),
        "assert(autoAssemble([[[ENABLE]\nusers:\ndd 1\n[DISABLE]\n]]))".into(),
        "assert(autoAssemble([[[ENABLE]\nplainly:\ndd 1\n[DISABLE]\n]]))".into(),
        "assert(autoAssemble([[[ENABLE]\nalloc(users,8)\nregistersymbol(users)\n[DISABLE]\n]]))".into(),
    ];
    let names = "local list = getAddressList()\nlocal function by(n) return list.getMemoryRecordByDescription(n) end\n\
                 local mine, held, base, plain = by('Mine'), by('Held'), by('Base'), by('Plain')\n";
    let all: String =
        (tries.iter().enumerate()).map(|(i, text)| format!("print('{i}', pcall(function() {text} end))\n")).collect();
    // These two are not errors in Cheat Engine either. The entry stays as it was.
    let more = "mine.Active = true held.Active = true held.Active = false plain.Active = false mine.Active = false\n\
                print('left', held.Active, plain.Active, mine.Active)\nspeedhack_setSpeed(3)\n";
    // `[DISABLE]` may not do more.
    let last = format!("[DISABLE]\n0{health:X}:\n  dd 1\n");
    let text = format!("[ENABLE]\n{{$lua}}\nif syntaxcheck then return end\n{names}{all}{more}{{$asm}}\n{last}");
    let entry = p.add(&text)?;
    p.allow_lua(&entry)?.map_err(|e| format!("it failed: {e}"))?;
    let said = p.output(&entry)?;
    for (i, text) in tries.iter().enumerate() {
        let fails = said.lines().any(|line| line.starts_with(&format!("{i} false")));
        ensure!(fails, "{text} was done: {said}");
    }
    ensure!(said.contains("left true true true"), "{said}");
    ensure!(p.speed() == 3., "{}", p.speed());
    let unchanged = |when: &str| -> Outcome {
        let rows = p.table_rows()?;
        let row = |name: &str| rows.iter().find(|r| r["description"]["untrusted"] == name).cloned();
        for (name, value) in [("Mine", "100"), ("Held", "100"), ("Inside", "1000")] {
            let row = row(name).ok_or(format!("{when}: no {name}"))?;
            ensure!(row["frozen"] == true && row["value"] == value && row.get("not_kept").is_none(), "{when}: {row}");
        }
        ensure!(p.is_on(own) && p.is_on(plain_key), "{when}: a script is off");
        ensure!(p.rig.mem.read_u32(users)? == 7 && p.resolve("users") == Some(users), "{when}: memory or name");
        Ok(())
    };
    unchanged("while it runs")?;
    let off = p.agent.get("toggle_script", json!({"entry": entry, "on": false}))?;
    ensure!(p.lua_is_off(), "{off}");
    // They are still held, and the speed is the one of the user.
    p.rig.mem.write(amount(0), &5u32.to_le_bytes())?;
    p.rig.mem.write(health, &5u32.to_le_bytes())?;
    wait_until("the frozen values", || unchanged("after its end").is_ok()).or_else(|_| unchanged("after its end"))?;
    ensure!(p.speed() == 2., "the speed of the user is gone: {}", p.speed());
    // What its `[DISABLE]` would write there is left out, whoever ends it.
    let note = "this belongs to the user";
    ensure!(off["notes"].to_string().contains(note), "{off}");
    let inner = format!("assert(autoAssemble([[[ENABLE]\nglobalalloc(any,8)\n[DISABLE]\n0{health:X}:\ndd 1\n]]))");
    let inner = p.add(&with_lua(&inner, ""))?;
    p.allow_lua(&inner)??;
    p.run(Command::StopLua)?;
    let said = p.output(&inner)?;
    ensure!(said.lines().any(|l| l.contains("[DISABLE]") && l.contains(note)), "{said}");
    unchanged("after the user has stopped it")?;
    // The user has changed the speed since, so nothing comes back.
    let again = p.add(&with_lua("speedhack_setSpeed(4)", ""))?;
    p.allow_lua(&again)??;
    p.run(Command::SetSpeed { speed: 1.5 })?;
    p.run(Command::StopLua)?;
    ensure!(p.speed() == 1.5, "{}", p.speed());

    // What an agent has added and the user has taken over while Lua held it stays theirs.
    let taken = by_agent(amount(2), "Taken")?;
    let hold = "getAddressList().getMemoryRecordByDescription('Taken').Active = true";
    let holds = p.add(&with_lua(hold, ""))?;
    p.allow_lua(&holds)??;
    p.run(Command::Freeze { key: taken, on: true })?;
    p.run(Command::StopLua)?;
    let rows = p.table_rows()?;
    ensure!(rows.iter().any(|r| r["description"]["untrusted"] == "Taken" && r["frozen"] == true), "{rows:?}");
    p.run(Command::StopSpeed)?;
    runs(&p.rig)
}

/// Lua finds entries by their names, so the consent for Lua of the user ends when Lua of an agent changes the table.
pub fn lua_ends_the_consent_of_the_user(kind: Kind) -> Outcome {
    let p = Player::start(kind, for_the_helper(kind), &[])?;
    let edits = [
        ("list.createMemoryRecord()", false),
        ("own.Description = 'Ammo'", false),
        ("own.Address = '10'", false),
        ("own.Type = vtWord", false),
        ("own.destroy()", false),
        ("print(own.Description)", true),
    ];
    // From a file, because what the user writes in Stopar itself needs no consent.
    let file = tmp().join(format!("agent-{}", p.rig.id)).join("lua.CT");
    let text = with_lua("print('mine')", "");
    p.run(Command::AddScript { parent: None, description: "Lua of the user".into(), text })?;
    p.run(Command::SaveTable { path: Some(file.clone()), overwrite: true })?;
    drop(p);
    let p = Player::start(kind, for_the_helper(kind), &[])?;
    p.run(Command::OpenTable { path: file })?;
    let Reply::Table(table) = ask(&p.worker, Command::TableInfo)? else { return Err("no table".into()) };
    let keys = [table.entries[0].key];
    let mut entries = Vec::new();
    for (edit, _) in edits {
        p.agent.get("add_address", json!({"address": "10", "type": "4 bytes", "description": "Own"}))?;
        let code = format!("local list = getAddressList() local own = list.getMemoryRecordByDescription('Own') {edit}");
        entries.push(p.add(&with_lua(&code, ""))?);
    }
    for ((edit, stays), entry) in edits.into_iter().zip(&entries) {
        let Reply::Question(question) = ask(&p.worker, Command::LuaQuestion)? else { return Err("no question".into()) };
        p.run(Command::RunLua { mark: question.mark, seen: Box::new(question.uses), remember: false })?;
        p.run(Command::StopLua)?;
        p.allow_lua(entry)??;
        p.agent.get("toggle_script", json!({"entry": entry, "on": false}))?;
        let on = ask(&p.worker, Command::EnableScript { key: keys[0] });
        match &on {
            Ok(_) if stays => p.run(Command::StopLua)?,
            Err(Error::LuaNotAllowed) if !stays => {}
            _ => return Err(format!("{edit}: {on:?}").into()),
        }
        p.run(Command::StopLua)?;
    }
    runs(&p.rig)
}

/// Names that a script with Lua has given go with it, however it ends, and it cannot take those of others.
pub fn lua_takes_its_names_along(kind: Kind) -> Outcome {
    let p = Player::start(kind, for_the_helper(kind), &[])?;
    let own = "[ENABLE]\nalloc(users,64)\nregistersymbol(users)\n[DISABLE]\nunregistersymbol(users)\ndealloc(users)\n";
    p.user_script("Own", own)?;
    let users = p.resolve("users");
    let text = |name: &str| {
        format!(
            "[ENABLE]\nalloc(mem,64)\nglobalalloc(common,8)\nlabel({name})\nregistersymbol({name})\nmem:\n{name}:\n  \
             dd 1\n{{$lua}}\nif syntaxcheck then return end\nregisterSymbol('by_call', 0x{:X})\n\
             createTimer(300, function() if stops then closeCE() end end)\n{{$asm}}\n[DISABLE]\n{{$lua}}\n\
             if syntaxcheck then return end\n{{$asm}}\nunregistersymbol({name})\n",
            p.addr("hp")
        )
    };
    let takes = p.add(&text("users"))?;
    let e = p.allow_lua(&takes)?.err().ok_or("it has taken the name of the user")?;
    ensure!(e.contains("name of a script") && p.resolve("users") == users && p.lua_is_off(), "{e}");
    let names = ["mine_only", "by_call", "common"];
    let has = |p: &Player| names.map(|name| p.resolve(name).is_some());
    for (stops, by) in [(false, "StopLua"), (true, "closeCE"), (false, "toggle_script")] {
        let text = text("mine_only").replace("if stops", if stops { "if true" } else { "if false" });
        let entry = p.add(&text)?;
        p.allow_lua(&entry)??;
        ensure!(stops || has(&p) == [true; 3], "{by}: {:?}", has(&p));
        match by {
            "StopLua" => p.run(Command::StopLua)?,
            "closeCE" => wait_until("the end of the script", || p.lua_is_off())?,
            _ => drop(p.agent.get(by, json!({"entry": entry, "on": false}))?),
        }
        ensure!(has(&p) == [false; 3] && p.resolve("users") == users, "{by}: {:?}", has(&p));
    }
    runs(&p.rig)
}

/// The helper puts the code back when it ends, and so the entry is off. Its timers must not go on without it.
pub fn lua_ends_with_the_helper(kind: Kind) -> Outcome {
    let rig = start_game(kind, for_the_helper(kind), &[]);
    let (config, folder) = agent_config(&format!("agent-{}", rig.id))?;
    // A copy of its own, so that no helper of another test is meant.
    let helper = folder.join("stopar-helper");
    fs::copy(HELPER, &helper)?;
    let worker = Worker::start(Config { helper: helper.clone(), ..config });
    ask(&worker, Command::Attach { pid: rig.pid })?;
    allow(&worker)?;
    let p = Player { agent: Agent::start(&folder)?, rig, worker };
    let before = code(&p.rig)?;
    let text = "[ENABLE]\naobscanmodule(shot,$process,8B 01 29 D0 89 01 0F 1F 84)\nshot+2:\n  nop 2\n{$lua}\n\
                if syntaxcheck then return end\ncreateTimer().OnTimer = print\n{$asm}\n[DISABLE]\nshot+2:\n  db 29 D0\n";
    let entry = p.add(text)?;
    p.allow_lua(&entry)??;
    ensure!(!site_is_original(&p.rig) && !p.lua_is_off(), "it is not on");
    for process in stopar_target::process::list() {
        if fs::read_link(format!("/proc/{}/exe", process.pid)).is_ok_and(|exe| exe == helper) {
            // SAFETY: only the copy of this test.
            unsafe { libc::kill(process.pid, libc::SIGKILL) };
            break;
        }
    }
    wait_until("the original code", || site_is_original(&p.rig))?;
    wait_until("the end of its Lua", || p.lua_is_off())?;
    let shown = p.agent.get("show_script", json!({"entry": entry}))?;
    ensure!(shown.get("on").is_none() && shown["lua"]["runs"] == false, "{shown}");
    // The next one starts another helper.
    p.allow_lua(&entry)??;
    ensure!(!site_is_original(&p.rig), "it is not on again");
    p.agent.get("toggle_script", json!({"entry": entry, "on": false}))?;
    code_unchanged(&p.rig, &before)?;
    runs(&p.rig)
}

/// The program loads a library only after Stopar has opened it, as games do with a map, also after a restart. Names lead
/// there and back at once, and never to where it was before.
pub fn library_loaded_later(kind: Kind) -> Outcome {
    const LOAD: u32 = 9;
    const UNLOAD: u32 = 10;
    const MOVE: u32 = 11;
    let mut p = Player::start(kind, Via::Test, &[])?;
    let library = Path::new(kind.late()?).file_name().and_then(|n| n.to_str()).ok_or("no name")?.to_owned();
    for run in 0..2 {
        if run > 0 {
            p.restart(kind, Via::Test, &[])?;
        }
        // The user looks at a table full of addresses in it all the time.
        let drawn = p.add_entry("Drawn", format!("{library}+10"), None)?;
        let draw = || ask(&p.worker, Command::EntryValues { keys: vec![drawn] });
        let missing = p.agent.call("read_memory", json!({"address": format!("{library}+3000"), "length": 4}))?;
        ensure!(missing.as_ref().is_err_and(|e| e.contains("not loaded")), "{missing:?}");
        draw()?;
        let mut last = 0;
        for action in [LOAD, MOVE, MOVE] {
            let [value, function] = p.rig.late(action);
            ensure!(value != last && value != 0, "the library is at the same place, {value:X}");
            last = value;
            draw()?;
            let modules = p.agent.get("list_modules", json!({"name": library}))?;
            let base = modules["rows"][0]["address"].as_str().ok_or(format!("{library} is not listed: {modules}"))?;
            let base = u64::from_str_radix(base, 16)?;
            let (at, code) = (value - base, function - base);
            p.rig.mem.write(value, &1234u32.to_le_bytes())?;
            // With and without quotes, which are two ways in the code.
            for address in [format!("{library}+{at:X}"), format!("\"{library}\"+{at:X}")] {
                let read = p.agent.get("read_values", json!({"addresses": [address], "type": "4 bytes"}))?;
                ensure!(read["rows"][0]["address"] == format!("{value:X}").as_str(), "{address}: {read}");
                ensure!(read["rows"][0]["value"] == "1234", "{address}: {read}");
                let memory = p.agent.get("read_memory", json!({"address": address, "length": 4}))?;
                ensure!(memory["lines"][0].as_str().is_some_and(|l| l.ends_with("D2 04 00 00")), "{memory}");
                let found = p.agent.get("inspect", json!({"address": address}))?;
                let name = found["module"]["untrusted"].as_str();
                ensure!(name == Some(format!("{library}+{at:X}").as_str()), "{found}");
            }
            let bytes: [u8; 10] = p.rig.mem.read_array(function)?;
            let pattern = bytes.map(|b| format!("{b:02X}")).join(" ");
            let found = p.agent.get("find_pattern", json!({"pattern": pattern, "module": library}))?;
            ensure!(
                found["count"] == 1 && found["places"][0]["address"] == format!("{function:X}").as_str(),
                "{found}"
            );
            let code = p.agent.get("disassemble", json!({"address": format!("{library}+{code:X}"), "count": 2}))?;
            ensure!(code["module"]["untrusted"].as_str().is_some_and(|m| m.starts_with(&library)), "{code}");
            // And back: an address in it gets its name.
            let found = p.agent.get("inspect", json!({"address": format!("{value:X}")}))?;
            ensure!(found["module"]["untrusted"].as_str().is_some_and(|m| m.starts_with(&library)), "{found}");
            let entry = json!({"address": format!("{value:X}"), "type": "4 bytes", "description": "Late"});
            let entry = p.agent.get("add_address", entry)?;
            ensure!(entry["value"] == "1234" && entry.get("problem").is_none(), "{entry}");
            let entries = match ask(&p.worker, Command::TableInfo)? {
                Reply::Table(table) => table.entries.clone(),
                other => return Err(format!("{other:?}").into()),
            };
            let written = &entries.last().ok_or("no entry")?.address;
            ensure!(written.contains(&library), "{written}");
        }
        // What the user sees follows by itself.
        wait_until(
            "the drawn entry",
            || matches!(draw(), Ok(Reply::Values(all)) if all[0].address.is_some_and(|at| last.abs_diff(at) < 0x40000)),
        )?;
        p.rig.late(UNLOAD);
        for address in [format!("{library}+3000"), format!("\"{library}\"+3000")] {
            let gone = p.agent.call("read_memory", json!({"address": address, "length": 4}))?;
            ensure!(gone.as_ref().is_err_and(|e| e.contains("not loaded")), "{gone:?}");
        }
        ensure!(matches!(draw()?, Reply::Values(all) if all[0].address.is_none()), "the old address is still used");
    }
    runs(&p.rig)
}

/// What an agent writes for an old game whose memory can all run: Lua writes its values without assembly. The question says
/// what that means, and changes of values still go through the window.
pub fn writes_values_of_an_old_game(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, for_the_helper(kind), Options { args: &[], old: true, ..Default::default() });
    let (config, folder) = agent_config(&format!("agent-{}", rig.id))?;
    let worker = Worker::start(config);
    ask(&worker, Command::Attach { pid: rig.pid })?;
    allow(&worker)?;
    let p = Player { rig, worker, agent: Agent::start(&folder)? };
    let (value, site) = (p.addr("health_int"), p.addr("hook_site"));
    let lua = format!("writeInteger(0x{value:X}, 250)\nprint(pcall(writeInteger, 0x{site:X}, 1))");
    let entry = p.add(&with_lua(&lua, ""))?;
    let warned = |change: &AgentChange| matches!(change, AgentChange::Lua { values_run: true, .. });
    let on = p.change("toggle_script", json!({"entry": entry, "on": true}), true, warned)??;
    ensure!(p.rig.mem.read_u32(value)? == 250 && site_is_original(&p.rig), "{on}");
    ensure!(on.to_string().contains(".text"), "{on}");
    // A value there may be code as far as Stopar can tell, so it asks in the window, also when values are allowed.
    ask(&p.worker, Command::LetAgentChange { on: true })?;
    let in_window = |change: &AgentChange| matches!(change, AgentChange::Value { above: false, runs: true, .. });
    let args = json!({"address": format!("{value:X}"), "type": "4 bytes", "value": 251});
    p.change("set_value", args, true, in_window)??;
    ensure!(p.rig.mem.read_u32(value)? == 251, "the value is another one");
    runs(&p.rig)
}

/// An error in Lua ends the wait for the player, so that the agent can put it right while they play. It never ends their
/// search, and the same one does not come again.
pub fn lua_errors_come_by_themselves(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, for_the_helper(kind), Options { args: &[], ..Default::default() });
    let (config, folder) = agent_config(&format!("agent-{}", rig.id))?;
    let worker = Worker::start(Config { agent_wait: Duration::from_secs(3), ..config });
    ask(&worker, Command::Attach { pid: rig.pid })?;
    allow(&worker)?;
    let p = Player { rig, worker, agent: Agent::start(&folder)? };
    p.run(Command::AgentStrip(Some("Delete".into())))?;
    let site = p.addr("hook_site");
    let bad = with_lua(&format!("createHotkey(function() writeInteger(0x{site:X}, 1) end, VK_F8)"), "");
    let entry = p.add(&bad)?;
    p.allow_lua(&entry)??;

    // What the player does while the agent waits in one call: keys of Lua, and in the end they stop the search.
    let plays = |keys: u32, end: bool| {
        let queue = p.worker.sender();
        thread::spawn(move || {
            let press = || {
                let (to, info) = channel();
                queue.send(Origin::User, Command::LuaInfo, move |reply| drop(to.send(reply)));
                if let Ok(Ok(Reply::Lua(info))) = info.recv() {
                    info.keys.iter().for_each(|k| queue.send(Origin::User, Command::PressHotkey { id: k.id }, |_| {}));
                }
            };
            sleep(Duration::from_millis(500));
            (0..keys).for_each(|_| press());
            if end {
                sleep(Duration::from_millis(1500));
                queue.send(Origin::User, Command::EndGuided, |_| {});
            }
        })
    };
    let failure = || match ask(&p.worker, Command::AgentInfo) {
        Ok(Reply::Agents(info)) => info.lua_failure,
        _ => None,
    };
    // During a search first: it goes on until the player ends it, and its answer has the error.
    let (player, begin) = (plays(1, true), Instant::now());
    let args = json!({"instruction": "Take a hit, then press Home", "change": "decreased"});
    let found = p.agent.get("search_with_player", args)?;
    ensure!(begin.elapsed() >= Duration::from_millis(1900), "the error has ended the search: {found}");
    ensure!(found["ended"].is_string() && found["lua_failed"]["entry"] == entry, "{found}");
    let errors = &found["lua_failed"]["errors"];
    ensure!(errors.as_array().is_some_and(|e| e.len() == 1) && errors[0]["times"] == 1, "{found}");
    let told = errors[0]["text"]["untrusted"].as_str().unwrap_or_default();
    ensure!(told.contains("only change that with autoAssemble"), "{found}");
    player.join().map_err(|_| "the player has panicked")?;
    // The same again, many times: the wait goes on, and all of it is only counted.
    let player = plays(13, false);
    let quiet = p.agent.get("wait_for_player", json!({}))?;
    ensure!(quiet["nothing_yet"] == true && quiet.get("lua_failed").is_none(), "{quiet}");
    player.join().map_err(|_| "the player has panicked")?;
    ensure!(failure().is_some_and(|f| f.times == 14 && f.told), "{:?}", failure());

    // Another script, whose timer fails again and again. The first time ends the wait at once.
    p.agent.get("toggle_script", json!({"entry": entry, "on": false}))?;
    let again = "function again() createTimer(20, function() again() error('no ammo yet') end) end\nagain()";
    let entry = p.add(&with_lua(&format!("createTimer(600, function() {again} end)"), ""))?;
    p.allow_lua(&entry)??;
    let begin = Instant::now();
    let failed = p.agent.get("wait_for_player", json!({}))?;
    ensure!(begin.elapsed() < Duration::from_millis(2500), "the wait did not end");
    ensure!(failed["lua_failed"]["entry"] == entry && failed.get("nothing_yet").is_none(), "{failed}");
    ensure!(
        failed["lua_failed"]["errors"][0]["text"]["untrusted"].as_str().is_some_and(|t| t.contains("no ammo")),
        "{failed}"
    );
    let quiet = p.agent.get("wait_for_player", json!({}))?;
    ensure!(quiet["nothing_yet"] == true && quiet.get("lua_failed").is_none(), "{quiet}");
    ensure!(failure().is_some_and(|f| f.times > 20 && f.told), "{:?}", failure());
    let shown = p.agent.get("show_script", json!({"entry": entry}))?;
    ensure!(shown["lua"]["output"][0]["times"].as_u64().is_some_and(|n| n > 20), "{shown}");
    runs(&p.rig)
}

/// A script that did not work is put right in its place. It has to be off for that, the user is asked about the new text,
/// and what they have turned on themselves is theirs, also for Lua of the agent.
pub fn puts_its_script_right(kind: Kind) -> Outcome {
    let p = Player::start(kind, for_the_helper(kind), &[])?;
    let before = code(&p.rig)?;
    let site = p.addr("hook_site");
    let text =
        |byte: &str| format!("[ENABLE]\n0{site:X}:\n  db 8B 01 {byte}\n[DISABLE]\n0{site:X}:\n  db 8B 01 29 D0\n");
    let (wrong, right) = (text("66 90"), text("90 90"));
    let entry = p.add(&wrong)?;
    let key = Key::from_number(entry.as_u64().ok_or("no entry")? as u32);
    let (on, off) = (json!({"entry": entry, "on": true}), json!({"entry": entry, "on": false}));
    p.agree("toggle_script", on.clone())?;
    let edit = |text: &str| p.agent.call("edit_entry", json!({"entry": entry, "text": text}));
    for refused in [edit(&right)?, p.agent.call("remove_entry", json!({"entry": entry}))?] {
        ensure!(refused.as_ref().is_err_and(|e| e.contains("Turn it off first")), "{refused:?}");
    }
    p.agree("toggle_script", off.clone())?;
    edit(&right)??;
    // Agreeing to the first text was not about this one.
    let whole = |c: &AgentChange| matches!(c, AgentChange::Script { text, on: true, .. } if *text == right);
    p.change("toggle_script", on.clone(), true, whole)??;
    ensure!(p.rig.mem.read_array::<4>(site)? == [0x8b, 0x01, 0x90, 0x90], "the old text was used");
    // The user takes the change back while the script is on: the one from before is there, and off.
    p.run(Command::UndoLast)?;
    ensure!(!p.is_on(key) && site_is_original(&p.rig), "the script is still on");
    let Reply::Script(info) = ask(&p.worker, Command::Script { key })? else { return Err("no script".into()) };
    ensure!(info.text == wrong, "{}", info.text);
    ensure!(edit(&right)?.is_err_and(|e| e.contains("belongs to the user now")), "the user has taken it back");

    // Turned on by the user, and off again.
    let entry = p.add(&right)?;
    let key = Key::from_number(entry.as_u64().ok_or("no entry")? as u32);
    p.run(Command::AllowScript { key, text: right.clone(), remember: false })?;
    p.run(Command::EnableScript { key })?;
    p.run(Command::DisableScript { key })?;
    for tool in ["edit_entry", "remove_entry"] {
        let args = if tool == "edit_entry" { json!({"entry": entry, "text": wrong}) } else { json!({"entry": entry}) };
        let refused = p.agent.call(tool, args)?;
        ensure!(refused.as_ref().is_err_and(|e| e.contains("belongs to the user now")), "{refused:?}");
    }
    // Lua of the agent does no more than the agent: neither to that one nor to one of the user.
    p.add_entry("Theirs", format!("{:X}", p.addr("health_int")), None)?;
    p.agent.get("add_address", json!({"address": "10", "type": "4 bytes", "description": "Own"}))?;
    p.run(Command::RenameEntry { key, description: "Taken over".into() })?;
    let lua = "local list = getAddressList()\nfor _, name in ipairs({'Taken over', 'Theirs', 'Own'}) do\n\
               \x20 local r = list.getMemoryRecordByDescription(name)\n\
               \x20 print(name, (pcall(function() r.Description = 'x' r.Description = name end)), \
               (pcall(function() r.destroy() end)))\nend";
    let table = p.table_rows()?.len();
    let lua = p.add(&with_lua(lua, ""))?;
    p.allow_lua(&lua)??;
    let said = p.output(&lua)?;
    for line in ["Taken over false false", "Theirs false false", "Own true true"] {
        ensure!(said.contains(line), "{line}: {said}");
    }
    ensure!(p.table_rows()?.len() == table, "one is gone and one is new");
    runs(&p.rig)?;
    code_unchanged(&p.rig, &before)
}
