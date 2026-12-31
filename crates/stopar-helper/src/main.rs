//! The Stopar helper. Stopar starts it directly, through `pkexec`, or with `--launch` as a parent
//! of the game.
//!
//! It consists of two processes: the worker talks to Stopar and holds ptrace, the watchdog (its
//! parent) waits for its end and restores the target after a crash.
//!
//! After a start through `pkexec` both give up root before they do anything else, see `privileges`.

mod journal;
mod privileges;
mod server;
mod space;
mod stacks;
mod target;
mod tracer;
mod wine;

use journal::Journal;
use server::Server;
use space::Space;
use std::{
    env,
    ffi::OsString,
    io, mem,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Command, ExitCode, Stdio, exit},
    time::Duration,
};
use stopar_helper::protocol::{self, FailKind, Response};
use target::{Caller, Target};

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
    let uid = caller_uid(uid, euid)?;
    if euid == 0 && !launch.is_empty() {
        return Err("--launch must not run as root".into());
    }
    // SAFETY: fd 0 is our end of the socket and nobody else in this process uses it.
    let socket = unsafe { OwnedFd::from_raw_fd(0) };
    let (caller, groups) = check_peer(&socket, uid)?;
    if euid == 0 {
        privileges::drop_root(caller, &groups).map_err(|e| format!("cannot give up root: {e}"))?;
    }
    // If the parent ignored this signal, the kernel would not tell us how the worker ended.
    // SAFETY: only restores the default action.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
    let (to_watchdog, from_worker) = protocol::socketpair().map_err(|e| e.to_string())?;
    let journal = Journal::new().map_err(|e| e.to_string())?;
    // After a crash of the worker the game becomes a child of the watchdog, which may then repair it.
    subreaper();
    // SAFETY: the process has a single thread.
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error().to_string()),
        0 => {
            // SAFETY: getppid changes nothing.
            let watchdog = unsafe { libc::getppid() };
            drop(from_worker);
            let server =
                Server { socket, watchdog: to_watchdog, caller, journal, target: None, space: Space::default() };
            exit(work(server, &launch, watchdog))
        }
        worker => {
            // SAFETY: only ignores signals; the watchdog must survive Ctrl+C and the end of the session.
            unsafe {
                for signal in IGNORED {
                    libc::signal(signal, libc::SIG_IGN);
                }
            }
            drop(to_watchdog);
            Ok(watch(socket, from_worker, caller, journal, worker))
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

/// The other end must belong to the same user. Returns the identity that user had when creating the socket.
fn check_peer(socket: &OwnedFd, uid: u32) -> Result<(Caller, Vec<u32>), String> {
    // SAFETY: the structure and the array hold only numbers and the lengths match their sizes.
    let (peer, groups) = unsafe {
        let mut peer: libc::ucred = mem::zeroed();
        let mut len = size_of::<libc::ucred>() as u32;
        let option = |name, value, len| libc::getsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, name, value, len);
        if option(libc::SO_PEERCRED, (&raw mut peer).cast(), &mut len) < 0 {
            return Err("stdin must be a socket from Stopar".into());
        }
        // The kernel allows no more groups than this.
        let mut groups = vec![0u32; 65536];
        let mut len = (groups.len() * size_of::<u32>()) as u32;
        if option(libc::SO_PEERGROUPS, groups.as_mut_ptr().cast(), &mut len) < 0 {
            return Err(format!("cannot read the groups of the user: {}", io::Error::last_os_error()));
        }
        groups.truncate(len as usize / size_of::<u32>());
        (peer, groups)
    };
    if peer.uid != uid {
        return Err("socket belongs to a different user".into());
    }
    Ok((Caller { uid, gid: peer.gid }, groups))
}

fn subreaper() {
    // SAFETY: changes only who inherits orphaned descendants.
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
}

fn work(mut server: Server, launch: &[OsString], watchdog: i32) -> i32 {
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
                    let kind = FailKind::Other;
                    let _ = protocol::send(&server.socket, &Response::Failed { kind, message }, &[]);
                    return 0;
                }
            }
        }
    };
    let ready = Response::Ready { launched, worker: std::process::id() as i32 };
    if protocol::send(&server.socket, &ready, &[]).is_err() {
        return 0;
    }
    server.run(watchdog)
}

/// Waits for the end of the worker and reverts its changes after a crash.
fn watch(socket: OwnedFd, from_worker: OwnedFd, caller: Caller, journal: Journal, worker: i32) -> u8 {
    if ended_in_order(worker) {
        return 0;
    }
    let (restored, problems) = match protocol::receive::<i32>(&from_worker, Some(Duration::ZERO), 3) {
        Ok((pid, fds)) => match fds.try_into() {
            Ok(fds) => tracer::restore_all(&Target::from_descriptors(pid, caller, fds), &journal),
            Err(_) => (0, vec!["the worker passed on an incomplete target".into()]),
        },
        // The worker had no target yet.
        Err(_) => (0, Vec::new()),
    };
    let failed = !problems.is_empty();
    let _ = protocol::send(&socket, &Response::WorkerDied { restored, problems }, &[]);
    failed.into()
}

/// `false` after a crash, and also if it is not known how the worker ended.
fn ended_in_order(worker: i32) -> bool {
    loop {
        let mut status = 0;
        // SAFETY: status is a valid variable.
        if unsafe { libc::waitpid(worker, &mut status, 0) } == worker {
            return libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return false;
        }
    }
}
