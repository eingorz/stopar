//! State of the scan: steps that can be undone, snapshots, and the job running in the background.

use crate::{
    Error,
    lua::SharedKeyboard,
    places::{Place, Places},
    pointers::Found,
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
use stopar_target::{Mapping, Memory, maps};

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
    /// The program that runs Lua scripts from tables.
    pub lua: PathBuf,
    /// Opens web pages, with the address as its only argument.
    pub opener: PathBuf,
    /// The keyboard as the window sees it. Without it, scripts cannot ask for keys.
    pub keyboard: SharedKeyboard,
    /// How often frozen values are written.
    pub freeze_interval: Duration,
    /// Directory for pointer paths, which stay between runs of Stopar.
    pub paths: PathBuf,
    /// File with marks of scripts the user has allowed; without it they are forgotten at the end.
    pub allowed_scripts: Option<PathBuf>,
    /// Most paths one pointer scan may find.
    pub max_paths: u64,
    /// Most RAM for the search for paths, in bytes. It never takes more than a quarter of what is free.
    pub path_memory: u64,
    /// `$XDG_RUNTIME_DIR`, where AI agents connect once the user lets them.
    pub runtime: Option<PathBuf>,
    /// How long the user has to answer a question of an agent.
    pub agent_question: Duration,
    /// How long one call of an agent waits for the player, unless the program of the agent can wait for hours.
    pub agent_wait: Duration,
}

