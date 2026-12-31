//! Messages between Stopar and the helper, and between the two processes of the helper: one message
//! is one packet of JSON, fds use `SCM_RIGHTS`.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io, mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    ptr,
    time::Duration,
};

/// Most bytes replaced in one place.
pub const MAX_CHANGE: usize = 1024;
/// Most places and bytes in one patch.
pub const MAX_CHANGES: usize = 512;
pub const MAX_PATCH: usize = 8 << 10;
pub const MAX_ALLOC: u32 = 1 << 20;
/// A patch with the most bytes in the most places fits in, see the test.
const MAX_MESSAGE: usize = 160 << 10;

/// Bytes to replace in one place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub addr: u64,
    /// What has to be there now.
    pub expect: Vec<u8>,
    pub new: Vec<u8>,
    /// Where to move a thread that stands in the middle.
    pub moves: Vec<(u64, u64)>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Open {
        pid: i32,
    },
    Alloc {
        near: Option<u64>,
        size: u32,
    },
    /// Memory from `Alloc` of this helper.
    Free {
        addr: u64,
    },
    /// All the changes, or none of them.
    Patch {
        changes: Vec<Change>,
    },
    Revert {
        id: u32,
    },
    /// Leaves the changes of a patch in the program for good: they are not reverted any more.
    Keep {
        id: u32,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Response {
    Ready { launched: Option<i32>, worker: i32 },
    Opened,
    Allocated { addr: u64 },
    Freed,
    Patched { id: u32 },
    Reverted,
    Kept,
    Failed { kind: FailKind, message: String },
    WorkerDied { restored: usize, problems: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailKind {
    /// The kernel denied access; the helper with a password can help.
    Permission,
    /// The process does not belong to the calling user.
    NotOwned,
    Gone,
    /// Another debugger holds the process.
    Busy,
    Timeout,
    /// Memory does not contain what the caller expected, or an active patch is in the way.
    Conflict,
    /// There is no free space within reach of a jump.
    NoSpace,
    Invalid,
    Other,
}

/// Most descriptors in one message.
const MAX_FDS: usize = 4;
const FD_SIZE: usize = size_of::<RawFd>();

/// Has room for more than `MAX_FDS`, so that surplus descriptors arrive and can be refused.
#[repr(C, align(8))]
struct Control([u8; 128]);

pub fn send<T: Serialize>(socket: &impl AsRawFd, message: &T, fds: &[RawFd]) -> io::Result<()> {
    let body = serde_json::to_vec(message)?;
    if body.len() > MAX_MESSAGE || fds.len() > MAX_FDS {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut iov = libc::iovec { iov_base: body.as_ptr().cast_mut().cast(), iov_len: body.len() };
    let mut control = Control([0; 128]);
    let size = (fds.len() * FD_SIZE) as u32;
    // SAFETY: all pointers in msghdr lead to variables that outlive the call, and control is large
    // enough and aligned for one SCM_RIGHTS message with MAX_FDS descriptors.
    let sent = unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        if !fds.is_empty() {
            msg.msg_control = control.0.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_SPACE(size) as usize;
            let header = libc::CMSG_FIRSTHDR(&msg);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size) as usize;
            ptr::copy_nonoverlapping(fds.as_ptr().cast(), libc::CMSG_DATA(header), size as usize);
        }
        libc::sendmsg(socket.as_raw_fd(), &msg, libc::MSG_NOSIGNAL)
    };
    if sent < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Reports a closed connection as `UnexpectedEof` and a timeout as `TimedOut`. A message with more than
/// `max_fds` descriptors is refused and all of them are closed.
pub fn receive<T: DeserializeOwned>(
    socket: &impl AsRawFd,
    timeout: Option<Duration>,
    max_fds: usize,
) -> io::Result<(T, Vec<OwnedFd>)> {
    let mut poll = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let millis = timeout.map_or(-1, |t| t.as_millis() as i32);
    loop {
        // SAFETY: poll is one valid structure.
        match unsafe { libc::poll(&mut poll, 1, millis) } {
            0 => return Err(io::ErrorKind::TimedOut.into()),
            n if n > 0 => break,
            _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
            _ => return Err(io::Error::last_os_error()),
        }
    }
    let mut body = vec![0; MAX_MESSAGE];
    let mut iov = libc::iovec { iov_base: body.as_mut_ptr().cast(), iov_len: body.len() };
    let mut control = Control([0; 128]);
    let mut fds = Vec::new();
    // SAFETY: see `send`; the kernel fills in only whole messages, and nobody else owns the received fds.
    let (got, flags) = unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = control.0.len();
        let mut got = libc::recvmsg(socket.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
        if got < 0 && io::Error::last_os_error().kind() == io::ErrorKind::ConnectionReset {
            // The other end closed with a message of ours unread. The kernel says so once, ahead of messages that
            // came before that, such as the one about a crash.
            got = libc::recvmsg(socket.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
        }
        if got < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut header = libc::CMSG_FIRSTHDR(&msg);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*header).cmsg_len - libc::CMSG_LEN(0) as usize) / FD_SIZE;
                let data = libc::CMSG_DATA(header).cast::<RawFd>();
                fds.extend((0..count).map(|i| OwnedFd::from_raw_fd(ptr::read_unaligned(data.add(i)))));
            }
            header = libc::CMSG_NXTHDR(&msg, header);
        }
        (got as usize, msg.msg_flags)
    };
    if got == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0 || fds.len() > max_fds {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((serde_json::from_slice(&body[..got])?, fds))
}

pub fn socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: fds has room for two descriptors; after success only we own them.
    unsafe {
        if libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn surplus_descriptors_are_refused_and_closed() {
        for (sent, allowed) in [(1, 0), (2, 1), (4, 3)] {
            let (ours, theirs) = socketpair().unwrap();
            let (mut reader, writer) = io::pipe().unwrap();
            send(&ours, &7, &vec![writer.as_raw_fd(); sent]).unwrap();
            drop(writer);
            let refused = receive::<i32>(&theirs, None, allowed).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
            // The pipe ends only once every copy of its writing end is closed.
            let mut poll = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: poll is one valid structure.
            assert_eq!(unsafe { libc::poll(&mut poll, 1, 2000) }, 1, "a descriptor stayed open");
            assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        }
    }

    #[test]
    fn the_largest_patch_fits_into_a_message() {
        let bytes = vec![255; MAX_PATCH / MAX_CHANGES];
        let change = Change { addr: u64::MAX, expect: bytes.clone(), new: bytes, moves: Vec::new() };
        let (ours, theirs) = socketpair().unwrap();
        send(&ours, &Request::Patch { changes: vec![change; MAX_CHANGES] }, &[]).unwrap();
        let (request, _) = receive::<Request>(&theirs, None, 0).unwrap();
        assert!(matches!(request, Request::Patch { changes } if changes.len() == MAX_CHANGES));
    }

    #[test]
    fn the_last_message_arrives_even_if_ours_was_not_read() {
        let (ours, theirs) = socketpair().unwrap();
        send(&ours, &1, &[]).unwrap();
        send(&theirs, &2, &[]).unwrap();
        drop(theirs);
        assert_eq!(receive::<i32>(&ours, None, 0).unwrap().0, 2);
        assert_eq!(receive::<i32>(&ours, None, 0).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn expected_descriptors_arrive() {
        let (ours, theirs) = socketpair().unwrap();
        send(&ours, &7, &[0, 1, 2]).unwrap();
        let (value, fds) = receive::<i32>(&theirs, None, 3).unwrap();
        assert_eq!((value, fds.len()), (7, 3));
    }
}
