//! What the process with Lua takes away from itself before it reads the first byte from a table.
//!
//! It keeps one descriptor, the connection to Stopar, and system calls for memory, time and that connection. Files
//! and the network are forbidden twice, by Landlock and by the filter of system calls. Whatever else would be asked
//! for ends the process at once. If any part cannot be turned on, nothing runs.

use landlock::{
    ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
    Scope,
};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule,
};
use std::{collections::BTreeMap, io};

/// The only descriptor that stays open.
pub const CONNECTION: i32 = 0;
/// All of the memory of the process. While Lua makes a buffer larger, it can hold more than its own limit says.
const MAX_ADDRESS_SPACE: u64 = 768 << 20;

fn check(result: i32, what: &str) -> Result<(), String> {
    if result == 0 { Ok(()) } else { Err(format!("{what}: {}", io::Error::last_os_error())) }
}

fn limit(resource: libc::__rlimit_resource_t, most: u64) -> Result<(), String> {
    let limit = libc::rlimit { rlim_cur: most, rlim_max: most };
    // SAFETY: a valid pointer to a complete structure.
    check(unsafe { libc::setrlimit(resource, &limit) }, "a limit cannot be set")
}

/// Closes everything but the connection, lowers the priority and sets limits. The process ends with Stopar.
fn give_up(parent: i32) -> Result<(), String> {
    // SAFETY: plain system calls with valid arguments; nothing in this process uses other descriptors.
    unsafe {
        check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL), "the end of Stopar cannot be watched")?;
        if libc::getppid() != parent {
            return Err("Stopar has ended".into());
        }
        check(libc::close_range(1, u32::MAX, 0), "descriptors cannot be closed")?;
        check(libc::prctl(libc::PR_SET_DUMPABLE, 0), "dumps cannot be turned off")?;
        check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), "new rights cannot be given up")?;
        // The game and the window come first. Without it, the script is only less polite.
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
    limit(libc::RLIMIT_AS, MAX_ADDRESS_SPACE)?;
    limit(libc::RLIMIT_CORE, 0)?;
    limit(libc::RLIMIT_FSIZE, 0)
}

/// No file, no TCP port and no signal to other processes.
fn landlock() -> Result<(), String> {
    let missing = |e: &dyn std::fmt::Display| {
        format!(
            "Landlock is not available ({e}). It needs Linux 5.13 or newer with Landlock among its security modules"
        )
    };
    let ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V1))
        .map_err(|e| missing(&e))?
        // Newer kernels can forbid more. The filter of system calls forbids all of that as well.
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(ABI::V5))
        .and_then(|r| r.handle_access(AccessNet::from_all(ABI::V4)))
        .and_then(|r| r.scope(Scope::from_all(ABI::V6)))
        .map_err(|e| missing(&e))?;
    let status = ruleset.create().and_then(|r| r.no_new_privs(true).restrict_self()).map_err(|e| missing(&e))?;
    if status.ruleset == RulesetStatus::NotEnforced || !status.no_new_privs {
        return Err(missing(&"the kernel does not enforce it"));
    }
    Ok(())
}

fn install(rules: BTreeMap<i64, Vec<SeccompRule>>, other: SeccompAction, listed: SeccompAction) -> Result<(), String> {
    let failed = |e: &dyn std::fmt::Display| format!("the filter of system calls cannot be turned on: {e}");
    let filter = SeccompFilter::new(rules, other, listed, std::env::consts::ARCH.try_into().map_err(|e| failed(&e))?);
    let program: BpfProgram = filter.and_then(TryInto::try_into).map_err(|e| failed(&e))?;
    seccompiler::apply_filter_all_threads(&program).map_err(|e| failed(&e))
}

fn seccomp() -> Result<(), String> {
    let refused = |e: seccompiler::BackendError| format!("the filter of system calls cannot be made: {e}");
    let argument = |index, op, value| SeccompCondition::new(index, SeccompCmpArgLen::Dword, op, value);
    let rule = |conditions| SeccompRule::new(conditions).map_err(refused);
    let connection = || argument(0, SeccompCmpOp::Eq, CONNECTION as u64).map_err(refused);
    let not_runnable = || argument(2, SeccompCmpOp::MaskedEq(libc::PROT_EXEC as u64), 0).map_err(refused);
    let anonymous = libc::MAP_ANONYMOUS as u64;

    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    for call in [libc::SYS_read, libc::SYS_write, libc::SYS_recvfrom, libc::SYS_sendto] {
        rules.insert(call, vec![rule(vec![connection()?])?]);
    }
    let own_memory = vec![not_runnable()?, argument(3, SeccompCmpOp::MaskedEq(anonymous), anonymous).map_err(refused)?];
    rules.insert(libc::SYS_mmap, vec![rule(own_memory)?]);
    rules.insert(libc::SYS_mprotect, vec![rule(vec![not_runnable()?])?]);
    for call in [
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_brk,
        libc::SYS_futex,
        libc::SYS_poll,
        libc::SYS_ppoll,
        libc::SYS_nanosleep,
        libc::SYS_clock_nanosleep,
        libc::SYS_clock_gettime,
        libc::SYS_gettimeofday,
        libc::SYS_time,
        libc::SYS_getrandom,
        libc::SYS_sched_yield,
        libc::SYS_restart_syscall,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigprocmask,
        libc::SYS_sigaltstack,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ] {
        rules.insert(call, Vec::new());
    }
    // The C library may look for a file on its own, for example when it returns memory. It gets an error.
    let harmless = [libc::SYS_open, libc::SYS_openat, libc::SYS_newfstatat, libc::SYS_stat, libc::SYS_access];
    for call in harmless {
        rules.insert(call, Vec::new());
    }
    let files = harmless.into_iter().map(|call| (call, Vec::new())).collect();
    // Of two filters, the stricter answer counts. The first one still has to allow the second.
    install(files, SeccompAction::Allow, SeccompAction::Errno(libc::EACCES as u32))?;
    install(rules, SeccompAction::KillProcess, SeccompAction::Allow)
}

/// Tries what must not work any more. An error in the rules must not go unnoticed.
fn verify() -> Result<(), String> {
    // SAFETY: plain system calls with valid arguments.
    let opened = unsafe { libc::open(c"/".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
    if opened != -1 {
        return Err("files can still be opened".into());
    }
    Ok(())
}

/// First part, while the process still has one thread. `parent` is the process of Stopar.
pub fn prepare(parent: i32) -> Result<(), String> {
    // Reads the time zone, so that `os.date` needs no file later.
    let now: libc::time_t = 0;
    // SAFETY: valid pointers, and there is no other thread.
    unsafe {
        let mut out = std::mem::zeroed();
        libc::localtime_r(&now, &mut out);
        libc::localtime(&now);
    }
    give_up(parent)?;
    landlock()
}

/// Second part, once all threads run. After it, only the listed system calls are left.
pub fn close() -> Result<(), String> {
    // Landlock needed one more.
    limit(libc::RLIMIT_NOFILE, 1)?;
    seccomp()?;
    verify()
}
