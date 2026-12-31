//! Short ptrace interventions: stop all threads, do something, let them go.
//!
//! When the tracer dies, the kernel releases the threads right where they are. So at every moment
//! the target must be in a state in which it can go on:
//! - a syscall in the target runs from the short code `syscall; jmp $`, so an orphaned thread only
//!   waits in a loop until the watchdog restores its registers;
//! - a thread inside the bytes to be patched is moved first, and only then are the bytes replaced.

use crate::{
    journal::{Hijack, Journal, Patched},
    stacks::{Leads, Search},
    target::{Process, Target},
};
use std::{
    collections::BTreeSet,
    io,
    ops::Range,
    ptr,
    time::{Duration, Instant},
};
use stopar_helper::protocol::{Change, FailKind};
use stopar_target::{Mapping, Memory, ProcDir, maps};

#[derive(Debug)]
pub struct Failure {
    pub kind: FailKind,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Failure>;

pub fn fail<T>(kind: FailKind, message: impl Into<String>) -> Result<T> {
    Err(Failure { kind, message: message.into() })
}

impl From<stopar_target::Error> for Failure {
    fn from(e: stopar_target::Error) -> Self {
        use stopar_target::Error::*;
        let kind = match e {
            Permission => FailKind::Permission,
            Gone => FailKind::Gone,
            Io(_) => FailKind::Other,
        };
        Failure { kind, message: e.to_string() }
    }
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        stopar_target::Error::from(e).into()
    }
}

const STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// Wine server attaches to threads only for a moment, so a refusal is not taken seriously this long.
const DENIED_GRACE: Duration = Duration::from_millis(200);
/// How long to wait for threads to leave the bytes that are to be restored.
const LEAVE_TIMEOUT: Duration = Duration::from_millis(500);
/// How long the program runs at least between two attempts.
const RETRY: Duration = Duration::from_millis(1);
const SYSCALL_STOP: i32 = libc::SIGTRAP | 0x80;
const PTRACE_SETSIGMASK: libc::c_uint = 0x420b;
const PTRACE_GETSIGMASK: libc::c_uint = 0x420a;
const PTRACE_SET_DISPATCH: libc::c_uint = 0x4210;
const PTRACE_GET_DISPATCH: libc::c_uint = 0x4211;
/// `syscall; jmp $`
const STUB: [u8; 4] = [0x0f, 0x05, 0xeb, 0xfe];
const CODE64: u64 = 0x33;
/// The mask after blocking everything: SIGKILL and SIGSTOP cannot be blocked.
const ALL_BLOCKED: u64 = !(1 << (libc::SIGKILL - 1) | 1 << (libc::SIGSTOP - 1));

