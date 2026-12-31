//! Pointer paths of one game: finding them, checking them after restarts of the game, and keeping them
//! between runs of Stopar.
//!
//! There is one search for each program. It is saved after every step in a file of its own, without
//! addresses that are only valid for one run of the game.

use crate::{
    Error, FilterInfo, Summary,
    places::Places,
    scan::{Live, Scan, free_space},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};
use stopar_core::{
    Base, Control, Engine, Kind, Limited, MAX_DEPTH, Path as Route, PathLimit, PathQuery, PathSet, PointerSize, Reach,
    Region, follow,
};
use stopar_table::{Fields, Style, ValueKind};
use stopar_target::{Bits, Details, Memory, Module, process};

/// Most paths a filter collects, as for results of a scan.
const FILTER_LIMIT: usize = 100_000;
/// An automatic search ends once it has this many paths: some of them will not survive a restart.
const ENOUGH: u64 = 50;
/// Left free on the disk when the paths are saved.
const DISK_RESERVE: u64 = 1 << 30;
const MAGIC: &[u8; 8] = b"STOPAR\x01\n";
/// Nothing Stopar writes gets near this.
const MAX_HEADER: u32 = 16 << 20;

/// Where paths may start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PathModules {
    /// The program itself, for example `game.exe`.
    Main,
    /// All that belong to the game, without Wine, drivers and other libraries of the system.
    Game,
    /// Those of the system too.
    All,
    Named(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathOptions {
    /// Most pointers one after another.
    pub depth: usize,
    pub max_offset: u32,
    /// Also look for offsets down to `-max_offset`.
    pub negative: bool,
    pub modules: PathModules,
    /// The last offset, known from an instruction that works with the value. It may be larger than `max_offset`.
    #[serde(default)]
    pub last: Option<i32>,
}

/// One way to make a search that found too much smaller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Narrowing {
    NotNegative,
    /// Without libraries of the system.
    GameModules,
    /// Only from the program itself.
    MainModule,
    FewerOffsets,
}

impl Default for PathOptions {
    fn default() -> Self {
        Self { depth: 5, max_offset: 0x1000, negative: false, modules: PathModules::Main, last: None }
    }
}

impl PathOptions {
    /// What to try when these found nothing.
    pub fn deeper(&self) -> Self {
        Self {
            depth: (self.depth + 1).min(MAX_DEPTH),
            max_offset: self.max_offset.saturating_mul(2).min(0x1_0000),
            negative: true,
            modules: if self.modules == PathModules::All { PathModules::All } else { PathModules::Game },
            last: self.last,
        }
    }

    /// What to try when these found more than Stopar keeps, each change on its own. `complete` is the length up to
    /// which all paths fit.
    fn narrower(&self, complete: usize) -> Vec<(Narrowing, Self)> {
        let mut out = Vec::new();
        if self.negative {
            out.push((Narrowing::NotNegative, Self { negative: false, ..self.clone() }));
        }
        match self.modules {
            PathModules::All => {
                out.push((Narrowing::GameModules, Self { modules: PathModules::Game, ..self.clone() }));
            }
            PathModules::Game => {
                out.push((Narrowing::MainModule, Self { modules: PathModules::Main, ..self.clone() }));
            }
            PathModules::Main | PathModules::Named(_) => {}
        }
        // Paths with one offset hardly ever exist.
        let depth = complete.max(2).min(self.depth - 1);
        if depth >= 2 {
            out.push((Narrowing::FewerOffsets, Self { depth, ..self.clone() }));
        }
        out
    }

    fn reach(&self) -> Reach {
        Reach { ahead: self.max_offset, behind: if self.negative { self.max_offset } else { 0 } }
    }

    /// What an automatic search tries, one after another.
    fn automatic(last: Option<i32>) -> Vec<Self> {
        let main = |depth, max_offset| Self { depth, max_offset, last, ..Self::default() };
        vec![
            main(3, 0x400),
            main(4, 0x800),
            main(5, 0x1000),
            Self { modules: PathModules::Game, ..main(4, 0x800) },
            Self { modules: PathModules::Game, negative: true, ..main(5, 0x400) },
        ]
    }
}

/// What the next step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathStage {
    /// The game runs and its paths have been checked; a restart shows which of them last.
    Checked,
    /// The game has ended, or another program is attached.
    Waiting,
    /// The game was started again, and the value has to be found again.
    FindAgain,
}

/// One run of the game in which the paths were found or checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathRound {
    pub pid: i32,
    /// Tells the run from a later one with the same PID.
    run: String,
    /// Where the value was.
    pub address: u64,
    /// Paths left after it.
    pub left: u64,
}

