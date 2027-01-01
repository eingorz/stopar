//! Protocol and client of the helper.
//!
//! The helper gets one end of a `SOCK_SEQPACKET` socketpair as stdin. It can do only six things:
//! open the memory of a process of the calling user, allocate in it and free that again, replace a few bytes,
//! restore them, and leave them as they are.
//! It restores everything it replaced when the connection closes, except for what it was told to leave.

pub mod protocol;

use protocol::{Change, FailKind, Request, Response};
use std::{
    ffi::OsStr,
    fmt, fs, io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use stopar_target::Memory;

/// The only place from which the helper may start with root rights, see `packaging/README.md`.
pub const INSTALLED_HELPER: &str = "/usr/lib/stopar/stopar-helper";
const PKEXEC: &str = "/usr/bin/pkexec";

/// The helper itself limits an intervention to a few seconds, this is one more safeguard.
const REPLY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum Error {
    Failed {
        kind: FailKind,
        message: String,
    },
    /// The worker of the helper crashed. The watchdog cleaned up, or reports what it could not restore.
    HelperDied {
        restored: usize,
        problems: Vec<String>,
    },
    /// The helper did not start, the user closed the password prompt, or the watchdog crashed as well.
    Disconnected,
    /// The helper for use with a password is missing, or somebody other than root could replace it.
    NotInstalled(String),
    Io(io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn is(&self, wanted: FailKind) -> bool {
        matches!(self, Error::Failed { kind, .. } if *kind == wanted)
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset => {
                Error::Disconnected
            }
            _ => Error::Io(e),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Failed { message, .. } => write!(f, "{message}"),
            Error::HelperDied { restored, problems } if problems.is_empty() => {
                write!(f, "helper crashed, {restored} change(s) reverted")
            }
            Error::HelperDied { problems, .. } => write!(f, "helper crashed: {}", problems.join("; ")),
            Error::Disconnected => write!(f, "helper is not running"),
            Error::NotInstalled(reason) => write!(f, "the helper is not installed for use with a password: {reason}"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

/// The helper under the same user: enough for a process in its own user namespace (Proton).
pub fn direct(helper: &Path) -> Command {
    Command::new(helper)
}

/// The helper after entering a password. It always starts from [`INSTALLED_HELPER`]: a path from
/// elsewhere would let anybody who can choose it run their own program as root.
pub fn privileged() -> Result<Command> {
    for path in [PKEXEC, INSTALLED_HELPER] {
        only_root_can_change(Path::new(path)).map_err(Error::NotInstalled)?;
    }
    let mut command = Command::new(PKEXEC);
    command.arg(INSTALLED_HELPER);
    Ok(command)
}

/// The file and all directories above it must belong to root and be writable only by root.
fn only_root_can_change(file: &Path) -> std::result::Result<(), String> {
    for path in file.ancestors() {
        let info = fs::symlink_metadata(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => format!("{} does not exist", path.display()),
            _ => format!("{}: {e}", path.display()),
        })?;
        let expected = if path == file { info.is_file() } else { info.is_dir() };
        if !expected || info.uid() != 0 || info.mode() & 0o022 != 0 {
            return Err(format!("{} can be changed by others than root", path.display()));
        }
    }
    Ok(())
}

/// A helper that starts the game itself, so it is its ancestor and Yama grants it access.
pub fn launching<S: AsRef<OsStr>>(helper: &Path, program: &OsStr, args: impl IntoIterator<Item = S>) -> Command {
    let mut command = Command::new(helper);
    command.arg("--launch").arg(program).args(args);
    command
}

pub struct Client {
    socket: OwnedFd,
    child: Child,
    /// PID of the program started through [`launching`].
    pub launched: Option<i32>,
    /// The worker, which holds ptrace.
    pub worker: i32,
}

impl Client {
    /// Starts the helper and waits for it. With [`privileged`] that lasts until the user enters the password.
    pub fn start(mut command: Command) -> Result<Self> {
        let (ours, theirs) = protocol::socketpair()?;
        // Its own process group: Ctrl+C in a terminal must not end the helper before it cleans up.
        let child = command.stdin(Stdio::from(theirs)).process_group(0).spawn()?;
        drop(command);
        let mut client = Self { socket: ours, child, launched: None, worker: 0 };
        match client.receive(None)?.0 {
            Response::Ready { launched, worker } => {
                client.launched = launched;
                client.worker = worker;
                Ok(client)
            }
            other => Err(unexpected(other)),
        }
    }

    pub fn helper_pid(&self) -> i32 {
        self.child.id() as i32
    }

    /// The helper checks that the process belongs to the caller and passes an fd to its memory.
    pub fn open(&mut self, pid: i32) -> Result<Memory> {
        match self.call(&Request::Open { pid })? {
            (Response::Opened, Some(fd)) => Ok(Memory::from_fd(pid, fd)),
            (other, _) => Err(unexpected(other)),
        }
    }

    /// Executable memory in the target. With `near`, within reach of a rel32 jump, otherwise anywhere.
    pub fn alloc(&mut self, near: Option<u64>, size: u32) -> Result<u64> {
        match self.call(&Request::Alloc { near, size })?.0 {
            Response::Allocated { addr } => Ok(addr),
            other => Err(unexpected(other)),
        }
    }

    /// Frees memory from [`alloc`](Self::alloc). Fails with `Busy` while a thread may still run in it.
    pub fn free(&mut self, addr: u64) -> Result<()> {
        match self.call(&Request::Free { addr })?.0 {
            Response::Freed => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    /// Replaces `expect` with `new`. `moves` says where to move a thread that stands in the middle.
    pub fn patch(&mut self, addr: u64, expect: &[u8], new: &[u8], moves: &[(u64, u64)]) -> Result<u32> {
        self.patch_all(vec![Change { addr, expect: expect.to_vec(), new: new.to_vec(), moves: moves.to_vec() }])
    }

    /// Makes all the changes at once, or none of them. They are also reverted together.
    pub fn patch_all(&mut self, changes: Vec<Change>) -> Result<u32> {
        match self.call(&Request::Patch { changes })?.0 {
            Response::Patched { id } => Ok(id),
            other => Err(unexpected(other)),
        }
    }

    pub fn revert(&mut self, id: u32) -> Result<()> {
        match self.call(&Request::Revert { id })?.0 {
            Response::Reverted => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    /// The changes stay even when the helper ends. Only for code that the program can go on with forever and that
    /// would do harm if it disappeared at a random moment.
    pub fn keep(&mut self, id: u32) -> Result<()> {
        match self.call(&Request::Keep { id })?.0 {
            Response::Kept => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    /// The next message without a request; used to find out that the helper crashed.
    pub fn wait_for_crash(&mut self) -> Error {
        match self.receive(Some(REPLY_TIMEOUT)) {
            Ok((other, _)) => unexpected(other),
            Err(e) => e,
        }
    }

    /// Why the helper has ended, if it has, without waiting. Between requests it says nothing else.
    pub fn crash(&mut self) -> Option<Error> {
        match self.receive(Some(Duration::ZERO)) {
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::TimedOut => None,
            Ok((other, _)) => Some(unexpected(other)),
            Err(e) => Some(e),
        }
    }

    fn call(&mut self, request: &Request) -> Result<(Response, Option<OwnedFd>)> {
        if let Err(e) = protocol::send(&self.socket, request, &[]) {
            if e.kind() == io::ErrorKind::InvalidInput {
                // Nothing was sent, so the helper goes on and so does all that it holds.
                return Err(Error::Failed { kind: FailKind::Invalid, message: "the request is too large".into() });
            }
            // A message about a crash may be waiting in the queue.
            return Err(self.receive(Some(Duration::ZERO)).err().unwrap_or(e.into()));
        }
        self.receive(Some(REPLY_TIMEOUT))
    }

    fn receive(&mut self, timeout: Option<Duration>) -> Result<(Response, Option<OwnedFd>)> {
        let (response, mut fds) = protocol::receive(&self.socket, timeout, 1)?;
        match (response, fds.pop()) {
            (Response::Failed { kind, message }, _) => Err(Error::Failed { kind, message }),
            (Response::WorkerDied { restored, problems }, _) => Err(Error::HelperDied { restored, problems }),
            ok => Ok(ok),
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: only closes the connection on a valid fd; the helper then reverts its changes and ends.
        unsafe { libc::shutdown(self.socket.as_raw_fd(), libc::SHUT_RDWR) };
        let deadline = Instant::now() + Duration::from_secs(10);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn unexpected(response: Response) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, format!("unexpected reply {response:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_of_root_may_run_as_root() {
        assert_eq!(only_root_can_change(Path::new("/usr/bin/env")), Ok(()));
        // A file of root in a directory where anybody may replace it would not be enough either.
        let own = std::env::current_exe().unwrap();
        for path in [own.as_path(), Path::new("/tmp"), Path::new("/usr/lib"), Path::new("/no/such/file")] {
            assert!(only_root_can_change(path).is_err(), "{}", path.display());
        }
    }

    #[test]
    fn polkit_policy_covers_exactly_the_installed_helper() {
        let policy = include_str!("../../../packaging/io.github.eingorz.stopar.policy");
        let path = format!(r#"<annotate key="org.freedesktop.policykit.exec.path">{INSTALLED_HELPER}</annotate>"#);
        assert_eq!(policy.matches("exec.path").count(), 1);
        assert!(policy.contains(&path));
        // A cached or missing password would let any program of the user start the helper.
        assert!(policy.contains("<allow_active>auth_admin</allow_active>"));
        assert!(!policy.contains("auth_admin_keep") && !policy.contains(">yes<"));
    }
}
