//! State of the scan: steps that can be undone, snapshots, and the job running in the background.

use crate::{
    Error,
    selection::{Rule, Selection},
};
use std::{
    env,
    ffi::CString,
    mem,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};
use stopar_core::{
    Compare, Control, Disk, Engine, FloatMatch, Kind, Query, Region, Relation, ResultSet, Row, Snapshot, Source, Stats,
    Value, ValueType, merge_regions,
};
use stopar_target::{Memory, maps};

/// Left free on the disk whatever the limit says.
const DISK_RESERVE: u64 = 1 << 30;

#[derive(Debug, Clone)]
pub struct Config {
    /// Directory for results and snapshots. It should be on a disk, not in RAM.
    pub scratch: PathBuf,
    /// Most disk space they may take.
    pub disk_limit: u64,
    pub threads: usize,
    /// The helper for processes that can be accessed without a password.
    pub helper: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let cache = absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")));
        Self {
            scratch: cache.unwrap_or_else(env::temp_dir).join("stopar"),
            disk_limit: 16 << 30,
            // The other half of the processor stays free for the game.
            threads: thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2)),
            helper: stopar_helper::INSTALLED_HELPER.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Before,
    After,
}

#[derive(Debug, Clone)]
pub struct SnapshotInfo {
    pub id: u32,
    pub group: Group,
    pub taken: SystemTime,
    pub bytes: u64,
}

/// One line of the list of steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepInfo {
    pub label: String,
    pub results: u64,
}

#[derive(Debug, Clone)]
pub struct ScanInfo {
    pub steps: Vec<StepInfo>,
    /// Results of the last step, including those that change on their own.
    pub results: u64,
    pub self_changing: u64,
    pub hide_self_changing: bool,
    pub can_undo: bool,
    pub snapshots: Vec<SnapshotInfo>,
    pub disk_used: u64,
    pub disk_limit: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResultRow {
    pub addr: u64,
    /// `None` for texts and byte patterns.
    pub kind: Option<Kind>,
    /// Value found by the last scan.
    pub value: Value,
    /// Value before that, if there was an earlier scan.
    pub previous: Option<Value>,
    /// Value right now, `None` if it cannot be read any more.
    pub current: Option<Value>,
    pub self_changing: bool,
}

/// What to try when nothing was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    /// No memory could be read, so the value may well be there.
    NothingRead,
    AllTypes,
    Unaligned,
    /// Include memory that is not writable.
    AllMemory,
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    /// Results left; zero for a snapshot.
    pub results: u64,
    /// What was read, and what could not be.
    pub stats: Stats,
    pub elapsed: Duration,
    pub hint: Option<Hint>,
    /// Snapshots only: addresses left out because they changed within a group.
    pub unstable: u64,
}

#[derive(Debug, Clone, Default)]
pub enum JobState {
    #[default]
    Idle,
    Running {
        /// From 0 to 1.
        progress: f32,
        found: u64,
    },
    Finished(Summary),
    Failed(Arc<Error>),
}

struct Step {
    label: String,
    results: u64,
    /// `None` once it had to make room for newer results.
    set: Option<ResultSet>,
    previous: Option<ResultSet>,
    /// Results of comparing snapshots, which replace those of a scan until undone.
    comparison: bool,
}

struct Taken {
    info: SnapshotInfo,
    snapshot: Arc<Snapshot>,
}

enum Done {
    First(Step),
    Next(Step),
    Marked(ResultSet),
    Snapshot(Group, SystemTime, Snapshot),
}

struct Job {
    control: Arc<Control>,
    thread: JoinHandle<Result<(Done, Summary), Error>>,
}

pub(crate) struct Scan {
    engine: Engine,
    disk_limit: u64,
    steps: Vec<Step>,
    hide_self_changing: bool,
    snapshots: Vec<Taken>,
    next_id: u32,
    /// Settings of the first scan, for hints.
    step: Option<usize>,
    selection: Selection,
    job: Option<Job>,
    last: JobState,
}

/// Memory of the running target, limited to what it can read itself.
///
/// `/proc/pid/mem` also reads mappings without any access as zeros. Wine turns freed memory into
/// such mappings, so without the limit freed values would look like valid zeros.
struct Live<'a> {
    memory: &'a Memory,
    readable: Vec<Region>,
}

impl<'a> Live<'a> {
    fn new(memory: &'a Memory) -> Result<Self, Error> {
        let maps = maps::read(memory.pid())?;
        if maps.is_empty() {
            return Err(stopar_target::Error::Gone.into());
        }
        let everything = Selection { writable: Rule::Any, ..Selection::default() };
        Ok(Self { memory, readable: merge_regions(everything.regions(&maps)) })
    }

