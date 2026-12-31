//! Scans of a running program through the shared commands.

use crate::{
    checks::{Outcome, ensure, next_line, runs, spawn_role, wait_until},
    rig::{Kind, Options, Rig, Via, tmp},
};
use libtest_mimic::Failed;
use std::{
    fs,
    time::{Duration, Instant},
};
use stopar_app::{
    Command, Config, Error, Group, Hint, JobState, Origin, Reply, ResultRow, Rule, ScanInfo, Selection, Session,
    Summary,
    core::{Compare, Encoding, FloatMatch, Kind as Number, Relation, Value, ValueType},
};

const CROSSING: &str = "0x5afe1234";
const PAGE: u64 = 4096;

struct Scanner {
    rig: Rig,
    session: Session,
}

impl Scanner {
    fn start(kind: Kind) -> Result<Self, Failed> {
        // No hot thread; the tests run side by side.
        let rig = Rig::start(kind, Via::Test, Options { args: &[], ..Default::default() });
        let scratch = tmp().join(&rig.id).join("scan");
        let mut session = Session::new(Config { scratch, disk_limit: 8 << 30, threads: 2, ..Config::default() });
        session.execute(Origin::User, Command::Attach { pid: rig.pid })?;
        Ok(Self { rig, session })
    }

    fn run(&mut self, command: Command) -> Result<Reply, Error> {
        self.session.execute(Origin::User, command)
    }

    /// Runs a command that works in the background and waits for it.
    fn job(&mut self, command: Command) -> Result<Summary, Failed> {
        let what = format!("{command:?}");
        self.run(command)?;
        match self.run(Command::WaitJob { time: Duration::from_secs(120) })? {
            Reply::Job(JobState::Finished(summary)) => Ok(summary),
            other => Err(format!("{what}: {other:?}").into()),
        }
    }

    fn first(&mut self, value_type: ValueType, compare: Compare, step: Option<usize>) -> Result<Summary, Failed> {
        self.first_in(value_type, compare, step, Selection::default())
    }

    fn first_in(
        &mut self,
        value_type: ValueType,
        compare: Compare,
        step: Option<usize>,
        selection: Selection,
    ) -> Result<Summary, Failed> {
        self.job(Command::FirstScan { value_type, compare, float_match: FloatMatch::Rounded, step, selection })
    }

    fn next(&mut self, compare: Compare) -> Result<Summary, Failed> {
        self.job(Command::NextScan { compare, float_match: FloatMatch::Rounded })
    }

    fn info(&mut self) -> ScanInfo {
        match self.run(Command::ScanInfo) {
            Ok(Reply::Scan(info)) => info,
            other => panic!("{other:?}"),
        }
    }

    fn rows(&mut self, offset: u64, limit: usize) -> Result<Vec<ResultRow>, Failed> {
        match self.run(Command::Results { offset, limit })? {
            Reply::Results(rows) => Ok(rows),
            other => Err(format!("{other:?}").into()),
        }
    }

    /// All rows for an address, one for each type. Rows are sorted, so it halves the range.
    fn rows_at(&mut self, addr: u64) -> Result<Vec<ResultRow>, Failed> {
        let (mut low, mut high) = (0, self.info().results);
        while low < high {
            let middle = (low + high) / 2;
            match self.rows(middle, 1)?.first() {
                Some(row) if row.addr < addr => low = middle + 1,
                _ => high = middle,
            }
        }
        Ok(self.rows(low, Number::ALL.len())?.into_iter().filter(|r| r.addr == addr).collect())
    }

    fn has(&mut self, addr: u64) -> Result<bool, Failed> {
        Ok(!self.rows_at(addr)?.is_empty())
    }

    /// Lets the program do something on behalf of the player.
    fn act(&mut self, action: i32) -> Outcome {
        let done = self.rig.mem.read_u32(self.rig.addr("actions"))?;
        self.rig.mem.write(self.rig.addr("action"), &action.to_le_bytes())?;
        wait_until("the action", || self.rig.mem.read_u32(self.rig.addr("actions")).is_ok_and(|now| now > done))
    }
}

const TAKE_DAMAGE: i32 = 1;
const FREE_MEMORY: i32 = 2;

fn exact(value: &str) -> Compare {
    Compare::Exact(value.into())
}

