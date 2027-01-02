//! Starts a test program in a given environment and cleans up after it.

use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Condvar, LazyLock, Mutex, OnceLock,
        atomic::{AtomicU32, Ordering},
    },
    thread::sleep,
    time::{Duration, Instant},
};
use stopar_helper::Client;
use stopar_target::{
    Memory,
    process::{self, Pick},
};
use stopar_testprogs as programs;

pub const HELPER: &str = env!("CARGO_BIN_EXE_stopar-helper");
const MARK: &str = "STOPAR_TEST_RIG";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    Native,
    Wine,
    Proton,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Kind {
    pub platform: Platform,
    pub bits: u32,
}

/// Who starts the program, and therefore who may access it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// The tests; the helper is then an unrelated process of the same user.
    Test,
    /// The tests, in a separate user namespace.
    Namespace,
    /// The helper with `--launch`.
    Helper,
}

impl Kind {
    pub fn all() -> impl Iterator<Item = Self> {
        let platforms = [Platform::Native, Platform::Wine, Platform::Proton];
        platforms.into_iter().flat_map(|platform| [64, 32].map(|bits| Self { platform, bits }))
    }

    pub fn name(self) -> String {
        format!("{:?}{}", self.platform, self.bits).to_lowercase()
    }

    pub fn parse(name: &str) -> Self {
        Self::all().find(|k| k.name() == name).expect("known kind")
    }

    pub fn program(self) -> programs::Program {
        match (self.platform, self.bits) {
            (Platform::Native, 64) => programs::linux64(),
            (Platform::Native, _) => programs::linux32(),
            (_, 64) => programs::win64(),
            _ => programs::win32(),
        }
    }

    /// The library that the program loads only when it is told to, see [`Rig::load_late`].
    pub fn late(self) -> programs::Program {
        match (self.platform, self.bits) {
            (Platform::Native, 64) => programs::late_linux64(),
            (Platform::Native, _) => programs::late_linux32(),
            (_, 64) => programs::late_win64(),
            _ => programs::late_win32(),
        }
    }

    /// Why this variant cannot run here.
    pub fn missing(self) -> Option<String> {
        if let Err(e) = self.program().and(self.late()) {
            return Some(e.to_owned());
        }
        match self.platform {
            Platform::Native => None,
            Platform::Wine => (!on_path("wine")).then(|| "wine is missing".into()),
            Platform::Proton => PROTON.as_ref().err().cloned(),
        }
    }

    /// How to start a helper that may attach to a program from [`Rig::start`].
    pub fn via(self) -> Via {
        if self.platform == Platform::Proton { Via::Test } else { Via::Helper }
    }
}

pub fn on_path(name: &str) -> bool {
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|dir| dir.join(name).is_file())
}

/// The installed Proton and its runtime.
struct Proton {
    dir: PathBuf,
    runtime: PathBuf,
}

static PROTON: LazyLock<Result<Proton, String>> = LazyLock::new(|| {
    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is missing")?);
    let common = home.join(".local/share/Steam/steamapps/common");
    let runtime = common.join("SteamLinuxRuntime_4");
    if !runtime.join("_v2-entry-point").is_file() {
        return Err("Steam Linux Runtime 4 is missing".into());
    }
    let dir = common.join("Proton - Experimental");
    // 4183110 is Steam Linux Runtime 4.
    let manifest = fs::read_to_string(dir.join("toolmanifest.vdf")).map_err(|_| "Proton Experimental is missing")?;
    if !manifest.contains("4183110") {
        return Err("Proton Experimental needs another runtime".into());
    }
    let mut copy = Command::new("cp");
    copy.args(["--reflink=always", "--"]).arg(dir.join("version")).arg(tmp().join("reflink"));
    if !copy.stderr(Stdio::null()).status().is_ok_and(|s| s.success()) {
        return Err("Proton cannot be copied cheaply (file system without reflink)".into());
    }
    Ok(Proton { dir, runtime })
});

/// Temporary directory of this run.
pub fn tmp() -> &'static Path {
    programs::run::dir()
}

fn copy_tree(from: &Path, to: &Path) {
    let ok = Command::new("cp").args(["-a", "--reflink=auto", "--"]).arg(from).arg(to).status().unwrap().success();
    assert!(ok, "cp {} failed", from.display());
}

/// Prepares a prefix in advance for a role that runs in another process.
pub fn prepare(kind: Kind) {
    if kind.platform != Platform::Native {
        template(kind.platform);
    }
}

/// Tells a role which prefix it may use; the test that started it holds the prefix.
pub const PREFIX: &str = "STOPAR_TEST_PREFIX";
/// Most prefixes of one platform, with the template. Each has thousands of files, so tests wait for a free
/// one instead.
const MAX_PREFIXES: usize = 3;

