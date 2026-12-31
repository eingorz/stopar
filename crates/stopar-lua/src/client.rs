//! Stopar's end of the process with Lua: starting it, talking to it, and ending it whatever it does.

use crate::protocol::{EXIT_PROTOCOL, EXIT_STUCK, FromLua, ToLua, receive, send};
use std::{
    fmt,
    io::{self, Read},
    os::{
        fd::{AsRawFd, OwnedFd, RawFd},
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Turning the sandbox on takes milliseconds.
const START: Duration = Duration::from_secs(10);
/// For a whole message once it has begun.
const MESSAGE: Duration = Duration::from_secs(5);
/// The process reads whenever it does not compute, and that is limited.
const SEND: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum Error {
    /// The system does not allow the sandbox, so nothing runs.
    NoSandbox(String),
    Io(io::Error),
    /// The process has ended; why, as far as it is known.
    Ended(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoSandbox(why) => {
                write!(f, "Lua does not run, because this system does not allow to separate it: {why}")
            }
            Error::Io(e) => write!(f, "the process for Lua cannot be started: {e}"),
            Error::Ended(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

/// Ends the process from any thread, also while it computes or while somebody waits for it.
#[derive(Clone)]
pub struct Killer(Arc<Mutex<Child>>);

impl Killer {
    pub fn kill(&self) -> Option<ExitStatus> {
        let mut child = self.0.lock().unwrap();
        let _ = child.kill();
        child.wait().ok()
    }

    pub fn pid(&self) -> i32 {
        self.0.lock().unwrap().id() as i32
    }
}

pub struct Process {
    socket: UnixStream,
    /// How long to wait for a message to begin.
    first: Option<Duration>,
    killer: Killer,
}

/// Reads one message that has to be complete in time, however slowly its parts come.
struct Timed<'a> {
    socket: &'a UnixStream,
    /// How long to wait for its beginning; `None` for as long as it takes.
    first: Option<Duration>,
    /// Set by its beginning.
    ends: Option<Instant>,
}

impl Read for Timed<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = match self.ends {
            None => self.first,
            Some(ends) => Some(ends.saturating_duration_since(Instant::now())),
        };
        if left.is_some_and(|left| left.is_zero()) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "a message was not finished in time"));
        }
        self.socket.set_read_timeout(left)?;
        let result = self.socket.read(buffer);
        self.ends.get_or_insert_with(|| Instant::now() + MESSAGE);
        match result {
            Err(e) if [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut].contains(&e.kind()) => {
                Err(io::Error::new(io::ErrorKind::InvalidData, "a message was not finished in time"))
            }
            result => result,
        }
    }
}

impl Process {
    /// Starts the program and waits until its sandbox is on. The thread that calls this has to live as long as the
    /// process, because the kernel ends the process together with it.
    pub fn start(program: &Path) -> Result<Self, Error> {
        let (ours, theirs) = UnixStream::pair()?;
        let mut command = Command::new(program);
        command.arg(std::process::id().to_string()).env_clear().current_dir("/");
        if let Some(zone) = std::env::var_os("TZ") {
            command.env("TZ", zone);
        }
        command.stdin(Stdio::from(OwnedFd::from(theirs))).stdout(Stdio::null()).stderr(Stdio::null());
        let child = command.spawn()?;
        drop(command);
        let mut process = Self { first: Some(START), socket: ours, killer: Killer(Arc::new(Mutex::new(child))) };
        process.socket.set_write_timeout(Some(SEND))?;
        let first = process.receive()?;
        process.first = None;
        match first {
            FromLua::Ready => Ok(process),
            FromLua::Refused { why } => Err(Error::NoSandbox(why)),
            _ => Err(process.ended(io::ErrorKind::InvalidData.into())),
        }
    }

    pub fn killer(&self) -> Killer {
        self.killer.clone()
    }

    /// For waiting until a message comes.
    pub fn fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }

    pub fn send(&mut self, message: &ToLua) -> Result<(), Error> {
        match send(&mut self.socket, message) {
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => Err(Error::Io(e)),
            result => result.map_err(|e| self.ended(e)),
        }
    }

    /// The next message. After any error the process is gone.
    pub fn receive(&mut self) -> Result<FromLua, Error> {
        let mut timed = Timed { socket: &self.socket, first: self.first, ends: None };
        let result = receive(&mut timed);
        result.map_err(|e| self.ended(e))
    }

    fn ended(&mut self, e: io::Error) -> Error {
        if e.kind() == io::ErrorKind::InvalidData {
            self.killer.kill();
            return Error::Ended(format!("Lua was ended, because it does not follow the protocol: {e}"));
        }
        // Its end is not always there as soon as the connection is closed.
        let mut status = None;
        for _ in 0..200 {
            status = self.killer.0.lock().unwrap().try_wait().ok().flatten();
            if status.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let status = status.or_else(|| self.killer.kill());
        Error::Ended(match status.map(|s| (s.code(), s.signal())) {
            Some((Some(EXIT_STUCK), _)) => "the script computed for too long without a pause and was ended".into(),
            Some((Some(EXIT_PROTOCOL), _)) => "Lua has ended because of a bug in Stopar".into(),
            Some((_, Some(libc::SIGSYS))) => {
                "Lua was ended, because it asked the system for something forbidden".into()
            }
            Some((_, Some(libc::SIGKILL))) => "Lua was ended".into(),
            _ => "Lua has ended unexpectedly, perhaps because it needed too much memory".into(),
        })
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.killer.kill();
    }
}