pub fn finds_every_type(kind: Kind) -> Outcome {
    let mut s = Scanner::start(kind)?;
    let text = |encoding, ignore_case| ValueType::Text { encoding, ignore_case };
    let bytes = vec![0xde, 0xc0, 0x57, 0x0b, 0xa2];
    let cases = [
        ("byte", ValueType::Number(Number::Byte), "200", Value::Int(200)),
        ("short", ValueType::Number(Number::Bytes2), "-12345", Value::Int(-12345)),
        ("health_int", ValueType::Number(Number::Bytes4), "100", Value::Int(100)),
        ("long", ValueType::Number(Number::Bytes8), "0x0123456789abcdef", Value::Int(0x0123456789abcdef)),
        ("health", ValueType::Number(Number::Float), "100", Value::Float(100.0)),
        ("double", ValueType::Number(Number::Double), "1234.5", Value::Double(1234.5)),
        ("name", text(Encoding::Utf8, false), "Stopar Test", Value::Text("Stopar Test".into())),
        ("name", text(Encoding::Utf8, true), "sTOPAR tEST", Value::Text("Stopar Test".into())),
        ("wide_name", text(Encoding::Utf16, false), "Stopar Wide", Value::Text("Stopar Wide".into())),
        ("bytes", ValueType::Bytes, "DE C0 ?? 0B A?", Value::Bytes(bytes)),
        ("double", ValueType::All, "1234.5", Value::Double(1234.5)),
        ("health_int", ValueType::All, "100", Value::Int(100)),
    ];
    for (name, value_type, typed, value) in cases {
        let summary = s.first(value_type, exact(typed), None)?;
        ensure!(summary.stats.bytes_read > 1 << 16, "{name}: read only {} bytes", summary.stats.bytes_read);
        let addr = s.rig.addr(name);
        let rows = s.rows_at(addr)?;
        ensure!(
            rows.iter().any(|r| r.value == value && r.current.as_ref() == Some(&value)),
            "{value_type} {typed}: {} results, at {addr:#x} {rows:?}",
            summary.results
        );
    }

    // Unaligned values across a border of pages and of memory protection.
    let int = ValueType::Number(Number::Bytes4);
    let (pages, protection) = (s.rig.addr("arena") + PAGE - 2, s.rig.addr("arena") + 3 * PAGE - 2);
    s.first(int, exact(CROSSING), None)?;
    ensure!(!s.has(pages)?, "an aligned scan found an unaligned value");
    s.first(int, exact(CROSSING), Some(1))?;
    ensure!(s.has(pages)?, "a value across pages is missing");
    ensure!(!s.has(protection)?, "part of the value is not in the selected memory");
    s.first_in(int, exact(CROSSING), Some(1), Selection { writable: Rule::Any, ..Default::default() })?;
    ensure!(s.has(protection)?, "a value across regions is missing");

    let empty = s.first(ValueType::Number(Number::Float), exact("-7654321.25"), None)?;
    ensure!(empty.results == 0 && empty.hint == Some(Hint::AllTypes), "no advice for an empty scan: {empty:?}");
    ensure!(empty.stats.bytes_read > 0, "an empty scan must say what it read");
    runs(&s.rig)
}