impl Default for Config {
    fn default() -> Self {
        let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let cache = absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")));
        let data = absolute("XDG_DATA_HOME").or_else(|| Some(absolute("HOME")?.join(".local/share")));
        Self {
            allowed_scripts: data.as_ref().map(|data| data.join("stopar/scripts")),
            paths: data.unwrap_or_else(env::temp_dir).join("stopar/pointers"),
            max_paths: 5_000_000,
            path_memory: 2 << 30,
            runtime: stopar_agent::runtime_dir(),
            agent_question: Duration::from_secs(120),
            // Many programs give up after a minute.
            agent_wait: Duration::from_secs(50),
            scratch: cache.unwrap_or_else(env::temp_dir).join("stopar"),
            disk_limit: 16 << 30,
            // The other half of the processor stays free for the game.
            threads: thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2)),
            helper: stopar_helper::INSTALLED_HELPER.into(),
            lua: "/usr/lib/stopar/stopar-lua".into(),
            opener: "xdg-open".into(),
            keyboard: SharedKeyboard::default(),
            freeze_interval: Duration::from_millis(50),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Before,
    After,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanInfo {
    pub steps: Vec<StepInfo>,
    /// Results of the last step, including those that change on their own.
    pub results: u64,
    pub self_changing: u64,
    pub hide_self_changing: bool,
    /// Results in modules, which stay at the same place after a restart of the game.
    pub in_modules: u64,
    /// Set while a filter is on.
    pub filter: Option<FilterInfo>,
    /// Changes whenever the rows do.
    pub version: u64,
    /// Type of the last scan.
    pub value_type: Option<ValueType>,
    /// The last step compares snapshots.
    pub comparison: bool,
    pub can_undo: bool,
    pub snapshots: Vec<SnapshotInfo>,
    pub disk_used: u64,
    /// Highest use since the last job began.
    pub disk_peak: u64,
    pub disk_limit: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilterInfo {
    pub found: u64,
    pub running: bool,
    /// There may be more than were looked for.
    pub limited: bool,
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
    pub place: Place,
    /// Up to eight bytes in memory right now, for showing the address as other types.
    pub bytes: Vec<u8>,
    /// How many pointer paths lead there, when the value is looked for again after a restart.
    pub paths: Option<u64>,
}

/// Most results a filter collects. Nobody reads through more, and they are kept in RAM.
const FILTER_LIMIT: usize = 100_000;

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
    /// It was a scan or a check of pointer paths, not one of values.
    pub paths: bool,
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

#[derive(Clone)]
struct Step {
    label: String,
    results: u64,
    /// `None` once it had to make room for newer results.
    set: Option<ResultSet>,
    previous: Option<ResultSet>,
    in_modules: u64,
    /// Results of comparing snapshots, which replace those of a scan until undone.
    comparison: bool,
    by_agent: bool,
}

/// Steps of the user that an agent has replaced. They come back with one undo.
struct Kept {
    steps: Vec<Step>,
    hide_self_changing: bool,
    /// How many steps the agent has made instead. What the user adds to them is undone first.
    instead: usize,
}

struct Taken {
    info: SnapshotInfo,
    snapshot: Arc<Snapshot>,
    by_agent: bool,
}

enum Done {
    First(Step),
    Next(Step),
    Marked(ResultSet),
    Snapshot(Group, SystemTime, Snapshot),
    Paths(Found),
}

/// Results that match a filter, collected in the background.
struct Filter {
    control: Arc<Control>,
    thread: Option<JoinHandle<Vec<Row>>>,
    rows: Vec<Row>,
}

impl Filter {
    fn settle(&mut self) -> bool {
        let Some(thread) = self.thread.take_if(|t| t.is_finished()) else { return false };
        self.rows = thread.join().unwrap_or_default();
        true
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        // It holds only its own references, so there is no need to wait.
        self.control.cancel();
    }
}

struct Job {
    by_agent: bool,
    control: Arc<Control>,
    thread: JoinHandle<Result<(Done, Summary), Error>>,
}

pub(crate) struct Scan {
    engine: Engine,
    disk_limit: u64,
    /// The command that runs now comes from an agent.
    pub by_agent: bool,
    steps: Vec<Step>,
    kept: Option<Kept>,
    hide_self_changing: bool,
    snapshots: Vec<Taken>,
    next_id: u32,
    /// Settings of the first scan, for hints.
    step: Option<usize>,
    selection: Selection,
    job: Option<Job>,
    last: JobState,
    filter: Option<Filter>,
    /// Text and "static only", kept for the next results.
    wanted: (String, bool),
    places: Option<Arc<Places>>,
    version: u64,
    /// Left by a job for the pointer paths.
    paths: Option<(Found, bool)>,
}

/// Memory of the running target, limited to what it can read itself.
///
/// `/proc/pid/mem` also reads mappings without any access as zeros. Wine turns freed memory into
/// such mappings, so without the limit freed values would look like valid zeros.
pub(crate) struct Live<'a> {
    memory: &'a Memory,
    readable: Vec<Region>,
}

impl<'a> Live<'a> {
    pub fn new(memory: &'a Memory) -> Result<Self, Error> {
        let maps = maps::read(memory.pid())?;
        if maps.is_empty() {
            return Err(stopar_target::Error::Gone.into());
        }
        Ok(Self::with(memory, &maps))
    }

    fn with(memory: &'a Memory, maps: &[Mapping]) -> Self {
        let everything = Selection { writable: Rule::Any, ..Selection::default() };
        Self { memory, readable: merge_regions(everything.regions(maps)) }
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

fn ask_for_new_scan() -> Error {
    let why = "this would delete results of the user for good. Ask them to press “New scan” in Stopar if they do not \
               need them any more";
    Error::Agent(why.into())
}

fn lower_priority() {
    // SAFETY: on Linux, 0 means the calling thread. Failure only leaves the priority as it was.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) };
}

pub(crate) fn free_space(dir: &Path) -> Option<u64> {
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
            by_agent: false,
            steps: Vec::new(),
            kept: None,
            hide_self_changing: false,
            snapshots: Vec::new(),
            next_id: 1,
            step: None,
            selection: Selection::default(),
            job: None,
            last: JobState::Idle,
            filter: None,
            wanted: Default::default(),
            places: None,
            version: 0,
            paths: None,
        }
    }

    /// Forgets everything when another process is attached.
    pub fn reset(&mut self, places: Option<Arc<Places>>) {
        self.cancel();
        self.steps.clear();
        self.kept = None;
        self.snapshots.clear();
        self.hide_self_changing = false;
        self.last = JobState::Idle;
        self.places = places;
        self.paths = None;
        self.wanted = Default::default();
        self.rows_changed();
    }

