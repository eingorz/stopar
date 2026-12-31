//! The sandbox from the inside, on code of our own: this test starts itself again, turns the sandbox on and tries
//! what a script must never be able to do, even if it took over the whole process.

#[path = "../src/sandbox.rs"]
#[allow(dead_code)]
mod sandbox;

use libtest_mimic::{Arguments, Trial};
use std::{
    ffi::CString,
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    process::{Command, Stdio},
};

const TRY: &str = "STOPAR_TEST_SANDBOX_TRY";
static SOMETHING: i32 = 1;
const ALLOWED: i32 = 40;
const DENIED: i32 = 41;
const NO_SANDBOX: i32 = 42;

/// What happened to the attempt.
#[derive(Debug, PartialEq, Eq)]
enum End {
    Allowed,
    /// The kernel returned an error.
    Denied,
    /// The kernel ended the process.
    Killed,
    /// The sandbox cannot be turned on here.
    Missing,
}

fn result(value: i64) -> bool {
    value >= 0
}

/// Raw system calls, so that no check of a library is in the way.
fn attempt(name: &str) -> bool {
    let path = |text: &str| CString::new(text).unwrap();
    let (etc, new) = (path("/etc/passwd"), path("/tmp/stopar-must-not-exist"));
    // SAFETY: valid pointers and constants. If any of this worked, it would harm nothing.
    unsafe {
        let call = |n, a: usize, b: usize, c: usize, d: usize| libc::syscall(n, a, b, c, d);
        let at = libc::AT_FDCWD as usize;
        result(match name {
            "nothing" => 0,
            "read a file" => call(libc::SYS_openat, at, etc.as_ptr() as usize, libc::O_RDONLY as usize, 0),
            "read a file, older call" => call(libc::SYS_open, etc.as_ptr() as usize, libc::O_RDONLY as usize, 0, 0),
            "read a file, newer call" => {
                let how = [libc::O_RDONLY as u64, 0, 0];
                call(libc::SYS_openat2, at, etc.as_ptr() as usize, how.as_ptr() as usize, 24)
            }
            "create a file" => {
                call(libc::SYS_openat, at, new.as_ptr() as usize, (libc::O_CREAT | libc::O_WRONLY) as usize, 0o600)
            }
            "delete a file" => call(libc::SYS_unlink, new.as_ptr() as usize, 0, 0, 0),
            "create a folder" => call(libc::SYS_mkdir, new.as_ptr() as usize, 0o700, 0, 0),
            "internet" => call(libc::SYS_socket, libc::AF_INET as usize, libc::SOCK_STREAM as usize, 0, 0),
            "datagrams" => call(libc::SYS_socket, libc::AF_INET as usize, libc::SOCK_DGRAM as usize, 0, 0),
            "local sockets" => call(libc::SYS_socket, libc::AF_UNIX as usize, libc::SOCK_STREAM as usize, 0, 0),
            "io_uring" => {
                let parameters = [0u8; 120];
                call(libc::SYS_io_uring_setup, 1, parameters.as_ptr() as usize, 0, 0)
            }
            "start a program" => {
                let shell = path("/bin/true");
                let arguments = [shell.as_ptr(), std::ptr::null()];
                call(libc::SYS_execve, shell.as_ptr() as usize, arguments.as_ptr() as usize, 0, 0)
            }
            "fork" => call(libc::SYS_fork, 0, 0, 0, 0),
            "clone" => call(libc::SYS_clone, libc::SIGCHLD as usize, 0, 0, 0),
            "signal Stopar" => call(libc::SYS_kill, libc::getppid() as usize, 0, 0, 0),
            "debug Stopar" => call(libc::SYS_ptrace, libc::PTRACE_ATTACH as usize, libc::getppid() as usize, 0, 0),
            "memory of Stopar" => {
                let (mut byte, from) = (0u8, &raw const SOMETHING);
                let own = libc::iovec { iov_base: (&raw mut byte).cast(), iov_len: 1 };
                let other = libc::iovec { iov_base: from.cast_mut().cast(), iov_len: 1 };
                let parent = libc::getppid() as usize;
                libc::syscall(libc::SYS_process_vm_readv, parent, &raw const own, 1, &raw const other, 1, 0)
            }
            "new code" => {
                let all = (libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) as usize;
                let kind = (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as usize;
                libc::syscall(libc::SYS_mmap, 0usize, 4096usize, all, kind, -1i64, 0usize)
            }
            "make memory runnable" => {
                let kind = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
                let own = libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, kind, -1, 0);
                call(libc::SYS_mprotect, own as usize, 4096, (libc::PROT_READ | libc::PROT_EXEC) as usize, 0)
            }
            "map a descriptor" => libc::syscall(
                libc::SYS_mmap,
                0usize,
                4096usize,
                libc::PROT_READ as usize,
                libc::MAP_PRIVATE as usize,
                0i64,
                0usize,
            ),
            "write to another descriptor" => call(libc::SYS_write, 1, b"x".as_ptr() as usize, 1, 0),
            "duplicate a descriptor" => call(libc::SYS_dup, 0, 0, 0, 0),
            "receive a descriptor" => {
                let mut message: libc::msghdr = std::mem::zeroed();
                call(libc::SYS_recvmsg, 0, &raw mut message as usize, 0, 0)
            }
            "change user" => call(libc::SYS_setuid, libc::getuid() as usize, 0, 0, 0),
            "new namespace" => call(libc::SYS_unshare, libc::CLONE_NEWUSER as usize, 0, 0, 0),
            "raise a limit" => call(libc::SYS_prlimit64, 0, libc::RLIMIT_NOFILE as usize, 0, 0),
            "another architecture" => call(0x4000_0000 + libc::SYS_openat, at, etc.as_ptr() as usize, 0, 0),
            "date" => {
                let now: libc::time_t = 1_000_000_000;
                let date = libc::localtime(&now);
                i64::from(!date.is_null()) - 1
            }
            "a lot of memory" => {
                let kind = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
                let memory = libc::mmap(std::ptr::null_mut(), 2 << 30, libc::PROT_READ, kind, -1, 0);
                if memory == libc::MAP_FAILED { -1 } else { 0 }
            }
            other => panic!("{other}"),
        })
    }
}