    fn value(&self, row: &Row, value_type: ValueType) -> Option<Value> {
        let mut bytes = vec![0; row.width];
        (self.read(row.addr, &mut bytes) == row.width).then(|| row.decode(value_type, &bytes))?
    }
}

impl Source for Live<'_> {
    fn read(&self, addr: u64, buf: &mut [u8]) -> usize {
        let next = self.readable.partition_point(|r| r.end <= addr);
        let Some(region) = self.readable.get(next).filter(|r| r.start <= addr) else { return 0 };
        let len = buf.len().min((region.end - addr) as usize);
        self.memory.read_partial(addr, &mut buf[..len])
    }
}

fn lower_priority() {
    // SAFETY: on Linux, 0 means the calling thread. Failure only leaves the priority as it was.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
}

fn free_space(dir: &Path) -> Option<u64> {
    let existing = dir.ancestors().find(|d| d.exists())?;
    let path = CString::new(existing.as_os_str().as_bytes()).ok()?;
    // SAFETY: all zeros is a valid statvfs, and the kernel only writes into it.
    let mut stat: libc::statvfs = unsafe { mem::zeroed() };
    // SAFETY: the path is terminated and `stat` outlives the call.
    (unsafe { libc::statvfs(path.as_ptr(), &mut stat) } == 0).then(|| stat.f_bavail * stat.f_frsize)
}

/// A process that ended has no memory map left, and reads look like unmapped memory.
fn check_alive(memory: &Memory) -> Result<(), Error> {
    if maps::read(memory.pid())?.is_empty() { Err(stopar_target::Error::Gone.into()) } else { Ok(()) }
}

fn hint(value_type: ValueType, step: Option<usize>, selection: &Selection, summary: &Summary) -> Option<Hint> {
    if summary.results > 0 {
        None
    } else if summary.stats.bytes_read == 0 && summary.stats.bytes_failed > 0 {
        Some(Hint::NothingRead)
    } else if matches!(value_type, ValueType::Number(_)) {
        Some(Hint::AllTypes)
    } else if value_type == ValueType::All && step != Some(1) {
        Some(Hint::Unaligned)
    } else {
        (selection.writable == Rule::Only).then_some(Hint::AllMemory)
    }
}

impl Scan {
    pub fn new(config: Config) -> Self {
        let mut engine = Engine::new(Arc::new(Disk::new(config.scratch, config.disk_limit)), config.threads);
        engine.thread_start = lower_priority;
        Self {
            engine,
            disk_limit: config.disk_limit,
            steps: Vec::new(),
            hide_self_changing: false,
            snapshots: Vec::new(),
            next_id: 1,
            step: None,
            selection: Selection::default(),
            job: None,
            last: JobState::Idle,
        }
    }

    /// Forgets everything, for example when another process is attached.
    pub fn reset(&mut self) {
        self.cancel();
        self.steps.clear();
        self.snapshots.clear();
        self.hide_self_changing = false;
        self.last = JobState::Idle;
    }

    /// Takes over the outcome of a finished job.
    pub fn settle(&mut self) {
        let Some(job) = self.job.take_if(|job| job.thread.is_finished()) else { return };
        self.last = match job.thread.join() {
            Ok(Ok((done, summary))) => {
                self.accept(done);
                JobState::Finished(summary)
            }
            Ok(Err(e)) => JobState::Failed(Arc::new(e)),
            Err(_) => JobState::Failed(Arc::new(Error::Internal)),
        };
    }

    fn accept(&mut self, done: Done) {
        match done {
            Done::First(step) => {
                self.steps = vec![step];
                self.hide_self_changing = false;
            }
            Done::Next(step) => self.steps.push(step),
            Done::Marked(set) => {
                if let Some(step) = self.steps.last_mut() {
                    step.set = Some(set);
                    self.hide_self_changing = true;
                }
            }
            Done::Snapshot(group, taken, snapshot) => {
                let info = SnapshotInfo { id: self.next_id, group, taken, bytes: snapshot.len() };
                self.next_id += 1;
                self.snapshots.push(Taken { info, snapshot: Arc::new(snapshot) });
            }
        }
    }

    pub fn state(&mut self) -> JobState {
        match &self.job {
            Some(job) => JobState::Running { progress: job.control.progress(), found: job.control.found() },
            None => self.last.clone(),
        }
    }

    pub fn wait(&mut self, time: Duration) -> JobState {
        let start = Instant::now();
        while self.job.as_ref().is_some_and(|job| !job.thread.is_finished()) && start.elapsed() < time {
            thread::sleep(Duration::from_millis(1));
        }
        self.settle();
        self.state()
    }

    /// Stops the running job and waits for its threads. Earlier results stay.
    pub fn cancel(&mut self) {
        if let Some(job) = self.job.take() {
            job.control.cancel();
            let _ = job.thread.join();
            self.last = JobState::Idle;
        }
    }