/// An address that many paths lead to, among the results of the scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Suggestion {
    pub addr: u64,
    pub paths: u64,
    /// Its row in the list of results, `None` when it is not shown there.
    pub row: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathsInfo {
    pub name: String,
    pub kind: ValueKind,
    /// Path and name of the program, to recognize it when it is started again.
    pub program: String,
    pub file: String,
    pub stage: PathStage,
    pub options: PathOptions,
    /// The options were chosen by Stopar.
    pub automatic: bool,
    pub found: u64,
    pub left: u64,
    /// Paths left by their number of offsets: how many have at most as many as the index.
    pub up_to: Vec<u64>,
    /// The first one is the scan, each other one a check after a restart.
    pub rounds: Vec<PathRound>,
    pub limit: Option<PathLimit>,
    /// Pointers in the memory of the game, and how long the scan took.
    pub pointers: u64,
    pub elapsed: Duration,
    /// The last check found no path to this address and changed nothing.
    pub missed: Option<u64>,
    pub suggestion: Option<Suggestion>,
    pub can_undo: bool,
    /// Rows to show.
    pub shown: u64,
    pub filter: Option<FilterInfo>,
    /// Why the paths will be lost when Stopar ends.
    pub not_saved: Option<String>,
    /// Changes whenever the rows do.
    pub version: u64,
}

impl PathsInfo {
    /// Ways to a smaller search, when this one was stopped because there is too much to find.
    pub fn narrower(&self) -> Vec<(Narrowing, PathOptions)> {
        match self.limit {
            Some(PathLimit { what: Limited::Paths | Limited::Memory, complete }) => self.options.narrower(complete),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathRow {
    /// As in the table, for example `game.exe`.
    pub module: Arc<str>,
    pub offset: u64,
    /// In the order in which they are added.
    pub offsets: Vec<i32>,
    /// After how many restarts the path still led to the value.
    pub survived: usize,
    pub restarts: usize,
    /// Addresses it goes through now, up to the first pointer that is not valid.
    pub through: Vec<u64>,
    /// The value at its end, `None` when it leads nowhere.
    pub value: Option<String>,
}

impl PathRow {
    /// Where the path ends now.
    pub fn end(&self) -> Option<u64> {
        self.through.last().copied().filter(|_| self.through.len() == self.offsets.len() + 1)
    }

    /// An entry of a table; there the last offset is applied first.
    fn fields(&self, description: &str, kind: ValueKind) -> Fields {
        Fields {
            description: description.to_owned(),
            address: format!("\"{}\"+{:X}", self.module, self.offset),
            offsets: self.offsets.iter().rev().map(|o| signed(*o)).collect(),
            kind,
        }
    }
}

/// [`ValueKind`] in the file.
#[derive(Debug, Clone, Serialize, Deserialize)]
enum SavedKind {
    Number(String),
    Text { len: usize, wide: bool },
    Bytes(usize),
    Bits { start: u8, len: u8 },
}

impl SavedKind {
    fn of(kind: ValueKind) -> Self {
        match kind {
            ValueKind::Number(kind) => Self::Number(kind.to_string()),
            ValueKind::Text { len, wide } => Self::Text { len, wide },
            ValueKind::Bytes(len) => Self::Bytes(len),
            ValueKind::Bits { start, len } => Self::Bits { start, len },
        }
    }

    fn kind(&self) -> Option<ValueKind> {
        const MAX: usize = stopar_table::MAX_LEN;
        Some(match self {
            Self::Number(name) => ValueKind::Number(Kind::ALL.into_iter().find(|k| k.to_string() == *name)?),
            Self::Text { len, wide } if (1..=MAX).contains(len) => ValueKind::Text { len: *len, wide: *wide },
            Self::Bytes(len) if (1..=MAX).contains(len) => ValueKind::Bytes(*len),
            Self::Bits { start: start @ 0..8, len: len @ 1..=64 } => ValueKind::Bits { start: *start, len: *len },
            _ => return None,
        })
    }
}

/// Everything about a search except the paths themselves; also the header of its file.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct About {
    name: String,
    kind: SavedKind,
    program: String,
    file: String,
    eight: bool,
    /// Names of modules by their number in the paths.
    modules: Vec<String>,
    options: PathOptions,
    automatic: bool,
    rounds: Vec<PathRound>,
    limit: Option<(String, usize)>,
    pointers: u64,
    elapsed_ms: u64,
}

/// A search after one of its steps. It never changes, so going back only means keeping the one before.
pub(crate) struct Search {
    about: About,
    kind: ValueKind,
    /// The paths left, and then those removed, the ones that lasted longest first.
    sets: Vec<PathSet>,
    before: Option<Arc<Search>>,
    not_saved: Option<String>,
}

const LIMITS: [(Limited, &str); 3] = [(Limited::Paths, "paths"), (Limited::Memory, "memory"), (Limited::Disk, "disk")];

impl Search {
    fn size(&self) -> PointerSize {
        if self.about.eight { PointerSize::Eight } else { PointerSize::Four }
    }

    fn restarts(&self) -> usize {
        self.about.rounds.len() - 1
    }

    fn limit(&self) -> Option<PathLimit> {
        let (name, complete) = self.about.limit.as_ref()?;
        let (what, _) = LIMITS.into_iter().find(|(_, n)| n == name)?;
        Some(PathLimit { what, complete: *complete })
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        let path = file_of(dir, &self.about.program);
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        // They are packed about as well as in the temporary files.
        let size: u64 = self.sets.iter().map(PathSet::disk_size).sum();
        if free_space(dir).is_some_and(|free| free < size + DISK_RESERVE) {
            return Err("there is not enough space on the disk".into());
        }
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let write = || -> io::Result<()> {
            let mut out = BufWriter::new(File::create(&temporary)?);
            let header = serde_json::to_vec(&self.about)?;
            out.write_all(MAGIC)?;
            out.write_all(&(header.len() as u32).to_le_bytes())?;
            out.write_all(&header)?;
            for set in &self.sets {
                set.save(&mut out)?;
            }
            out.into_inner()?.sync_all()?;
            fs::rename(&temporary, &path)
        };
        write().map_err(|e| {
            let _ = fs::remove_file(&temporary);
            e.to_string()
        })
    }

    /// `None` when there is no file. The file may be damaged or come from another version.
    fn load(dir: &Path, program: &str, engine: &Engine) -> Result<Option<Self>, Error> {
        let damaged = || Error::Scan(stopar_core::Error::Io(io::ErrorKind::InvalidData.into()));
        let io = |e| Error::Scan(stopar_core::Error::Io(e));
        let file = match File::open(file_of(dir, program)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            file => file.map_err(io)?,
        };
        let mut input = BufReader::new(file);
        let mut start = [0; 12];
        input.read_exact(&mut start).map_err(io)?;
        let length = u32::from_le_bytes(start[8..].try_into().unwrap());
        if start[..8] != *MAGIC || length > MAX_HEADER {
            return Err(damaged());
        }
        let mut header = vec![0; length as usize];
        input.read_exact(&mut header).map_err(io)?;
        let about: About = serde_json::from_slice(&header).map_err(|_| damaged())?;
        let kind = about.kind.kind().ok_or_else(damaged)?;
        if !same_program(&about.program, program)
            || about.rounds.is_empty()
            || about.modules.len() > usize::from(u16::MAX)
        {
            return Err(damaged());
        }
        let load = |_| PathSet::load(&mut input, about.modules.len(), &engine.disk);
        let sets = (0..about.rounds.len()).map(load).collect::<Result<Vec<_>, _>>()?;
        Ok(Some(Self { about, kind, sets, before: None, not_saved: None }))
    }
}

/// The file and its folder. Depending on how it was started, a Windows program is on another drive.
fn short_path(program: &str) -> String {
    let program = program.strip_suffix(" (deleted)").unwrap_or(program);
    let mut parts = program.rsplit(['/', '\\']).filter(|p| !p.is_empty());
    let (file, folder) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    format!("{folder}/{file}").to_lowercase()
}

fn same_program(a: &str, b: &str) -> bool {
    short_path(a) == short_path(b)
}

/// The name of the program for people, and a hash of what identifies it.
fn file_of(dir: &Path, program: &str) -> PathBuf {
    let program = short_path(program);
    let name = program.rsplit('/').next().unwrap_or_default();
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).take(40).collect();
    // FNV-1a; unlike the hash of the standard library, it never changes.
    let hash = program.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    dir.join(format!("{name}-{hash:016x}.paths"))
}

/// The attached game.
pub(crate) struct Game<'a> {
    pub memory: &'a Arc<Memory>,
    pub places: &'a Arc<Places>,
    pub details: &'a Details,
    pub bits: Bits,
}