struct Pool {
    idle: Vec<PathBuf>,
    made: usize,
}

static POOLS: [Mutex<Pool>; 2] = [const { Mutex::new(Pool { idle: Vec::new(), made: 0 }) }; 2];
static RETURNED: Condvar = Condvar::new();
static RETURNED_PROTON: Condvar = Condvar::new();

/// A prefix that only one test uses at a time. The next one gets it once no process of Wine is left in it, so
/// each test starts its own Wine server and services.
pub struct Prefix {
    pub dir: PathBuf,
    /// `None` in a role, where the prefix belongs to the test.
    platform: Option<Platform>,
    /// All processes have ended, so another test may use it.
    pub clean: bool,
}

fn pool(platform: Platform) -> (&'static Mutex<Pool>, &'static Condvar) {
    if platform == Platform::Proton { (&POOLS[1], &RETURNED_PROTON) } else { (&POOLS[0], &RETURNED) }
}

impl Prefix {
    pub fn take(platform: Platform) -> Option<Self> {
        if platform == Platform::Native {
            return None;
        }
        if let Some(dir) = env::var_os(PREFIX) {
            return Some(Self { dir: dir.into(), platform: None, clean: false });
        }
        let template = template(platform);
        let (pool, returned) = pool(platform);
        let full = |p: &mut Pool| p.idle.is_empty() && p.made == MAX_PREFIXES;
        let (mut pool, waited) =
            returned.wait_timeout_while(pool.lock().unwrap(), Duration::from_secs(100), full).unwrap();
        assert!(!waited.timed_out(), "no test returned a usable prefix");
        let dir = pool.idle.pop().unwrap_or_else(|| {
            pool.made += 1;
            // Once all copies are made, the template serves as the last prefix.
            if pool.made == MAX_PREFIXES {
                return template.to_owned();
            }
            let dir = tmp().join(format!("prefix-{}", next_id()));
            copy_tree(template, &dir);
            dir
        });
        Some(Self { dir, platform: Some(platform), clean: false })
    }
}

impl Drop for Prefix {
    fn drop(&mut self) {
        let Some(platform) = self.platform else { return };
        // One in which processes are left is not used again.
        if self.clean {
            let (pool, returned) = pool(platform);
            pool.lock().unwrap().idle.push(std::mem::take(&mut self.dir));
            returned.notify_one();
        }
    }
}

/// A finished prefix from which the others are copied.
fn template(platform: Platform) -> &'static Path {
    static WINE: OnceLock<PathBuf> = OnceLock::new();
    static PROTON_PREFIX: OnceLock<PathBuf> = OnceLock::new();
    let cell = if platform == Platform::Proton { &PROTON_PREFIX } else { &WINE };
    cell.get_or_init(|| {
        let dir = tmp().join(format!("template-{platform:?}"));
        if platform == Platform::Proton {
            copy_tree(&PROTON.as_ref().unwrap().dir, &tmp().join("proton"));
        }
        fs::create_dir_all(&dir).unwrap();
        let kind = Kind { platform, bits: 64 };
        let id = next_id();
        let log = File::create(tmp().join(format!("template-{platform:?}.log"))).unwrap();
        let status = command(kind, &dir, &id, kind.program().unwrap(), &["--life=0"])
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .status()
            .unwrap();
        assert!(status.success(), "preparing the {platform:?} prefix failed: {status}");
        // Wine server writes the registry only when it ends.
        stop_wine(&id);
        dir
    })
}

