//! Identity of the target. A PID is only a number that another process may get, and `exec` turns
//! a process into another program. So the helper holds the process, its `/proc` directory and its
//! memory open for the whole session and checks them again whenever it has stopped the target.

use crate::tracer::{self, Failure, Result, Stopped, fail};
use std::{
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
};
use stopar_helper::protocol::FailKind;
use stopar_target::{Memory, ProcDir, procdir};

/// The user on whose behalf the helper acts.
#[derive(Debug, Clone, Copy)]
pub struct Caller {
    pub uid: u32,
    pub gid: u32,
}

pub struct Process {
    pub pidfd: OwnedFd,
    pub dir: ProcDir,
    pub caller: Caller,
}

impl Process {
    pub fn open(pid: i32, caller: Caller) -> Result<Self> {
        if pid <= 0 {
            return fail(FailKind::Invalid, "invalid PID");
        }
        let pidfd = pidfd_open(pid)?;
        let process = Self { pidfd, dir: ProcDir::open(pid)?, caller };
        // If the process lived until now, nobody else could get its PID before the directory was opened.
        process.check_alive()?;
        Ok(process)
    }

    fn check_alive(&self) -> Result<()> {
        if has_ended(&self.pidfd) { fail(FailKind::Gone, "process is gone") } else { Ok(()) }
    }

    /// The process must run and belong to the caller, with nothing extra: a helper with a password must
    /// not get around the protection of setuid programs, programs with capabilities or those that
    /// disabled dumps (ssh-agent). The rules follow what the kernel asks of a debugger without rights.
    pub fn check(&self) -> Result<()> {
        const REFUSED: &str = "process does not belong to the current user or is protected";
        self.check_alive()?;
        let status = self.dir.file("status")?;
        // Files in /proc/PID belong to root if the process disabled dumps. The directory itself does not show it.
        let owner = status.metadata()?.uid();
        let status = procdir::read_lossy(status)?;
        let field = |name: &str| status.lines().find_map(|l| l.strip_prefix(name)).unwrap_or_default();
        // Real, effective, saved and file system ID.
        let all = |name, id: u32| {
            let ids: Vec<_> = field(name).split_whitespace().map(str::parse).collect();
            ids.len() == 4 && ids.iter().all(|i| *i == Ok(id))
        };
        if !all("Uid:", self.caller.uid) || !all("Gid:", self.caller.gid) || owner != self.caller.uid {
            return fail(FailKind::NotOwned, REFUSED);
        }
        let allowed = match namespace_levels(&self.dir.file("ns/user")?, self.caller.uid)? {
            // Our own namespace, where a capability is a right the caller does not have.
            Some(0) => u64::from_str_radix(field("CapPrm:").trim(), 16) == Ok(0),
            // The caller created the namespace, so all rights inside are the caller's anyway.
            Some(_) => true,
            None => false,
        };
        if allowed { Ok(()) } else { fail(FailKind::NotOwned, REFUSED) }
    }
}

/// How many user namespaces below ours this one is. `None` if somebody other than `owner` created
/// it or one above it, or if it does not lie below ours at all.
fn namespace_levels(namespace: &File, owner: u32) -> io::Result<Option<usize>> {
    const NS_GET_PARENT: libc::Ioctl = 0xb702;
    const NS_GET_OWNER_UID: libc::Ioctl = 0xb704;
    /// The kernel does not allow deeper nesting.
    const MAX_LEVELS: usize = 33;
    let id = |file: &File| file.metadata().map(|m| (m.dev(), m.ino()));
    let ours = id(&File::open("/proc/self/ns/user")?)?;
    let mut current = namespace.try_clone()?;
    for level in 0..MAX_LEVELS {
        if id(&current)? == ours {
            return Ok(Some(level));
        }
        let mut uid = u32::MAX;
        // SAFETY: uid is a valid variable for the result; nobody else owns the returned fd.
        unsafe {
            if libc::ioctl(current.as_raw_fd(), NS_GET_OWNER_UID, &mut uid) < 0 {
                return Err(io::Error::last_os_error());
            }
            if uid != owner {
                return Ok(None);
            }
            let parent = libc::ioctl(current.as_raw_fd(), NS_GET_PARENT);
            if parent < 0 {
                let e = io::Error::last_os_error();
                // The parent lies outside our namespace, so the target does as well.
                return if e.raw_os_error() == Some(libc::EPERM) { Ok(None) } else { Err(e) };
            }
            current = File::from_raw_fd(parent);
        }
    }
    Ok(None)
}

pub struct Target {
    pub process: Process,
    pub mem: Memory,
}

impl Target {
    /// Checks the process, stops it, checks it again and only then opens its memory. While it is
    /// stopped, it cannot turn into another program.
    pub fn open(pid: i32, caller: Caller) -> Result<Self> {
        let process = Process::open(pid, caller)?;
        let stopped = tracer::stop(&process)?;
        tracer::fault("open-stopped");
        let mem = Memory::from_fd(pid, process.dir.memory()?);
        drop(stopped);
        Ok(Self { process, mem })
    }

    /// Stops the target and checks that it is still the same program of the same user.
    pub fn stop(&self) -> Result<Stopped> {
        let stopped = tracer::stop(&self.process)?;
        if !self.mem.is_alive() {
            return fail(FailKind::Gone, "the program was replaced by another one");
        }
        Ok(stopped)
    }

    /// [`stop`](Self::stop) for a change of the target.
    pub fn intervene(&self) -> Result<Stopped> {
        let stopped = self.stop()?;
        tracer::fault("stopped");
        Ok(stopped)
    }

    /// Whether there is anything left to restore: neither the process nor its program has ended.
    pub fn is_alive(&self) -> bool {
        !has_ended(&self.process.pidfd) && self.mem.is_alive()
    }

    pub fn descriptors(&self) -> [i32; 3] {
        [self.process.pidfd.as_raw_fd(), self.process.dir.as_raw_fd(), self.mem.as_raw_fd()]
    }

    /// The target from the descriptors of another helper process.
    pub fn from_descriptors(pid: i32, caller: Caller, [pidfd, dir, mem]: [OwnedFd; 3]) -> Self {
        Self { process: Process { pidfd, dir: dir.into(), caller }, mem: Memory::from_fd(pid, mem) }
    }
}

/// A process with an open pidfd; the fd becomes readable when it ends.
fn has_ended(pidfd: &OwnedFd) -> bool {
    let mut poll = libc::pollfd { fd: pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: poll is one valid structure.
    unsafe { libc::poll(&mut poll, 1, 0) != 0 }
}

pub fn pidfd_open(pid: i32) -> Result<OwnedFd> {
    // SAFETY: nobody else owns the returned fd.
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0);
        if fd < 0 { Err(Failure::from(io::Error::last_os_error())) } else { Ok(OwnedFd::from_raw_fd(fd as i32)) }
    }
}