impl Game<'_> {
    fn same_program(&self, about: &About) -> bool {
        same_program(&self.details.program, &about.program)
    }

    fn is_main(&self, module: &Module) -> bool {
        // A native program may be started through a link with another name.
        let name = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
        module.name.eq_ignore_ascii_case(&self.details.file)
            || self.details.runtime == stopar_target::Runtime::Native && module.name == name(&self.details.program)
    }
}

enum Aside {
    Loaded(Result<Option<Arc<Search>>, Error>),
    Ends(Vec<(u64, u64)>),
}

/// Work that must not hold up a scan the user may start meanwhile.
struct Task<T> {
    control: Arc<Control>,
    thread: Option<JoinHandle<T>>,
}

impl<T: Send + 'static> Task<T> {
    fn start(work: impl FnOnce(&Control) -> T + Send + 'static) -> Self {
        let control = Arc::new(Control::default());
        let shared = control.clone();
        Self { control, thread: thread::Builder::new().name("paths".into()).spawn(move || work(&shared)).ok() }
    }

    fn settle(&mut self) -> Option<T> {
        self.thread.take_if(|t| t.is_finished())?.join().ok()
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        // It holds only its own references, so there is no need to wait.
        self.control.cancel();
    }
}

type Positions = Vec<(usize, u64)>;

