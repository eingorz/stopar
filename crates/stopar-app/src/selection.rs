//! Which memory is scanned.

use stopar_core::Region;
use stopar_target::Mapping;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rule {
    Only,
    #[default]
    Any,
    Never,
}

impl Rule {
    fn allows(self, set: bool) -> bool {
        match self {
            Rule::Only => set,
            Rule::Any => true,
            Rule::Never => !set,
        }
    }
}

/// By default all writable memory, because that is where games keep values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub writable: Rule,
    pub executable: Rule,
    pub from: u64,
    pub to: u64,
}

impl Default for Selection {
    fn default() -> Self {
        Self { writable: Rule::Only, executable: Rule::Any, from: 0, to: u64::MAX }
    }
}

impl Selection {
    pub fn regions(&self, maps: &[Mapping]) -> Vec<Region> {
        maps.iter()
            .filter(|m| m.read && self.writable.allows(m.write) && self.executable.allows(m.exec) && !is_device(m))
            .map(|m| Region { start: m.start.max(self.from), end: m.end.min(self.to) })
            .filter(|r| r.start < r.end)
            .collect()
    }
}

/// Mapped registers and buffers of a graphics card. Reading them may have side effects.
pub(crate) fn is_device(m: &Mapping) -> bool {
    m.path.starts_with("/dev/") && !m.path.starts_with("/dev/shm/") && !m.path.starts_with("/dev/zero")
}

#[cfg(test)]
mod tests {
    use super::*;
    use stopar_target::maps;

    #[test]
    fn selects_by_protection_and_range() {
        let maps = maps::parse(
            "1000-2000 r-xp 0 00:00 1 /game\n2000-3000 rw-p 0 00:00 1 /game\n3000-5000 rwxp 0 00:00 0 \n\
             5000-6000 -w-p 0 00:00 0 \n6000-7000 rw-s 0 00:00 9 /dev/nvidia0\n7000-8000 rw-s 0 00:00 9 /dev/shm/x\n",
        );
        let starts = |s: Selection| s.regions(&maps).iter().map(|r| (r.start, r.end)).collect::<Vec<_>>();
        let all = Selection::default();
        assert_eq!(starts(all), [(0x2000, 0x3000), (0x3000, 0x5000), (0x7000, 0x8000)]);
        assert_eq!(starts(Selection { executable: Rule::Never, ..all }), [(0x2000, 0x3000), (0x7000, 0x8000)]);
        assert_eq!(starts(Selection { writable: Rule::Never, ..all }), [(0x1000, 0x2000)]);
        assert_eq!(starts(Selection { from: 0x2800, to: 0x4000, ..all }), [(0x2800, 0x3000), (0x3000, 0x4000)]);
    }
}
