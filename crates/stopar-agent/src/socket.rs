//! The socket in `$XDG_RUNTIME_DIR/stopar`. Both sides check that the folder and the other process belong to their user.

use std::{
    env, fs,
    fs::{File, OpenOptions, Permissions},
    io,
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

const FOLDER: &str = "stopar";
const SOCKET: &str = "agent.sock";
const LOCK: &str = "agent.lock";

/// `$XDG_RUNTIME_DIR`. There is no fallback, because other places for temporary files can be shared with others.
pub fn runtime_dir() -> Option<PathBuf> {
    env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|dir| dir.is_absolute())
}

fn own_uid() -> u32 {
    // SAFETY: only returns a number.
    unsafe { libc::geteuid() }
}

fn denied(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, text)
}

/// The process on the other side, as the kernel knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub pid: i32,
    pub uid: u32,
}

impl Peer {
    fn of(stream: &impl AsFd) -> io::Result<Self> {
        let mut found = libc::ucred { pid: 0, uid: u32::MAX, gid: u32::MAX };
        let mut len = size_of::<libc::ucred>() as libc::socklen_t;
        let fd = stream.as_fd().as_raw_fd();
        // SAFETY: the kernel writes at most `len` bytes into `found`, which outlives the call.
        let result =
            unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut found).cast(), &raw mut len) };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { pid: found.pid, uid: found.uid })
    }

    /// Fails for a process of anybody but `uid`.
    fn check(self, uid: u32) -> io::Result<Self> {
        if self.uid == uid { Ok(self) } else { Err(denied("the other process belongs to another user")) }
    }
}

/// An open folder. Paths in it go through the descriptor, so nobody can put another one in its place, and they are
/// always short enough for a socket.
struct Folder(File);

impl Folder {
    fn open(runtime: &Path) -> io::Result<Self> {
        let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW;
        let dir = OpenOptions::new().read(true).custom_flags(flags).open(runtime.join(FOLDER))?;
        let found = dir.metadata()?;
        if found.uid() != own_uid() {
            return Err(denied("the folder of the socket belongs to another user"));
        }
        if found.mode() & 0o077 != 0 {
            return Err(denied("others can open the folder of the socket"));
        }
        Ok(Self(dir))
    }

    fn create(runtime: &Path) -> io::Result<Self> {
        match fs::DirBuilder::new().mode(0o700).create(runtime.join(FOLDER)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        Self::open(runtime)
    }

    fn path(&self, name: &str) -> PathBuf {
        format!("/proc/self/fd/{}/{name}", self.0.as_raw_fd()).into()
    }
}

/// Connects to the window. `NotFound` and `ConnectionRefused` mean that nobody listens.
pub fn connect(runtime: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(Folder::open(runtime)?.path(SOCKET))?;
    Peer::of(&stream)?.check(own_uid())?;
    Ok(stream)
}

/// The side of the window. Dropping it removes the socket; after a crash, the next one replaces it.
pub struct Listener {
    listener: UnixListener,
    folder: Folder,
    /// Held as long as this window listens, so that two windows do not take the socket from each other.
    _lock: File,
    closed: AtomicBool,
    uid: u32,
}

impl Listener {
    /// `AddrInUse` means that another window listens.
    pub fn bind(runtime: &Path) -> io::Result<Self> {
        Self::bind_for(runtime, own_uid())
    }

    /// Accepts processes of another user than this one. Only a test has a use for it.
    fn bind_for(runtime: &Path, uid: u32) -> io::Result<Self> {
        let folder = Folder::create(runtime)?;
        let flags = libc::O_NOFOLLOW;
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false).mode(0o600).custom_flags(flags);
        let lock = options.open(folder.path(LOCK))?;
        lock.try_lock().map_err(|_| io::Error::from(io::ErrorKind::AddrInUse))?;
        let path = folder.path(SOCKET);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        // The folder keeps others out until the rights of the socket itself are set.
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        Ok(Self { listener, folder, _lock: lock, closed: AtomicBool::new(false), uid })
    }