/// Which paths are shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct View {
    text: String,
    up_to: Option<usize>,
    removed: bool,
}

pub(crate) struct Pointers {
    dir: PathBuf,
    max_paths: u64,
    memory: u64,
    search: Option<Arc<Search>>,
    /// Identifies the attached process, and whether it is the program of the search.
    run: Option<(i32, String, bool)>,
    aside: Option<Task<Aside>>,
    /// Where the paths lead in the attached process, with the most frequent ends first.
    ends: Vec<(u64, u64)>,
    /// The same by address; `None` while it is not known yet.
    paths_to: Option<HashMap<u64, u64>>,
    /// For which results of the scan the suggestion was looked for.
    suggested: Option<(u64, Option<Suggestion>)>,
    missed: Option<u64>,
    /// An agent has found the paths, so another search of an agent may replace them.
    pub by_agent: bool,
    view: View,
    /// Positions that match the text: which set, and where in it.
    filter: Option<(Task<Positions>, Positions)>,
    version: u64,
}

/// What a finished job leaves.
pub(crate) enum Found {
    Search(Arc<Search>),
    Missed(u64),
}

impl Pointers {
    pub fn new(dir: PathBuf, max_paths: u64, memory: u64) -> Self {
        Self {
            dir,
            max_paths,
            memory,
            search: None,
            run: None,
            aside: None,
            ends: Vec::new(),
            paths_to: None,
            suggested: None,
            missed: None,
            by_agent: false,
            view: View::default(),
            filter: None,
            version: 0,
        }
    }

    /// Another process is attached. Paths of its program are read from the disk unless they are here.
    pub fn attached(&mut self, game: &Game, scan: &Scan) {
        let known = self.search.as_ref().is_some_and(|s| game.same_program(&s.about));
        self.run = Some((game.memory.pid(), run(game.memory.pid()), known));
        self.aside = None;
        self.forget_ends();
        self.missed = None;
        if known {
            self.count_ends(game, scan);
        } else {
            self.set(None);
            // Of those on the disk nobody knows any more.
            self.by_agent = false;
            let (dir, program, engine) = (self.dir.clone(), game.details.program.clone(), scan.engine());
            self.aside = Some(Task::start(move |_| {
                Aside::Loaded(Search::load(&dir, &program, &engine).map(|s| s.map(Arc::new)))
            }));
        }
    }

    fn set(&mut self, search: Option<Arc<Search>>) {
        self.search = search;
        self.view = View::default();
        self.changed();
    }

    fn changed(&mut self) {
        self.version += 1;
        self.suggested = None;
        self.start_filter();
    }

    fn forget_ends(&mut self) {
        self.ends.clear();
        self.paths_to = None;
    }

    /// Finds out where the paths lead now, which helps to find the value again.
    fn count_ends(&mut self, game: &Game, scan: &Scan) {
        let (Some(search), PathStage::FindAgain) = (self.search.clone(), self.stage(true)) else { return };
        let (memory, places, engine) = (game.memory.clone(), game.places.clone(), scan.engine());
        self.aside = Some(Task::start(move |control| {
            let modules = addresses(&search.about.modules, &places);
            let count = |live: Live| engine.count_ends(&live, &search.sets[0], &modules, search.size(), control).ok();
            let mut ends = Live::new(&memory).ok().and_then(count).unwrap_or_default();
            ends.truncate(FILTER_LIMIT);
            Aside::Ends(ends)
        }));
    }

    /// Takes over what has finished meanwhile.
    pub fn settle(&mut self, game: Option<&Game>, scan: &Scan) {
        match self.aside.as_mut().and_then(Task::settle) {
            Some(Aside::Loaded(Ok(Some(search)))) => {
                self.set(Some(search));
                if let (Some(run), Some(game)) = (&mut self.run, game) {
                    run.2 = true;
                    self.count_ends(game, scan);
                }
            }
            Some(Aside::Loaded(Err(_))) => {
                // Kept aside, so that the next search does not overwrite it.
                if let Some(game) = game {
                    let path = file_of(&self.dir, &game.details.program);
                    let _ = fs::rename(&path, path.with_extension("damaged"));
                }
            }
            Some(Aside::Ends(ends)) => {
                self.paths_to = Some(ends.iter().copied().collect());
                self.ends = ends;
                self.suggested = None;
            }
            _ => {}
        }
        if let Some((task, rows)) = &mut self.filter
            && let Some(found) = task.settle()
        {
            *rows = found;
            self.version += 1;
        }
    }

    pub fn accept(&mut self, found: Found, by_agent: bool) {
        self.missed = None;
        match found {
            Found::Search(search) => {
                // A check after a restart does not change whose they are.
                if search.before.is_none() {
                    self.by_agent = by_agent;
                }
                if let Some(run) = &mut self.run {
                    run.2 = true;
                }
                self.forget_ends();
                self.set(Some(search));
            }
            Found::Missed(addr) => self.missed = Some(addr),
        }
    }