/// The usual story: find, take damage, narrow down, undo; and what can go wrong on the way.
pub fn follows_a_value(kind: Kind) -> Outcome {
    let mut s = Scanner::start(kind)?;
    let health = s.rig.addr("health");
    let first = s.first(ValueType::All, exact("100"), None)?;
    s.act(TAKE_DAMAGE)?;
    let second = s.next(exact("87"))?;
    ensure!(second.results < first.results, "{} of {}", second.results, first.results);
    let rows = s.rows_at(health)?;
    let float = rows.iter().find(|r| r.kind == Some(Number::Float)).ok_or("health is missing")?;
    ensure!(float.value == Value::Float(87.0) && float.previous == Some(Value::Float(100.0)), "{float:?}");
    ensure!(!s.rows_at(s.rig.addr("health_int"))?.is_empty(), "health as an integer is missing");
    s.run(Command::UndoScan)?;
    let info = s.info();
    ensure!(info.results == first.results && info.steps.len() == 1 && !info.can_undo, "after undo: {info:?}");
    for compare in [Compare::Decreased, Compare::DecreasedBy("13".into()), Compare::Changed] {
        s.next(compare.clone())?;
        ensure!(s.has(health)?, "{compare:?} lost the value");
        s.run(Command::UndoScan)?;
    }
    s.next(Compare::Unchanged)?;
    ensure!(!s.has(health)?, "a changed value counts as unchanged");

    // A failed scan and a cancelled one leave the results alone.
    let before = s.info().results;
    let bad = s.run(Command::NextScan { compare: exact("x"), float_match: FloatMatch::Rounded });
    ensure!(matches!(bad, Err(Error::Scan(_))), "{bad:?}");
    s.run(Command::FindSelfChanging { time: Duration::from_secs(600) })?;
    let busy = s.run(Command::NextScan { compare: Compare::Changed, float_match: FloatMatch::Rounded });
    ensure!(matches!(busy, Err(Error::Busy)), "{busy:?}");
    // The program keeps running while a scan reads its memory.
    runs(&s.rig)?;
    let running = s.run(Command::JobStatus)?;
    ensure!(matches!(running, Reply::Job(JobState::Running { .. })), "{running:?}");
    let start = Instant::now();
    s.run(Command::CancelJob)?;
    ensure!(start.elapsed() < Duration::from_secs(20), "cancelling took {:?}", start.elapsed());
    ensure!(s.info().results == before && s.info().self_changing == 0, "cancelling changed the results");

    // Unknown value, stopped only by the disk limit.
    s.run(Command::SetDiskLimit { bytes: 1000 })?;
    s.run(Command::FirstScan {
        value_type: ValueType::Number(Number::Bytes4),
        compare: Compare::Unknown,
        float_match: FloatMatch::Rounded,
        step: None,
        selection: Selection::default(),
    })?;
    let full = s.run(Command::WaitJob { time: Duration::from_secs(60) })?;
    ensure!(
        matches!(&full, Reply::Job(JobState::Failed(e)) if e.to_string().contains("disk space")),
        "the limit is not reported: {full:?}"
    );
    ensure!(s.info().results == before, "a failed scan changed the results");
    s.run(Command::SetDiskLimit { bytes: 8 << 30 })?;

    // Memory that disappears between scans is dropped and counted.
    let doomed = s.rig.addr("doomed") + 16;
    s.first(ValueType::Number(Number::Bytes4), exact(CROSSING), None)?;
    ensure!(s.has(doomed)?, "the page to be freed was not found");
    s.act(FREE_MEMORY)?;
    let gone = s.next(Compare::Unchanged)?;
    ensure!(gone.stats.lost > 0 && gone.stats.bytes_failed > 0, "freed memory is not in the summary: {gone:?}");
    ensure!(!s.has(doomed)?, "a value in freed memory is still a result");
    runs(&s.rig)?;

    // A program that quits is an error, not an empty result.
    s.run(Command::ClearScan)?;
    s.first(ValueType::Number(Number::Bytes4), exact(CROSSING), Some(1))?;
    let before = s.info().results;
    // SAFETY: the test started this process.
    unsafe { libc::kill(s.rig.pid, libc::SIGKILL) };
    wait_until("the end of the program", || stopar_target::maps::read(s.rig.pid).map_or(true, |m| m.is_empty()))?;
    s.run(Command::NextScan { compare: Compare::Unchanged, float_match: FloatMatch::Rounded })?;
    let ended = s.run(Command::WaitJob { time: Duration::from_secs(60) })?;
    ensure!(
        matches!(&ended, Reply::Job(JobState::Failed(e)) if matches!(**e, Error::Target(stopar_target::Error::Gone))),
        "after the end of the program: {ended:?}"
    );
    ensure!(s.info().results == before, "results disappeared with the program");
    Ok(())
}

pub fn hides_self_changing(kind: Kind) -> Outcome {
    let mut s = Scanner::start(kind)?;
    let (health, noise) = (s.rig.addr("health_int"), s.rig.addr("noise"));
    let all = s.first(ValueType::Number(Number::Bytes4), Compare::Unknown, None)?;
    s.job(Command::FindSelfChanging { time: Duration::from_millis(500) })?;
    let info = s.info();
    ensure!(info.results == all.results && info.self_changing > 0, "{info:?}");
    ensure!(!s.has(noise)?, "a value that changes on its own is not hidden");
    ensure!(s.has(health)?, "a quiet value is hidden");
    s.run(Command::HideSelfChanging(false))?;
    let shown = s.rows_at(noise)?;
    ensure!(shown.len() == 1 && shown[0].self_changing, "{shown:?}");
    s.run(Command::HideSelfChanging(true))?;

    s.act(TAKE_DAMAGE)?;
    s.next(Compare::Changed)?;
    ensure!(s.has(health)? && !s.has(noise)?, "marks did not survive the next scan");
    s.run(Command::HideSelfChanging(false))?;
    ensure!(s.has(noise)?, "a hidden value was dropped from the scan");
    s.run(Command::UndoScan)?;
    s.next(Compare::UnchangedFor(Duration::from_millis(300)))?;
    ensure!(!s.has(noise)? && !s.has(health)?, "changed values passed as unchanged");
    ensure!(s.has(s.rig.addr("chain"))?, "a constant value is missing");
    runs(&s.rig)
}