fn stop_wine(id: &str) {
    let marked = || marked(id);
    for p in marked().iter().filter(|p| p.name == "wineserver") {
        // SAFETY: we started the process, it carries our mark.
        unsafe { libc::kill(p.pid, libc::SIGINT) };
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marked().is_empty() && Instant::now() < deadline {
        sleep(Duration::from_millis(20));
    }
    kill_marked(id);
}

fn next_id() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// A command that starts `program` in the given environment with its prefix in `dir`.
fn command(kind: Kind, dir: &Path, id: &str, program: &str, args: &[&str]) -> Command {
    let mut command = match kind.platform {
        Platform::Native => Command::new(program),
        Platform::Wine => {
            let mut c = Command::new("wine");
            c.arg(program);
            c
        }
        Platform::Proton => {
            let mut c = Command::new(PROTON.as_ref().unwrap().runtime.join("_v2-entry-point"));
            c.args(["--verb=run", "--"]).arg(tmp().join("proton/proton")).arg("run").arg(program);
            c
        }
    };
    let home = dir.join("home");
    fs::create_dir_all(&home).unwrap();
    command.args(args).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", &home).env("LANG", "C.UTF-8");
    command.env(MARK, id).env("WINEDEBUG", "-all").env("USER", "stopar");
    match kind.platform {
        Platform::Native => {}
        Platform::Wine => {
            command
                .env("WINEPREFIX", dir.join("prefix"))
                .env("WINEDLLOVERRIDES", "mscoree,mshtml=;winemenubuilder.exe=");
        }
        Platform::Proton => {
            // Everything Proton or the runtime would write to Steam goes to the temporary directory.
            let var = tmp().join("runtime");
            for dir in [&dir.join("compat"), &dir.join("client"), &var] {
                fs::create_dir_all(dir).unwrap();
            }
            command
                .env("STEAM_COMPAT_DATA_PATH", dir.join("compat"))
                .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", dir.join("client"))
                .env("PRESSURE_VESSEL_VARIABLE_DIR", var)
                .env("PYTHONDONTWRITEBYTECODE", "1");
        }
    }
    command
}

/// Our running processes with the given mark. The environment is read only for our own descendants.
fn marked(id: &str) -> Vec<process::Process> {
    let own = std::process::id() as i32;
    let wanted = format!("{MARK}={id}");
    let is_marked = |pid: i32| {
        let env = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        env.split(|b| *b == 0).any(|v| v == wanted.as_bytes())
    };
    process::tree(&process::list(), own).into_iter().filter(|p| p.pid != own && is_marked(p.pid)).collect()
}

/// `false` if some of them would not end.
fn kill_marked(id: &str) -> bool {
    for _ in 0..200 {
        let left = marked(id);
        if left.is_empty() {
            return true;
        }
        for p in left {
            // SAFETY: we started the process, it carries our mark.
            unsafe {
                libc::kill(p.pid, libc::SIGKILL);
                libc::waitpid(p.pid, std::ptr::null_mut(), libc::WNOHANG);
            }
        }
        sleep(Duration::from_millis(10));
    }
    eprintln!("{id}: some processes cannot be ended");
    false
}

pub struct Rig {
    pub id: String,
    pub pid: i32,
    /// Root of the tree in which the program runs.
    pub root: i32,
    pub addresses: HashMap<String, u64>,
    /// The tests' own access for checking; the tests are an ancestor of all targets.
    pub mem: Memory,
    pub client: Option<Client>,
    /// Returned after all processes have ended.
    pub prefix: Option<Prefix>,
}

pub struct Options<'a> {
    pub args: &'a [&'a str],
    pub fault: &'a str,
    /// Start through the imitation launcher.
    pub launcher: bool,
    /// The 32-bit Windows program that does not say that its data cannot run.
    pub old: bool,
    pub id: Option<String>,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self { args: &["--hot"], fault: "", launcher: false, old: false, id: None }
    }
}

impl Rig {
    pub fn start(kind: Kind, via: Via, options: Options) -> Self {
        let id = options.id.unwrap_or_else(next_id);
        let dir = tmp().join(&id);
        fs::create_dir_all(&dir).unwrap();
        let prefix = Prefix::take(kind.platform);
        let program = if options.old { programs::old32() } else { kind.program() };
        let (program, mut args) = (program.unwrap(), Vec::new());
        let program = if options.launcher {
            args.push(program);
            programs::launcher().unwrap()
        } else {
            program
        };
        args.extend(options.args);
        let report = dir.join("report");
        let drive = if kind.platform == Platform::Native { "" } else { "Z:" };
        let report_arg = format!("--report={drive}{}", report.display());
        args.push(&report_arg);
        let late_arg = format!("--late={drive}{}", kind.late().unwrap());
        args.push(&late_arg);
        let game = command(kind, prefix.as_ref().map_or(&dir, |p| &p.dir), &id, program, &args);
        let log = dir.join("out.log");
        let out = File::create(&log).unwrap();
        let wrap = |mut wrapper: Command| {
            wrapper.env_clear();
            for (key, value) in game.get_envs() {
                wrapper.env(key, value.unwrap_or_default());
            }
            wrapper.stdout(out.try_clone().unwrap()).stderr(out.try_clone().unwrap());
            wrapper
        };
        let game_args: Vec<OsString> = game.get_args().map(Into::into).collect();
        let (root, client) = match via {
            Via::Helper => {
                let launching = stopar_helper::launching(Path::new(HELPER), game.get_program(), &game_args);
                let mut launching = wrap(launching);
                launching.env("STOPAR_FAULT", options.fault);
                let client = Client::start(launching).expect("the helper starts");
                (client.launched.unwrap(), Some(client))
            }
            Via::Test | Via::Namespace => {
                let mut plain = if via == Via::Namespace {
                    let mut c = Command::new("unshare");
                    c.args(["--user", "--map-current-user", "--"]).arg(game.get_program());
                    c
                } else {
                    Command::new(game.get_program())
                };
                plain.args(&game_args);
                (wrap(plain).stdin(Stdio::null()).spawn().unwrap().id() as i32, None)
            }
        };
        let addresses = wait_for_addresses(&report, &log);
        let pid = match (kind.platform, options.launcher) {
            (Platform::Native, _) => root,
            // Wine creates processes with a double fork, hence our whole tree with the mark.
            _ => match process::pick_game(&marked(&id)) {
                Pick::Game(pid) => pid,
                other => panic!("game not found: {other:?}"),
            },
        };
        let mem = Memory::open(pid).expect("tests may access their own descendant");
        Self { id, pid, root, addresses, mem, client, prefix }
    }