    /// Whatever was shown is out of date.
    fn rows_changed(&mut self) {
        self.version += 1;
        self.start_filter();
    }

    pub fn filter(&mut self, text: &str, static_only: bool) {
        self.wanted = (text.trim().to_owned(), static_only);
        self.rows_changed();
    }

    fn start_filter(&mut self) {
        self.filter = None;
        let (text, static_only) = self.wanted.clone();
        let (Some(set), Some(places)) = (self.current().cloned(), self.places.clone()) else { return };
        if text.is_empty() && !static_only {
            return;
        }
        let control = Arc::new(Control::default());
        let (shared, hide) = (control.clone(), self.hide_self_changing);
        let work = move || {
            let everything = vec![Region { start: 0, end: u64::MAX }];
            let regions = if static_only { places.static_regions() } else { everything };
            // An address is typed with or without 0x, or as the offset in a module.
            let digits = text.trim_start_matches("0x").to_ascii_uppercase();
            let (name, offset) = match text.rsplit_once('+') {
                Some((name, offset)) if !name.is_empty() => (name.trim(), offset.trim().to_ascii_uppercase()),
                _ => (text.as_str(), String::new()),
            };
            let named = if text.is_empty() { Vec::new() } else { places.regions_named(name) };
            let keep = |row: &Row| {
                let hex = || format!("{:X}", row.addr);
                let in_named = || {
                    let next = named.partition_point(|r| r.end <= row.addr);
                    named.get(next).is_some_and(|r| r.start <= row.addr)
                        && (offset.is_empty()
                            || places.module(row.addr).is_some_and(|(_, at)| format!("{at:X}").starts_with(&offset)))
                };
                text.is_empty() || hex().contains(&digits) || row.value.to_string().starts_with(&text) || in_named()
            };
            set.filter(&regions, hide, FILTER_LIMIT, &shared, keep).unwrap_or_default()
        };
        let thread = thread::Builder::new().name("filter".into()).spawn(work).ok();
        self.filter = Some(Filter { control, thread, rows: Vec::new() });
    }

    /// Takes over the outcome of a finished job.
    pub fn settle(&mut self) {
        if self.filter.as_mut().is_some_and(Filter::settle) {
            self.version += 1;
        }
        let Some(job) = self.job.take_if(|job| job.thread.is_finished()) else { return };
        let by_agent = job.by_agent;
        self.last = match job.thread.join() {
            Ok(Ok((Done::Paths(found), summary))) => {
                self.paths = Some((found, by_agent));
                JobState::Finished(Summary { paths: true, ..summary })
            }
            Ok(Ok((done, summary))) => {
                self.accept(done, by_agent);
                self.rows_changed();
                JobState::Finished(summary)
            }
            Ok(Err(e)) => JobState::Failed(Arc::new(e)),
            Err(_) => JobState::Failed(Arc::new(Error::Internal)),
        };
    }

    fn accept(&mut self, done: Done, by_agent: bool) {
        match done {
            Done::First(step) => {
                if by_agent {
                    self.keep()
                } else {
                    self.kept = None
                }
                self.steps = vec![Step { by_agent, ..step }];
                self.agent_went_on(by_agent, 0);
                self.hide_self_changing = false;
            }
            Done::Next(step) => {
                let before = self.steps.len();
                self.steps.push(Step { by_agent, ..step });
                self.agent_went_on(by_agent, before);
            }
            Done::Marked(set) => {
                if let Some(step) = self.steps.last_mut() {
                    step.set = Some(set);
                    self.hide_self_changing = true;
                }
            }
            Done::Snapshot(group, taken, snapshot) => {
                let info = SnapshotInfo { id: self.next_id, group, taken, bytes: snapshot.len() };
                self.next_id += 1;
                self.snapshots.push(Taken { info, snapshot: Arc::new(snapshot), by_agent });
            }
            Done::Paths(found) => self.paths = Some((found, by_agent)),
        }
    }

