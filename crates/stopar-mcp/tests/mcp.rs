//! The program as an MCP client sees it: one JSON message in a line. The game is this process itself.

use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc::channel,
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{AgentInfo, Command as Do, Config, Origin, Reply, Worker};
use stopar_testprogs::run;

struct Mcp {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    next: u32,
    progress: Vec<Value>,
    /// Requests without an answer so far, and answers that came before the test has asked for them.
    open: HashSet<u32>,
    early: HashMap<u32, Value>,
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Mcp {
    fn start(runtime: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_stopar-mcp"))
            .env("XDG_RUNTIME_DIR", runtime)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (input, output) = (child.stdin.take(), BufReader::new(child.stdout.take().unwrap()));
        Self { child, input, output, next: 0, progress: Vec::new(), open: HashSet::new(), early: HashMap::new() }
    }

    /// As clients did before the version 2026-07-28 of the protocol.
    fn with_handshake(runtime: &Path) -> Self {
        let mut mcp = Self::start(runtime);
        let client = json!({"name": "old client", "version": "1"});
        let params = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client});
        let result = mcp.ask("initialize", params);
        assert_eq!(result["result"]["protocolVersion"], "2025-06-18", "{result}");
        assert!(result["result"]["instructions"].as_str().unwrap().contains("untrusted"));
        mcp.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        mcp
    }

    fn line(&mut self, line: &[u8]) {
        let input = self.input.as_mut().unwrap();
        input.write_all(line).unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
    }

    fn write(&mut self, message: &Value) {
        self.line(message.to_string().as_bytes());
    }

    fn begin(&mut self, method: &str, params: Value) -> u32 {
        self.next += 1;
        self.write(&json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}));
        self.open.insert(self.next);
        self.next
    }

    /// Reads one message.
    fn read(&mut self) {
        let mut line = String::new();
        assert!(self.output.read_line(&mut line).unwrap() > 0, "stopar-mcp has ended");
        let message: Value = serde_json::from_str(&line).expect("only messages on standard output");
        if message["method"] == "notifications/progress" {
            self.progress.push(message["params"].clone());
        } else if message["id"].is_null() && message["error"].is_object() {
            // About a line that could not be read, so it is not known which request it was.
        } else {
            let id = message["id"].as_u64().and_then(|id| u32::try_from(id).ok());
            let id = id.filter(|id| self.open.remove(id)).unwrap_or_else(|| panic!("nobody waits for {message}"));
            self.early.insert(id, message);
        }
    }

    fn wait(&mut self, id: u32) -> Value {
        loop {
            if let Some(message) = self.early.remove(&id) {
                return message;
            }
            assert!(self.open.contains(&id), "{id} has its answer already");
            self.read();
        }
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        let id = self.begin(method, params);
        self.wait(id)
    }

    /// Text of the answer, and whether it is an error.
    fn call(&mut self, tool: &str, args: Value) -> (String, bool) {
        text(&self.ask("tools/call", json!({"name": tool, "arguments": args})))
    }
}

fn text(answer: &Value) -> (String, bool) {
    let result = &answer["result"];
    let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{answer}"));
    (text.to_owned(), result["isError"] == true)
}

fn runtime(name: &str) -> PathBuf {
    let runtime = run::dir().join(name);
    fs::create_dir_all(&runtime).unwrap();
    runtime
}

fn window(runtime: &Path) -> Worker {
    let config = Config {
        runtime: Some(runtime.into()),
        scratch: runtime.join("scan"),
        paths: runtime.join("paths"),
        allowed_scripts: None,
        ..Config::default()
    };
    let worker = Worker::start(config);
    ask(&worker, Do::Attach { pid: std::process::id() as i32 });
    allow(&worker);
    worker
}

/// A program that another test starts in this moment holds the lock of the socket for an instant.
fn allow(worker: &Worker) {
    until("the access", || {
        let (sender, receiver) = channel();
        worker.send(Origin::User, Do::AllowAgents { on: true }, move |reply| sender.send(reply).unwrap());
        match receiver.recv().unwrap() {
            Err(e) if e.to_string().contains("another window") => false,
            other => other.map(|_| true).unwrap(),
        }
    });
}

fn ask(worker: &Worker, command: Do) -> Reply {
    let (sender, receiver) = channel();
    worker.send(Origin::User, command, move |reply| sender.send(reply).unwrap());
    receiver.recv().unwrap().unwrap()
}

fn info(worker: &Worker) -> AgentInfo {
    let Reply::Agents(info) = ask(worker, Do::AgentInfo) else { panic!() };
    info
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        sleep(Duration::from_millis(5));
    }
}

/// A change that waits until somebody answers.
fn change(value: &u32) -> Value {
    let address = format!("{:X}", value as *const u32 as u64);
    json!({"name": "write_bytes", "arguments": {"address": address, "bytes": "01"}})
}

