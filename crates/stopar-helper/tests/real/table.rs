//! The whole way through the shared commands: attach, find a value, put it into the table, freeze it,
//! save the table and open it again.

use crate::{
    checks::{Outcome, ensure, next_line, spawn_role_in, wait_until},
    rig::{HELPER, Kind, Options, Platform, Prefix, Rig, Via, tmp},
};
use libtest_mimic::Failed;
use std::{
    collections::HashMap,
    fs,
    sync::mpsc::channel,
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{
    Access, Command, Config, Details, Entry, EntryValue, Error, Fields, FilterInfo, JobState, Key, Live, Origin, Reply,
    ResultRow, Runtime, ScanInfo, Selection, Session, TableInfo, Undone, ValueKind, Worker,
    core::{Compare, FloatMatch, Kind as Number, Value, ValueType},
};
use stopar_target::Memory;

pub const FLOAT: ValueKind = ValueKind::Number(Number::Float);
const INT: ValueKind = ValueKind::Number(Number::Bytes4);

pub struct User {
    pub rig: Rig,
    pub session: Session,
}

macro_rules! ask {
    ($user:expr, $command:expr, $reply:pat => $value:expr) => {{
        let command = $command;
        let what = format!("{command:?}");
        match $user.session.execute(Origin::User, command) {
            Ok($reply) => $value,
            other => return Err(format!("{what}: {other:?}").into()),
        }
    }};
}
pub(crate) use ask;

pub fn config(dir: &str) -> Config {
    let (scratch, paths) = (tmp().join(dir).join("scan"), tmp().join(dir).join("paths"));
    let allowed_scripts = Some(tmp().join(dir).join("scripts"));
    let common = Config { disk_limit: 8 << 30, threads: 2, helper: HELPER.into(), ..Config::default() };
    Config { scratch, paths, allowed_scripts, ..common }
}

impl User {
    fn start(kind: Kind) -> Result<Self, Failed> {
        Self::start_with(kind, &[], None)
    }

    /// `config` is needed where something has to stay for the next start.
    pub fn start_with(kind: Kind, args: &[&str], given: Option<Config>) -> Result<Self, Failed> {
        let rig = Rig::start(kind, Via::Test, Options { args, ..Default::default() });
        let mut session = Session::new(given.unwrap_or_else(|| config(&rig.id)));
        session.execute(Origin::User, Command::Attach { pid: rig.pid })?;
        Ok(Self { rig, session })
    }

    pub fn run(&mut self, command: Command) -> Outcome {
        ask!(self, command, _ => Ok(()))
    }

    pub fn scan(&mut self, command: Command) -> Outcome {
        self.run(command)?;
        ask!(self, Command::WaitJob { time: Duration::from_secs(60) }, Reply::Job(JobState::Finished(_)) => Ok(()))
    }

    pub fn info(&mut self) -> Result<ScanInfo, Failed> {
        ask!(self, Command::ScanInfo, Reply::Scan(info) => Ok(info))
    }

    pub fn rows(&mut self, limit: usize) -> Result<Vec<ResultRow>, Failed> {
        ask!(self, Command::Results { offset: 0, limit }, Reply::Results(rows) => Ok(rows))
    }

    fn filter(&mut self, text: &str, static_only: bool) -> Result<FilterInfo, Failed> {
        self.run(Command::FilterResults { text: text.into(), static_only })?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let filter = self.info()?.filter.ok_or("no filter")?;
            if !filter.running {
                return Ok(filter);
            }
            ensure!(Instant::now() < deadline, "the filter does not end");
            sleep(Duration::from_millis(2));
        }
    }

    fn table(&mut self) -> Result<TableInfo, Failed> {
        ask!(self, Command::TableInfo, Reply::Table(info) => Ok(info))
    }

    pub fn entry(&mut self, description: &str) -> Result<Entry, Failed> {
        let entries = self.table()?.entries;
        Ok(entries.iter().find(|e| e.description == description).ok_or(format!("no {description}"))?.clone())
    }

    pub fn value(&mut self, key: Key) -> Result<EntryValue, Failed> {
        let values = ask!(self, Command::EntryValues { keys: vec![key] }, Reply::Values(values) => values);
        Ok(values.into_iter().next().ok_or("no value")?)
    }

    pub fn text(&mut self, key: Key) -> Result<String, Failed> {
        match self.value(key)?.live {
            Live::Value { text, .. } => Ok(text),
            other => Err(format!("{other:?}").into()),
        }
    }

    fn add(
        &mut self,
        parent: Option<Key>,
        name: &str,
        address: &str,
        offsets: &[&str],
        kind: ValueKind,
    ) -> Result<Key, Failed> {
        let offsets = offsets.iter().map(|o| (*o).to_owned()).collect();
        let fields = Fields { description: name.into(), address: address.into(), offsets, kind };
        ask!(self, Command::AddEntry { parent, fields }, Reply::Added(keys) => Ok(keys[0]))
    }

    /// The program takes 13 from `health` and `health_int`.
    pub fn hit(&mut self) -> Outcome {
        let mem = &self.rig.mem;
        let done = mem.read_u32(self.rig.addr("actions"))?;
        self.rig.act(1);
        wait_until("the action", || mem.read_u32(self.rig.addr("actions")).is_ok_and(|now| now > done))
    }

    fn health(&self) -> Result<f32, Failed> {
        Ok(f32::from_le_bytes(self.rig.mem.read_array(self.rig.addr("health"))?))
    }

    fn reaches(&self, health: f32) -> Outcome {
        wait_until("the frozen value", || self.health().is_ok_and(|now| now == health))
    }
}

