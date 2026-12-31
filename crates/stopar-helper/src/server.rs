//! The worker: checks requests and carries them out on one target.

use crate::{
    journal::Journal,
    space::Space,
    target::{Caller, Target, pidfd_open},
    tracer::{self, Failure, Result, fail},
};
use std::{
    os::fd::{AsRawFd, OwnedFd},
    ptr,
};
use stopar_helper::protocol::{
    self, Change, FailKind, MAX_ALLOC, MAX_CHANGE, MAX_CHANGES, MAX_PATCH, Request, Response,
};
use stopar_target::maps;

pub struct Server {
    pub socket: OwnedFd,
    /// Where the watchdog gets the descriptors of the target.
    pub watchdog: OwnedFd,
    pub caller: Caller,
    pub journal: Journal,
    pub target: Option<Target>,
    pub space: Space,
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
                let addr = self.space.alloc(target(&self.target)?, &self.journal, near, size)?;
                Ok((Response::Allocated { addr }, None))
            }
            Request::Free { addr } => {
                self.space.free(target(&self.target)?, &self.journal, addr)?;
                Ok((Response::Freed, None))
            }
            Request::Patch { changes } => {
                let size: usize = changes.iter().map(|c| c.new.len()).sum();
                if changes.is_empty() || changes.len() > MAX_CHANGES || size > MAX_PATCH || !changes.iter().all(valid) {
                    return fail(FailKind::Invalid, "invalid patch size");
                }
                let target = target(&self.target)?;
                let stopped = target.intervene()?;
                let maps = maps::read_in(&target.process.dir)?;
                let id = stopped.patch(&target.mem, &maps, &self.journal, &changes)?;
                Ok((Response::Patched { id }, None))
            }
            Request::Revert { id } => {
                tracer::revert(target(&self.target)?, &self.journal, id)?;
                Ok((Response::Reverted, None))
            }
            Request::Keep { id } => {
                let changes = self.journal.of_patch(id);
                if changes.is_empty() {
                    return fail(FailKind::Invalid, "unknown patch");
                }
                changes.iter().for_each(|(i, _)| self.journal.clear(*i));
                Ok((Response::Kept, None))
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
}

fn target(target: &Option<Target>) -> Result<&Target> {
    target.as_ref().map_or_else(|| fail(FailKind::Invalid, "no target"), Ok)
}

fn valid(change: &Change) -> bool {
    let (len, new) = (change.expect.len(), change.new.len());
    len != 0 && len == new && len <= MAX_CHANGE && change.addr.checked_add(len as u64).is_some()
}
