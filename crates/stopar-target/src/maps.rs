//! `/proc/pid/maps`. Reading needs only `PTRACE_MODE_READ`, which Yama does not restrict.

use crate::{ProcDir, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapping {
    pub start: u64,
    pub end: u64,
    pub read: bool,
    pub write: bool,
    pub exec: bool,
    pub shared: bool,
    pub offset: u64,
    pub inode: u64,
    /// Path, `[heap]` and the like; empty for anonymous memory.
    pub path: String,
}

impl Mapping {
    pub fn len(&self) -> u64 {
        self.end - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    pub fn contains(&self, addr: u64) -> bool {
        (self.start..self.end).contains(&addr)
    }

    pub fn is_file(&self) -> bool {
        self.inode != 0 && self.path.starts_with('/')
    }

    pub fn file_name(&self) -> Option<&str> {
        if !self.is_file() {
            return None;
        }
        let path = self.path.strip_suffix(" (deleted)").unwrap_or(&self.path);
        path.rsplit('/').next()
    }
}

pub fn read(pid: i32) -> Result<Vec<Mapping>> {
    read_in(&ProcDir::open(pid)?)
}

pub fn read_in(dir: &ProcDir) -> Result<Vec<Mapping>> {
    Ok(parse(&dir.read("maps")?))
}

pub fn parse(text: &str) -> Vec<Mapping> {
    text.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<Mapping> {
    let mut rest = line;
    let mut field = || {
        rest = rest.trim_start_matches(' ');
        let (head, tail) = rest.split_once(' ').unwrap_or((rest, ""));
        rest = tail;
        head
    };
    let (start, end) = field().split_once('-')?;
    let perms = field().as_bytes();
    let offset = field();
    let _dev = field();
    let inode = field();
    Some(Mapping {
        start: u64::from_str_radix(start, 16).ok()?,
        end: u64::from_str_radix(end, 16).ok()?,
        read: perms.first() == Some(&b'r'),
        write: perms.get(1) == Some(&b'w'),
        exec: perms.get(2) == Some(&b'x'),
        shared: perms.get(3) == Some(&b's'),
        offset: u64::from_str_radix(offset, 16).ok()?,
        inode: inode.parse().ok()?,
        path: rest.trim_start_matches(' ').to_owned(),
    })
}

/// Free space nearest to `near` within reach of a rel32 jump (±2 GB), aligned to 64 kB.
/// Leaves out the areas into which the heap and the stack grow.
pub fn free_near(maps: &[Mapping], near: u64, size: u64, limit: u64) -> Option<u64> {
    const ALIGN: u64 = 0x1_0000;
    const REACH: u64 = 0x7fff_0000;
    const HEAP_ROOM: u64 = 64 << 20;
    const STACK_ROOM: u64 = 16 << 20;
    let low = near.saturating_sub(REACH).max(ALIGN);
    let high = near.saturating_add(REACH).min(limit);
    let mut best: Option<u64> = None;
    let mut gap_start = 0;
    let end = Mapping { start: limit, end: limit, ..parse_line("0-0 ---p 0 0:0 0")? };
    for m in maps.iter().filter(|m| m.start < limit).chain([&end]) {
        let from = gap_start.max(low).next_multiple_of(ALIGN);
        let to = m.start.saturating_sub(if m.path == "[stack]" { STACK_ROOM } else { 0 }).min(high);
        if let Some(last) = to.checked_sub(size).map(|a| a / ALIGN * ALIGN).filter(|a| *a >= from) {
            let candidate = near.clamp(from, last) / ALIGN * ALIGN;
            if best.is_none_or(|b| candidate.abs_diff(near) < b.abs_diff(near)) {
                best = Some(candidate);
            }
        }
        gap_start = m.end + if m.path == "[heap]" { HEAP_ROOM } else { 0 };
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_paths_with_spaces() {
        let maps =
            parse("7f00-8f00 rw-s 0000a000 08:01 42                   /a b/c d.exe (deleted)\nff-100 ---p 0 0:0 0 \n");
        assert_eq!(maps.len(), 2);
        assert_eq!(maps[0].file_name(), Some("c d.exe"));
        assert!(maps[0].shared && maps[0].write && !maps[0].exec);
        assert_eq!((maps[0].offset, maps[0].inode), (0xa000, 42));
        assert_eq!(maps[1].path, "");
    }

    #[test]
    fn free_near_picks_closest_gap_in_reach() {
        let maps = parse("400000-500000 r-xp 0 0:0 0\n510000-900000 rw-p 0 0:0 0\n");
        assert_eq!(free_near(&maps, 0x480000, 0x1000, 1 << 47), Some(0x500000));
        assert_eq!(free_near(&maps, 0x410000, 0x1000, 1 << 47), Some(0x3f0000));
        let full = parse("10000-140000000 ---p 0 0:0 0\n");
        assert_eq!(free_near(&full, 0x500000, 0x1000, 1 << 47), None);
    }

    #[test]
    fn free_near_leaves_room_for_heap_and_stack() {
        let maps = parse("10000-500000 r-xp 0 0:0 0\n500000-600000 rw-p 0 0:0 0 [heap]\n");
        assert_eq!(free_near(&maps, 0x480000, 0x1000, 1 << 47), Some(0x4600000));
    }
}