    fn start(
        &mut self,
        memory: &Arc<Memory>,
        work: impl FnOnce(&Engine, &Live, &Control) -> Result<(Done, Summary), Error> + Send + 'static,
    ) -> Result<(), Error> {
        self.idle()?;
        self.make_room();
        let (engine, memory) = (self.engine.clone(), memory.clone());
        let control = Arc::new(Control::default());
        let shared = control.clone();
        let thread = thread::Builder::new()
            .name("scan".into())
            .spawn(move || {
                let start = Instant::now();
                let result = work(&engine, &Live::new(&memory)?, &shared);
                // Without this, a game that quit would look like a scan that found nothing.
                if !matches!(result, Err(Error::Scan(stopar_core::Error::Cancelled))) {
                    check_alive(&memory)?;
                }
                let (done, summary) = result?;
                Ok((done, Summary { elapsed: start.elapsed(), ..summary }))
            })
            .map_err(|e| Error::Target(stopar_target::Error::Io(e)))?;
        self.job = Some(Job { control, thread });
        Ok(())
    }

    pub fn idle(&self) -> Result<(), Error> {
        if self.job.is_some() { Err(Error::Busy) } else { Ok(()) }
    }

    /// Adjusts the limit to the free space and drops the oldest steps if the next one, which is
    /// at most about as large as the last, would not fit.
    fn make_room(&mut self) {
        let disk = &self.engine.disk;
        let free = free_space(disk.dir()).unwrap_or(u64::MAX);
        disk.set_limit(self.disk_limit.min(disk.used().saturating_add(free.saturating_sub(DISK_RESERVE))));
        let next = self.current().map_or(0, ResultSet::disk_size);
        for index in 0..self.steps.len().saturating_sub(1) {
            if self.engine.disk.used() + next <= self.engine.disk.limit() {
                break;
            }
            self.steps[index].set = None;
            self.steps[index].previous = None;
            // The last step still shows its previous values.
            if index + 2 < self.steps.len() {
                self.steps[index + 1].previous = None;
            }
        }
    }

    pub fn set_disk_limit(&mut self, bytes: u64) {
        self.disk_limit = bytes;
    }

    fn current(&self) -> Option<&ResultSet> {
        self.steps.last()?.set.as_ref()
    }

    fn results(&self) -> Result<ResultSet, Error> {
        self.current().cloned().ok_or(Error::NoResults)
    }

    fn regions(memory: &Memory, selection: &Selection) -> Result<Vec<Region>, Error> {
        let maps = maps::read(memory.pid())?;
        if maps.is_empty() {
            return Err(stopar_target::Error::Gone.into());
        }
        let regions = selection.regions(&maps);
        if regions.is_empty() { Err(Error::NothingSelected) } else { Ok(regions) }
    }

    pub fn first(
        &mut self,
        memory: &Arc<Memory>,
        value_type: ValueType,
        compare: Compare,
        float_match: FloatMatch,
        step: Option<usize>,
        selection: Selection,
    ) -> Result<(), Error> {
        self.idle()?;
        let query = Query::first(value_type, step, &compare, float_match)?;
        let regions = Self::regions(memory, &selection)?;
        self.start(memory, move |engine, live, control| {
            let (set, stats) = engine.first(live, regions, &query, control)?;
            let mut summary = Summary { results: set.len(), stats, ..Default::default() };
            summary.hint = hint(value_type, step, &selection, &summary);
            let results = set.len();
            Ok((
                Done::First(Step {
                    label: compare.to_string(),
                    results,
                    set: Some(set),
                    previous: None,
                    comparison: false,
                }),
                summary,
            ))
        })?;
        (self.step, self.selection) = (step, selection);
        Ok(())
    }

    pub fn next(&mut self, memory: &Arc<Memory>, compare: Compare, float_match: FloatMatch) -> Result<(), Error> {
        self.idle()?;
        let old = self.results()?;
        let query = Query::next(&old, &compare, float_match)?;
        let (step, selection) = (self.step, self.selection);
        self.start(memory, move |engine, live, control| {
            let (set, stats) = engine.next(live, &old, &query, control)?;
            let mut summary = Summary { results: set.len(), stats, ..Default::default() };
            summary.hint = hint(old.value_type(), step, &selection, &summary);
            let results = set.len();
            let label = compare.to_string();
            let step = Step { label, results, set: Some(set), previous: Some(old), comparison: false };
            Ok((Done::Next(step), summary))
        })
    }

    pub fn undo(&mut self) -> Result<(), Error> {
        self.idle()?;
        let last = self.steps.last().ok_or(Error::NothingToUndo)?;
        match self.steps.len() {
            1 if !last.comparison => return Err(Error::NothingToUndo),
            1 => {}
            n if self.steps[n - 2].set.is_none() => return Err(Error::StepDropped),
            _ => {}
        }
        self.steps.pop();
        self.last = JobState::Idle;
        Ok(())
    }

