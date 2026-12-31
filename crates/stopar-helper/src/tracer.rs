//! Short ptrace interventions: stop all threads, do something, let them go.
//!
//! When the tracer dies, the kernel releases the threads right where they are. So at every moment
//! the target must be in a state in which it can go on:
//! - a syscall in the target runs from the short code `syscall; jmp $`, so an orphaned thread only
//!   waits in a loop until the watchdog restores its registers;
//! - a thread inside the bytes to be patched is moved first, and only then are the bytes replaced.

use crate::journal::{Hijack, Journal, Patch};
use std::{
    collections::BTreeSet,
    fs, io,
    ops::RangeInclusive,
    ptr,
    time::{Duration, Instant},
};
use stopar_helper::protocol::{FailKind, MAX_PATCH};
use stopar_target::{Mapping, Memory};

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

/// State of a process or thread from `/proc`: the state letter and the PID of its tracer.
fn task_status(pid: i32, tid: i32) -> Option<(char, i32)> {
    let status = fs::read_to_string(format!("/proc/{pid}/task/{tid}/status")).ok()?;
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
pub struct Stopped {
    pid: i32,
    tids: BTreeSet<i32>,
}

impl Drop for Stopped {
    fn drop(&mut self) {
        for tid in &self.tids {
            // An error means the thread has ended meanwhile.
            let _ = ptrace(libc::PTRACE_DETACH, *tid, 0, 0);
        }
    }
}

/// Stops all threads. After `Timeout` the calling process must exit: a thread that did not
/// stop cannot be detached in any other way.
pub fn stop(pid: i32) -> Result<Stopped> {
    let started = Instant::now();
    let deadline = started + STOP_TIMEOUT;
    let mut stopped = Stopped { pid, tids: BTreeSet::new() };
    loop {
        let mut complete = true;
        for entry in fs::read_dir(format!("/proc/{pid}/task"))?.flatten() {
            let Some(tid) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else { continue };
            if stopped.tids.contains(&tid) {
                continue;
            }
            if let Err(e) = ptrace(libc::PTRACE_SEIZE, tid, 0, libc::PTRACE_O_TRACESYSGOOD as usize) {
                match (e.raw_os_error(), task_status(pid, tid)) {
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
            }
        }
        if complete {
            break;
        }
    }
    if stopped.tids.is_empty() { fail(FailKind::Gone, "process is gone") } else { Ok(stopped) }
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
        restore_hijack(mem, &saved)?;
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

    /// Replaces the bytes at `addr`. Moves threads inside them according to `moves`.
    pub fn patch(
        &self,
        mem: &Memory,
        journal: &Journal,
        addr: u64,
        expect: &[u8],
        new: &[u8],
        moves: &[(u64, u64)],
    ) -> Result<u32> {
        if mem.read_vec(addr, expect.len())? != expect {
            return fail(FailKind::Conflict, format!("unexpected bytes at {addr:#x}"));
        }
        let mut moved = Vec::new();
        for &tid in &self.tids {
            let regs = get_regs(tid)?;
            if regs.rip <= addr || regs.rip >= addr + expect.len() as u64 {
                continue;
            }
            let destination = moves.iter().find(|(from, _)| *from == regs.rip);
            match destination {
                Some((_, to)) if (regs.orig_rax as i64) < 0 => {
                    moved.push((tid, libc::user_regs_struct { rip: *to, ..regs }));
                }
                _ => return fail(FailKind::Busy, format!("thread {tid} is inside the patched bytes")),
            }
        }
        let mut entry = Patch { addr, len: expect.len(), original: [0; MAX_PATCH], new: [0; MAX_PATCH] };
        entry.original[..expect.len()].copy_from_slice(expect);
        entry.new[..new.len()].copy_from_slice(new);
        let Some(id) = journal.add_patch(entry) else {
            return fail(FailKind::NoSpace, "too many active patches");
        };
        for (tid, regs) in &moved {
            set_regs(*tid, regs)?;
        }
        fault("patch-before-write");
        // In one write. SIGKILL does not interrupt it within a page; at a page border there is
        // a theoretical window before the watchdog restores the bytes.
        if let Err(e) = mem.write(addr, new) {
            // A write restores the original bytes, and if that fails too, the watchdog does it from the record.
            mem.write(addr, expect)?;
            journal.clear_patch(id);
            return Err(e.into());
        }
        fault("patch-after-write");
        Ok(id)
    }
}

/// Restores the bytes, unless somebody else has replaced them meanwhile.
pub fn revert(mem: &Memory, journal: &Journal, id: u32, patch: &Patch) -> Result<()> {
    let current = mem.read_vec(patch.addr, patch.len)?;
    if current == patch.new[..patch.len] {
        mem.write(patch.addr, &patch.original[..patch.len])?;
    } else if current != patch.original[..patch.len] {
        return fail(FailKind::Conflict, format!("bytes at {:#x} were changed by someone else", patch.addr));
    }
    journal.clear_patch(id);
    Ok(())
}

/// Restores a thread after our syscall. Registers come last, and only if the thread really is in
/// our code: the tracer may have died before changing them or after restoring them.
fn restore_hijack(mem: &Memory, saved: &Hijack) -> io::Result<()> {
    let tid = saved.tid;
    let in_stub: RangeInclusive<u64> = saved.stub..=saved.stub + 2;
    match get_regs(tid) {
        Ok(now) => {
            if get_sigmask(tid)? == ALL_BLOCKED {
                set_sigmask(tid, saved.sigmask)?;
            }
            if let Some(config) = saved.dispatch
                && get_dispatch(tid).is_none()
            {
                set_dispatch(tid, config)?;
            }
            if in_stub.contains(&now.rip) {
                set_regs(tid, &saved.regs)?;
            }
        }
        // The thread has ended, only the code remains to be cleaned up.
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {}
        Err(e) => return Err(e),
    }
    mem.write(saved.stub, &saved.stub_original).map_err(|e| io::Error::other(e.to_string()))
}

/// Restores everything in the record. Called on disconnect and in the watchdog after a crash.
pub fn restore_all(mem: &Memory, journal: &Journal) -> Result<(usize, Vec<String>)> {
    let Some(target) = journal.target().filter(|_| journal.is_dirty()) else { return Ok((0, Vec::new())) };
    let stopped = stop(target.pid)?;
    debug_assert_eq!(stopped.pid, target.pid);
    let (mut restored, mut problems) = (0, Vec::new());
    if let Some(saved) = journal.hijack() {
        restore_hijack(mem, &saved)?;
        journal.clear_hijack();
        restored += 1;
    }
    for (id, patch) in journal.patches() {
        match revert(mem, journal, id, &patch) {
            Ok(()) => restored += 1,
            Err(e) => problems.push(e.message),
        }
    }
    Ok((restored, problems))
}

/// Place for the stub: the unused end of a code page in a file mapping. The linker fills it with
/// zeros and nothing jumps there. A new page would need the very syscall we are preparing.
fn find_cave(mem: &Memory, maps: &[Mapping]) -> Option<u64> {
    maps.iter().filter(|m| m.exec && m.read && !m.shared && m.is_file()).find_map(|m| {
        let tail: [u8; 16] = mem.read_array(m.end - 16).ok()?;
        (tail == [0; 16]).then_some(m.end - 8)
    })
}