    /// Looks for paths to `addr`. Without options, Stopar tries longer and longer ones, all with the last
    /// offset if it is given.
    #[allow(clippy::too_many_arguments)]
    pub fn find(
        &self,
        game: &Game,
        scan: &mut Scan,
        addr: u64,
        kind: ValueKind,
        name: String,
        options: Option<PathOptions>,
        last: Option<i32>,
    ) -> Result<(), Error> {
        // Modules may have been loaded since the game was attached.
        game.places.reload();
        if let Some((module, offset)) = game.places.module(addr) {
            return Err(Error::Static { module: module.to_string(), offset });
        }
        let automatic = options.is_none();
        let attempts = match options {
            Some(options) => vec![PathOptions { last: last.or(options.last), ..options }],
            None => PathOptions::automatic(last),
        };
        // Where the object starts that the value is in.
        let object = attempts[0].last.map(|last| addr.wrapping_sub(i64::from(last) as u64));
        let bad = |o: &PathOptions| !(1..=MAX_DEPTH).contains(&o.depth) || o.max_offset > Reach::MAX;
        if attempts.iter().any(bad) {
            return Err(Error::BadPathOptions);
        }
        // A module that shares its name with another one could not be found again by it.
        let modules: Vec<Module> = game.places.modules();
        let names: Vec<String> = modules.iter().map(|m| m.name.clone()).collect();
        let bases = |wanted: &PathModules| -> Vec<Base> {
            let all = modules.iter().enumerate().take(usize::from(u16::MAX));
            let inside = all.filter(|(_, m)| match wanted {
                PathModules::Main => game.is_main(m),
                PathModules::Game => {
                    let native = game.details.runtime == stopar_target::Runtime::Native;
                    game.is_main(m) || !m.is_system(&game.details.program, native)
                }
                PathModules::All => true,
                PathModules::Named(name) => m.name.eq_ignore_ascii_case(name),
            });
            let region = |m: &Module| Region { start: m.base, end: m.base + m.size.min(u32::MAX.into()) };
            let mut out: Vec<Base> = inside.map(|(i, m)| Base { region: region(m), module: i as u16 }).collect();
            out.dedup_by(|b, a| b.region.start < a.region.end);
            out
        };
        let attempts: Vec<(PathOptions, Vec<Base>)> =
            attempts.into_iter().map(|o| (bases(&o.modules), o)).map(|(b, o)| (o, b)).collect();
        if !automatic && attempts[0].1.is_empty() {
            return Err(Error::NoModule);
        }
        let size = if game.bits == Bits::B64 { PointerSize::Eight } else { PointerSize::Four };
        let reach = attempts.iter().map(|(o, _)| o.reach()).fold(Reach { ahead: 0, behind: 0 }, |a, b| Reach {
            ahead: a.ahead.max(b.ahead),
            behind: a.behind.max(b.behind),
        });
        let pid = game.memory.pid();
        let mut about = About {
            name,
            kind: SavedKind::of(kind),
            program: game.details.program.clone(),
            file: game.details.file.clone(),
            eight: game.bits == Bits::B64,
            modules: names,
            options: attempts[0].0.clone(),
            automatic,
            rounds: vec![PathRound { pid, run: run(pid), address: addr, left: 0 }],
            limit: None,
            pointers: 0,
            elapsed_ms: 0,
        };
        let regions = Scan::regions(game.memory, &crate::Selection::default())?;
        let free = free_memory().map_or(u64::MAX, |free| free / 4);
        let (dir, max_paths, memory) = (self.dir.clone(), self.max_paths, self.memory.min(free));
        scan.start_paths(game.memory, move |engine, live, control| {
            let start = std::time::Instant::now();
            let place = |addr: u64| Region { start: addr, end: addr.saturating_add(1) };
            let leads_to: Vec<Region> =
                regions.iter().copied().chain([Some(addr), object].into_iter().flatten().map(place)).collect();
            // Reading the memory takes most of the time.
            const MAPPED: f32 = 0.6;
            control.part(0., MAPPED);
            let (map, stats) = engine.map_pointers(live, regions, &leads_to, size, reach, control)?;
            let mut best: Option<(PathSet, Option<PathLimit>)> = None;
            let count = attempts.len() as f32;
            for (i, (options, bases)) in attempts.into_iter().enumerate() {
                let at = |i: usize| MAPPED + (1. - MAPPED) * i as f32 / count;
                control.part(at(i), at(i + 1));
                let query = PathQuery {
                    target: addr,
                    bases: &bases,
                    depth: options.depth,
                    reach: options.reach(),
                    last: options.last,
                    max_paths,
                    memory,
                };
                let (set, limit) = engine.find_paths(&map, &query, control)?;
                let enough = set.len() >= ENOUGH;
                // Looking in all modules may be worse than the few paths from the main one.
                if best
                    .as_ref()
                    .is_none_or(|(b, _)| set.len() > b.len() && (b.is_empty() || options.modules == PathModules::Main))
                {
                    about.options = options;
                    best = Some((set, limit));
                }
                if enough {
                    break;
                }
            }
            let (set, limit) = best.ok_or(Error::Internal)?;
            let name = |what| LIMITS.iter().find(|(w, _)| *w == what).map_or("", |(_, n)| *n).to_owned();
            about.limit = limit.map(|l| (name(l.what), l.complete));
            about.pointers = map.len();
            about.rounds[0].left = set.len();
            about.elapsed_ms = start.elapsed().as_millis() as u64;
            let summary = Summary { results: set.len(), stats, ..Summary::default() };
            let mut search = Search { about, kind, sets: vec![set], before: None, not_saved: None };
            if !search.sets[0].is_empty() {
                search.not_saved = search.save(&dir).err();
            }
            Ok((Found::Search(Arc::new(search)), summary))
        })
    }

