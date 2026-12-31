//! Pointer paths found by a scan. They stay on disk; only the ones asked for are unpacked.

use crate::{
    Error,
    engine::Control,
    store::{Blob, Disk, Record, Writer},
};
use std::{
    io::{self, Read, Write},
    sync::Arc,
};

/// Most pointers a path may follow.
pub const MAX_DEPTH: usize = 10;
/// Paths packed together.
const CHUNK: usize = 4096;
/// Bytes before the offsets: number of the module, number of offsets, place in the module.
const HEAD: usize = 8;

/// A way to an address: from a place in a module, over a pointer and an offset, and so on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Path {
    pub module: u16,
    /// Of the first pointer from the start of the module.
    pub offset: u32,
    /// What is added to each pointer, in the order in which they are followed.
    pub offsets: Vec<i32>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Chunk {
    /// Which of [`PathSet::blobs`].
    group: u32,
    file: u32,
    count: u32,
    record: Record,
    /// Number of paths by their length.
    lengths: [u32; MAX_DEPTH + 1],
}

/// Collects paths of one worker into chunks.
pub(crate) struct Shelf {
    width: usize,
    file: usize,
    raw: Vec<u8>,
    lengths: [u32; MAX_DEPTH + 1],
    chunks: Vec<Chunk>,
}

fn width(depth: usize) -> usize {
    HEAD + 4 * depth
}

impl Shelf {
    pub fn new(depth: usize, file: usize) -> Self {
        Self { width: width(depth), file, raw: Vec::new(), lengths: [0; MAX_DEPTH + 1], chunks: Vec::new() }
    }

    pub fn push(&mut self, module: u16, offset: u32, offsets: &[i32], writer: &mut Writer) -> Result<(), Error> {
        let end = self.raw.len() + self.width;
        self.raw.extend(module.to_le_bytes());
        self.raw.extend((offsets.len() as u16).to_le_bytes());
        self.raw.extend(offset.to_le_bytes());
        self.raw.extend(offsets.iter().flat_map(|o| o.to_le_bytes()));
        self.raw.resize(end, 0);
        self.lengths[offsets.len()] += 1;
        if self.raw.len() == CHUNK * self.width { self.flush(writer) } else { Ok(()) }
    }

    fn flush(&mut self, writer: &mut Writer) -> Result<(), Error> {
        if !self.raw.is_empty() {
            let record = writer.append(&self.raw)?;
            let count = (self.raw.len() / self.width) as u32;
            let lengths = std::mem::take(&mut self.lengths);
            self.chunks.push(Chunk { group: 0, file: self.file as u32, count, record, lengths });
            self.raw.clear();
        }
        Ok(())
    }

    pub fn finish(mut self, writer: &mut Writer) -> Result<Vec<Chunk>, Error> {
        self.flush(writer)?;
        Ok(self.chunks)
    }
}

/// Paths in a fixed order. Cloning is cheap, the files are shared.
#[derive(Debug, Clone)]
pub struct PathSet {
    depth: usize,
    chunks: Arc<Vec<Chunk>>,
    /// Number of paths before each chunk.
    before: Arc<Vec<u64>>,
    blobs: Vec<Arc<Vec<Blob>>>,
    lengths: [u64; MAX_DEPTH + 1],
}

impl PathSet {
    pub(crate) fn new(depth: usize) -> Self {
        Self { depth, chunks: Arc::default(), before: Arc::default(), blobs: Vec::new(), lengths: [0; MAX_DEPTH + 1] }
    }

    pub(crate) fn extend(&mut self, chunks: Vec<Chunk>, blobs: Arc<Vec<Blob>>) {
        if chunks.is_empty() {
            return;
        }
        let mut count = self.len();
        let (all, before) = (Arc::make_mut(&mut self.chunks), Arc::make_mut(&mut self.before));
        for chunk in chunks {
            before.push(count);
            count += u64::from(chunk.count);
            self.lengths.iter_mut().zip(chunk.lengths).for_each(|(sum, n)| *sum += u64::from(n));
            all.push(Chunk { group: self.blobs.len() as u32, ..chunk });
        }
        self.blobs.push(blobs);
    }

    /// Drops paths from the end.
    pub(crate) fn truncate(&mut self, count: u64) {
        while self.len() > count {
            let extra = self.len() - count;
            let Some(mut chunk) = Arc::make_mut(&mut self.chunks).pop() else { return };
            Arc::make_mut(&mut self.before).pop();
            self.lengths.iter_mut().zip(chunk.lengths).for_each(|(sum, n)| *sum -= u64::from(n));
            if extra < u64::from(chunk.count) {
                chunk.count -= extra as u32;
                self.before = Arc::new([&self.before[..], &[self.len()]].concat());
                self.chunks = Arc::new([&self.chunks[..], &[chunk]].concat());
                let at = self.chunks.len() - 1;
                let mut lengths = [0; MAX_DEPTH + 1];
                self.read(at, 0, usize::MAX).iter().for_each(|p| lengths[p.offsets.len()] += 1);
                Arc::make_mut(&mut self.chunks)[at].lengths = lengths;
                self.lengths.iter_mut().zip(lengths).for_each(|(sum, n)| *sum += u64::from(n));
            }
        }
    }

