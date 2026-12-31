//! Helper Stoparu. Spouští ho Stopar, buď přímo, přes `pkexec`, nebo s `--launch` jako předka hry.
//!
//! Skládá se ze dvou procesů: pracovní mluví se Stoparem a drží ptrace, hlídací (rodič) čeká na
//! jeho konec a po pádu vrátí cíl do původního stavu.

mod journal;
mod server;
mod tracer;

use journal::Journal;
use server::Server;
use std::{
    env,
    ffi::OsString,
    io, mem,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Command, ExitCode, Stdio, exit},
};
use stopar_helper::protocol::{self, Response};
use stopar_target::Memory;

const IGNORED: [i32; 4] = [libc::SIGINT, libc::SIGHUP, libc::SIGTERM, libc::SIGPIPE];

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("stopar-helper: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<u8, String> {
    let mut args = env::args_os().skip(1);
    let launch: Vec<OsString> = match args.next() {
        None => Vec::new(),
        Some(flag) if flag == "--launch" => args.collect(),
        Some(_) => return Err("usage: stopar-helper [--launch PROGRAM [ARGS...]]".into()),
    };
    // SAFETY: jen čte identitu procesu.
    let (uid, euid) = unsafe { (libc::getuid(), libc::geteuid()) };
    let caller = caller_uid(uid, euid)?;
    if euid == 0 && !launch.is_empty() {
        return Err("--launch must not run as root".into());
    }
    // SAFETY: fd 0 je náš konec socketu a nikdo jiný ho v tomto procesu nepoužívá.
    let socket = unsafe { OwnedFd::from_raw_fd(0) };
    check_peer(&socket, caller)?;
    let journal = Journal::new().map_err(|e| e.to_string())?;
    // Po pádu pracovního procesu se hra stane potomkem hlídacího, takže ji smí opravit.
    subreaper();
    // SAFETY: proces má jediné vlákno.
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error().to_string()),
        0 => {
            // SAFETY: getppid nic nemění.
            let watchdog = unsafe { libc::getppid() };
            exit(work(socket, caller, journal, &launch, watchdog))
        }
        worker => {
            // SAFETY: jen nastavuje ignorování signálů, hlídací proces musí přežít Ctrl+C i ukončení relace.
            unsafe {
                for signal in IGNORED {
                    libc::signal(signal, libc::SIG_IGN);
                }
            }
            Ok(watch(socket, journal, worker))
        }
    }
}

/// Uživatel, za kterého helper jedná. Root smí být jen přes `pkexec`.
fn caller_uid(uid: u32, euid: u32) -> Result<u32, String> {
    if uid != euid {
        return Err("must not be installed setuid".into());
    }
    if euid != 0 {
        return Ok(uid);
    }
    match env::var("PKEXEC_UID").ok().and_then(|v| v.parse().ok()) {
        Some(uid) if uid != 0 => Ok(uid),
        _ => Err("root is supported only through pkexec".into()),
    }
}

/// Na druhém konci musí být týž uživatel.
fn check_peer(socket: &OwnedFd, caller: u32) -> Result<(), String> {
    // SAFETY: struktura je jen z čísel a délka odpovídá její velikosti.
    let (result, peer) = unsafe {
        let mut peer: libc::ucred = mem::zeroed();
        let mut len = size_of::<libc::ucred>() as u32;
        let result =
            libc::getsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut peer).cast(), &mut len);
        (result, peer)
    };
    if result < 0 {
        return Err("stdin must be a socket from Stopar".into());
    }
    if peer.uid != caller { Err("socket belongs to a different user".into()) } else { Ok(()) }
}

fn subreaper() {
    // SAFETY: mění jen to, komu připadnou osiřelí potomci.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
}

fn work(socket: OwnedFd, caller: u32, journal: Journal, launch: &[OsString], watchdog: i32) -> i32 {
    subreaper();
    let launched = match launch {
        [] => None,
        [program, args @ ..] => {
            let mut command = Command::new(program);
            command.args(args).env_remove("STOPAR_FAULT").stdin(Stdio::null());
            // Hra nemá být ve skupině helperu, jinak by ji zasáhly signály určené jemu.
            match command.process_group(0).spawn() {
                Ok(child) => Some(child.id() as i32),
                Err(e) => {
                    let message = format!("cannot start {}: {e}", program.to_string_lossy());
                    let kind = protocol::FailKind::Other;
                    let _ = protocol::send(&socket, &Response::Failed { kind, message }, None);
                    return 0;
                }
            }
        }
    };
    let ready = Response::Ready { launched, worker: std::process::id() as i32 };
    if protocol::send(&socket, &ready, None).is_err() {
        return 0;
    }
    Server { socket, caller, journal, target: None }.run(watchdog)
}

/// Čeká na konec pracovního procesu a po pádu vrátí změny.
fn watch(socket: OwnedFd, journal: Journal, worker: i32) -> u8 {
    let mut status = 0;
    // SAFETY: status je platná proměnná.
    while unsafe { libc::waitpid(worker, &mut status, 0) } < 0 {
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            break;
        }
    }
    if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
        return 0;
    }
    let (restored, problems) = recover(&journal);
    let failed = !problems.is_empty();
    let _ = protocol::send(&socket, &Response::WorkerDied { restored, problems }, None);
    failed.into()
}

fn recover(journal: &Journal) -> (usize, Vec<String>) {
    let Some(target) = journal.target().filter(|_| journal.is_dirty()) else { return (0, Vec::new()) };
    if server::start_time(target.pid).ok() != Some(target.start_time) {
        // Cíl skončil, není co vracet.
        return (0, Vec::new());
    }
    match Memory::open(target.pid).map_err(Into::into).and_then(|mem| tracer::restore_all(&mem, journal)) {
        Ok(done) => done,
        Err(e) => (0, vec![e.message]),
    }
}
