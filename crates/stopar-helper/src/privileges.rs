//! Giving up root. The helper needs a single right, `CAP_SYS_PTRACE`; everything else it does as the
//! user who started it.

use crate::target::Caller;
use std::io;

const CAP_SYS_PTRACE: u32 = 19;
/// `_LINUX_CAPABILITY_VERSION_3`
const CAPABILITY_VERSION: u32 = 0x2008_0522;

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

fn check(result: libc::c_long) -> io::Result<()> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Becomes the caller for good and keeps only `CAP_SYS_PTRACE`. After an error the process must exit.
pub fn drop_root(caller: Caller, groups: &[u32]) -> io::Result<()> {
    // SAFETY: the calls only change the rights of this process, which has a single thread, and all
    // pointers lead to valid variables of the stated length.
    unsafe {
        let mut capability = 0;
        // Succeeds for every capability the kernel knows, then fails with EINVAL.
        while libc::prctl(libc::PR_CAPBSET_DROP, capability, 0, 0, 0) == 0 {
            capability += 1;
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINVAL) || capability <= CAP_SYS_PTRACE as i32 {
            return Err(io::Error::last_os_error());
        }
        check(libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0).into())?;
        check(libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0).into())?;
        check(libc::setgroups(groups.len(), groups.as_ptr()).into())?;
        check(libc::setresgid(caller.gid, caller.gid, caller.gid).into())?;
        check(libc::setresuid(caller.uid, caller.uid, caller.uid).into())?;
        let header = CapHeader { version: CAPABILITY_VERSION, pid: 0 };
        let ptrace = CapData { effective: 1 << CAP_SYS_PTRACE, permitted: 1 << CAP_SYS_PTRACE, inheritable: 0 };
        check(libc::syscall(libc::SYS_capset, &header, &[ptrace, CapData::default()]))?;
        check(libc::prctl(libc::PR_SET_KEEPCAPS, 0, 0, 0, 0).into())?;
        check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).into())?;
        // Other programs of the same user must not read or trace the helper.
        check(libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0).into())
    }
}