    /// Keeps only paths that lead to `addr` in the game that was started again.
    pub fn compare(&self, game: &Game, scan: &mut Scan, addr: u64) -> Result<(), Error> {
        let old = self.search.clone().filter(|s| !s.sets[0].is_empty()).ok_or(Error::NoPaths)?;
        match self.stage(true) {
            PathStage::FindAgain => {}
            PathStage::Checked => return Err(Error::NotRestarted),
            PathStage::Waiting => return Err(Error::OtherProgram),
        }
        let (places, dir, pid) = (game.places.clone(), self.dir.clone(), game.memory.pid());
        scan.start_paths(game.memory, move |engine, live, control| {
            let modules = addresses(&old.about.modules, &places);
            let (left, removed) = engine.check_paths(live, &old.sets[0], &modules, old.size(), addr, control)?;
            let summary = Summary { results: left.len(), ..Summary::default() };
            if left.is_empty() {
                // Most likely it is not the right address, so nothing is thrown away.
                return Ok((Found::Missed(addr), summary));
            }
            let mut about = old.about.clone();
            about.rounds.push(PathRound { pid, run: run(pid), address: addr, left: left.len() });
            let sets = [&[left, removed], &old.sets[1..]].concat();
            let mut search = Search { about, kind: old.kind, sets, before: None, not_saved: None };
            search.not_saved = search.save(&dir).err();
            // Only one step back; each of them keeps its files.
            let before = Search {
                about: old.about.clone(),
                kind: old.kind,
                sets: old.sets.clone(),
                before: None,
                not_saved: None,
            };
            search.before = Some(Arc::new(before));
            Ok((Found::Search(Arc::new(search)), summary))
        })
    }

    pub fn undo(&mut self, game: Option<&Game>, scan: &Scan) -> Result<(), Error> {
        let before = self.search.as_ref().and_then(|s| s.before.clone()).ok_or(Error::NothingToUndo)?;
        let not_saved = before.save(&self.dir).err();
        let before = Arc::try_unwrap(before).unwrap_or_else(|b| Search {
            about: b.about.clone(),
            kind: b.kind,
            sets: b.sets.clone(),
            before: None,
            not_saved: None,
        });
        self.set(Some(Arc::new(Search { not_saved, ..before })));
        if let Some(game) = game {
            self.count_ends(game, scan);
        }
        Ok(())
    }

