//! Protokol a klient helperu.
//!
//! Helper dostane jako stdin jeden konec `SOCK_SEQPACKET` socketpairu. Umí jen čtyři věci:
//! otevřít paměť procesu volajícího uživatele, alokovat v něm, přepsat pár bajtů a vrátit je.
//! Všechno, co přepsal, vrátí, když se spojení zavře.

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

/// Helper sám omezuje zásah na jednotky sekund, tohle je pojistka navíc.
const REPLY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum Error {
    Failed {
        kind: FailKind,
        message: String,
    },
    /// Pracovní proces helperu spadl. Hlídací proces po něm uklidil, nebo hlásí, co se nepovedlo.
    HelperDied {
        restored: usize,
        problems: Vec<String>,
    },
    /// Helper se nespustil, uživatel zavřel dotaz na heslo, nebo spadl i hlídací proces.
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

/// Helper pod stejným uživatelem: stačí pro proces ve vlastním user namespace (Proton).
pub fn direct(helper: &Path) -> Command {
    Command::new(helper)
}

/// Helper s právy roota po zadání hesla.
pub fn privileged(helper: &Path) -> Command {
    let mut command = Command::new("pkexec");
    command.arg(helper);
    command
}

/// Helper, který hru sám spustí, takže je jejím předkem a Yama mu přístup dovolí.
pub fn launching<S: AsRef<OsStr>>(helper: &Path, program: &OsStr, args: impl IntoIterator<Item = S>) -> Command {
    let mut command = Command::new(helper);
    command.arg("--launch").arg(program).args(args);
    command
}

pub struct Client {
    socket: OwnedFd,
    child: Child,
    /// PID programu spuštěného přes [`launching`].
    pub launched: Option<i32>,
    /// Pracovní proces, který drží ptrace.
    pub worker: i32,
}

impl Client {
    /// Spustí helper a počká na něj. U [`privileged`] trvá, dokud uživatel nezadá heslo.
    pub fn start(mut command: Command) -> Result<Self> {
        let mut fds = [0; 2];
        // SAFETY: fds má místo na dva deskriptory, po úspěchu je vlastníme jen my.
        let (ours, theirs) = unsafe {
            if libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) < 0 {
                return Err(io::Error::last_os_error().into());
            }
            (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
        };
        // Vlastní process group: Ctrl+C v terminálu nesmí shodit helper dřív, než po sobě uklidí.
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

    /// Helper ověří, že proces patří volajícímu, a předá fd na jeho paměť.
    pub fn open(&mut self, pid: i32) -> Result<Memory> {
        match self.call(&Request::Open { pid })? {
            (Response::Opened, Some(fd)) => Ok(Memory::from_fd(pid, fd)),
            (other, _) => Err(unexpected(other)),
        }
    }

    /// Spustitelná paměť v cíli. S `near` v dosahu skoku rel32, jinak kdekoli.
    pub fn alloc(&mut self, near: Option<u64>, size: u32) -> Result<u64> {
        match self.call(&Request::Alloc { near, size })?.0 {
            Response::Allocated { addr } => Ok(addr),
            other => Err(unexpected(other)),
        }
    }

    /// Přepíše `expect` na `new`. `moves` říká, kam přesunout vlákno stojící uprostřed.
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

    /// Další zpráva bez dotazu; používá se ke zjištění, že helper spadl.
    pub fn wait_for_crash(&mut self) -> Error {
        match self.receive(Some(REPLY_TIMEOUT)) {
            Ok((other, _)) => unexpected(other),
            Err(e) => e,
        }
    }

    fn call(&mut self, request: &Request) -> Result<(Response, Option<OwnedFd>)> {
        if let Err(e) = protocol::send(&self.socket, request, None) {
            // Zpráva o pádu může čekat ve frontě.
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
        // SAFETY: jen zavírá spojení na platném fd; helper na to vrátí změny a skončí.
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