#[test]
fn older_and_current_clients_get_the_same() {
    let runtime = runtime("versions");
    let mut old = Mcp::with_handshake(&runtime);
    let tools = old.ask("tools/list", json!({}))["result"]["tools"].clone();
    let tools = tools.as_array().unwrap();
    assert!(tools.len() > 30);
    let find = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
    assert_eq!(find("status")["annotations"]["readOnlyHint"], true);
    assert_eq!(find("set_value")["annotations"]["destructiveHint"], true);
    // Without a window, the agent learns what the user has to do.
    let (off, failed) = old.call("status", json!({}));
    assert!(failed && off.contains("start Stopar") && off.contains("“Agents”"), "{off}");

    let worker = window(&runtime);
    let (status, failed) = old.call("status", json!({}));
    assert!(!failed && status.contains("\"running\":true"), "{status}");
    assert_eq!(info(&worker).clients[0].name, "old client");

    let mut new = Mcp::start(&runtime);
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "new client", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let found = new.ask("server/discover", json!({"_meta": meta}));
    assert!(found["result"]["supportedVersions"].as_array().unwrap().contains(&json!("2026-07-28")), "{found}");
    let listed = new.ask("tools/list", json!({"_meta": meta}));
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), tools.len());
    let answer = new.ask("tools/call", json!({"_meta": meta, "name": "status", "arguments": {}}));
    assert_eq!(answer["result"]["resultType"], "complete");
    assert!(!text(&answer).1);
    assert!(info(&worker).clients.iter().any(|c| c.name == "new client"));
}

#[test]
fn bad_messages_do_no_harm() {
    let runtime = runtime("bad");
    let _worker = window(&runtime);
    let mut mcp = Mcp::with_handshake(&runtime);
    mcp.line(b"{ not json");
    mcp.line(&vec![b'x'; 3 << 20]);
    mcp.line("[".repeat(100_000).as_bytes());
    let huge = json!({"name": "check_script", "arguments": {"text": "x".repeat(2 << 20)}});
    let id = mcp.begin("tools/call", huge);
    assert!(mcp.wait(id)["error"].is_object(), "a message that is too long is refused");
    for (tool, args) in [
        ("no_such_tool", json!({})),
        ("attach", json!({"pid": 1})),
        ("status", json!({"more": 1})),
        ("check_script", json!({"text": "x".repeat(100_000)})),
        ("first_scan", json!({"type": "4 bytes", "compare": "exact"})),
    ] {
        assert!(mcp.call(tool, args).1, "{tool}");
    }
    assert!(!mcp.call("status", json!({})).1);
}

#[test]
fn waiting_shows_progress_and_can_be_cancelled() {
    let runtime = runtime("progress");
    let worker = window(&runtime);
    let mut mcp = Mcp::with_handshake(&runtime);
    let value = Box::new(7u32);
    let mut params = change(&value);
    params["_meta"] = json!({"progressToken": "t"});
    let id = mcp.begin("tools/call", params);
    until("a question", || info(&worker).question.is_some());
    while mcp.progress.len() < 2 {
        mcp.read();
    }
    mcp.write(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}}));
    until("the question is withdrawn", || info(&worker).question.is_none());
    assert!(!mcp.call("status", json!({})).1);
    let steps: Vec<f64> = mcp.progress.iter().map(|p| p["progress"].as_f64().unwrap()).collect();
    assert!(steps.len() >= 2 && steps.is_sorted_by(|a, b| a < b), "{:?}", mcp.progress);
    assert!(mcp.progress[0]["message"].as_str().unwrap().contains("the user"));
    assert_eq!(*value, 7);
}

#[test]
fn either_side_can_end_at_any_time() {
    let runtime = runtime("ends");
    let worker = window(&runtime);
    let value = Box::new(7u32);
    // Killed, and told to end by its client.
    for kill in [true, false] {
        let mut mcp = Mcp::with_handshake(&runtime);
        mcp.begin("tools/call", change(&value));
        until("a question", || info(&worker).question.is_some());
        if kill {
            mcp.child.kill().unwrap();
        } else {
            mcp.input = None;
        }
        until("its end", || mcp.child.try_wait().unwrap().is_some());
        until("the question goes away", || info(&worker).question.is_none() && info(&worker).clients.is_empty());
        // Otherwise there is a pause after a question that nobody has answered.
        ask(&worker, Do::AllowAgents { on: false });
        allow(&worker);
    }
    let mut mcp = Mcp::with_handshake(&runtime);
    let ended = |mcp: &mut Mcp, id| {
        let (ended, failed) = text(&mcp.wait(id));
        assert!(failed && ended.contains("has ended"), "{ended}");
        let (off, failed) = mcp.call("status", json!({}));
        assert!(failed && off.contains("does not let agents in"), "{off}");
    };
    // The access is turned off and on again; the same program connects again.
    let id = mcp.begin("tools/call", change(&value));
    until("a question", || info(&worker).question.is_some());
    ask(&worker, Do::AllowAgents { on: false });
    ended(&mut mcp, id);
    allow(&worker);
    // The window is closed, and another one is opened.
    let id = mcp.begin("tools/call", change(&value));
    until("a question", || info(&worker).question.is_some());
    drop(worker);
    ended(&mut mcp, id);
    let _worker = window(&runtime);
    assert!(!mcp.call("status", json!({})).1);
    assert_eq!(*value, 7);
}