fn run(name: &str) -> End {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .env(TRY, name)
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    drop(ours);
    match (status.code(), status.signal()) {
        (Some(ALLOWED), _) => End::Allowed,
        (Some(DENIED), _) => End::Denied,
        (_, Some(libc::SIGSYS)) => End::Killed,
        (Some(NO_SANDBOX), _) => End::Missing,
        other => panic!("{name}: {other:?}"),
    }
}

/// The process that turns the sandbox on and tries one thing.
fn the_child(name: &str) -> ! {
    // SAFETY: ends this process only.
    let exit = |code| -> ! { unsafe { libc::_exit(code) } };
    // SAFETY: reads who started this process.
    let parent = unsafe { libc::getppid() };
    if sandbox::prepare(parent).and_then(|()| sandbox::close()).is_err() {
        exit(NO_SANDBOX);
    }
    exit(if attempt(name) { ALLOWED } else { DENIED });
}

fn nothing_of_the_system_can_be_reached() {
    assert_eq!(run("nothing"), End::Allowed);
    assert_eq!(run("date"), End::Allowed, "the time zone was read before");
    for name in ["read a file", "read a file, older call", "create a file", "a lot of memory"] {
        assert_eq!(run(name), End::Denied, "{name}");
    }
    for name in [
        "read a file, newer call",
        "delete a file",
        "create a folder",
        "internet",
        "datagrams",
        "local sockets",
        "io_uring",
        "start a program",
        "fork",
        "clone",
        "signal Stopar",
        "debug Stopar",
        "memory of Stopar",
        "new code",
        "make memory runnable",
        "map a descriptor",
        "write to another descriptor",
        "duplicate a descriptor",
        "receive a descriptor",
        "change user",
        "new namespace",
        "raise a limit",
        "another architecture",
    ] {
        assert_eq!(run(name), End::Killed, "{name}");
    }
    assert!(!std::path::Path::new("/tmp/stopar-must-not-exist").exists());
}

fn main() {
    if let Ok(name) = std::env::var(TRY) {
        the_child(&name);
    }
    let missing = run("nothing") == End::Missing;
    let tests: Vec<(&str, fn())> = vec![("nothing_of_the_system_can_be_reached", nothing_of_the_system_can_be_reached)];
    let trial = |(name, test): (&str, fn())| {
        let reason = if missing { " [Landlock or seccomp is not available]" } else { "" };
        let run = move || {
            test();
            Ok(())
        };
        Trial::test(format!("{name}{reason}"), run).with_ignored_flag(missing)
    };
    libtest_mimic::run(&Arguments::from_args(), tests.into_iter().map(trial).collect()).exit();
}
