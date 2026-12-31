//! Zprávy mezi Stoparem a helperem: jedna zpráva je jeden paket s JSON, fd jde přes `SCM_RIGHTS`.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io, mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    ptr,
    time::Duration,
};

/// Nejdelší přepis: stačí na 14bajtový skok a dorovnání na celou instrukci.
pub const MAX_PATCH: usize = 32;
pub const MAX_ALLOC: u32 = 1 << 20;
const MAX_MESSAGE: usize = 16 << 10;

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Open { pid: i32 },
    Alloc { near: Option<u64>, size: u32 },
    Patch { addr: u64, expect: Vec<u8>, new: Vec<u8>, moves: Vec<(u64, u64)> },
    Revert { id: u32 },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Response {
    Ready { launched: Option<i32>, worker: i32 },
    Opened,
    Allocated { addr: u64 },
    Patched { id: u32 },
    Reverted,
    Failed { kind: FailKind, message: String },
    WorkerDied { restored: usize, problems: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailKind {
    /// Kernel přístup odmítl, pomůže helper s heslem.
    Permission,
    /// Proces nepatří volajícímu uživateli.
    NotOwned,
    Gone,
    /// Proces drží jiný debugger.
    Busy,
    Timeout,
    /// V paměti není, co volající čekal.
    Conflict,
    /// V dosahu skoku není volné místo.
    NoSpace,
    Invalid,
    Other,
}

#[repr(C, align(8))]
struct Control([u8; 64]);

pub fn send<T: Serialize>(socket: &impl AsRawFd, message: &T, fd: Option<RawFd>) -> io::Result<()> {
    let body = serde_json::to_vec(message)?;
    if body.len() > MAX_MESSAGE {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut iov = libc::iovec { iov_base: body.as_ptr().cast_mut().cast(), iov_len: body.len() };
    let mut control = Control([0; 64]);
    // SAFETY: všechny ukazatele v msghdr míří na proměnné, které přežijí volání, a control je
    // dost velký a zarovnaný pro jednu zprávu SCM_RIGHTS.
    let sent = unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        if let Some(fd) = fd {
            msg.msg_control = control.0.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_SPACE(size_of::<RawFd>() as u32) as usize;
            let header = libc::CMSG_FIRSTHDR(&msg);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as usize;
            ptr::write_unaligned(libc::CMSG_DATA(header).cast(), fd);
        }
        libc::sendmsg(socket.as_raw_fd(), &msg, libc::MSG_NOSIGNAL)
    };
    if sent < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Zavřené spojení hlásí jako `UnexpectedEof`, vypršení času jako `TimedOut`.
pub fn receive<T: DeserializeOwned>(
    socket: &impl AsRawFd,
    timeout: Option<Duration>,
) -> io::Result<(T, Option<OwnedFd>)> {
    let mut poll = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let millis = timeout.map_or(-1, |t| t.as_millis() as i32);
    loop {
        // SAFETY: poll je jedna platná struktura.
        match unsafe { libc::poll(&mut poll, 1, millis) } {
            0 => return Err(io::ErrorKind::TimedOut.into()),
            n if n > 0 => break,
            _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
            _ => return Err(io::Error::last_os_error()),
        }
    }
    let mut body = vec![0; MAX_MESSAGE];
    let mut iov = libc::iovec { iov_base: body.as_mut_ptr().cast(), iov_len: body.len() };
    let mut control = Control([0; 64]);
    let mut fd = None;
    // SAFETY: viz `send`; přijatý fd nikdo jiný nevlastní.
    let (got, flags) = unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(size_of::<RawFd>() as u32) as usize;
        let got = libc::recvmsg(socket.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
        if got < 0 {
            return Err(io::Error::last_os_error());
        }
        let header = libc::CMSG_FIRSTHDR(&msg);
        if !header.is_null() && (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
            fd = Some(OwnedFd::from_raw_fd(ptr::read_unaligned(libc::CMSG_DATA(header).cast())));
        }
        (got as usize, msg.msg_flags)
    };
    if got == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if flags & libc::MSG_TRUNC != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((serde_json::from_slice(&body[..got])?, fd))
}
