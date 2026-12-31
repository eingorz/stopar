//! The worker: checks requests and carries them out on one target.

use crate::{
    journal::{Journal, Target},
    tracer::{self, Failure, Place, Result, fail, fault},
};
use std::{
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    ptr,
};
use stopar_helper::protocol::{self, FailKind, MAX_ALLOC, MAX_PATCH, Request, Response};
use stopar_target::{Bits, Memory, maps, modules};

const PAGE: u64 = 0x1000;

pub struct Server {
    pub socket: OwnedFd,
    pub caller: u32,
    pub journal: Journal,
    pub target: Option<(Target, Memory)>,
}

impl Server {
    /// Runs until the connection closes or the watchdog disappears. Then it reverts all changes.
    pub fn run(&mut self, watchdog: i32) -> i32 {
        let Ok(watchdog) = pidfd_open(watchdog) else { return 1 };
        loop {
            let mut fds = [self.socket.as_raw_fd(), watchdog.as_raw_fd()].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            // SAFETY: fds is a valid array; waitpid only collects ended children, no thread is stopped
            // through ptrace now.
            unsafe {
                libc::poll(fds.as_mut_ptr(), 2, 500);
                while libc::waitpid(-1, ptr::null_mut(), libc::WNOHANG) > 0 {}
            }
            if fds[1].revents != 0 {
                break;
            }
            if fds[0].revents == 0 {
                continue;
            }
            let Ok((request, _)) = protocol::receive(&self.socket, None) else { break };
            let (response, fd) = match self.handle(request) {
                Ok((response, fd)) => (response, fd),
                Err(Failure { kind, message }) => (Response::Failed { kind, message }, None),
            };
            let fatal = matches!(response, Response::Failed { kind: FailKind::Timeout, .. });
            let sent = protocol::send(&self.socket, &response, fd);
            if fatal {
                // Only our end releases a thread that did not stop. The watchdog restores the rest.
                return 1;
            }
            if sent.is_err() {
                break;
            }
        }
        match &self.target {
            Some((_, mem)) => match tracer::restore_all(mem, &self.journal) {
                Ok((_, problems)) if problems.is_empty() => 0,
                _ => 1,
            },
            None => 0,
        }
    }

    fn handle(&mut self, request: Request) -> Result<(Response, Option<i32>)> {
        match request {
            Request::Open { pid } => {
                self.open(pid)?;
                Ok((Response::Opened, self.target.as_ref().map(|(_, mem)| mem.as_raw_fd())))
            }
            Request::Alloc { near, size } => {
                if size == 0 || size > MAX_ALLOC {
                    return fail(FailKind::Invalid, "invalid allocation size");
                }
                let addr = self.alloc(near, u64::from(size).next_multiple_of(PAGE))?;
                Ok((Response::Allocated { addr }, None))
            }
            Request::Patch { addr, expect, new, moves } => {
                let end = addr.checked_add(expect.len() as u64);
                if expect.is_empty() || expect.len() != new.len() || new.len() > MAX_PATCH || end.is_none() {
                    return fail(FailKind::Invalid, "invalid patch size");
                }
                let (stopped, mem) = self.stop()?;
                let id = stopped.patch(mem, &self.journal, addr, &expect, &new, &moves)?;
                Ok((Response::Patched { id }, None))
            }
            Request::Revert { id } => {
                let Some(patch) = self.journal.patch(id) else { return fail(FailKind::Invalid, "unknown patch") };
                let (_stopped, mem) = self.stop()?;
                tracer::revert(mem, &self.journal, id, &patch)?;
                Ok((Response::Reverted, None))
            }
        }
    }

    fn open(&mut self, pid: i32) -> Result<()> {
        if self.target.is_some() {
            return fail(FailKind::Invalid, "helper already has a target");
        }
        // Open first, then check. The fd belongs to the memory the process had when it was opened, so
        // a later exec of a setuid program gains nothing.
        let mem = Memory::open(pid)?;
        check_owner(pid, self.caller)?;
        let target = Target { pid, start_time: start_time(pid)? };
        self.journal.set_target(target);
        self.target = Some((target, mem));
        Ok(())
    }

