//! Short ptrace interventions: stop all threads, do something, let them go.
//!
//! When the tracer dies, the kernel releases the threads right where they are. So at every moment
//! the target must be in a state in which it can go on:
//! - a syscall in the target runs from the short code `syscall; jmp $`, so an orphaned thread only
//!   waits in a loop until the watchdog restores its registers;
//! - a thread inside the bytes to be patched is moved first, and only then are the bytes replaced.

use crate::{
    journal::{Hijack, Journal, Patch},
    target::{Process, Target},
};
use std::{
    collections::BTreeSet,
    io, ptr,
    time::{Duration, Instant},
};
use stopar_helper::protocol::{FailKind, MAX_PATCH};
use stopar_target::{Mapping, Memory, ProcDir};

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
}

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
    let mut stopped = Stopped { tids: BTreeSet::new() };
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
        // Two patches over each other could be reverted only in the right order.
        let end = addr + expect.len() as u64;
        if journal.patches().iter().any(|(_, p)| p.addr < end && addr < p.addr + p.len as u64) {
            return fail(FailKind::Conflict, format!("bytes at {addr:#x} belong to an active patch"));
        }
        if mem.read_vec(addr, expect.len())? != expect {
            return fail(FailKind::Conflict, format!("unexpected bytes at {addr:#x}"));
        }
        let mut moved = Vec::new();
        for &tid in &self.tids {
            let regs = get_regs(tid)?;
            if regs.rip <= addr || regs.rip >= end {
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

impl Stopped {
    /// A thread in the middle of the patched bytes would go on inside an original instruction.
    fn is_inside(&self, patch: &Patch) -> bool {
        let inside = patch.addr + 1..patch.addr + patch.len as u64;
        self.tids.iter().any(|tid| get_regs(*tid).is_ok_and(|regs| inside.contains(&regs.rip)))
    }

    /// Restores the bytes, unless somebody else has replaced them meanwhile.
    fn revert(&self, mem: &Memory, journal: &Journal, id: u32, patch: &Patch) -> Result<()> {
        let current = mem.read_vec(patch.addr, patch.len)?;
        if current == patch.new[..patch.len] {
            if self.is_inside(patch) {
                return fail(FailKind::Busy, format!("a thread stays inside the patch at {:#x}", patch.addr));
            }
            mem.write(patch.addr, &patch.original[..patch.len])?;
        } else if current != patch.original[..patch.len] {
            return fail(FailKind::Conflict, format!("bytes at {:#x} were changed by someone else", patch.addr));
        }
        journal.clear_patch(id);
        Ok(())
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
    let Some(patch) = journal.patch(id) else { return fail(FailKind::Invalid, "unknown patch") };
    let deadline = Instant::now() + LEAVE_TIMEOUT;
    loop {
        match target.stop()?.revert(&target.mem, journal, id, &patch) {
            Err(e) if e.kind == FailKind::Busy && Instant::now() < deadline => {}
            result => return result,
        }
        std::thread::sleep(Duration::from_millis(1));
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
        for (id, patch) in journal.patches() {
            match stopped.revert(&target.mem, journal, id, &patch) {
                Ok(()) => restored += 1,
                Err(e) => failures.push(e),
            }
        }
        drop(stopped);
        if !failures.iter().any(|e| e.kind == FailKind::Busy) || Instant::now() > deadline {
            return (restored, failures.into_iter().map(|e| e.message).collect());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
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

    #[test]
    fn a_failed_thread_does_not_keep_patches_from_being_reverted() {
        let program = Program::start("continue");
        let (mem, at) = (&program.target.mem, program.scratch);
        let journal = Journal::new().unwrap();
        let original: [u8; 8] = mem.read_array(at).unwrap();
        let stopped = program.target.stop().unwrap();
        stopped.patch(mem, &journal, at, &original, &[7; 8], &[]).unwrap();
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
        stopped.patch(mem, &journal, at + 2, &[1; 4], &[2; 4], &[]).unwrap();
        for (from, bytes) in [(0, &[1, 1, 2][..]), (2, &[2; 4]), (3, &[2]), (5, &[2, 1])] {
            let refused = stopped.patch(mem, &journal, at + from, bytes, &vec![3; bytes.len()], &[]).unwrap_err();
            assert_eq!(refused.kind, FailKind::Conflict);
        }
        stopped.patch(mem, &journal, at, &[1; 2], &[3; 2], &[]).unwrap();
        stopped.patch(mem, &journal, at + 6, &[1; 2], &[3; 2], &[]).unwrap();
        drop(stopped);
        assert_eq!(restore_all(&program.target, &journal), (3, Vec::new()));
        assert_eq!(mem.read_array(at).unwrap(), [1; 8]);
    }
}
