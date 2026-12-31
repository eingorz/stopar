//! The worker: checks requests and carries them out on one target.

use crate::{
    journal::Journal,
    target::{Caller, Target, pidfd_open},
    tracer::{self, Failure, Place, Result, Stopped, fail, fault},
};
use std::{
    os::fd::{AsRawFd, OwnedFd},
    ptr,
};
use stopar_helper::protocol::{self, FailKind, MAX_ALLOC, MAX_PATCH, Request, Response};
use stopar_target::{Bits, maps, modules::CodeSpace};

const PAGE: u64 = 0x1000;

pub struct Server {
    pub socket: OwnedFd,
    /// Where the watchdog gets the descriptors of the target.
    pub watchdog: OwnedFd,
    pub caller: Caller,
    pub journal: Journal,
    pub target: Option<Target>,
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
            let Ok((request, _)) = protocol::receive(&self.socket, None, 0) else { break };
            let (response, fd) = match self.handle(request) {
                Ok((response, fd)) => (response, fd),
                Err(Failure { kind, message }) => (Response::Failed { kind, message }, None),
            };
            // An intervention that is still in the record was not cleaned up.
            let fatal =
                matches!(response, Response::Failed { kind: FailKind::Timeout, .. }) || self.journal.hijack().is_some();
            let sent = protocol::send(&self.socket, &response, fd.as_slice());
            if fatal {
                // Only our end releases a thread that did not stop. The watchdog restores the rest.
                return 1;
            }
            if sent.is_err() {
                break;
            }
        }
        let clean = self.target.as_ref().is_none_or(|t| tracer::restore_all(t, &self.journal).1.is_empty());
        if clean { 0 } else { 1 }
    }

    fn handle(&mut self, request: Request) -> Result<(Response, Option<i32>)> {
        match request {
            Request::Open { pid } => {
                self.open(pid)?;
                Ok((Response::Opened, self.target.as_ref().map(|t| t.mem.as_raw_fd())))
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
                let target = self.target()?;
                let id = intervene(target)?.patch(&target.mem, &self.journal, addr, &expect, &new, &moves)?;
                Ok((Response::Patched { id }, None))
            }
            Request::Revert { id } => {
                tracer::revert(self.target()?, &self.journal, id)?;
                Ok((Response::Reverted, None))
            }
        }
    }

    fn open(&mut self, pid: i32) -> Result<()> {
        if self.target.is_some() {
            return fail(FailKind::Invalid, "helper already has a target");
        }
        let target = Target::open(pid, self.caller)?;
        // Before the first change, so that the watchdog restores exactly this process after a crash.
        protocol::send(&self.watchdog, &pid, &target.descriptors())?;
        self.target = Some(target);
        Ok(())
    }

    fn target(&self) -> Result<&Target> {
        self.target.as_ref().map_or_else(|| fail(FailKind::Invalid, "no target"), Ok)
    }

    fn alloc(&self, near: Option<u64>, size: u64) -> Result<u64> {
        const LIMIT32: u64 = 0xffff_0000;
        const LIMIT64: u64 = 0x7fff_ffff_0000;
        const MIDDLE32: u64 = 0x4000_0000;
        let Target { process, mem } = self.target()?;
        // The search takes long, so it comes before the game is stopped.
        let space = CodeSpace::find(mem, &maps::read_in(&process.dir)?, &process.dir.file("exe")?)?;
        let stopped = intervene(self.target()?)?;
        let maps = maps::read_in(&process.dir)?;
        let place = match (space.bits, near) {
            (Bits::B64, None) => Some(Place::Anywhere),
            (Bits::B64, Some(near)) => maps::free_near(&maps, near, size, LIMIT64).map(Place::Free),
            (Bits::B32, near) => maps::free_near(&maps, near.unwrap_or(MIDDLE32), size, LIMIT32)
                .map(Place::Free)
                .or_else(|| space.wine_slack(&maps, size).map(Place::Reserved)),
        };
        match place {
            Some(place) => stopped.mmap(mem, &maps, &self.journal, place, size),
            None => fail(FailKind::NoSpace, "no free memory within jump range"),
        }
    }
}

fn intervene(target: &Target) -> Result<Stopped> {
    let stopped = target.stop()?;
    fault("stopped");
    Ok(stopped)
}