    /// Deletes the search, also from the disk.
    pub fn forget(&mut self) -> Result<(), Error> {
        if let Some(search) = &self.search {
            match fs::remove_file(file_of(&self.dir, &search.about.program)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(Error::Scan(stopar_core::Error::Io(e)));
                }
                _ => {}
            }
        }
        self.aside = None;
        self.forget_ends();
        self.missed = None;
        self.set(None);
        Ok(())
    }

    pub fn filter(&mut self, text: &str, up_to: Option<usize>, removed: bool) {
        self.view = View { text: text.trim().to_ascii_uppercase(), up_to, removed };
        self.version += 1;
        self.start_filter();
    }

    fn start_filter(&mut self) {
        self.filter = None;
        let Some(search) = self.search.clone().filter(|_| !self.view.text.is_empty()) else { return };
        let (text, up_to) = (self.view.text.clone(), self.view.up_to.unwrap_or(MAX_DEPTH));
        let sets = if self.view.removed { search.sets.len() } else { 1 };
        let work = move |control: &Control| {
            let mut out = Vec::new();
            for (at, set) in search.sets[..sets].iter().enumerate() {
                let keep = |route: &Route| {
                    let module = search.about.modules.get(usize::from(route.module)).map_or("", String::as_str);
                    route.offsets.len() <= up_to
                        && (format!("{module}+{:X}", route.offset).to_ascii_uppercase().contains(&text)
                            || route.offsets.iter().any(|o| signed(*o) == text))
                };
                let found = set.filter(FILTER_LIMIT - out.len(), control, keep).unwrap_or_default();
                out.extend(found.into_iter().map(|i| (at, i)));
            }
            out
        };
        self.filter = Some((Task::start(work), Vec::new()));
    }

    /// Without a text: which part of which set is shown. Shorter paths come first in each.
    fn parts(&self, search: &Search) -> Vec<(usize, u64)> {
        let sets = if self.view.removed { search.sets.len() } else { 1 };
        let up_to = self.view.up_to.unwrap_or(MAX_DEPTH);
        search.sets[..sets].iter().map(|s| s.up_to(up_to)).enumerate().collect()
    }

    fn routes(&self, search: &Search, rows: Range<u64>) -> Vec<(usize, Route)> {
        let mut out = Vec::new();
        if let Some((_, found)) = &self.filter {
            let shown = found.iter().skip(rows.start as usize).take((rows.end - rows.start) as usize);
            out.extend(shown.flat_map(|(set, at)| Some((*set, search.sets[*set].rows(*at, 1).pop()?))));
            return out;
        }
        let mut start = 0;
        for (set, count) in self.parts(search) {
            let (from, to) = (rows.start.max(start), rows.end.min(start + count));
            if from < to {
                let part = search.sets[set].rows(from - start, (to - from) as usize);
                out.extend(part.into_iter().map(|r| (set, r)));
            }
            start += count;
        }
        out
    }

    fn row(&self, search: &Search, live: Option<(&Live, &Game)>, set: usize, route: Route) -> PathRow {
        let name = search.about.modules.get(usize::from(route.module)).map_or("", String::as_str);
        let restarts = search.restarts();
        let mut row = PathRow {
            module: name.into(),
            offset: route.offset.into(),
            // The set after the paths left holds those that failed in the last check, and so on.
            survived: restarts - set,
            restarts,
            through: Vec::new(),
            value: None,
            offsets: route.offsets.clone(),
        };
        if let Some((live, game)) = live
            && let Some(base) = stopar_table::Lookup::name(&**game.places, name)
        {
            row.through = follow(live, base, &route, search.size());
            row.value = row.end().and_then(|addr| {
                let mut bytes = vec![0; search.kind.size()];
                let read = stopar_core::Source::read(live, addr, &mut bytes);
                (read == bytes.len()).then(|| search.kind.show(&bytes, Style::default()))
            });
        }
        row
    }

    pub fn rows(&self, game: Option<&Game>, offset: u64, limit: usize) -> Result<Vec<PathRow>, Error> {
        let Some(search) = &self.search else { return Ok(Vec::new()) };
        let game = game.filter(|_| self.run.as_ref().is_some_and(|r| r.2));
        let live = game.and_then(|g| Some((Live::new(g.memory).ok()?, g)));
        let live = live.as_ref().map(|(live, game)| (live, *game));
        let routes = self.routes(search, offset..offset.saturating_add(limit as u64));
        Ok(routes.into_iter().map(|(set, route)| self.row(search, live, set, route)).collect())
    }

    /// The shortest of the paths that survived most restarts.
    pub fn best(&self) -> Result<Fields, Error> {
        let search = self.search.as_ref().ok_or(Error::NoPaths)?;
        let route = search.sets[0].rows(0, 1).pop().ok_or(Error::NoPaths)?;
        let row = self.row(search, None, 0, route);
        Ok(row.fields(&search.about.name, search.kind))
    }

    /// Entries for the table.
    pub fn fields(&self, offset: u64, limit: usize) -> Result<Vec<Fields>, Error> {
        let search = self.search.as_ref().ok_or(Error::NoPaths)?;
        let rows = self.rows(None, offset, limit)?;
        if rows.is_empty() {
            return Err(Error::NoPaths);
        }
        Ok(rows.iter().map(|r| r.fields(&search.about.name, search.kind)).collect())
    }

    /// How many paths lead to an address in a game that was started again.
    pub fn leading_to(&self, addr: u64) -> Option<u64> {
        Some(self.paths_to.as_ref()?.get(&addr).copied().unwrap_or(0))
    }

    fn stage(&self, running: bool) -> PathStage {
        match (&self.run, &self.search) {
            (Some((_, run, true)), Some(search)) if running => {
                if search.about.rounds.last().is_some_and(|r| r.run == *run) {
                    PathStage::Checked
                } else {
                    PathStage::FindAgain
                }
            }
            _ => PathStage::Waiting,
        }
    }

    /// The address with the most paths among the results of the scan.
    fn suggest(&mut self, scan: &Scan) -> Option<Suggestion> {
        const TRIED: usize = 64;
        let version = scan.results_version()?;
        if self.suggested.is_none_or(|(v, _)| v != version) {
            let mut tried = self.ends.iter().take(TRIED);
            let found = tried.find(|(addr, _)| scan.has_result(*addr));
            self.suggested = Some((
                version,
                found.map(|&(addr, paths)| {
                    let row = scan.position(addr);
                    Suggestion { addr, paths, row }
                }),
            ));
        }
        self.suggested?.1
    }

    pub fn info(&mut self, running: bool, scan: &Scan) -> Option<PathsInfo> {
        let search = self.search.clone()?;
        let stage = self.stage(running);
        let suggestion = if stage == PathStage::FindAgain { self.suggest(scan) } else { None };
        let about = &search.about;
        let filter = self.filter.as_ref().map(|(task, rows)| FilterInfo {
            found: rows.len() as u64,
            running: task.thread.is_some(),
            limited: rows.len() == FILTER_LIMIT,
        });
        Some(PathsInfo {
            name: about.name.clone(),
            kind: search.kind,
            program: about.program.clone(),
            file: about.file.clone(),
            stage,
            options: about.options.clone(),
            automatic: about.automatic,
            found: about.rounds[0].left,
            left: search.sets[0].len(),
            up_to: (0..=MAX_DEPTH).map(|n| search.sets[0].up_to(n)).collect(),
            rounds: about.rounds.clone(),
            limit: search.limit(),
            pointers: about.pointers,
            elapsed: Duration::from_millis(about.elapsed_ms),
            missed: self.missed,
            suggestion,
            can_undo: search.before.is_some(),
            shown: filter.map_or_else(|| self.parts(&search).iter().map(|(_, n)| n).sum(), |f| f.found),
            filter,
            not_saved: search.not_saved.clone(),
            version: self.version,
        })
    }
}