    pub fn addr(&self, name: &str) -> u64 {
        self.addresses[name]
    }

    /// Lets the program restart itself through `exec` and follows it.
    pub fn restart(&mut self) {
        let dir = tmp().join(&self.id);
        let report = dir.join("report");
        fs::remove_file(&report).unwrap();
        self.act(3);
        self.addresses = wait_for_addresses(&report, &dir.join("out.log"));
        self.mem = Memory::open(self.pid).unwrap();
    }

    /// Writes the number of an action, see `target.c`.
    pub fn act(&self, action: u32) {
        self.mem.write(self.addr("action"), &action.to_le_bytes()).unwrap();
    }

    /// Lets the program load its library (9), unload it (10) or load it at another address (11). Returns where the value
    /// and the function in it are now.
    pub fn late(&self, action: u32) -> [u64; 2] {
        let at = self.addr("late");
        let done = |mem: &Memory| mem.read_u32(self.addr("actions")).unwrap();
        let before = done(&self.mem);
        self.act(action);
        let deadline = Instant::now() + Duration::from_secs(10);
        while done(&self.mem) == before {
            assert!(Instant::now() < deadline, "the library was not loaded or unloaded");
            sleep(Duration::from_millis(5));
        }
        [0, 8].map(|i| self.mem.read_u64(at + i).unwrap())
    }

    pub fn processes(&self) -> Vec<process::Process> {
        marked(&self.id)
    }

    /// Helper for interventions: the one that started the program, or a new separate process.
    pub fn take_client(&mut self, fault: &str) -> Client {
        self.client.take().unwrap_or_else(|| {
            let mut command = stopar_helper::direct(Path::new(HELPER));
            command.env("STOPAR_FAULT", fault);
            Client::start(command).expect("the helper starts")
        })
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.client = None;
        // The mark of a program that disabled dumps cannot be read.
        if process::tree(&process::list(), std::process::id() as i32).iter().any(|p| p.pid == self.pid) {
            // SAFETY: it is our descendant.
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
                libc::waitpid(self.pid, std::ptr::null_mut(), 0);
            }
        }
        let clean = kill_marked(&self.id);
        if let Some(prefix) = &mut self.prefix {
            prefix.clean = clean;
        }
    }
}

fn wait_for_addresses(report: &Path, log: &Path) -> HashMap<String, u64> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let text = String::from_utf8_lossy(&fs::read(report).unwrap_or_default()).into_owned();
        let line = text.lines().find_map(|l| l.split_once("STOPAR-TARGET ")?.1.trim_end().strip_suffix(" ."));
        if let Some(line) = line {
            return line
                .split(' ')
                .filter_map(|pair| pair.split_once('='))
                .map(|(key, value)| (key.to_owned(), u64::from_str_radix(value, 16).unwrap()))
                .collect();
        }
        assert!(
            Instant::now() < deadline,
            "the program did not start: {}",
            fs::read_to_string(log).unwrap_or_default()
        );
        sleep(Duration::from_millis(5));
    }
}

/// Ends everything left after the tests and deletes the temporary directory of this run.
pub fn cleanup() {
    // SAFETY: the tests are over, nobody else waits for any child.
    while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
    let own = std::process::id() as i32;
    for p in process::tree(&process::list(), own).iter().filter(|p| p.pid != own) {
        eprintln!("leftover process {} ({}), ending it", p.pid, p.name);
        // SAFETY: it is our descendant.
        unsafe { libc::kill(p.pid, libc::SIGKILL) };
    }
    if env::var_os("STOPAR_TEST_KEEP").is_none() {
        programs::run::finish();
    }
}
