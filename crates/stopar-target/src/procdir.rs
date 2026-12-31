//! An open `/proc/PID` directory. Unlike a path, it never leads to another process that got the same
//! PID later: once the process ends, everything in it fails.

use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::OpenOptionsExt,
    },
};

#[derive(Debug)]
pub struct ProcDir(OwnedFd);

impl AsRawFd for ProcDir {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

impl From<OwnedFd> for ProcDir {
    fn from(fd: OwnedFd) -> Self {
        Self(fd)
    }
}

impl ProcDir {
    pub fn open(pid: i32) -> io::Result<Self> {
        let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW;
        let dir = OpenOptions::new().read(true).custom_flags(flags).open(format!("/proc/{pid}"))?;
        Ok(Self(dir.into()))
    }

    pub fn file(&self, name: &str) -> io::Result<File> {
        self.open_at(name, libc::O_RDONLY)
    }

    /// `/proc/PID/mem` for reading and writing.
    pub fn memory(&self) -> io::Result<OwnedFd> {
        self.open_at("mem", libc::O_RDWR).map(Into::into)
    }

    fn open_at(&self, name: &str, flags: i32) -> io::Result<File> {
        let name = CString::new(name)?;
        // SAFETY: name is a valid C string and nobody else owns the returned fd.
        unsafe {
            let fd = libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC);
            if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(File::from_raw_fd(fd)) }
        }
    }

    /// Names in `/proc` need not be UTF-8.
    pub fn read(&self, name: &str) -> io::Result<String> {
        read_lossy(self.file(name)?)
    }

    pub fn threads(&self) -> io::Result<Vec<i32>> {
        let task = self.open_at("task", libc::O_RDONLY | libc::O_DIRECTORY)?;
        let entries = fs::read_dir(format!("/proc/self/fd/{}", task.as_raw_fd()))?;
        entries
            .map(|e| Ok(e?.file_name().to_str().and_then(|s| s.parse().ok())))
            .filter_map(Result::transpose)
            .collect()
    }
}

pub fn read_lossy(mut file: File) -> io::Result<String> {
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(String::from_utf8_lossy(&data).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_its_own_process() {
        let dir = ProcDir::open(std::process::id() as i32).unwrap();
        assert!(dir.read("status").unwrap().contains(&format!("Pid:\t{}", std::process::id())));
        // SAFETY: only reads an identifier.
        assert!(dir.threads().unwrap().contains(&unsafe { libc::gettid() }));
    }

    #[test]
    fn fails_once_the_process_has_ended() {
        // This test program again, with nothing to run; until `wait` it is at least a zombie.
        let mut child =
            std::process::Command::new(std::env::current_exe().unwrap()).arg("no-such-test").spawn().unwrap();
        let dir = ProcDir::open(child.id() as i32).unwrap();
        assert!(dir.read("status").is_ok());
        child.wait().unwrap();
        assert!(dir.read("status").is_err() && dir.memory().is_err() && dir.threads().is_err());
    }
}