/// An offset as people write it.
fn signed(offset: i32) -> String {
    if offset < 0 { format!("-{:X}", offset.unsigned_abs()) } else { format!("{offset:X}") }
}

/// What programs can still use without swapping, in bytes.
fn free_memory() -> Option<u64> {
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?;
    line.trim().trim_end_matches(" kB").parse::<u64>().ok().map(|kb| kb * 1024)
}

fn addresses(modules: &[String], places: &Places) -> Vec<Option<u64>> {
    modules.iter().map(|name| stopar_table::Lookup::name(places, name)).collect()
}

fn run(pid: i32) -> String {
    process::identity(pid).unwrap_or_else(|| pid.to_string())
}

/// Running processes of a program that ended, the most likely one first.
pub(crate) fn find_program(program: &str, file: &str) -> Vec<Details> {
    let named = process::list().into_iter().filter(|p| p.name.eq_ignore_ascii_case(file));
    let mut found: Vec<Details> = named.filter_map(|p| Details::of(&p)).collect();
    found.retain(|d| same_program(&d.program, program));
    // A small process with the same name often only starts the game.
    found.sort_by_key(|d| std::cmp::Reverse(d.memory));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_recognized_on_another_drive_but_not_by_its_name_alone() {
        assert!(same_program(r"C:\Games\Some Game\Game.exe", r"Z:\mnt\some game\game.exe"));
        assert!(same_program("/games/a/run (deleted)", "/games/a/run"));
        assert!(!same_program(r"C:\One\Game.exe", r"C:\Two\Game.exe"));
        let file = file_of(Path::new("/p"), r"C:\One\My Game.exe");
        assert!(file.to_str().unwrap().starts_with("/p/my-game-exe-"), "{file:?}");
        assert_ne!(file, file_of(Path::new("/p"), r"C:\Two\My Game.exe"));
    }

    #[test]
    fn a_search_that_found_too_much_gets_smaller_step_by_step() {
        let wide = PathOptions { depth: 5, negative: true, modules: PathModules::All, ..Default::default() };
        let ways = |o: &PathOptions, complete| o.narrower(complete).into_iter().map(|(w, _)| w).collect::<Vec<_>>();
        use Narrowing::*;
        assert_eq!(ways(&wide, 3), [NotNegative, GameModules, FewerOffsets]);
        // Each of them changes one thing.
        let all = wide.narrower(3);
        assert_eq!(all[0].1, PathOptions { negative: false, ..wide.clone() });
        assert_eq!(all[1].1, PathOptions { modules: PathModules::Game, ..wide.clone() });
        assert_eq!(all[2].1, PathOptions { depth: 3, ..wide.clone() });
        assert_eq!(ways(&all[1].1, 3), [NotNegative, MainModule, FewerOffsets]);
        // It always ends.
        let mut options = wide;
        let mut steps = 0;
        while let Some((_, next)) = options.narrower(0).pop() {
            options = next;
            steps += 1;
        }
        assert_eq!((steps, options.depth, options.negative), (4, 2, false));
        assert_eq!(options.modules, PathModules::Main);
    }

    #[test]
    fn kinds_of_values_survive_the_file() {
        for kind in [
            ValueKind::Number(Kind::Float),
            ValueKind::Text { len: 9, wide: true },
            ValueKind::Bytes(4),
            ValueKind::Bits { start: 3, len: 2 },
        ] {
            assert_eq!(SavedKind::of(kind).kind(), Some(kind));
        }
        assert!(SavedKind::Number("Triple".into()).kind().is_none());
        assert!(SavedKind::Bytes(1 << 40).kind().is_none());
    }
}