    pub fn clear(&mut self) -> Result<(), Error> {
        self.idle()?;
        self.steps.clear();
        self.hide_self_changing = false;
        self.last = JobState::Idle;
        Ok(())
    }

    pub fn watch(&mut self, memory: &Arc<Memory>, time: Duration) -> Result<(), Error> {
        self.idle()?;
        let old = self.results()?;
        self.start(memory, move |engine, live, control| {
            let (set, stats) = engine.mark_self_changing(live, &old, time, control)?;
            let summary = Summary { results: set.len(), stats, ..Default::default() };
            Ok((Done::Marked(set), summary))
        })
    }

    pub fn hide_self_changing(&mut self, hide: bool) {
        self.hide_self_changing = hide;
    }

    pub fn forget_self_changing(&mut self) -> Result<(), Error> {
        self.idle()?;
        let set = self.steps.last_mut().and_then(|s| s.set.as_mut()).ok_or(Error::NoResults)?;
        *set = set.without_marks();
        Ok(())
    }

    pub fn take_snapshot(&mut self, memory: &Arc<Memory>, group: Group, selection: Selection) -> Result<(), Error> {
        self.idle()?;
        let regions = Self::regions(memory, &selection)?;
        let taken = SystemTime::now();
        self.start(memory, move |engine, live, control| {
            let (snapshot, stats) = engine.snapshot(live, regions, control)?;
            Ok((Done::Snapshot(group, taken, snapshot), Summary { stats, ..Default::default() }))
        })
    }

    pub fn remove_snapshot(&mut self, id: u32) -> Result<(), Error> {
        let before = self.snapshots.len();
        self.snapshots.retain(|s| s.info.id != id);
        if self.snapshots.len() == before { Err(Error::NoSnapshot) } else { Ok(()) }
    }

    pub fn compare_snapshots(
        &mut self,
        memory: &Arc<Memory>,
        value_type: ValueType,
        step: Option<usize>,
        relation: Relation,
    ) -> Result<(), Error> {
        self.idle()?;
        let group = |group| -> Vec<Arc<Snapshot>> {
            self.snapshots.iter().filter(|s| s.info.group == group).map(|s| s.snapshot.clone()).collect()
        };
        let (before, after) = (group(Group::Before), group(Group::After));
        if before.is_empty() || after.is_empty() {
            return Err(Error::NoSnapshot);
        }
        let label = match relation {
            Relation::Different => "Snapshots, different after",
            Relation::Higher => "Snapshots, higher after",
            Relation::Lower => "Snapshots, lower after",
        };
        self.start(memory, move |engine, _, control| {
            let found = engine.compare(&before, &after, value_type, step, relation, control)?;
            let results = found.after.len();
            let summary = Summary { results, unstable: found.unstable, ..Default::default() };
            let step = Step {
                label: label.into(),
                results,
                set: Some(found.after),
                previous: Some(found.before),
                comparison: true,
            };
            Ok((Done::Next(step), summary))
        })
    }

    pub fn info(&self) -> ScanInfo {
        let last = self.steps.last();
        let earlier = self.steps.len().checked_sub(2).map(|i| self.steps[i].set.is_some());
        ScanInfo {
            steps: self.steps.iter().map(|s| StepInfo { label: s.label.clone(), results: s.results }).collect(),
            results: last.map_or(0, |s| s.results),
            self_changing: self.current().map_or(0, ResultSet::self_changing),
            hide_self_changing: self.hide_self_changing,
            can_undo: earlier.unwrap_or(last.is_some_and(|s| s.comparison)),
            snapshots: self.snapshots.iter().map(|s| s.info.clone()).collect(),
            disk_used: self.engine.disk.used(),
            disk_limit: self.engine.disk.limit(),
        }
    }

    /// Rows with their values now. Only the visible ones are read.
    pub fn rows(&self, memory: &Memory, offset: u64, limit: usize) -> Vec<ResultRow> {
        let Some(set) = self.current() else { return Vec::new() };
        // The rows can be shown even when the program has ended.
        let live = Live::new(memory).ok();
        let rows = set.rows(self.hide_self_changing, offset, limit);
        let previous = self.steps.last().and_then(|s| s.previous.as_ref());
        let previous = previous.map_or_else(|| vec![None; rows.len()], |p| p.values_at(&rows));
        let now = |row: &Row| live.as_ref()?.value(row, set.value_type());
        rows.into_iter()
            .zip(previous)
            .map(|(row, previous)| ResultRow {
                addr: row.addr,
                kind: row.kind,
                current: now(&row),
                value: row.value,
                previous,
                self_changing: row.self_changing,
            })
            .collect()
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel();
    }
}