pub fn compares_snapshots(kind: Kind) -> Outcome {
    let mut s = Scanner::start(kind)?;
    let snapshot = |group| Command::TakeSnapshot { group, selection: Selection::default() };
    let compare = |value_type, relation| Command::CompareSnapshots { value_type, step: None, relation };
    let float = ValueType::Number(Number::Float);
    let early = s.run(compare(float, Relation::Lower));
    ensure!(matches!(early, Err(Error::NoSnapshot)), "{early:?}");
    for _ in 0..3 {
        let taken = s.job(snapshot(Group::Before))?;
        ensure!(taken.stats.bytes_read > 0, "{taken:?}");
        std::thread::sleep(Duration::from_millis(30));
    }
    s.act(TAKE_DAMAGE)?;
    for _ in 0..2 {
        s.job(snapshot(Group::After))?;
        std::thread::sleep(Duration::from_millis(30));
    }
    let (health, noise, falling) = (s.rig.addr("health"), s.rig.addr("noise"), s.rig.addr("hp_float"));
    let summary = s.job(compare(float, Relation::Lower))?;
    ensure!(summary.unstable > 0, "nothing changed within a group: {summary:?}");
    let rows = s.rows_at(health)?;
    ensure!(
        rows.len() == 1 && rows[0].value == Value::Float(87.0) && rows[0].previous == Some(Value::Float(100.0)),
        "{rows:?}"
    );
    ensure!(!s.has(noise)? && !s.has(falling)?, "a value that keeps changing passed");
    ensure!(s.info().snapshots.len() == 5, "{:?}", s.info());
    s.job(compare(float, Relation::Higher))?;
    ensure!(!s.has(health)?, "lower counts as higher");
    s.run(Command::UndoScan)?;
    ensure!(s.has(health)?, "undo did not bring the comparison back");
    s.job(compare(ValueType::All, Relation::Different))?;
    ensure!(s.has(s.rig.addr("health_int"))?, "the comparison of all types lost an integer");
    s.next(exact("87"))?;
    ensure!(s.has(health)?, "a scan cannot go on from a comparison");
    let id = s.info().snapshots[0].id;
    let used = s.info().disk_used;
    s.run(Command::RemoveSnapshot { id })?;
    ensure!(s.info().snapshots.len() == 4 && s.info().disk_used < used, "removing a snapshot freed nothing");
    runs(&s.rig)
}

/// `kill -9` in the middle of writing results.
pub fn killed_leaves_no_files(_: Kind) -> Outcome {
    let id = "killed-scan";
    let (mut child, mut lines) = spawn_role(&["scan"], id);
    let line = next_line(&mut lines)?;
    let scratch = tmp().join("killed").join("scratch");
    let open = || {
        let fds = fs::read_dir(format!("/proc/{}/fd", child.id())).into_iter().flatten().flatten();
        let maps = fs::read_to_string(format!("/proc/{}/maps", child.id())).unwrap_or_default();
        let place = scratch.to_str().unwrap();
        maps.contains(place)
            || fds.filter_map(|f| fs::read_link(f.path()).ok()).any(|p| p.to_string_lossy().contains(place))
    };
    let used = wait_until("a temporary file in use", open);
    child.kill()?;
    child.wait()?;
    used?;
    let target = line.strip_prefix("scanning ").ok_or(line.clone())?.parse()?;
    // SAFETY: the killed role started this process for us; it is our descendant now.
    unsafe { libc::kill(target, libc::SIGKILL) };
    let left: Vec<_> = fs::read_dir(&scratch)?.flatten().map(|f| f.path()).collect();
    ensure!(left.is_empty(), "files left behind: {left:?}");
    Ok(())
}

/// The process killed by [`killed_leaves_no_files`]. It scans its own child.
pub fn scan_forever() {
    // SAFETY: changes only who inherits orphaned descendants.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
    let id = Some("killed-scan".to_owned());
    let rig =
        Rig::start(Kind::parse("native64"), Via::Test, Options { args: &["--fill=64"], id, ..Default::default() });
    let scratch = tmp().join("killed").join("scratch");
    let mut session = Session::new(Config { scratch, disk_limit: 8 << 30, threads: 2, ..Config::default() });
    session.execute(Origin::User, Command::Attach { pid: rig.pid }).unwrap();
    println!("scanning {}", rig.pid);
    loop {
        let scan = Command::FirstScan {
            value_type: ValueType::All,
            compare: Compare::Unknown,
            float_match: FloatMatch::Rounded,
            step: None,
            selection: Selection::default(),
        };
        session.execute(Origin::User, scan).unwrap();
        session.execute(Origin::User, Command::WaitJob { time: Duration::from_secs(60) }).unwrap();
    }
}
