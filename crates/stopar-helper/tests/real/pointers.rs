//! Pointer paths over several real restarts of the program, each time with another layout of memory.

use crate::{
    checks::{Outcome, ensure, wait_until},
    rig::{Kind, Options, Platform, Rig, Via, tmp},
    table::{FLOAT, User, ask, config},
};
use libtest_mimic::Failed;
use std::{
    collections::BTreeSet,
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_app::{
    Command, Config, Error, JobState, Narrowing, Origin, PathModules, PathOptions, PathRow, PathStage, PathsInfo,
    Reply, Selection, Session,
    core::{Compare, FloatMatch, Kind as Number, ValueType},
};
use stopar_target::Memory;

const WORLD: &[&str] = &["--world"];

impl User {
    fn paths(&mut self) -> Result<PathsInfo, Failed> {
        let info = ask!(self, Command::PathsInfo, Reply::Paths(info) => info);
        Ok(*info.ok_or("no paths")?)
    }

    fn path_rows(&mut self) -> Result<Vec<PathRow>, Failed> {
        ask!(self, Command::Paths { offset: 0, limit: usize::MAX }, Reply::PathRows(rows) => Ok(rows))
    }

    /// Ends the program and starts it again; Stopar goes on.
    fn restart_game(&mut self, kind: Kind) -> Outcome {
        let old = self.rig.mem.pid();
        // SAFETY: we started the process.
        unsafe { libc::kill(old, libc::SIGKILL) };
        wait_until("the end of the program", || !self.rig.mem.is_alive())?;
        ensure!(self.paths()?.stage == PathStage::Waiting, "{:?}", self.paths()?.stage);
        // The old one goes first, so that its prefix can be used again.
        self.rig = {
            let Rig { .. } = std::mem::replace(&mut self.rig, placeholder());
            Rig::start(kind, Via::Test, Options { args: WORLD, ..Default::default() })
        };
        self.attach_again()
    }

    fn attach_again(&mut self) -> Outcome {
        // It is recognized by its program, not by its name alone.
        let info = self.paths()?;
        let find = Command::FindProgram { program: info.program, file: info.file };
        let found = ask!(self, find, Reply::Descriptions(all) => all);
        ensure!(found.iter().any(|d| d.pid == self.rig.pid), "the new process was not found: {found:?}");
        self.run(Command::Attach { pid: self.rig.pid })?;
        ensure!(self.paths()?.stage == PathStage::FindAgain, "{:?}", self.paths()?.stage);
        Ok(())
    }

    fn find_value(&mut self, text: &str, first: bool) -> Outcome {
        let (compare, float_match) = (Compare::Exact(text.into()), FloatMatch::Rounded);
        self.scan(if first {
            let value_type = ValueType::Number(Number::Float);
            Command::FirstScan { value_type, compare, float_match, step: None, selection: Selection::default() }
        } else {
            Command::NextScan { compare, float_match }
        })
    }

    fn finish_job(&mut self) -> Outcome {
        let wait = Command::WaitJob { time: Duration::from_secs(60) };
        ask!(self, wait, Reply::Job(JobState::Finished(s)) => ensure!(s.paths, "{s:?}"));
        Ok(())
    }
}

/// Stands in for a program that has ended.
pub fn placeholder() -> Rig {
    Rig {
        id: "none".into(),
        pid: 0,
        root: 0,
        addresses: Default::default(),
        mem: Memory::open(std::process::id() as i32).expect("own memory"),
        client: None,
        prefix: None,
    }
}

/// Module, its offset, and the offsets, as they stay after a restart.
type Known = (String, u64, Vec<i32>);

fn known(rows: &[PathRow]) -> BTreeSet<Known> {
    rows.iter().map(|r| (r.module.to_string(), r.offset, r.offsets.clone())).collect()
}

/// Paths may start in all modules of the game without those of the system, and too many paths come with advice.
pub fn leave_out_the_system(kind: Kind) -> Outcome {
    let few = 1;
    let keep = config(&format!("pointers-system-{}", kind.name()));
    let mut u = User::start_with(kind, WORLD, Some(Config { max_paths: few, ..keep }))?;
    let health = u.rig.addr("player_health");
    let exe = std::path::Path::new(kind.program()?).file_name().unwrap().to_str().unwrap().to_owned();
    let find = |u: &mut User, modules| -> Outcome {
        let options = Some(PathOptions { depth: 4, max_offset: 0x400, negative: true, modules, last: None });
        u.run(Command::FindPaths { addr: health, kind: FLOAT, name: "Health".into(), options, last: None })?;
        u.finish_job()
    };
    let modules = ask!(u, Command::ListModules, Reply::Modules(m) => m);
    let native = kind.platform == Platform::Native;
    let program = ask!(u, Command::Status, Reply::Status(Some(s)) => s.process.program.clone());
    let own: Vec<_> = modules.iter().filter(|m| !m.is_system(&program, native)).map(|m| m.name.clone()).collect();
    ensure!(own == [exe.clone()] && modules.len() > 1, "{own:?} of {} modules", modules.len());

    find(&mut u, PathModules::All)?;
    let info = u.paths()?;
    let ways: Vec<Narrowing> = info.narrower().into_iter().map(|(way, _)| way).collect();
    ensure!(info.found == few && ways.starts_with(&[Narrowing::NotNegative, Narrowing::GameModules]), "{info:?}");
    find(&mut u, PathModules::Game)?;
    let rows = u.path_rows()?;
    ensure!(!rows.is_empty() && rows.iter().all(|r| *r.module == *exe), "{rows:?}");
    Ok(())
}

pub fn last_after_restarts(kind: Kind) -> Outcome {
    let keep = config(&format!("pointers-{}", kind.name()));
    let mut u = User::start_with(kind, WORLD, Some(keep.clone()))?;
    let last = if kind.bits == 64 { 0x1a0 } else { 0x19c };
    // Where the two paths that always work start.
    let modules = ask!(u, Command::ListModules, Reply::Modules(m) => m);
    let mut expected = Vec::new();
    for (name, offsets) in [("world", vec![0x38, 0x2b0, last]), ("engine", vec![0x20, 0x38, 0x2b0, last])] {
        let addr = u.rig.addr(name);
        let module = modules.iter().find(|m| (m.base..m.base + m.size).contains(&addr)).ok_or("not in a module")?;
        expected.push((module.name.clone(), addr - module.base, offsets));
    }

    let world = u.rig.addr("world");
    let find = |addr, options| Command::FindPaths { addr, kind: FLOAT, name: "Health".into(), options, last: None };
    let result = u.session.execute(Origin::User, find(world, None));
    ensure!(matches!(result, Err(Error::Static { .. })), "an address in a module needs no pointer: {result:?}");
    let health = u.rig.addr("player_health");
    let elsewhere = PathOptions { modules: PathModules::Named("missing.dll".into()), ..Default::default() };
    ensure!(matches!(u.session.execute(Origin::User, find(health, Some(elsewhere))), Err(Error::NoModule)), "module");
    // The microseconds since the start of the program pass through the addresses of its heap. When the search meets them
    // there, a path begins with them that leads elsewhere a moment later.
    let clock = u.rig.addr("elapsed_us");
    // Too short to get there.
    u.run(find(health, Some(PathOptions { depth: 1, max_offset: 0x40, ..Default::default() })))?;
    u.finish_job()?;
    let by_clock = |rows: &[PathRow]| rows.iter().all(|r| r.through.first() == Some(&clock));
    let (info, rows) = (u.paths()?, u.path_rows()?);
    ensure!(info.found == rows.len() as u64 && by_clock(&rows) && !info.automatic, "{rows:?}: {info:?}");

    // All paths but those of the clock have to hold.
    let hold = |rows: &[PathRow]| -> Outcome {
        for row in rows.iter().filter(|r| r.through.first() != Some(&clock)) {
            ensure!(row.end() == Some(health) && row.value.as_deref() == Some("100"), "{row:?}");
        }
        Ok(())
    };
    // The automatic search ends with the first options that give enough paths. The memory is laid out by chance, so now
    // and then there are hundreds of them already with three pointers, or more with five than are kept. It has to have
    // all that fit into the options it chose, up to the length it says is complete.
    u.run(find(health, None))?;
    u.finish_job()?;
    let info = u.paths()?;
    ensure!(info.stage == PathStage::Checked && info.automatic && info.not_saved.is_none(), "{info:?}");
    ensure!(info.left == info.found, "{info:?}");
    let complete = info.limit.as_ref().map_or(info.options.depth, |l| l.complete);
    ensure!(complete >= expected[0].2.len(), "{info:?}");
    let limit = info.up_to[complete] as usize;
    let rows = ask!(u, Command::Paths { offset: 0, limit }, Reply::PathRows(rows) => rows);
    ensure!(rows.len() == limit && rows.is_sorted_by_key(|r| r.offsets.len()), "shorter paths come first");
    let found = known(&rows);
    let missing: Vec<_> = expected.iter().filter(|e| e.2.len() <= complete && !found.contains(e)).collect();
    ensure!(missing.is_empty(), "missing {missing:?}: {info:?}");
    hold(&rows)?;

    // With these options both paths have to be there however the memory is laid out.
    let options = PathOptions { depth: 4, max_offset: 0x400, ..Default::default() };
    u.run(find(health, Some(options)))?;
    u.finish_job()?;
    let info = u.paths()?;
    let rows = u.path_rows()?;
    ensure!(info.stage == PathStage::Checked && !info.automatic && info.not_saved.is_none(), "{info:?}");
    ensure!(info.found == rows.len() as u64 && info.left == info.found && info.limit.is_none(), "{info:?}");
    ensure!(rows.is_sorted_by_key(|r| r.offsets.len()), "shorter paths come first");
    let first = known(&rows);
    ensure!(expected.iter().all(|e| first.contains(e)), "missing {expected:?} among {} paths", first.len());
    hold(&rows)?;
    let result = u.session.execute(Origin::User, Command::ComparePaths { addr: health });
    ensure!(matches!(result, Err(Error::NotRestarted)), "{result:?}");

    let mut addresses = BTreeSet::from([health]);
    let mut left = first;
    for restart in 1..=3 {
        if restart == 2 {
            // Stopar is started again as well.
            u.session = Session::new(keep.clone());
            u.run(Command::Attach { pid: u.rig.pid })?;
            let deadline = Instant::now() + Duration::from_secs(20);
            while u.paths().is_err() {
                ensure!(Instant::now() < deadline, "the paths were not read from the disk");
                sleep(Duration::from_millis(5));
            }
            ensure!(known(&u.path_rows()?) == left, "other paths came back from the disk");
            ensure!(u.paths()?.stage == PathStage::Checked && u.paths()?.rounds.len() == 2, "{:?}", u.paths()?);
        }
        u.restart_game(kind)?;
        let health = u.rig.addr("player_health");
        addresses.insert(health);

        // The way the window leads: the value now, the value after a change.
        u.find_value("100", true)?;
        u.hit()?;
        u.find_value("87", false)?;
        let deadline = Instant::now() + Duration::from_secs(20);
        let suggestion = loop {
            if let Some(suggestion) = u.paths()?.suggestion {
                break suggestion;
            }
            ensure!(Instant::now() < deadline, "no address is suggested");
            sleep(Duration::from_millis(5));
        };
        ensure!(suggestion.addr == health && suggestion.paths >= 2, "{suggestion:?}, not {health:x}");
        let rows = u.rows(usize::MAX)?;
        ensure!(rows.iter().any(|r| r.addr == health && r.paths == Some(suggestion.paths)), "paths of a result");
        let shown = u.rig.addr("shown_health");
        ensure!(rows.iter().any(|r| r.addr == shown && r.paths < Some(suggestion.paths)), "the copy is a result too");

        // Somewhere no path leads: nothing may be lost.
        u.run(Command::ComparePaths { addr: health + 0x4_0001 })?;
        u.finish_job()?;
        let info = u.paths()?;
        ensure!(info.missed == Some(health + 0x4_0001) && info.left == left.len() as u64, "{info:?}");

        u.run(Command::ComparePaths { addr: health })?;
        u.finish_job()?;
        let info = u.paths()?;
        let rows = u.path_rows()?;
        let now = known(&rows);
        ensure!(
            info.stage == PathStage::Checked && info.missed.is_none() && info.rounds.len() == restart + 1,
            "{info:?}"
        );
        ensure!(now.is_subset(&left) && now.len() as u64 == info.left && info.not_saved.is_none(), "{info:?}");
        ensure!(rows.iter().all(|r| r.end() == Some(health) && r.survived == restart), "a path leads elsewhere");
        ensure!(expected.iter().all(|e| now.contains(e)), "a path that always works was removed");
        if restart == 1 {
            u.run(Command::UndoComparePaths)?;
            ensure!(u.paths()?.stage == PathStage::FindAgain && known(&u.path_rows()?) == left, "undo");
            u.run(Command::ComparePaths { addr: health })?;
            u.finish_job()?;
        }
        left = now;
    }
    ensure!(addresses.len() >= 3, "the memory was laid out the same way: {addresses:x?}");
    let info = u.paths()?;
    ensure!(info.left < info.found, "no path was removed: {info:?}");

    // Removed paths can be shown again, those that lasted longer first.
    u.run(Command::FilterPaths { text: String::new(), up_to: None, removed: true })?;
    let rows = u.path_rows()?;
    ensure!(rows.len() as u64 == info.found && rows.is_sorted_by_key(|r| 3 - r.survived), "{} rows", rows.len());
    let text = format!("{}+{:x}", expected[0].0, expected[0].1);
    u.run(Command::FilterPaths { text, up_to: Some(3), removed: false })?;
    wait_until("the filter", || u.paths().is_ok_and(|i| i.filter.is_some_and(|f| !f.running)))?;
    let rows = u.path_rows()?;
    let fits = |r: &PathRow| *r.module == *expected[0].0 && r.offset == expected[0].1 && r.offsets.len() <= 3;
    ensure!(rows.iter().all(fits) && known(&rows).contains(&expected[0]), "{} rows match", rows.len());
    ensure!(rows.len() == left.iter().filter(|(_, at, o)| *at == expected[0].1 && o.len() <= 3).count(), "filter");
    u.run(Command::FilterPaths { text: String::new(), up_to: None, removed: false })?;

    // The best path into the table, and from its file after another restart.
    ask!(u, Command::AddPaths { parent: None, offset: 0, limit: 1 }, Reply::Added(k) => ensure!(k.len() == 1, "{k:?}"));
    let file = tmp().join(&u.rig.id).with_extension("CT");
    let save = Command::SaveTable { path: Some(file.clone()), overwrite: false };
    ask!(u, save, Reply::Table(_) => ());
    u.restart_game(kind)?;
    u.session = Session::new(keep);
    u.run(Command::Attach { pid: u.rig.pid })?;
    ask!(u, Command::OpenTable { path: file }, Reply::Table(_) => ());
    let key = u.entry("Health")?.key;
    ensure!(u.value(key)?.address == Some(u.rig.addr("player_health")), "{:?}", u.value(key)?);
    ensure!(u.text(key)? == "100", "{:?}", u.value(key)?);
    u.run(Command::Freeze { key, on: true })?;
    u.hit()?;
    let now = |u: &User| u.rig.mem.read_array(u.rig.addr("player_health")).map(f32::from_le_bytes);
    wait_until("the frozen value", || now(&u).is_ok_and(|v| v == 100.))?;
    if kind.platform == Platform::Native {
        u.run(Command::ForgetPaths)?;
        let info = ask!(u, Command::PathsInfo, Reply::Paths(info) => info);
        ensure!(info.is_none(), "{info:?}");
    }
    Ok(())
}