    /// Keeps steps of the user before an agent replaces them.
    fn keep(&mut self) {
        if self.kept.is_none() && self.steps.iter().any(|s| !s.by_agent) {
            let (steps, hide_self_changing) = (self.steps.clone(), self.hide_self_changing);
            self.kept = Some(Kept { steps, hide_self_changing, instead: 0 });
        }
    }

    /// Steps of an agent right after those that are there instead of the kept ones belong to them.
    fn agent_went_on(&mut self, by_agent: bool, before: usize) {
        if let Some(kept) = self.kept.as_mut().filter(|k| by_agent && k.instead >= before) {
            kept.instead = self.steps.len();
        }
    }

    /// Whether the user has gone on from results of an agent. Then there would be two things to keep.
    fn check_agent(&self) -> Result<(), Error> {
        let goes_on = |kept: &Kept| self.steps.iter().skip(kept.instead).any(|s| !s.by_agent);
        if self.by_agent && self.kept.as_ref().is_some_and(goes_on) { Err(ask_for_new_scan()) } else { Ok(()) }
    }

    pub fn is_snapshot_of_agent(&self, id: u32) -> bool {
        self.snapshots.iter().any(|s| s.info.id == id && s.by_agent)
    }

    pub fn snapshots_of_agents(&self) -> usize {
        self.snapshots.iter().filter(|s| s.by_agent).count()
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
        self.make_room()?;
        self.engine.disk.reset_peak();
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
        self.job = Some(Job { by_agent: self.by_agent, control, thread });
        Ok(())
    }

