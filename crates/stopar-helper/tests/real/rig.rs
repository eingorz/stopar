//! Spuštění testovacího programu v daném prostředí a úklid po něm.

use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        LazyLock, OnceLock,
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

/// Kdo program spustí, a tedy kdo k němu smí.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// Testy; helper je pak cizí proces téhož uživatele.
    Test,
    /// Testy ve vlastním user namespace.
    Namespace,
    /// Helper s `--launch`.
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

    /// Proč tu tuhle variantu nejde spustit.
    pub fn missing(self) -> Option<String> {
        if let Err(e) = self.program() {
            return Some(e.to_owned());
        }
        match self.platform {
            Platform::Native => None,
            Platform::Wine => (!on_path("wine")).then(|| "chybí wine".into()),
            Platform::Proton => PROTON.as_ref().err().cloned(),
        }
    }

    /// Jak spustit helper, který se na program z [`Rig::start`] smí připojit.
    pub fn via(self) -> Via {
        if self.platform == Platform::Proton { Via::Test } else { Via::Helper }
    }
}

pub fn on_path(name: &str) -> bool {
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|dir| dir.join(name).is_file())
}

/// Nainstalovaný Proton a jeho runtime.
struct Proton {
    dir: PathBuf,
    runtime: PathBuf,
}

static PROTON: LazyLock<Result<Proton, String>> = LazyLock::new(|| {
    let home = PathBuf::from(env::var_os("HOME").ok_or("chybí HOME")?);
    let common = home.join(".local/share/Steam/steamapps/common");
    let runtime = common.join("SteamLinuxRuntime_4");
    if !runtime.join("_v2-entry-point").is_file() {
        return Err("chybí Steam Linux Runtime 4".into());
    }
    let dir = common.join("Proton - Experimental");
    // 4183110 je Steam Linux Runtime 4.
    let manifest = fs::read_to_string(dir.join("toolmanifest.vdf")).map_err(|_| "chybí Proton Experimental")?;
    if !manifest.contains("4183110") {
        return Err("Proton Experimental chce jiný runtime".into());
    }
    let mut copy = Command::new("cp");
    copy.args(["--reflink=always", "--"]).arg(dir.join("version")).arg(tmp().join("reflink"));
    if !copy.stderr(Stdio::null()).status().is_ok_and(|s| s.success()) {
        return Err("Proton nejde levně zkopírovat (souborový systém bez reflink)".into());
    }
    Ok(Proton { dir, runtime })
});

/// Dočasný adresář tohoto běhu.
pub fn tmp() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        // Pomocná role běží v jiném procesu, ale ve stejném adresáři.
        let dir = env::var_os("STOPAR_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("real-{}", std::process::id())));
        fs::create_dir_all(&dir).unwrap();
        dir
    })
}

fn copy_tree(from: &Path, to: &Path) {
    let ok = Command::new("cp").args(["-a", "--reflink=auto", "--"]).arg(from).arg(to).status().unwrap().success();
    assert!(ok, "cp {} selhalo", from.display());
}

/// Připraví prefix dopředu pro roli, která běží v jiném procesu.
pub fn prepare(kind: Kind) {
    if kind.platform != Platform::Native {
        template(kind.platform);
    }
}

/// Připravený prefix, který si každý test zkopíruje.
fn template(platform: Platform) -> &'static Path {
    static WINE: OnceLock<PathBuf> = OnceLock::new();
    static PROTON_PREFIX: OnceLock<PathBuf> = OnceLock::new();
    let cell = if platform == Platform::Proton { &PROTON_PREFIX } else { &WINE };
    cell.get_or_init(|| {
        let dir = tmp().join(format!("template-{platform:?}"));
        if env::var_os("STOPAR_TEST_TMP").is_some() {
            return dir;
        }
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
        assert!(status.success(), "příprava prefixu {platform:?} selhala: {status}");
        // Wine server zapisuje registr až při konci.
        stop_wine(&id);
        dir
    })
}

fn stop_wine(id: &str) {
    let marked = || marked(id);
    for p in marked().iter().filter(|p| p.name == "wineserver") {
        // SAFETY: proces jsme spustili my, má naši značku.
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

/// Příkaz, který spustí `program` v daném prostředí s prefixem v `dir`.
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
            // Všechno, co by Proton nebo runtime zapisovaly do Steamu, jde do dočasného adresáře.
            for name in ["compat", "client", "var"] {
                fs::create_dir_all(dir.join(name)).unwrap();
            }
            command
                .env("STEAM_COMPAT_DATA_PATH", dir.join("compat"))
                .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", dir.join("client"))
                .env("PRESSURE_VESSEL_VARIABLE_DIR", dir.join("var"))
                .env("PRESSURE_VESSEL_GC_RUNTIMES", "0")
                .env("PYTHONDONTWRITEBYTECODE", "1");
        }
    }
    command
}

