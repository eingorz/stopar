//! Protocol and client of the helper.
//!
//! The helper gets one end of a `SOCK_SEQPACKET` socketpair as stdin. It can do only four things:
//! open the memory of a process of the calling user, allocate in it, replace a few bytes and restore them.
//! It restores everything it replaced when the connection closes.

pub mod protocol;

use protocol::{FailKind, Request, Response};
use std::{
    ffi::OsStr,
    fmt, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use stopar_target::Memory;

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
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

/// The helper under the same user: enough for a process in its own user namespace (Proton).
pub fn direct(helper: &Path) -> Command {
    Command::new(helper)
}

/// The helper with root rights after entering a password.
pub fn privileged(helper: &Path) -> Command {
    let mut command = Command::new("pkexec");
    command.arg(helper);
    command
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
        let mut fds = [0; 2];
        // SAFETY: fds has room for two descriptors; after success only we own them.
        let (ours, theirs) = unsafe {
            if libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) < 0 {
                return Err(io::Error::last_os_error().into());
            }
            (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
        };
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

    /// Replaces `expect` with `new`. `moves` says where to move a thread that stands in the middle.
    pub fn patch(&mut self, addr: u64, expect: &[u8], new: &[u8], moves: &[(u64, u64)]) -> Result<u32> {
        let request = Request::Patch { addr, expect: expect.to_vec(), new: new.to_vec(), moves: moves.to_vec() };
        match self.call(&request)?.0 {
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

    /// The next message without a request; used to find out that the helper crashed.
    pub fn wait_for_crash(&mut self) -> Error {
        match self.receive(Some(REPLY_TIMEOUT)) {
            Ok((other, _)) => unexpected(other),
            Err(e) => e,
        }
    }

    fn call(&mut self, request: &Request) -> Result<(Response, Option<OwnedFd>)> {
        if let Err(e) = protocol::send(&self.socket, request, None) {
            // A message about a crash may be waiting in the queue.
            return Err(self.receive(Some(Duration::ZERO)).err().unwrap_or(e.into()));
        }
        self.receive(Some(REPLY_TIMEOUT))
    }

    fn receive(&mut self, timeout: Option<Duration>) -> Result<(Response, Option<OwnedFd>)> {
        match protocol::receive(&self.socket, timeout)? {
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