    /// Waits for the next process of the same user; others are turned away. `None` after [`close`](Self::close).
    pub fn accept(&self) -> Option<(UnixStream, Peer)> {
        loop {
            let accepted = self.listener.accept();
            if self.closed.load(Relaxed) {
                return None;
            }
            match accepted {
                Ok((stream, _)) => {
                    if let Ok(peer) = Peer::of(&stream).and_then(|peer| peer.check(self.uid)) {
                        return Some((stream, peer));
                    }
                }
                // For example too many open files. It must not take the whole processor.
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        }
    }

    /// Nobody can connect from now on, and `accept` returns.
    pub fn close(&self) {
        if self.closed.swap(true, Relaxed) {
            return;
        }
        let _ = fs::remove_file(self.folder.path(SOCKET));
        // SAFETY: the descriptor is open as long as `self` lives.
        unsafe { libc::shutdown(self.listener.as_raw_fd(), libc::SHUT_RDWR) };
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::fs::symlink,
        sync::Arc,
        thread,
    };
    use stopar_testprogs::run;

    fn dir(name: &str) -> PathBuf {
        let dir = run::dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_the_same_user_gets_through() {
        let dir = dir("socket");
        assert_eq!(connect(&dir).unwrap_err().kind(), io::ErrorKind::NotFound);
        let listener = Arc::new(Listener::bind(&dir).unwrap());
        let mode = |name: &str| fs::symlink_metadata(dir.join(name)).unwrap().mode() & 0o777;
        assert_eq!((mode("stopar"), mode("stopar/agent.sock")), (0o700, 0o600));
        // Another window must not take it over.
        assert_eq!(Listener::bind(&dir).err().unwrap().kind(), io::ErrorKind::AddrInUse);

        let mut stream = connect(&dir).unwrap();
        let (mut other, peer) = listener.accept().unwrap();
        assert_eq!(peer, Peer { pid: std::process::id() as i32, uid: own_uid() });
        stream.write_all(b"x").unwrap();
        other.read_exact(&mut [0]).unwrap();

        let waiting = listener.clone();
        let waiting = thread::spawn(move || waiting.accept().is_none());
        thread::sleep(std::time::Duration::from_millis(50));
        listener.close();
        assert!(waiting.join().unwrap(), "closing wakes the one who waits");
        assert!(!dir.join("stopar/agent.sock").exists());
        drop(listener);

        // A socket left by a crash.
        drop(UnixListener::bind(Folder::open(&dir).unwrap().path(SOCKET)).unwrap());
        assert_eq!(connect(&dir).unwrap_err().kind(), io::ErrorKind::ConnectionRefused);
        drop(Listener::bind(&dir).unwrap());

        // For a listener of somebody else we are the stranger: the kernel tells who connects.
        let foreign = Arc::new(Listener::bind_for(&dir, own_uid() + 1).unwrap());
        let mut stream = connect(&dir).unwrap();
        let accepting = foreign.clone();
        let accepting = thread::spawn(move || accepting.accept().is_none());
        assert_eq!(stream.read(&mut [0]).unwrap(), 0, "a foreign process is turned away");
        foreign.close();
        assert!(accepting.join().unwrap());
    }

    #[test]
    fn a_folder_open_to_others_is_refused() {
        let dir = dir("open-folder");
        fs::create_dir(dir.join(FOLDER)).unwrap();
        fs::set_permissions(dir.join(FOLDER), Permissions::from_mode(0o755)).unwrap();
        assert_eq!(Listener::bind(&dir).err().unwrap().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(connect(&dir).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        fs::remove_dir(dir.join(FOLDER)).unwrap();
        fs::create_dir_all(dir.join("elsewhere")).unwrap();
        symlink(dir.join("elsewhere"), dir.join(FOLDER)).unwrap();
        assert!(Listener::bind(&dir).is_err(), "a symlink is not followed");
    }
}