    pub fn len(&self) -> u64 {
        self.lengths.iter().sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Most offsets a path in this set can have.
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Number of paths with at most `length` offsets.
    pub fn up_to(&self, length: usize) -> u64 {
        self.lengths.iter().take(length + 1).sum()
    }

    /// Space of the files; those shared with another set count in both.
    pub fn disk_size(&self) -> u64 {
        self.blobs.iter().flat_map(|b| b.iter()).map(Blob::size).sum()
    }

    pub(crate) fn chunks(&self) -> usize {
        self.chunks.len()
    }

    pub(crate) fn read(&self, chunk: usize, skip: usize, limit: usize) -> Vec<Path> {
        let chunk = &self.chunks[chunk];
        let mut raw = vec![0; chunk.record.raw_len()];
        self.blobs[chunk.group as usize][chunk.file as usize].read(chunk.record, &mut raw);
        raw.chunks_exact(width(self.depth)).take(chunk.count as usize).skip(skip).take(limit).map(decode).collect()
    }

    /// Paths `offset..offset + limit`.
    pub fn rows(&self, offset: u64, limit: usize) -> Vec<Path> {
        let mut out: Vec<Path> = Vec::new();
        let mut at = self.before.partition_point(|before| *before <= offset).saturating_sub(1);
        while out.len() < limit && at < self.chunks.len() {
            let skip = offset.saturating_sub(self.before[at]) as usize;
            out.extend(self.read(at, skip, limit - out.len()));
            at += 1;
        }
        out
    }

    /// Positions of at most `limit` paths that `keep` accepts. `None` if it was cancelled.
    pub fn filter(&self, limit: usize, control: &Control, mut keep: impl FnMut(&Path) -> bool) -> Option<Vec<u64>> {
        let mut out = Vec::new();
        for (at, before) in self.before.iter().enumerate() {
            if control.is_cancelled() {
                return None;
            }
            for (i, path) in self.read(at, 0, usize::MAX).iter().enumerate() {
                if keep(path) {
                    out.push(before + i as u64);
                }
            }
            if out.len() >= limit {
                break;
            }
        }
        out.truncate(limit);
        Some(out)
    }

    /// Writes the paths so that [`PathSet::load`] can read them in another run of the program.
    pub fn save(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&(self.depth as u32).to_le_bytes())?;
        out.write_all(&(self.chunks.len() as u32).to_le_bytes())?;
        for (at, chunk) in self.chunks.iter().enumerate() {
            let paths = self.read(at, 0, usize::MAX);
            let mut raw = Vec::with_capacity(paths.len() * width(self.depth));
            for path in &paths {
                raw.extend(path.module.to_le_bytes());
                raw.extend((path.offsets.len() as u16).to_le_bytes());
                raw.extend(path.offset.to_le_bytes());
                let padded = path.offsets.iter().copied().chain(std::iter::repeat(0)).take(self.depth);
                raw.extend(padded.flat_map(i32::to_le_bytes));
            }
            let packed = lz4_flex::block::compress(&raw);
            out.write_all(&chunk.count.to_le_bytes())?;
            out.write_all(&(packed.len() as u32).to_le_bytes())?;
            out.write_all(&packed)?;
        }
        Ok(())
    }

    /// Reads what [`PathSet::save`] wrote. The file may be damaged, so everything in it is checked;
    /// `modules` is the number of modules paths may refer to.
    pub fn load(input: &mut impl Read, modules: usize, disk: &Arc<Disk>) -> Result<Self, Error> {
        let damaged = || Error::Io(io::Error::new(io::ErrorKind::InvalidData, "the saved paths are damaged"));
        let number = |input: &mut dyn Read| -> Result<usize, Error> {
            let mut bytes = [0; 4];
            input.read_exact(&mut bytes).map_err(Error::disk)?;
            Ok(u32::from_le_bytes(bytes) as usize)
        };
        let depth = number(input)?;
        if !(1..=MAX_DEPTH).contains(&depth) {
            return Err(damaged());
        }
        let (width, mut writer, mut shelf) = (width(depth), Writer::new(disk), Shelf::new(depth, 0));
        for _ in 0..number(input)? {
            let (count, size) = (number(input)?, number(input)?);
            let largest = CHUNK * width;
            if !(1..=CHUNK).contains(&count) || size > lz4_flex::block::get_maximum_output_size(largest) {
                return Err(damaged());
            }
            let mut packed = vec![0; size];
            input.read_exact(&mut packed).map_err(Error::disk)?;
            let raw = lz4_flex::block::decompress(&packed, count * width).map_err(|_| damaged())?;
            if raw.len() != count * width {
                return Err(damaged());
            }
            for bytes in raw.chunks_exact(width) {
                let length = usize::from(u16::from_le_bytes([bytes[2], bytes[3]]));
                if !(1..=depth).contains(&length) || usize::from(u16::from_le_bytes([bytes[0], bytes[1]])) >= modules {
                    return Err(damaged());
                }
                let path = decode(bytes);
                shelf.push(path.module, path.offset, &path.offsets, &mut writer)?;
            }
        }
        let chunks = shelf.finish(&mut writer)?;
        let mut out = Self::new(depth);
        out.extend(chunks, Arc::new(vec![writer.finish()?]));
        Ok(out)
    }
}

fn decode(bytes: &[u8]) -> Path {
    let length = usize::from(u16::from_le_bytes([bytes[2], bytes[3]]));
    let offsets = bytes[HEAD..].as_chunks::<4>().0.iter().take(length).map(|b| i32::from_le_bytes(*b));
    Path {
        module: u16::from_le_bytes([bytes[0], bytes[1]]),
        offset: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
        offsets: offsets.collect(),
    }
}