/// Naše běžící procesy s danou značkou. Prostředí čteme jen u vlastních potomků.
fn marked(id: &str) -> Vec<process::Process> {
    let own = std::process::id() as i32;
    let wanted = format!("{MARK}={id}");
    let is_marked = |pid: i32| {
        let env = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        env.split(|b| *b == 0).any(|v| v == wanted.as_bytes())
    };
    process::tree(&process::list(), own).into_iter().filter(|p| p.pid != own && is_marked(p.pid)).collect()
}

fn kill_marked(id: &str) {
    for _ in 0..200 {
        let left = marked(id);
        if left.is_empty() {
            return;
        }
        for p in left {
            // SAFETY: proces jsme spustili my, má naši značku.
            unsafe {
                libc::kill(p.pid, libc::SIGKILL);
                libc::waitpid(p.pid, std::ptr::null_mut(), libc::WNOHANG);
            }
        }
        sleep(Duration::from_millis(10));
    }
    eprintln!("{id}: některé procesy nejde ukončit");
}

pub struct Rig {
    pub id: String,
    pub pid: i32,
    /// Kořen stromu, ve kterém program běží.
    pub root: i32,
    pub addresses: HashMap<String, u64>,
    /// Vlastní přístup testů ke kontrole; testy jsou předkem všech cílů.
    pub mem: Memory,
    pub client: Option<Client>,
}

pub struct Options<'a> {
    pub args: &'a [&'a str],
    pub fault: &'a str,
    /// Spustit přes napodobeninu launcheru.
    pub launcher: bool,
    pub id: Option<String>,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Self { args: &["--hot"], fault: "", launcher: false, id: None }
    }
}

impl Rig {
    pub fn start(kind: Kind, via: Via, options: Options) -> Self {
        let id = options.id.unwrap_or_else(next_id);
        let dir = tmp().join(&id);
        match kind.platform {
            Platform::Native => fs::create_dir_all(&dir).unwrap(),
            platform => copy_tree(template(platform), &dir),
        }
        let (program, mut args) = (kind.program().unwrap(), Vec::new());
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
        let game = command(kind, &dir, &id, program, &args);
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
                let client = Client::start(launching).expect("helper se spustí");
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
            // Wine vytváří procesy dvojitým forkem, proto celý náš strom se značkou.
            _ => match process::pick_game(&marked(&id)) {
                Pick::Game(pid) => pid,
                other => panic!("hra nenalezena: {other:?}"),
            },
        };
        let mem = Memory::open(pid).expect("testy smí k vlastnímu potomkovi");
        Self { id, pid, root, addresses, mem, client }
    }

    pub fn addr(&self, name: &str) -> u64 {
        self.addresses[name]
    }

    pub fn processes(&self) -> Vec<process::Process> {
        marked(&self.id)
    }

    /// Helper pro zásahy: ten, který program spustil, nebo nový samostatný proces.
    pub fn take_client(&mut self, fault: &str) -> Client {
        self.client.take().unwrap_or_else(|| {
            let mut command = stopar_helper::direct(Path::new(HELPER));
            command.env("STOPAR_FAULT", fault);
            Client::start(command).expect("helper se spustí")
        })
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.client = None;
        kill_marked(&self.id);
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
        assert!(Instant::now() < deadline, "program se nespustil: {}", fs::read_to_string(log).unwrap_or_default());
        sleep(Duration::from_millis(5));
    }
}

/// Ukončí vše, co po testech zbylo, a smaže dočasný adresář tohoto běhu.
pub fn cleanup() {
    // SAFETY: testy skončily, na žádného potomka už nikdo jiný nečeká.
    while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
    let own = std::process::id() as i32;
    for p in process::tree(&process::list(), own).iter().filter(|p| p.pid != own) {
        eprintln!("zbylý proces {} ({}), ukončuji", p.pid, p.name);
        // SAFETY: je to náš potomek.
        unsafe { libc::kill(p.pid, libc::SIGKILL) };
    }
    if env::var_os("STOPAR_TEST_KEEP").is_none() {
        let _ = fs::remove_dir_all(tmp());
    }
}
