//! Reading and writing the file of a table.

use crate::Error;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Tables with embedded files can have megabytes, but not more than this.
pub const MAX_FILE: u64 = 64 << 20;

/// State of a file on the disk, to notice that another program has changed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    ino: u64,
    size: u64,
    modified: (i64, i64),
}

impl Stamp {
    fn of(meta: &fs::Metadata) -> Self {
        Self { ino: meta.ino(), size: meta.size(), modified: (meta.mtime(), meta.mtime_nsec()) }
    }
}

pub fn read(path: &Path) -> Result<(Vec<u8>, Stamp), Error> {
    // Without waiting for the other end if somebody put a pipe there.
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Error::NotATable);
    }
    let mut data = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_FILE { Err(Error::TooLarge) } else { Ok((data, Stamp::of(&meta))) }
}

/// Replaces the file in one step: after a crash or a full disk there is either the old or the new one.
/// With `expected`, fails if the file has changed since; without it, whatever is there is replaced.
pub fn write(path: &Path, data: &[u8], expected: Option<&Stamp>) -> Result<Stamp, Error> {
    // A link stays a link, its target is replaced.
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let old = fs::metadata(&path).ok();
    if expected.is_some() && old.as_ref().map(Stamp::of).as_ref() != expected {
        return Err(Error::ChangedOnDisk);
    }
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let (mut file, temporary) = create(dir, &path)?;
    let result = (|| {
        file.write_all(data)?;
        if let Some(old) = &old {
            file.set_permissions(fs::Permissions::from_mode(old.mode() & 0o777))?;
        }
        file.sync_all()?;
        let stamp = Stamp::of(&file.metadata()?);
        fs::rename(&temporary, &path)?;
        Ok(stamp)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    } else if let Ok(dir) = File::open(dir) {
        // The new name survives a power failure too; the data is safe even if this fails.
        let _ = dir.sync_all();
    }
    result
}

fn create(dir: &Path, path: &Path) -> io::Result<(File, PathBuf)> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?.to_string_lossy();
    let name: String = name.chars().take(60).collect();
    for n in 0..100 {
        let temporary = dir.join(format!(".{name}.{}-{n}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temporary) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            result => return result.map(|file| (file, temporary)),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}