    /// Runs work on pointer paths as the job.
    pub fn start_paths(
        &mut self,
        memory: &Arc<Memory>,
        work: impl FnOnce(&Engine, &Live, &Control) -> Result<(Found, Summary), Error> + Send + 'static,
    ) -> Result<(), Error> {
        // By default the allocator starts to keep large blocks after the first ones are freed. A search needs
        // hundreds of megabytes for a moment, which then belong to the game again.
        const LARGE: libc::c_int = 128 << 10;
        // SAFETY: only changes a setting of the allocator.
        unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, LARGE) };
        self.start(memory, move |engine, live, control| {
            let result = work(engine, live, control);
            // SAFETY: only returns unused memory to the system.
            unsafe { libc::malloc_trim(0) };
            let (found, summary) = result?;
            Ok((Done::Paths(found), summary))
        })
    }

    /// And whether an agent has looked for them.
    pub fn take_paths(&mut self) -> Option<(Found, bool)> {
        self.paths.take()
    }

    pub fn engine(&self) -> Engine {
        self.engine.clone()
    }

    /// Changes with the results; `None` without any.
    pub fn results_version(&self) -> Option<u64> {
        self.current().map(|_| self.version)
    }

    pub fn has_result(&self, addr: u64) -> bool {
        let Some(set) = self.current() else { return false };
        let here = [Region { start: addr, end: addr.saturating_add(1) }];
        set.count_in(&here) > 0
    }

    /// Which of the shown rows is at the address.
    pub fn position(&self, addr: u64) -> Option<u64> {
        match &self.filter {
            Some(filter) => filter.rows.iter().position(|r| r.addr == addr).map(|at| at as u64),
            None => self.current()?.position(self.hide_self_changing, addr),
        }
    }

    fn modules(&self) -> Vec<Region> {
        self.places.as_ref().map(|p| p.static_regions()).unwrap_or_default()
    }

    pub fn idle(&self) -> Result<(), Error> {
        if self.job.is_some() { Err(Error::Busy) } else { Ok(()) }
    }

    /// Adjusts the limit to the free space and drops the oldest steps if the next one, which is
    /// at most about as large as the last, would not fit.
    fn make_room(&mut self) -> Result<(), Error> {
        let disk = &self.engine.disk;
        let free = free_space(disk.dir()).unwrap_or(u64::MAX);
        disk.set_limit(self.disk_limit.min(disk.used().saturating_add(free.saturating_sub(DISK_RESERVE))));
        let next = self.current().map_or(0, ResultSet::disk_size);
        let is_full = |disk: &Disk| disk.used() + next > disk.limit();
        // The user has no use for steps from before once they go on themselves.
        if is_full(&self.engine.disk) && self.kept.is_some() {
            if self.by_agent {
                return Err(ask_for_new_scan());
            }
            self.kept = None;
        }
        for index in 0..self.steps.len().saturating_sub(1) {
            if self.engine.disk.used() + next <= self.engine.disk.limit() {
                break;
            }
            if self.by_agent && !self.steps[index].by_agent && self.steps[index].set.is_some() {
                return Err(ask_for_new_scan());
            }
            self.steps[index].set = None;
            self.steps[index].previous = None;
            // The last step still shows its previous values.
            if index + 2 < self.steps.len() {
                self.steps[index + 1].previous = None;
            }
        }
        Ok(())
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

    pub fn regions(memory: &Memory, selection: &Selection) -> Result<Vec<Region>, Error> {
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
        self.check_agent()?;
        let query = Query::first(value_type, step, &compare, float_match)?;
        let regions = Self::regions(memory, &selection)?;
        let modules = self.modules();
        self.start(memory, move |engine, live, control| {
            let (set, stats) = engine.first(live, regions, &query, control)?;
            let in_modules = set.count_in(&modules);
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
                    by_agent: false,
                    in_modules,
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
        let modules = self.modules();
        self.start(memory, move |engine, live, control| {
            let (set, stats) = engine.next(live, &old, &query, control)?;
            let in_modules = set.count_in(&modules);
            let mut summary = Summary { results: set.len(), stats, ..Default::default() };
            summary.hint = hint(old.value_type(), step, &selection, &summary);
            let results = set.len();
            let label = compare.to_string();
            let step = Step {
                label,
                results,
                set: Some(set),
                previous: Some(old),
                comparison: false,
                by_agent: false,
                in_modules,
            };
            Ok((Done::Next(step), summary))
        })
    }

    pub fn undo(&mut self) -> Result<(), Error> {
        self.idle()?;
        self.check_agent()?;
        // Back to what the user had before the agent, in one step.
        if let Some(kept) = self.kept.take_if(|k| self.steps.len() <= k.instead && (!self.by_agent || k.instead <= 1)) {
            (self.steps, self.hide_self_changing) = (kept.steps, kept.hide_self_changing);
            self.last = JobState::Idle;
            self.rows_changed();
            return Ok(());
        }
        let last = self.steps.last().ok_or(Error::NothingToUndo)?;
        match self.steps.len() {
            1 if !last.comparison => return Err(Error::NothingToUndo),
            1 => {}
            n if self.steps[n - 2].set.is_none() => return Err(Error::StepDropped),
            _ => {}
        }
        if self.by_agent && self.steps.last().is_some_and(|s| !s.by_agent) {
            self.keep();
        }
        self.steps.pop();
        if let Some(kept) = self.kept.as_mut().filter(|_| self.by_agent) {
            kept.instead = self.steps.len();
        }
        self.last = JobState::Idle;
        self.rows_changed();
        Ok(())
    }

    /// Throws away the last step of an agent, whose values were read at a wrong time. The one before is there again.
    pub fn take_back(&mut self) -> Result<(), Error> {
        self.idle()?;
        if self.steps.len() < 2 || self.steps[self.steps.len() - 2].set.is_none() {
            return Err(Error::StepDropped);
        }
        self.steps.pop();
        if let Some(kept) = &mut self.kept {
            kept.instead = kept.instead.min(self.steps.len());
        }
        self.rows_changed();
        Ok(())
    }

    pub fn clear(&mut self) -> Result<(), Error> {
        self.idle()?;
        self.kept = None;
        self.steps.clear();
        self.hide_self_changing = false;
        self.last = JobState::Idle;
        self.rows_changed();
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
        self.rows_changed();
    }

    pub fn forget_self_changing(&mut self) -> Result<(), Error> {
        self.idle()?;
        let set = self.steps.last_mut().and_then(|s| s.set.as_mut()).ok_or(Error::NoResults)?;
        *set = set.without_marks();
        self.rows_changed();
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
        if self.by_agent && self.snapshots.iter().any(|s| s.info.id == id && !s.by_agent) {
            return Err(Error::Agent("this snapshot is one of the user, and you can delete only your own".into()));
        }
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
        let modules = self.modules();
        self.start(memory, move |engine, _, control| {
            let found = engine.compare(&before, &after, value_type, step, relation, control)?;
            let results = found.after.len();
            let in_modules = found.after.count_in(&modules);
            let summary = Summary { results, unstable: found.unstable, ..Default::default() };
            let step = Step {
                label: label.into(),
                results,
                set: Some(found.after),
                previous: Some(found.before),
                comparison: true,
                by_agent: false,
                in_modules,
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
            in_modules: last.map_or(0, |s| s.in_modules),
            filter: self.filter.as_ref().map(|f| FilterInfo {
                found: f.rows.len() as u64,
                running: f.thread.is_some(),
                limited: f.rows.len() == FILTER_LIMIT,
            }),
            version: self.version,
            value_type: self.current().map(ResultSet::value_type),
            comparison: last.is_some_and(|s| s.comparison),
            can_undo: earlier.unwrap_or(last.is_some_and(|s| s.comparison))
                || self.kept.as_ref().is_some_and(|k| self.steps.len() <= k.instead),
            snapshots: self.snapshots.iter().map(|s| s.info.clone()).collect(),
            disk_used: self.engine.disk.used(),
            disk_peak: self.engine.disk.peak(),
            disk_limit: self.engine.disk.limit(),
        }
    }

    /// For each address its values in all snapshots.
    pub fn snapshot_values(&self, addresses: &[(u64, Kind)]) -> Vec<Vec<Option<String>>> {
        let mut out = vec![Vec::new(); addresses.len()];
        for taken in &self.snapshots {
            let mut values = vec![None; addresses.len()];
            for kind in Kind::ALL {
                let wanted = || addresses.iter().enumerate().filter(move |(_, (_, k))| *k == kind);
                let only: Vec<u64> = wanted().map(|(_, (addr, _))| *addr).collect();
                for ((at, _), bytes) in wanted().zip(taken.snapshot.read(&only, kind.size())) {
                    values[at] = bytes.map(|b| kind.decode(&b).to_string());
                }
            }
            out.iter_mut().zip(values).for_each(|(row, value)| row.push(value));
        }
        out
    }

    /// Rows with their values now. Only the visible ones are read.
    pub fn rows(
        &self,
        memory: &Memory,
        places: &Places,
        maps: &[Mapping],
        offset: u64,
        limit: usize,
    ) -> Vec<ResultRow> {
        let Some(set) = self.current() else { return Vec::new() };
        // The rows can be shown even when the program has ended.
        let live = Live::with(memory, maps);
        let rows = match &self.filter {
            Some(filter) => filter.rows.iter().skip(offset as usize).take(limit).cloned().collect(),
            None => set.rows(self.hide_self_changing, offset, limit),
        };
        let previous = self.steps.last().and_then(|s| s.previous.as_ref());
        let previous = previous.map_or_else(|| vec![None; rows.len()], |p| p.values_at(&rows));
        rows.into_iter()
            .zip(previous)
            .map(|(row, previous)| {
                let mut bytes = vec![0; 8];
                let readable = live.read(row.addr, &mut bytes);
                bytes.truncate(readable);
                ResultRow {
                    addr: row.addr,
                    kind: row.kind,
                    current: live.value(&row, set.value_type()),
                    value: row.value,
                    previous,
                    self_changing: row.self_changing,
                    place: places.place(row.addr, maps),
                    bytes,
                    paths: None,
                }
            })
            .collect()
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel();
    }
}
