//! The Stopar helper. Stopar starts it directly, through `pkexec`, or with `--launch` as a parent
//! of the game.
//!
//! It consists of two processes: the worker talks to Stopar and holds ptrace, the watchdog (its
//! parent) waits for its end and restores the target after a crash.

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
    // SAFETY: only reads the identity of the process.
    let (uid, euid) = unsafe { (libc::getuid(), libc::geteuid()) };
    let caller = caller_uid(uid, euid)?;
    if euid == 0 && !launch.is_empty() {
        return Err("--launch must not run as root".into());
    }
    // SAFETY: fd 0 is our end of the socket and nobody else in this process uses it.
    let socket = unsafe { OwnedFd::from_raw_fd(0) };
    check_peer(&socket, caller)?;
    let journal = Journal::new().map_err(|e| e.to_string())?;
    // After a crash of the worker the game becomes a child of the watchdog, which may then repair it.
    subreaper();
    // SAFETY: the process has a single thread.
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error().to_string()),
        0 => {
            // SAFETY: getppid changes nothing.
            let watchdog = unsafe { libc::getppid() };
            exit(work(socket, caller, journal, &launch, watchdog))
        }
        worker => {
            // SAFETY: only ignores signals; the watchdog must survive Ctrl+C and the end of the session.
            unsafe {
                for signal in IGNORED {
                    libc::signal(signal, libc::SIG_IGN);
                }
            }
            Ok(watch(socket, journal, worker))
        }
    }
}

/// The user the helper acts for. Root is allowed only through `pkexec`.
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

/// The other end must belong to the same user.
fn check_peer(socket: &OwnedFd, caller: u32) -> Result<(), String> {
    // SAFETY: the structure holds only numbers and the length matches its size.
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
    // SAFETY: changes only who inherits orphaned descendants.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
}

fn work(socket: OwnedFd, caller: u32, journal: Journal, launch: &[OsString], watchdog: i32) -> i32 {
    subreaper();
    let launched = match launch {
        [] => None,
        [program, args @ ..] => {
            let mut command = Command::new(program);
            command.args(args).env_remove("STOPAR_FAULT").stdin(Stdio::null());
            // The game must not be in the helper's group, or signals meant for the helper would hit it.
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

/// Waits for the end of the worker and reverts its changes after a crash.
fn watch(socket: OwnedFd, journal: Journal, worker: i32) -> u8 {
    let mut status = 0;
    // SAFETY: status is a valid variable.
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
        // The target has ended, there is nothing to restore.
        return (0, Vec::new());
    }
    match Memory::open(target.pid).map_err(Into::into).and_then(|mem| tracer::restore_all(&mem, journal)) {
        Ok(done) => done,
        Err(e) => (0, vec![e.message]),
    }
}