pub fn find_freeze_save_and_open(kind: Kind) -> Outcome {
    let mut u = User::start(kind)?;
    let address = u.rig.addr("health");
    let typed = |v: &str| Compare::Exact(v.into());
    u.scan(Command::FirstScan {
        value_type: ValueType::Number(Number::Float),
        compare: typed("100"),
        float_match: FloatMatch::Rounded,
        step: None,
        selection: Selection::default(),
    })?;
    u.hit()?;
    u.scan(Command::NextScan { compare: typed("87"), float_match: FloatMatch::Rounded })?;
    let info = u.info()?;
    ensure!(info.in_modules > 0 && info.in_modules <= info.results, "{info:?}");
    ensure!(u.filter("", true)?.found == info.in_modules, "static only differs from {}", info.in_modules);
    let filter = u.filter(&format!("{address:x}"), true)?;
    let rows = u.rows(10)?;
    ensure!(filter.found == 1 && rows.len() == 1 && rows[0].addr == address, "{filter:?} {rows:?}");
    let row = &rows[0];
    ensure!(row.current == Some(Value::Float(87.0)) && row.previous == Some(Value::Float(100.0)), "{row:?}");
    ensure!(row.bytes[..4] == 87f32.to_le_bytes(), "{row:?}");
    let (module, offset) = row.place.module.clone().ok_or("not in a module")?;
    if kind.platform != Platform::Native {
        ensure!(module.ends_with(".exe") && row.place.region == format!("{module} .data"), "{:?}", row.place);
    }
    ensure!(u.filter("no such thing", false)?.found == 0, "a filter that matches nothing");
    ensure!(u.filter("87", false)?.found >= 1, "filter by value");

    let group = ask!(u, Command::AddGroup { parent: None, description: "Player".into() }, Reply::Added(k) => k[0]);
    let add = Command::AddAddresses { parent: Some(group), addresses: vec![(address, FLOAT)] };
    let health = ask!(u, add, Reply::Added(keys) => keys[0]);
    u.run(Command::RenameEntry { key: health, description: "Health".into() })?;
    let entry = u.entry("Health")?;
    ensure!(entry.address == format!("\"{module}\"+{offset:X}") && entry.depth == 1, "{entry:?}");
    ensure!(u.text(health)? == "87", "{:?}", u.value(health)?);

    u.run(Command::Freeze { key: health, on: true })?;
    u.hit()?;
    u.reaches(87.0)?;
    u.run(Command::SetEntryValue { key: health, text: "500".into() })?;
    ensure!(u.health()? == 500.0, "a new value of a frozen entry is written at once");
    u.hit()?;
    u.reaches(500.0)?;
    ensure!(u.value(health)?.frozen, "it stays frozen");

    let file = tmp().join(&u.rig.id).join("table.CT");
    ensure!(u.table()?.modified, "not saved yet");
    ask!(u, Command::SaveTable { path: Some(file.clone()), overwrite: false }, Reply::Table(i) => ensure!(!i.modified, "saved"));
    let saved = fs::read(&file)?;

    // Another start of the same program, and Stopar started again.
    drop(u);
    let mut u = User::start(kind)?;
    ask!(u, Command::OpenTable { path: file.clone() }, Reply::Table(i) => ensure!(i.entries.len() == 2, "{i:?}"));
    let health = u.entry("Health")?.key;
    ensure!(u.value(health)?.address == Some(u.rig.addr("health")), "the address leads elsewhere");
    ensure!(u.text(health)? == "100", "{:?}", u.value(health)?);
    u.run(Command::Freeze { key: health, on: true })?;
    u.hit()?;
    u.reaches(100.0)?;
    u.run(Command::Freeze { key: health, on: false })?;
    u.hit()?;
    sleep(Duration::from_millis(150));
    ensure!(u.health()? == 87.0, "a released value changes again, now {}", u.health()?);
    u.run(Command::SaveTable { path: None, overwrite: false })?;
    ensure!(fs::read(&file)? == saved, "saving without edits changed the file");
    Ok(())
}