/// In a debug build, tests can kill the helper at exactly this point.
pub fn fault(_stage: &str) {
    #[cfg(debug_assertions)]
    if std::env::var("STOPAR_FAULT").is_ok_and(|s| s == _stage) {
        // SAFETY: we send the signal to ourselves.
        unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

fn ptrace(request: libc::c_uint, tid: i32, addr: usize, data: usize) -> io::Result<()> {
    // SAFETY: the caller passes addresses of valid variables, or numbers as the request documents.
    if unsafe { libc::ptrace(request, tid, addr, data) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn get_regs(tid: i32) -> io::Result<libc::user_regs_struct> {
    // SAFETY: the structure holds only numbers, zeros are a valid value.
    let mut regs = unsafe { std::mem::zeroed() };
    ptrace(libc::PTRACE_GETREGS, tid, 0, &raw mut regs as usize)?;
    Ok(regs)
}

fn set_regs(tid: i32, regs: &libc::user_regs_struct) -> io::Result<()> {
    ptrace(libc::PTRACE_SETREGS, tid, 0, ptr::from_ref(regs) as usize)
}

fn get_sigmask(tid: i32) -> io::Result<u64> {
    let mut mask = 0u64;
    ptrace(PTRACE_GETSIGMASK, tid, 8, &raw mut mask as usize)?;
    Ok(mask)
}

fn set_sigmask(tid: i32, mask: u64) -> io::Result<()> {
    ptrace(PTRACE_SETSIGMASK, tid, 8, &raw const mask as usize)
}

/// Enabled syscall user dispatch; Wine uses it to catch syscalls from Windows code.
/// Kernels before 6.4 do not know the request, there it returns `None`.
fn get_dispatch(tid: i32) -> Option<[u64; 4]> {
    let mut config = [0u64; 4];
    ptrace(PTRACE_GET_DISPATCH, tid, 32, &raw mut config as usize).ok()?;
    (config[0] != 0).then_some(config)
}

fn set_dispatch(tid: i32, config: [u64; 4]) -> io::Result<()> {
    ptrace(PTRACE_SET_DISPATCH, tid, 32, &raw const config as usize)
}

/// State of a thread from `/proc`: the state letter and the PID of its tracer. `None` if the process
/// has no such thread.
fn task_status(process: &ProcDir, tid: i32) -> Option<(char, i32)> {
    let status = process.read(&format!("task/{tid}/status")).ok()?;
    let field = |name: &str| status.lines().find_map(|l| l.strip_prefix(name)).map(str::trim);
    Some((field("State:")?.chars().next()?, field("TracerPid:")?.parse().ok()?))
}

/// Waits for the next ptrace stop; `None` means the thread has ended.
fn wait_stop(tid: i32, deadline: Instant) -> Result<Option<i32>> {
    loop {
        let mut status = 0;
        // SAFETY: status is a valid variable.
        match unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) } {
            0 if Instant::now() > deadline => {
                return fail(FailKind::Timeout, format!("thread {tid} did not stop in time"));
            }
            0 => std::thread::sleep(Duration::from_micros(50)),
            n if n > 0 && libc::WIFSTOPPED(status) => return Ok(Some(status)),
            _ => return Ok(None),
        }
    }
}

/// Where to allocate in the target.
#[derive(Clone, Copy)]
pub enum Place {
    Anywhere,
    /// Free space; if somebody takes it meanwhile, the allocation fails.
    Free(u64),
    /// Unused end of a block reserved by Wine, see `modules::wine_slack`.
    Reserved(u64),
}

/// Stopped threads. Dropping it releases them all.
#[derive(Debug)]
pub struct Stopped {
    tids: BTreeSet<i32>,
    since: Instant,
    /// Until when stacks may be searched.
    search_until: Instant,
}

/// The game stands still at most this long because its stacks are searched, however many patches and threads there
/// are. Mostly it takes far less than a millisecond; this is enough for more than a hundred megabytes.
const MOST_SEARCH: Duration = Duration::from_millis(200);

impl Drop for Stopped {
    fn drop(&mut self) {
        for tid in &self.tids {
            // An error means the thread has ended meanwhile.
            let _ = ptrace(libc::PTRACE_DETACH, *tid, 0, 0);
        }
    }
}

/// Checks the process, stops all its threads and checks it again: only now it cannot change under our
/// hands. After `Timeout` the calling process must exit: a thread that did not stop cannot be
/// detached in any other way.
pub fn stop(process: &Process) -> Result<Stopped> {
    process.check()?;
    let stopped = stop_threads(&process.dir)?;
    process.check()?;
    Ok(stopped)
}

fn stop_threads(process: &ProcDir) -> Result<Stopped> {
    let started = Instant::now();
    let deadline = started + STOP_TIMEOUT;
    let mut stopped = Stopped { tids: BTreeSet::new(), since: started, search_until: started };
    loop {
        // `exec` in another thread ends a stopped one, or gives its ID to a running one.
        let known = stopped.tids.len();
        stopped.tids.retain(|tid| get_regs(*tid).is_ok());
        let mut complete = stopped.tids.len() == known;
        for tid in process.threads()? {
            if stopped.tids.contains(&tid) {
                continue;
            }
            if let Err(e) = ptrace(libc::PTRACE_SEIZE, tid, 0, libc::PTRACE_O_TRACESYSGOOD as usize) {
                match (e.raw_os_error(), task_status(process, tid)) {
                    (Some(libc::ESRCH), _) | (_, None | Some(('Z' | 'X', _))) => continue,
                    (Some(libc::EPERM), Some((_, tracer))) => {
                        if started.elapsed() > DENIED_GRACE && tracer == 0 {
                            return fail(FailKind::Permission, "ptrace denied by the kernel");
                        }
                        if Instant::now() > deadline {
                            return fail(FailKind::Busy, format!("process is traced by PID {tracer}"));
                        }
                        complete = false;
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    _ => return Err(e.into()),
                }
            }
            complete = false;
            if interrupt(tid, deadline)? {
                stopped.tids.insert(tid);
                // Another process may have got the ID of a thread that ended since it was listed.
                if task_status(process, tid).is_none() {
                    stopped.tids.remove(&tid);
                    let _ = ptrace(libc::PTRACE_DETACH, tid, 0, 0);
                }
            }
        }
        if complete {
            break;
        }
    }
    if stopped.tids.is_empty() {
        fail(FailKind::Gone, "process is gone")
    } else {
        // When stopping itself took long, because Wine held some thread, there is still a moment for the search.
        stopped.search_until = (started + MOST_SEARCH).max(Instant::now() + MOST_SEARCH / 4);
        Ok(stopped)
    }
}

/// Returns `false` if the thread has ended meanwhile.
fn interrupt(tid: i32, deadline: Instant) -> Result<bool> {
    if ptrace(libc::PTRACE_INTERRUPT, tid, 0, 0).is_err() {
        return Ok(false);
    }
    while let Some(status) = wait_stop(tid, deadline)? {
        if status >> 16 == libc::PTRACE_EVENT_STOP {
            return Ok(true);
        }
        // The target must get a signal that arrived before our stop.
        if ptrace(libc::PTRACE_CONT, tid, 0, libc::WSTOPSIG(status) as usize).is_err() {
            return Ok(false);
        }
    }
    Ok(false)
}

impl Stopped {
    /// Releases the threads and lets them run at least as long as they have stood still, before another attempt.
    pub fn release_for_a_while(self, least: Duration) {
        let stood = self.since.elapsed();
        drop(self);
        std::thread::sleep(stood.max(least));
    }

    /// Performs `mmap` in the target.
    pub fn mmap(&self, mem: &Memory, maps: &[Mapping], journal: &Journal, place: Place, size: u64) -> Result<u64> {
        const SYS_MMAP: u64 = 9;
        const FLAGS: i32 = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
        let (addr, flags) = match place {
            Place::Anywhere => (0, FLAGS),
            Place::Free(addr) => (addr, FLAGS | libc::MAP_FIXED_NOREPLACE),
            Place::Reserved(addr) => (addr, FLAGS | libc::MAP_FIXED),
        };
        let prot = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
        let args = [addr, size, prot as u64, flags as u64, u64::MAX, 0];
        let result = self.syscall(mem, maps, journal, SYS_MMAP, args)? as i64;
        if (-4095..0).contains(&result) {
            return Err(io::Error::from_raw_os_error(-result as i32).into());
        }
        Ok(result as u64)
    }

    fn syscall(&self, mem: &Memory, maps: &[Mapping], journal: &Journal, nr: u64, args: [u64; 6]) -> Result<u64> {
        if journal.hijack().is_some() {
            return fail(FailKind::Other, "the previous intervention was not cleaned up");
        }
        let Some(stub) = find_cave(mem, maps) else {
            return fail(FailKind::NoSpace, "no unused executable bytes for a syscall");
        };
        let Some(&tid) = self.tids.first() else { return fail(FailKind::Gone, "process is gone") };
        let regs = get_regs(tid)?;
        let saved = Hijack {
            tid,
            regs,
            sigmask: get_sigmask(tid)?,
            dispatch: get_dispatch(tid),
            stub,
            stub_original: mem.read_array(stub)?,
        };
        journal.set_hijack(saved);
        let result = self.run_stub(mem, &saved, nr, args);
        if let Err(e) = &result
            && e.kind == FailKind::Timeout
        {
            // The thread is running, its registers cannot be restored now. The watchdog will do it.
            return result;
        }
        // After an error the record stays, and the worker must exit so that the watchdog can try again.
        self.restore_hijack(mem, &saved)?;
        journal.clear_hijack();
        result
    }

    fn run_stub(&self, mem: &Memory, saved: &Hijack, nr: u64, args: [u64; 6]) -> Result<u64> {
        let tid = saved.tid;
        mem.write(saved.stub, &STUB)?;
        if saved.dispatch.is_some() {
            set_dispatch(tid, [0; 4])?;
        }
        set_sigmask(tid, u64::MAX)?;
        let [rdi, rsi, rdx, r10, r8, r9] = args;
        // The thread may have stopped in 32-bit code or inside a syscall. `orig_rax` -1 says there is
        // nothing to restart; the original value returns with the other registers and the kernel repeats the syscall.
        let regs = libc::user_regs_struct {
            rax: nr,
            orig_rax: u64::MAX,
            rip: saved.stub,
            cs: CODE64,
            rdi,
            rsi,
            rdx,
            r10,
            r8,
            r9,
            ..saved.regs
        };
        set_regs(tid, &regs)?;
        fault("hijacked");
        let deadline = Instant::now() + STOP_TIMEOUT;
        let mut syscall_stops = 0;
        while syscall_stops < 2 {
            ptrace(libc::PTRACE_SYSCALL, tid, 0, 0)?;
            match wait_stop(tid, deadline)? {
                Some(status) if libc::WSTOPSIG(status) == SYSCALL_STOP => syscall_stops += 1,
                Some(_) => {}
                None => return fail(FailKind::Gone, "thread exited during a syscall"),
            }
            fault(if syscall_stops == 1 { "syscall-entry" } else { "syscall-exit" });
        }
        Ok(get_regs(tid)?.rax)
    }

    /// Frees memory that `mmap` returned.
    pub fn munmap(&self, mem: &Memory, maps: &[Mapping], journal: &Journal, addr: u64, size: u64) -> Result<()> {
        const SYS_MUNMAP: u64 = 11;
        match self.syscall(mem, maps, journal, SYS_MUNMAP, [addr, size, 0, 0, 0, 0])? as i64 {
            0 => Ok(()),
            e => Err(io::Error::from_raw_os_error(-e as i32).into()),
        }
    }

    /// Makes all changes and returns their number. Moves threads inside them according to `moves`.
    pub fn patch(&self, mem: &Memory, maps: &[Mapping], journal: &Journal, changes: &[Change]) -> Result<u32> {
        let id = journal.patches().last().map_or(1, |last| last.wrapping_add(1));
        let new: Vec<Patched> = changes.iter().map(|c| Patched::new(id, c.addr, &c.expect, &c.new)).collect();
        // Two changes over each other could be reverted only in the right order.
        let mut taken: Vec<_> = journal.changes().iter().map(|(_, c)| c.range()).collect();
        for change in &new {
            let range = change.range();
            if taken.iter().any(|t| t.start < range.end && range.start < t.end) {
                return fail(FailKind::Conflict, format!("bytes at {:#x} belong to an active patch", change.addr));
            }
            taken.push(range);
            if mem.read_vec(change.addr, change.original().len())? != change.original() {
                return fail(FailKind::Conflict, format!("unexpected bytes at {:#x}", change.addr));
            }
        }
        let inside: Vec<_> = new.iter().map(Patched::inside).collect();
        let mut moved = Vec::new();
        let search = Search::new(&inside, self.search_until);
        for &tid in &self.tids {
            let regs = get_regs(tid)?;
            if search.contains(regs.rip) {
                let destination = changes.iter().flat_map(|c| &c.moves).find(|(from, _)| *from == regs.rip);
                match destination {
                    Some((_, to)) if (regs.orig_rax as i64) < 0 => {
                        moved.push((tid, regs, *to));
                    }
                    _ => return fail(FailKind::Busy, format!("thread {tid} is inside the patched bytes")),
                }
            }
            match search.thread(mem, maps, &regs) {
                Leads::Nowhere => {}
                Leads::Inside => {
                    return fail(FailKind::Busy, format!("thread {tid} will return into the patched bytes"));
                }
                Leads::Unknown => {
                    return fail(FailKind::Busy, format!("the stacks of thread {tid} could not be searched"));
                }
            }
        }
        if !journal.add(&new) {
            return fail(FailKind::NoSpace, "too many active patches");
        }
        let move_threads = |back: bool| -> Result<()> {
            for (tid, regs, to) in &moved {
                set_regs(*tid, &libc::user_regs_struct { rip: if back { regs.rip } else { *to }, ..*regs })?;
            }
            Ok(())
        };
        if let Err(e) = move_threads(false) {
            journal.of_patch(id).iter().for_each(|(i, _)| journal.clear(*i));
            // One that has ended needs nothing.
            let _ = move_threads(true);
            return Err(e);
        }
        fault("patch-before-write");
        // Each change in one write. SIGKILL does not interrupt it within a page.
        for (i, change) in new.iter().enumerate() {
            if let Err(e) = mem.write(change.addr, change.new_bytes()) {
                // The other places were not touched. Of these, what cannot be put back stays in the record, so that
                // the end of the helper or the watchdog tries it again.
                let mut clean = true;
                for (slot, change) in journal.of_patch(id) {
                    let touched = new[..=i].iter().any(|c| c.addr == change.addr);
                    if touched {
                        let _ = mem.write(change.addr, change.original());
                    }
                    let is_back = |now: Vec<u8>| now == change.original();
                    if !touched || mem.read_vec(change.addr, change.original().len()).is_ok_and(is_back) {
                        journal.clear(slot);
                    } else {
                        clean = false;
                    }
                }
                if clean {
                    // Threads were moved behind the jump, which is not there.
                    let _ = move_threads(true);
                }
                return Err(e.into());
            }
            fault("patch-halfway");
        }
        fault("patch-after-write");
        Ok(id)
    }

    /// Whether a thread runs in one of the ranges or may return there.
    pub fn uses(&self, mem: &Memory, maps: &[Mapping], ranges: &[Range<u64>]) -> bool {
        let search = Search::new(ranges, self.search_until);
        let mut threads = self.tids.iter().filter_map(|tid| get_regs(*tid).ok());
        threads.any(|regs| search.contains(regs.rip) || search.thread(mem, maps, &regs) != Leads::Nowhere)
    }

    /// Restores all bytes of a patch and returns how many changes it had. While a thread is inside one of them,
    /// nothing is restored. Bytes that somebody else has replaced stay, and so does their record; only data are
    /// expected to be changed by the program itself. A place that fails does not keep the others from being
    /// restored, and one that is no longer in the program has nothing to restore.
    fn revert(&self, mem: &Memory, maps: &[Mapping], journal: &Journal, patch: u32) -> Result<usize> {
        let changes = journal.of_patch(patch);
        // Somebody else's bytes are the least of the problems: what could not be read or written says more, and must
        // not be hidden by them.
        let (mut ours, mut done, mut failure, mut foreign) = (Vec::new(), 0, None, None);
        for (i, change) in &changes {
            let now = match mem.read_vec(change.addr, change.original().len()) {
                Ok(now) => now,
                Err(_) if is_gone(maps, change) => {
                    journal.clear(*i);
                    done += 1;
                    continue;
                }
                Err(e) => {
                    let message = format!("bytes at {:#x} cannot be read: {e}", change.addr);
                    failure = Some(Failure { kind: Failure::from(e).kind, message });
                    continue;
                }
            };
            if now == change.new_bytes() || is_torn(change, &now) {
                ours.push((*i, change));
            } else if now == change.original() || is_data(maps, change) {
                journal.clear(*i);
                done += 1;
            } else {
                let message = format!("bytes at {:#x} were changed by someone else", change.addr);
                foreign = Some(Failure { kind: FailKind::Conflict, message });
            }
        }
        let inside: Vec<_> = ours.iter().map(|(_, c)| c.inside()).collect();
        if self.uses(mem, maps, &inside) {
            return fail(FailKind::Busy, "a thread stays inside the patched bytes");
        }
        for (i, change) in ours {
            match mem.write(change.addr, change.original()) {
                Ok(()) => {
                    journal.clear(i);
                    done += 1;
                }
                Err(e) => {
                    let message = format!("bytes at {:#x} cannot be restored: {e}", change.addr);
                    failure = Some(Failure { kind: Failure::from(e).kind, message });
                }
            }
            fault("revert-halfway");
        }
        failure.or(foreign).map_or(Ok(done), Err)
    }

    /// Registers of all threads.
    pub fn registers(&self) -> Vec<(i32, libc::user_regs_struct)> {
        self.tids.iter().filter_map(|tid| Some((*tid, get_regs(*tid).ok()?))).collect()
    }

    /// Lets a thread continue elsewhere.
    pub fn send_to(&self, tid: i32, regs: &libc::user_regs_struct, rip: u64) -> Result<()> {
        Ok(set_regs(tid, &libc::user_regs_struct { rip, ..*regs })?)
    }

    /// Restores a thread after our syscall. Each part is restored only if it is still as we left it:
    /// the tracer may have died before changing it or after restoring it.
    fn restore_hijack(&self, mem: &Memory, saved: &Hijack) -> Result<()> {
        let tid = saved.tid;
        let current: [u8; STUB.len()] = mem.read_array(saved.stub)?;
        if self.tids.contains(&tid) {
            if get_sigmask(tid)? == ALL_BLOCKED {
                set_sigmask(tid, saved.sigmask)?;
            }
            if let Some(config) = saved.dispatch
                && get_dispatch(tid).is_none()
            {
                set_dispatch(tid, config)?;
            }
            let in_stub = (saved.stub..=saved.stub + 2).contains(&get_regs(tid)?.rip);
            if in_stub && current == STUB {
                set_regs(tid, &saved.regs)?;
            }
        }
        if current == STUB {
            mem.write(saved.stub, &saved.stub_original)?;
        } else if current != saved.stub_original {
            return fail(FailKind::Conflict, format!("bytes at {:#x} were changed by someone else", saved.stub));
        }
        Ok(())
    }
}

/// Reverts one patch. If a thread stands inside, lets the target run for a moment and tries again.
pub fn revert(target: &Target, journal: &Journal, id: u32) -> Result<()> {
    if journal.of_patch(id).is_empty() {
        return fail(FailKind::Invalid, "unknown patch");
    }
    let deadline = Instant::now() + LEAVE_TIMEOUT;
    loop {
        let stopped = target.stop()?;
        let maps = maps::read_in(&target.process.dir)?;
        match stopped.revert(&target.mem, &maps, journal, id) {
            Err(e) if e.kind == FailKind::Busy && Instant::now() < deadline => {}
            result => return result.map(drop),
        }
        stopped.release_for_a_while(RETRY);
    }
}

/// Restores everything in the record. Called on disconnect and in the watchdog after a crash.
/// One failure does not stop the rest; what failed stays in the record.
pub fn restore_all(target: &Target, journal: &Journal) -> (usize, Vec<String>) {
    let mut restored = 0;
    let deadline = Instant::now() + LEAVE_TIMEOUT;
    loop {
        // If the program has ended, there is nothing to restore.
        if !journal.is_dirty() || !target.is_alive() {
            return (restored, Vec::new());
        }
        let stopped = match target.stop() {
            Ok(stopped) => stopped,
            Err(_) if !target.is_alive() => return (restored, Vec::new()),
            Err(e) => return (restored, vec![e.message]),
        };
        let maps = match maps::read_in(&target.process.dir) {
            Ok(maps) if !maps.is_empty() => maps,
            // Without the map, nobody knows what may be restored and where threads will return.
            result => {
                if Instant::now() > deadline {
                    let why = result.err().map_or_else(|| "it is empty".into(), |e| e.to_string());
                    return (restored, vec![format!("the memory map of the program cannot be read: {why}")]);
                }
                stopped.release_for_a_while(RETRY);
                continue;
            }
        };
        let mut failures = Vec::new();
        if let Some(saved) = journal.hijack() {
            match stopped.restore_hijack(&target.mem, &saved) {
                Ok(()) => {
                    journal.clear_hijack();
                    restored += 1;
                }
                Err(e) => failures.push(e),
            }
        }
        for patch in journal.patches() {
            match stopped.revert(&target.mem, &maps, journal, patch) {
                Ok(count) => restored += count,
                Err(e) => failures.push(e),
            }
        }
        if !failures.iter().any(|e| e.kind == FailKind::Busy) || Instant::now() > deadline {
            return (restored, failures.into_iter().map(|e| e.message).collect());
        }
        stopped.release_for_a_while(RETRY);
    }
}

/// A write across the border of two pages that was killed in between.
fn is_torn(change: &Patched, now: &[u8]) -> bool {
    let first = (change.addr.next_multiple_of(0x1000) - change.addr) as usize;
    (first..now.len())
        .step_by(0x1000)
        .any(|at| now[..at] == change.new_bytes()[..at] && now[at..] == change.original()[at..])
}

/// No memory is mapped there any more, for example because the module was unloaded.
fn is_gone(maps: &[Mapping], change: &Patched) -> bool {
    let range = change.range();
    !maps.is_empty() && !maps.iter().any(|m| m.start < range.end && range.start < m.end)
}

/// Memory for values, which the program changes as it runs.
fn is_data(maps: &[Mapping], change: &Patched) -> bool {
    let range = change.range();
    let mut touched = maps.iter().filter(|m| m.start < range.end && range.start < m.end).peekable();
    touched.peek().is_some() && touched.all(|m| m.write && !m.exec)
}

/// Place for the stub: the unused end of a code page in a file mapping. The linker fills it with
/// zeros and nothing jumps there. A new page would need the very syscall we are preparing.
fn find_cave(mem: &Memory, maps: &[Mapping]) -> Option<u64> {
    maps.iter().filter(|m| m.exec && m.read && !m.shared && m.is_file()).find_map(|m| {
        let tail: [u8; 16] = mem.read_array(m.end - 16).ok()?;
        (tail == [0; 16]).then_some(m.end - 8)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::Caller;
    use std::{
        fs,
        process::{Child, Command, Stdio},
    };

    /// Our own test program, a child of the test and so open to it.
    struct Program {
        child: Child,
        target: Target,
        scratch: u64,
    }

    impl Program {
        fn start(name: &str) -> Self {
            let report = stopar_testprogs::run::dir().join(name);
            let program = stopar_testprogs::linux64().expect("the test program is built");
            let child = Command::new(program)
                .arg(format!("--report={}", report.display()))
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let line = loop {
                let line = fs::read_to_string(&report).unwrap_or_default();
                if line.ends_with(" .\n") {
                    break line;
                }
                assert!(Instant::now() < deadline, "the program did not start");
                std::thread::sleep(Duration::from_millis(1));
            };
            fs::remove_file(&report).unwrap();
            let scratch = line.split(' ').find_map(|f| f.strip_prefix("scratch=")).unwrap();
            // SAFETY: only reads the identity of the process.
            let caller = unsafe { Caller { uid: libc::getuid(), gid: libc::getgid() } };
            let target = Target::open(child.id() as i32, caller).unwrap();
            Self { child, target, scratch: u64::from_str_radix(scratch, 16).unwrap() }
        }

        /// A record of a syscall whose code was at `stub`.
        fn hijack(&self, stub: u64) -> Hijack {
            let tid = self.child.id() as i32;
            // SAFETY: the structure holds only numbers, zeros are a valid value.
            let regs = unsafe { std::mem::zeroed() };
            Hijack { tid, regs, sigmask: 0, dispatch: None, stub, stub_original: [1, 2, 3, 4] }
        }
    }

    impl Drop for Program {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn patch(stopped: &Stopped, mem: &Memory, journal: &Journal, addr: u64, expect: &[u8], new: &[u8]) -> Result<u32> {
        let change = Change { addr, expect: expect.to_vec(), new: new.to_vec(), moves: Vec::new() };
        stopped.patch(mem, &[], journal, &[change])
    }

    #[test]
    fn a_failed_thread_does_not_keep_patches_from_being_reverted() {
        let program = Program::start("continue");
        let (mem, at) = (&program.target.mem, program.scratch);
        let journal = Journal::new().unwrap();
        let original: [u8; 8] = mem.read_array(at).unwrap();
        let stopped = program.target.stop().unwrap();
        patch(&stopped, mem, &journal, at, &original, &[7; 8]).unwrap();
        // Nothing is mapped there, so restoring the thread fails.
        journal.set_hijack(program.hijack(0x10));

        let maps = stopar_target::maps::read_in(&program.target.process.dir).unwrap();
        assert!(stopped.mmap(mem, &maps, &journal, Place::Anywhere, 4096).is_err());
        assert_eq!(journal.hijack().unwrap().stub, 0x10, "the record was overwritten");
        drop(stopped);

        let (restored, problems) = restore_all(&program.target, &journal);
        assert_eq!((restored, problems.len()), (1, 1), "{problems:?}");
        assert_eq!(mem.read_array(at).unwrap(), original);
        assert!(journal.hijack().is_some() && journal.patches().is_empty());
    }

    #[test]
    fn code_for_a_syscall_is_replaced_only_where_it_is() {
        let program = Program::start("stub");
        let (mem, at) = (&program.target.mem, program.scratch);
        let journal = Journal::new().unwrap();
        journal.set_hijack(program.hijack(at));
        mem.write(at, &[9; 4]).unwrap();
        assert_eq!(restore_all(&program.target, &journal).1.len(), 1);
        assert_eq!(mem.read_array(at).unwrap(), [9; 4], "bytes of somebody else were overwritten");

        mem.write(at, &STUB).unwrap();
        assert_eq!(restore_all(&program.target, &journal), (1, Vec::new()));
        assert_eq!(mem.read_array(at).unwrap(), [1, 2, 3, 4]);
        assert!(!journal.is_dirty());
        // The thread was elsewhere, so it kept its registers and the program runs on.
        assert!(program.target.stop().is_ok() && program.target.is_alive());
    }

    #[test]
    fn overlapping_patches_are_refused() {
        let program = Program::start("overlap");
        let (mem, at) = (&program.target.mem, program.scratch);
        let journal = Journal::new().unwrap();
        mem.write(at, &[1; 8]).unwrap();
        let stopped = program.target.stop().unwrap();
        patch(&stopped, mem, &journal, at + 2, &[1; 4], &[2; 4]).unwrap();
        for (from, bytes) in [(0, &[1, 1, 2][..]), (2, &[2; 4]), (3, &[2]), (5, &[2, 1])] {
            let refused = patch(&stopped, mem, &journal, at + from, bytes, &vec![3; bytes.len()]).unwrap_err();
            assert_eq!(refused.kind, FailKind::Conflict);
        }
        patch(&stopped, mem, &journal, at, &[1; 2], &[3; 2]).unwrap();
        patch(&stopped, mem, &journal, at + 6, &[1; 2], &[3; 2]).unwrap();
        drop(stopped);
        assert_eq!(restore_all(&program.target, &journal), (3, Vec::new()));
        assert_eq!(mem.read_array(at).unwrap(), [1; 8]);
    }

    #[test]
    fn a_patch_with_one_wrong_change_changes_nothing() {
        let program = Program::start("group");
        let (mem, at) = (&program.target.mem, program.scratch);
        let journal = Journal::new().unwrap();
        mem.write(at, &[1; 8]).unwrap();
        let change = |offset: u64, expect: u8| Change {
            addr: at + offset,
            expect: vec![expect; 2],
            new: vec![9; 2],
            moves: Vec::new(),
        };
        let stopped = program.target.stop().unwrap();
        for (second, third) in [(change(2, 5), change(4, 1)), (change(1, 1), change(4, 1))] {
            let refused = stopped.patch(mem, &[], &journal, &[change(0, 1), second, third]).unwrap_err();
            assert_eq!(refused.kind, FailKind::Conflict);
            assert!(!journal.is_dirty());
            assert_eq!(mem.read_array(at).unwrap(), [1; 8]);
        }
        let id = stopped.patch(mem, &[], &journal, &[change(0, 1), change(4, 1)]).unwrap();
        assert_eq!(mem.read_array(at).unwrap(), [9, 9, 1, 1, 9, 9, 1, 1]);
        // Somebody else has changed one of the places in the meantime. The other one is still restored.
        mem.write(at + 4, &[7]).unwrap();
        assert_eq!(stopped.revert(mem, &[], &journal, id).unwrap_err().kind, FailKind::Conflict);
        assert_eq!(mem.read_array(at).unwrap(), [1, 1, 1, 1, 7, 9, 1, 1]);
        // In memory for values that is nothing unusual.
        let maps = maps::read_in(&program.target.process.dir).unwrap();
        assert_eq!(stopped.revert(mem, &maps, &journal, id).unwrap(), 1);
        assert_eq!(mem.read_array(at).unwrap(), [1, 1, 1, 1, 7, 9, 1, 1]);
        assert!(!journal.is_dirty());
    }

    fn change(addr: u64, expect: u8, new: u8) -> Change {
        Change { addr, expect: vec![expect; 4], new: vec![new; 4], moves: Vec::new() }
    }

    #[test]
    fn one_place_that_is_gone_does_not_keep_the_others_changed() {
        let program = Program::start("gone");
        let (mem, at) = (&program.target.mem, program.scratch);
        let journal = Journal::new().unwrap();
        mem.write(at, &[1; 4]).unwrap();
        // Three pages of its own; the middle one disappears after the patch.
        let stopped = program.target.stop().unwrap();
        let maps = || maps::read_in(&program.target.process.dir).unwrap();
        let block = stopped.mmap(mem, &maps(), &journal, Place::Anywhere, 0x3000).unwrap();
        let (gone, last) = (block + 0x1000, block + 0x2000);
        let changes = [change(block, 0, 9), change(gone, 0, 9), change(at, 1, 9), change(last, 0, 9)];
        let id = stopped.patch(mem, &maps(), &journal, &changes).unwrap();
        stopped.munmap(mem, &maps(), &journal, gone, 0x1000).unwrap();
        assert_eq!(stopped.revert(mem, &maps(), &journal, id).unwrap(), 4);
        for (addr, bytes) in [(block, [0; 4]), (at, [1; 4]), (last, [0; 4])] {
            assert_eq!(mem.read_array(addr).unwrap(), bytes);
        }
        assert!(!journal.is_dirty());

        // It is still in the map, but cannot be read: this is reported, and only this stays in the record.
        let changes = [change(block, 0, 9), change(at, 1, 9)];
        let id = stopped.patch(mem, &maps(), &journal, &changes).unwrap();
        let mut old = maps();
        stopped.munmap(mem, &old, &journal, block, 0x1000).unwrap();
        old.retain(|m| m.contains(block) || m.contains(at));
        assert!(stopped.revert(mem, &old, &journal, id).is_err());
        assert_eq!(mem.read_array(at).unwrap(), [1; 4]);
        assert_eq!(journal.changes().iter().map(|(_, c)| c.addr).collect::<Vec<_>>(), [block]);
        // The next attempt knows that it is gone.
        drop(stopped);
        assert_eq!(restore_all(&program.target, &journal), (1, Vec::new()));
        assert!(!journal.is_dirty() && program.target.is_alive());
    }

    #[test]
    fn a_place_that_cannot_be_read_is_not_hidden_by_foreign_bytes() {
        let program = Program::start("hidden");
        let (mem, at) = (&program.target.mem, program.scratch);
        let journal = Journal::new().unwrap();
        mem.write(at, &[1; 4]).unwrap();
        let stopped = program.target.stop().unwrap();
        let maps = || maps::read_in(&program.target.process.dir).unwrap();
        let block = stopped.mmap(mem, &maps(), &journal, Place::Anywhere, 0x1000).unwrap();
        for changes in [[change(block, 0, 9), change(at, 1, 9)], [change(at, 1, 9), change(block + 0x10, 0, 9)]] {
            let id = stopped.patch(mem, &maps(), &journal, &changes).unwrap();
            mem.write(at, &[7]).unwrap();
            // The old map still has the block, so it counts as memory that cannot be read, and the other as code.
            let mut old = maps();
            old.retain(|m| m.contains(block));
            let there = mem.read_vec(block, 0x1000).unwrap();
            stopped.munmap(mem, &maps(), &journal, block, 0x1000).unwrap();
            assert_ne!(stopped.revert(mem, &old, &journal, id).unwrap_err().kind, FailKind::Conflict);
            for (slot, _) in journal.changes() {
                journal.clear(slot);
            }
            mem.write(at, &[1; 4]).unwrap();
            let again = stopped.mmap(mem, &maps(), &journal, Place::Free(block), 0x1000).unwrap();
            assert_eq!(again, block);
            mem.write(block, &vec![0; there.len()]).unwrap();
        }
    }

    #[test]
    fn all_patches_together_hold_the_program_only_for_a_while() {
        let program = Program::start("deadline");
        let (mem, at) = (&program.target.mem, program.scratch);
        let journal = Journal::new().unwrap();
        mem.write(at, &[1; 8]).unwrap();
        let mut stopped = program.target.stop().unwrap();
        let maps = maps::read_in(&program.target.process.dir).unwrap();
        let first = stopped.patch(mem, &maps, &journal, &[change(at, 1, 9)]).unwrap();
        let second = stopped.patch(mem, &maps, &journal, &[change(at + 4, 1, 9)]).unwrap();
        // It has stood still for so long that nothing more may be searched, whichever patch it is.
        stopped.since = Instant::now().checked_sub(MOST_SEARCH).unwrap();
        stopped.search_until = Instant::now();
        for id in [first, second] {
            assert_eq!(stopped.revert(mem, &maps, &journal, id).unwrap_err().kind, FailKind::Busy);
        }
        // Then it runs for as long, and the next attempt has its whole time again.
        let start = Instant::now();
        stopped.release_for_a_while(RETRY);
        assert!(start.elapsed() >= MOST_SEARCH);
        assert_eq!(restore_all(&program.target, &journal), (2, Vec::new()));
        assert_eq!(mem.read_array(at).unwrap(), [1; 8]);
    }

    #[test]
    fn a_patch_that_cannot_be_written_leaves_nothing_behind() {
        let program = Program::start("unwritten");
        let (mem, at) = (&program.target.mem, program.scratch);
        let journal = Journal::new().unwrap();
        mem.write(at, &[1; 8]).unwrap();
        let stopped = program.target.stop().unwrap();
        let maps = || maps::read_in(&program.target.process.dir).unwrap();
        // Memory that can be read but not written, not even by a debugger: a shared mapping of a read-only file.
        let path = stopped.mmap(mem, &maps(), &journal, Place::Anywhere, 0x1000).unwrap();
        mem.write(path, b"/proc/self/exe\0").unwrap();
        let (open, mmap) = (2, 9);
        let file = stopped.syscall(mem, &maps(), &journal, open, [path, 0, 0, 0, 0, 0]).unwrap();
        let (read, shared) = (libc::PROT_READ as u64, libc::MAP_SHARED as u64);
        let locked = stopped.syscall(mem, &maps(), &journal, mmap, [0, 0x1000, read, shared, file, 0]).unwrap();
        let maps = maps();
        assert!(mem.write(locked, &[1]).is_err(), "the kernel lets it be written");
        let now = mem.read_vec(locked, 4).unwrap();
        let last = Change { addr: locked, expect: now, new: vec![9; 4], moves: Vec::new() };
        // A thread inside the first place, which is to be moved behind the jump.
        let tid = program.child.id() as i32;
        let running = get_regs(tid).unwrap();
        set_regs(tid, &libc::user_regs_struct { rip: at + 1, orig_rax: u64::MAX, ..running }).unwrap();
        let first = Change { moves: vec![(at + 1, at + 0x100)], ..change(at, 1, 9) };
        for _ in 0..2 {
            assert!(stopped.patch(mem, &maps, &journal, &[first.clone(), last.clone()]).is_err());
            assert_eq!(get_regs(tid).unwrap().rip, at + 1, "the thread was left behind a jump that is not there");
            assert_eq!(mem.read_array(at).unwrap(), [1; 8]);
            assert!(!journal.is_dirty(), "the places are taken for good");
        }
        set_regs(tid, &running).unwrap();
        assert!(stopped.patch(mem, &maps, &journal, &[change(at, 1, 9)]).is_ok());
    }

    #[test]
    fn a_write_killed_between_two_pages_is_reverted() {
        let change = Patched::new(1, 0x1ffc, &[1, 1, 1, 1, 1, 1], &[2, 2, 2, 2, 2, 2]);
        assert!(is_torn(&change, &[2, 2, 2, 2, 1, 1]));
        for other in [[1, 1, 1, 1, 2, 2], [2, 2, 2, 1, 1, 1], [2, 2, 2, 2, 1, 3]] {
            assert!(!is_torn(&change, &other));
        }
    }
}