    /// Stops the target and checks again that it is still the same process of the same user.
    fn stop(&self) -> Result<(tracer::Stopped, &Memory)> {
        let Some((target, mem)) = &self.target else { return fail(FailKind::Invalid, "no target") };
        let stopped = tracer::stop(target.pid)?;
        if start_time(target.pid)? != target.start_time {
            return fail(FailKind::Gone, "process is gone");
        }
        check_owner(target.pid, self.caller)?;
        fault("stopped");
        Ok((stopped, mem))
    }

    fn alloc(&self, near: Option<u64>, size: u64) -> Result<u64> {
        const LIMIT32: u64 = 0xffff_0000;
        const LIMIT64: u64 = 0x7fff_ffff_0000;
        const MIDDLE32: u64 = 0x4000_0000;
        let (stopped, mem) = self.stop()?;
        let maps = maps::read(mem.pid())?;
        let place = match (modules::target_bits(mem, &maps)?, near) {
            (Bits::B64, None) => Some(Place::Anywhere),
            (Bits::B64, Some(near)) => maps::free_near(&maps, near, size, LIMIT64).map(Place::Free),
            (Bits::B32, near) => maps::free_near(&maps, near.unwrap_or(MIDDLE32), size, LIMIT32)
                .map(Place::Free)
                .or_else(|| modules::wine_slack(mem, &maps, size).map(Place::Reserved)),
        };
        match place {
            Some(place) => stopped.mmap(mem, &maps, &self.journal, place, size),
            None => fail(FailKind::NoSpace, "no free memory within jump range"),
        }
    }
}

/// The target must belong to the caller and have nothing extra: a root helper must not get around
/// the protection of setuid programs, programs with capabilities or those that disabled dumps (ssh-agent).
fn check_owner(pid: i32, caller: u32) -> Result<()> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    let field = |name: &str| status.lines().find_map(|l| l.strip_prefix(name)).unwrap_or_default();
    let mut uids = field("Uid:").split_whitespace().peekable();
    let same_uid = uids.peek().is_some() && uids.all(|u| u.parse() == Ok(caller));
    // The /proc directory of a process protected this way belongs to root.
    let dumpable = fs::metadata(format!("/proc/{pid}"))?.uid() == caller;
    let own_namespace = fs::read_link(format!("/proc/{pid}/ns/user"))? == fs::read_link("/proc/self/ns/user")?;
    let capable = own_namespace && u64::from_str_radix(field("CapPrm:").trim(), 16) != Ok(0);
    if same_uid && dumpable && !capable {
        Ok(())
    } else {
        fail(FailKind::NotOwned, "process does not belong to the current user or is protected")
    }
}

pub fn start_time(pid: i32) -> io::Result<u64> {
    let stat = fs::read(format!("/proc/{pid}/stat"))?;
    let stat = String::from_utf8_lossy(&stat);
    // The start time is the 20th field after the name in parentheses.
    let value = stat.rfind(')').and_then(|i| stat[i + 1..].split_whitespace().nth(19)?.parse().ok());
    value.ok_or(io::ErrorKind::InvalidData.into())
}

fn pidfd_open(pid: i32) -> io::Result<OwnedFd> {
    // SAFETY: nobody else owns the returned fd.
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0);
        if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(OwnedFd::from_raw_fd(fd as i32)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_check_accepts_only_own_processes() {
        // SAFETY: only reads the identity of the process.
        let uid = unsafe { libc::getuid() };
        assert!(check_owner(std::process::id() as i32, uid).is_ok());
        // Only /proc/1/status is read, the memory of the init process is not opened.
        assert!(check_owner(1, uid).is_err());
        assert!(check_owner(std::process::id() as i32, uid + 1).is_err());
    }
}
