//! Temporary files for results and snapshots.
//!
//! The files have no name, so the kernel frees them as soon as the process ends, however it ends.
//! Workers append compressed records with plain writes, where a full disk is an ordinary error.
//! Finished files are only read, through `mmap`.

use crate::Error;
use memmap2::{Mmap, UncheckedAdvice};
use std::{
    fs::{File, OpenOptions},
    io,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

/// Directory for temporary files and the space they may take together.
#[derive(Debug)]
pub struct Disk {
    dir: PathBuf,
    limit: AtomicU64,
    used: AtomicU64,
    peak: AtomicU64,
}

impl Disk {
    pub fn new(dir: PathBuf, limit: u64) -> Self {
        Self { dir, limit: limit.into(), used: 0.into(), peak: 0.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn limit(&self) -> u64 {
        self.limit.load(Relaxed)
    }

    pub fn set_limit(&self, limit: u64) {
        self.limit.store(limit, Relaxed);
    }

    pub fn used(&self) -> u64 {
        self.used.load(Relaxed)
    }

    /// Highest use since the last [`Disk::reset_peak`].
    pub fn peak(&self) -> u64 {
        self.peak.load(Relaxed)
    }

    pub fn reset_peak(&self) {
        self.peak.store(self.used(), Relaxed);
    }

    fn reserve(&self, bytes: u64) -> Result<(), Error> {
        let used = self.used.fetch_add(bytes, Relaxed) + bytes;
        if used > self.limit() {
            self.used.fetch_sub(bytes, Relaxed);
            return Err(Error::DiskLimit { limit: self.limit() });
        }
        self.peak.fetch_max(used, Relaxed);
        Ok(())
    }

    fn create(&self) -> io::Result<File> {
        std::fs::create_dir_all(&self.dir)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).mode(0o600);
        match options.clone().custom_flags(libc::O_TMPFILE).open(&self.dir) {
            Err(e) if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::EISDIR | libc::EINVAL)) => {}
            other => return other,
        }
        // The file system has no unnamed files; remove the name right away instead.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = self.dir.join(format!("scan-{}-{}", process::id(), NEXT.fetch_add(1, Relaxed)));
        let file = options.create_new(true).open(&path)?;
        std::fs::remove_file(&path)?;
        Ok(file)
    }
}

/// Space taken from the limit, given back on drop.
#[derive(Debug)]
struct Reserved {
    disk: Arc<Disk>,
    bytes: u64,
}

impl Drop for Reserved {
    fn drop(&mut self) {
        self.disk.used.fetch_sub(self.bytes, Relaxed);
    }
}

/// One file being written by one worker.
pub(crate) struct Writer {
    file: Option<File>,
    space: Reserved,
    packed: Vec<u8>,
}

/// Where a record lies in its file.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Record {
    offset: u64,
    packed: u32,
    raw: u32,
}

impl Record {
    pub fn raw_len(self) -> usize {
        self.raw as usize
    }
}

impl Writer {
    pub fn new(disk: &Arc<Disk>) -> Self {
        Self { file: None, space: Reserved { disk: disk.clone(), bytes: 0 }, packed: Vec::new() }
    }

    pub fn append(&mut self, raw: &[u8]) -> Result<Record, Error> {
        self.packed.resize(lz4_flex::block::get_maximum_output_size(raw.len()), 0);
        let size = lz4_flex::block::compress_into(raw, &mut self.packed).unwrap_or(usize::MAX);
        let bytes = if size < raw.len() { &self.packed[..size] } else { raw };
        let record = Record { offset: self.space.bytes, packed: bytes.len() as u32, raw: raw.len() as u32 };
        if bytes.is_empty() {
            return Ok(record);
        }
        self.space.disk.reserve(bytes.len() as u64)?;
        self.space.bytes += bytes.len() as u64;
        let file = match &mut self.file {
            Some(file) => file,
            none => none.insert(self.space.disk.create().map_err(Error::disk)?),
        };
        file.write_all_at(bytes, record.offset).map_err(Error::disk)?;
        Ok(record)
    }

    pub fn finish(self) -> Result<Blob, Error> {
        // SAFETY: the file has no name and its only handle is dropped here, so nobody can change
        // or truncate it while it is mapped.
        let map = self.file.map(|file| unsafe { Mmap::map(&file) }).transpose().map_err(Error::disk)?;
        Ok(Blob { map, space: self.space })
    }
}

/// A finished file.
#[derive(Debug)]
pub(crate) struct Blob {
    map: Option<Mmap>,
    space: Reserved,
}

impl Blob {
    pub fn size(&self) -> u64 {
        self.space.bytes
    }

    /// Unpacks a record into the start of `out` and returns its length.
    pub fn read(&self, record: Record, out: &mut [u8]) -> usize {
        let raw = record.raw as usize;
        let Some(map) = self.map.as_ref().filter(|_| raw > 0) else { return raw };
        let packed = &map[record.offset as usize..][..record.packed as usize];
        if record.packed == record.raw {
            out[..raw].copy_from_slice(packed);
        } else {
            let done = lz4_flex::block::decompress_into(packed, &mut out[..raw]);
            assert_eq!(done.ok(), Some(raw), "our own record does not unpack");
        }
        if packed.len() >= 1 << 12 {
            // Keeps whole result files from counting as our memory during a scan. A page fault maps
            // the whole 64 kB around it, so that much has to be released.
            const AROUND: usize = 1 << 16;
            let start = record.offset as usize / AROUND * AROUND;
            let end = (record.offset as usize + packed.len()).next_multiple_of(AROUND).min(map.len());
            // SAFETY: a shared mapping of a file is read again from the file on the next access.
            let _ = unsafe { map.unchecked_advise_range(UncheckedAdvice::DontNeed, start, end - start) };
        }
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(limit: u64) -> Arc<Disk> {
        Arc::new(Disk::new(std::env::temp_dir().join(format!("stopar-store-{}-{limit}", process::id())), limit))
    }

    #[test]
    fn records_survive_and_space_is_returned() {
        let disk = disk(1 << 20);
        let mut writer = Writer::new(&disk);
        let noise: Vec<u8> = (0..70_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let records = [writer.append(&noise), writer.append(&[]), writer.append(&[7; 5000])].map(Result::unwrap);
        let blob = writer.finish().unwrap();
        assert!(disk.used() == blob.size() && disk.used() > 0 && disk.used() < 76_000);
        let mut out = vec![0; 70_000];
        assert_eq!(blob.read(records[0], &mut out), 70_000);
        assert_eq!(out, noise);
        assert_eq!(blob.read(records[1], &mut out), 0);
        assert_eq!(blob.read(records[2], &mut out), 5000);
        assert!(out[..5000].iter().all(|b| *b == 7));
        assert_eq!(std::fs::read_dir(disk.dir()).unwrap().count(), 0, "files have no name");
        drop(blob);
        assert_eq!(disk.used(), 0);
        assert!(disk.peak() > 0);
        std::fs::remove_dir(disk.dir()).unwrap();
    }

    #[test]
    fn limit_is_an_error_and_leaves_nothing() {
        let disk = disk(100);
        let mut writer = Writer::new(&disk);
        let noise: Vec<u8> = (0..=255).collect();
        assert!(matches!(writer.append(&noise), Err(Error::DiskLimit { limit: 100 })));
        drop(writer);
        assert_eq!(disk.used(), 0);
    }
}