pub fn pointers_groups_and_errors(kind: Kind) -> Outcome {
    let mut u = User::start(kind)?;
    // On native programs the name comes from the file.
    let rows = ask!(u, Command::ListModules, Reply::Modules(m) => m);
    let chain = u.rig.addr("chain");
    let module = rows.iter().find(|m| (m.base..m.base + m.size).contains(&chain)).ok_or("chain is not in a module")?;
    let base = format!("{}+{:X}", module.name, chain - module.base);
    // The last offset is applied first: chain -> +18 -> +2C.
    let hp = u.add(None, "Chain", &base, &["2C", "18"], INT)?;
    ensure!(u.text(hp)? == "4242", "{:?}", u.value(hp)?);
    let same = u.add(None, "Brackets", &format!("[[{base}]+18]+2C"), &[], INT)?;
    ensure!(u.value(same)?.address == u.value(hp)?.address, "brackets lead elsewhere");
    let object = u.add(None, "Object", &base, &["0", "18"], INT)?;
    let relative = u.add(Some(object), "Relative", "+2C", &[], INT)?;
    ensure!(u.text(relative)? == "4242", "{:?}", u.value(relative)?);
    let fields = Fields { description: String::new(), address: "+2C".into(), offsets: vec![], kind: INT };
    ask!(u, Command::Evaluate { fields, parent: Some(object) }, Reply::Evaluated(_, Some(v)) => ensure!(v == "4242", "{v}"));

    u.run(Command::Freeze { key: relative, on: true })?;
    u.run(Command::SetEntryValue { key: hp, text: "7".into() })?;
    sleep(Duration::from_millis(150));
    ensure!(u.text(relative)? == "7", "two entries with one address fight: {}", u.text(relative)?);
    u.run(Command::EditEntry {
        key: object,
        fields: Fields { description: "Object".into(), address: base.clone(), offsets: vec!["8".into()], kind: INT },
    })?;
    ensure!(!u.value(relative)?.frozen, "an entry that moved elsewhere must not stay frozen");
    ask!(u, Command::UndoLast, Reply::Undone(what) => ensure!(what == Undone::Edit, "{what:?}"));
    ensure!(u.text(relative)? == "7", "{:?}", u.value(relative)?);

    let problem = |live: Live| if let Live::Problem(text) = live { Ok(text) } else { Err(format!("{live:?}")) };
    for (address, offsets, expected) in [
        ("missing.dll+10", vec![], "missing.dll is not loaded"),
        ("10", vec![], "Unreadable"),
        ("8", vec!["0"], "No valid pointer at 8"),
    ] {
        let key = u.add(None, "Broken", address, &offsets, INT)?;
        let text = problem(u.value(key)?.live)?;
        ensure!(text == expected, "{address}: {text}");
        ensure!(u.run(Command::SetEntryValue { key, text: "1".into() }).is_err(), "{address} was written");
        ensure!(u.run(Command::Freeze { key, on: true }).is_err(), "{address} was frozen");
    }
    let wrong = Fields { description: String::new(), address: "10+".into(), offsets: vec![], kind: INT };
    let result = u.session.execute(Origin::User, Command::AddEntry { parent: None, fields: wrong });
    ensure!(matches!(result, Err(Error::Address(_))), "{result:?}");

    // Writes and edits of the table are undone in the order in which they were made.
    u.run(Command::SetEntryValue { key: hp, text: "9".into() })?;
    let last = u.add(None, "Last", "10", &[], INT)?;
    ask!(u, Command::UndoLast, Reply::Undone(what) => ensure!(what == Undone::Edit, "{what:?}"));
    ensure!(!u.table()?.entries.iter().any(|e| e.key == last), "the entry is still there");
    ask!(u, Command::UndoLast, Reply::Undone(what) => ensure!(matches!(what, Undone::Write { .. }), "{what:?}"));
    ensure!(u.text(hp)? == "7", "{}", u.text(hp)?);
    // The game has changed the value meanwhile, so undo asks first.
    let ticking = u.rig.addr("hp");
    u.run(Command::WriteValue { addr: ticking, kind: INT, text: "5000000".into() })?;
    wait_until("a change", || u.rig.mem.read_u32(ticking).is_ok_and(|v| v != 5_000_000))?;
    let result = u.session.execute(Origin::User, Command::UndoLast);
    ensure!(matches!(result, Err(Error::Changed { addr }) if addr == ticking), "{result:?}");
    u.run(Command::UndoAnyway)?;
    ensure!(u.rig.mem.read_u32(ticking)? <= 1_000_000, "the value was not reverted");
    Ok(())
}

/// Like the window: commands through the worker, and the description of processes.
pub fn worker_describes_and_attaches(kind: Kind) -> Outcome {
    let rig = Rig::start(kind, Via::Test, Options { args: &[], ..Default::default() });
    let worker = Worker::start(config(&rig.id));
    let ask = |command| {
        let (sender, receiver) = channel();
        worker.send(Origin::User, command, move |reply| drop(sender.send(reply)));
        receiver.recv_timeout(Duration::from_secs(60)).map_err(|e| Failed::from(e.to_string()))
    };
    let all: HashMap<i32, Details> = match ask(Command::DescribeProcesses)?? {
        Reply::Descriptions(all) => all.into_iter().map(|d| (d.pid, d)).collect(),
        other => return Err(format!("{other:?}").into()),
    };
    let d = all.get(&rig.pid).ok_or("the program is not listed")?;
    let runtime = match kind.platform {
        Platform::Native => Runtime::Native,
        Platform::Wine => Runtime::Wine,
        Platform::Proton => Runtime::Proton,
    };
    let bits = if kind.bits == 64 { stopar_app::Bits::B64 } else { stopar_app::Bits::B32 };
    ensure!(d.runtime == runtime && d.bits == Some(bits) && d.access == Access::Direct, "{d:?}");
    ensure!(d.is_game == (kind.platform != Platform::Native) && d.memory > 1 << 16, "{d:?}");
    // The helper starts aside; meanwhile the session answers.
    match ask(Command::AttachWithHelper { pid: rig.pid, privileged: false })? {
        // Without a password, the helper is just another process of the user.
        Err(Error::NeedsHelper) if kind.platform != Platform::Proton => {
            drop(ask(Command::Attach { pid: rig.pid })??);
        }
        reply => drop(reply?),
    }
    match ask(Command::Status)?? {
        Reply::Status(Some(s)) => ensure!(s.running && s.process.pid == rig.pid && s.bits == bits, "{s:?}"),
        other => return Err(format!("{other:?}").into()),
    }
    drop(rig);
    match ask(Command::Status)?? {
        Reply::Status(Some(s)) => ensure!(!s.running, "{s:?}"),
        other => return Err(format!("{other:?}").into()),
    }
    let gone = ask(Command::ReadMemory { addr: 0x1000, len: 4 })?;
    ensure!(gone.is_err(), "{gone:?}");
    Ok(())
}

/// After `kill -9` of Stopar the program runs on and the value changes again.
pub fn killed_releases_frozen_values(kind: Kind) -> Outcome {
    let id = format!("freeze-{}", kind.name());
    let prefix = Prefix::take(kind.platform);
    let (mut child, mut lines) = spawn_role_in(prefix.as_ref(), &["freeze", &kind.name(), &id], &id);
    let line = next_line(&mut lines)?;
    let fields: Vec<u64> = line.split(' ').filter_map(|f| f.parse().ok()).collect();
    let [pid, hp, ticks] = fields[..] else { return Err(line.into()) };
    let addresses = HashMap::from([("hp".to_owned(), hp), ("ticks".to_owned(), ticks)]);
    let pid = pid as i32;
    let rig = Rig { id, pid, root: pid, addresses, mem: Memory::open(pid)?, client: None, prefix };
    // The program takes one every 5 ms.
    let start = rig.mem.read_u32(hp)?;
    sleep(Duration::from_millis(400));
    ensure!(start.abs_diff(rig.mem.read_u32(hp)?) <= 20, "the value is not frozen");
    child.kill()?;
    child.wait()?;
    let before = rig.mem.read_u64(ticks)?;
    wait_until("the value to change", || rig.mem.read_u32(hp).is_ok_and(|now| now + 40 < start))?;
    ensure!(rig.mem.read_u64(ticks)? > before, "the program stands still");
    Ok(())
}

/// The process that gets killed.
pub fn freeze_role(args: &[String]) {
    // SAFETY: changes only who inherits orphaned descendants.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
    let options = Options { args: &[], id: Some(args[1].clone()), ..Default::default() };
    let rig = Rig::start(Kind::parse(&args[0]), Via::Test, options);
    let mut session = Session::new(config(&rig.id));
    let mut run = |command| session.execute(Origin::User, command).unwrap();
    run(Command::Attach { pid: rig.pid });
    let address = format!("{:x}", rig.addr("hp"));
    let fields = Fields { description: "hp".into(), address, offsets: vec![], kind: INT };
    let Reply::Added(keys) = run(Command::AddEntry { parent: None, fields }) else { panic!() };
    run(Command::Freeze { key: keys[0], on: true });
    println!("frozen {} {} {}", rig.pid, rig.addr("hp"), rig.addr("ticks"));
    sleep(Duration::from_secs(60));
}
