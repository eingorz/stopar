//! Compares pointer scans with a slow and simple search, on random graphs of pointers with a fixed seed.

mod fake;

use fake::{Fake, PAGE, Pages, Random};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, RwLock},
};
use stopar_core::{
    Base, Control, Disk, Engine, Error, Limited, MAX_DEPTH, Path, PathQuery, PathSet, PointerSize, Reach, Region,
    Source, follow,
};

const GAME: u64 = 0x40_0000;
const LIBRARY: u64 = 0x50_0000;
/// Crosses the border of two cells of the scan.
const HEAP: u64 = 0x7b_f000;

struct Case {
    memory: Fake,
    regions: Vec<Region>,
    size: PointerSize,
    target: u64,
}

fn region(start: u64, pages: u64) -> Region {
    Region { start, end: start + pages * PAGE }
}

/// Two modules and a heap with a hole. Pointers prefer a few places, so they share nodes and make cycles.
fn case(random: &mut Random, size: PointerSize) -> Case {
    let regions = vec![region(GAME, 2), region(LIBRARY, 1), region(HEAP, 2), region(HEAP + 4 * PAGE, 1)];
    let mut pages = Pages(BTreeMap::new());
    for r in &regions {
        for page in r.start / PAGE..r.end / PAGE {
            pages.0.insert(page, vec![0; PAGE as usize]);
        }
    }
    let width = size.bytes() as u64;
    let place = |random: &mut Random, regions: &[Region]| {
        let r = random.pick(regions);
        // Often right at the border of a region or a page.
        let border = random.pick(&[r.start, r.end - 8, r.start + PAGE - 8]);
        let near = border + random.next() % 6 * width;
        let any = r.start + random.next() % (r.end - r.start);
        if random.below(3) == 0 { near.min(r.end - width) } else { any / width * width }
    };
    // Pointers of one object lie next to each other, so several are within reach at once.
    let objects: Vec<u64> = (0..5).map(|_| place(random, &regions)).collect();
    let hubs: Vec<u64> = (0..24).map(|_| random.pick(&objects) + random.next() % 6 * width).collect();
    for _ in 0..500 {
        let from = if random.below(2) == 0 { random.pick(&hubs) } else { place(random, &regions) };
        let to = if random.below(3) == 0 { place(random, &regions) } else { random.pick(&hubs) };
        // Pointers inside of objects, before them, and with odd values.
        let to = to.wrapping_add_signed(random.pick(&[0, 0, -8, -16, -32, 8, 16, 40, -1, 3]));
        let bytes = to.to_le_bytes();
        // Some are not aligned and must not be taken.
        let from = if random.below(20) == 0 { from + 2 } else { from };
        pages.put(from, &bytes[..size.bytes()]);
    }
    let target = random.pick(&hubs[4..]) + random.pick(&[0, 4, 5, 12]);
    Case { memory: Fake(RwLock::new(pages)), regions, size, target }
}

fn bases(modules: &[(u64, u64)]) -> Vec<Base> {
    modules
        .iter()
        .enumerate()
        .map(|(i, (start, pages))| Base { region: region(*start, *pages), module: i as u16 })
        .collect()
}

/// Tries every aligned word in reach of every pointer.
fn reference(case: &Case, bases: &[Base], depth: usize, reach: Reach) -> BTreeSet<Path> {
    struct Search<'a> {
        pages: &'a Pages,
        case: &'a Case,
        bases: &'a [Base],
        depth: usize,
        reach: Reach,
        out: BTreeSet<Path>,
    }
    impl Search<'_> {
        fn is_base(&self, addr: u64) -> bool {
            self.bases.iter().any(|b| (b.region.start..b.region.end).contains(&addr))
        }

        fn from(&mut self, start: (u16, u32), through: &[u64], offsets: &[i32]) {
            if offsets.len() == self.depth {
                return;
            }
            let width = self.case.size.bytes();
            let Some(bytes) = self.pages.number(*through.last().unwrap(), width) else { return };
            let value = u64::from_le_bytes(bytes);
            if value == 0 {
                return;
            }
            for offset in -i64::from(self.reach.behind)..=i64::from(self.reach.ahead) {
                let addr = value.wrapping_add_signed(offset);
                let offsets = [offsets, &[offset as i32]].concat();
                if addr == self.case.target {
                    self.out.insert(Path { module: start.0, offset: start.1, offsets });
                } else if addr.is_multiple_of(width as u64)
                    && self.pages.byte(addr).is_some()
                    && !through.contains(&addr)
                    && !self.is_base(addr)
                {
                    self.from(start, &[through, &[addr]].concat(), &offsets);
                }
            }
        }
    }
    let pages = case.memory.0.read().unwrap();
    let mut search = Search { pages: &pages, case, bases, depth, reach, out: BTreeSet::new() };
    for base in bases {
        for addr in (base.region.start..base.region.end).step_by(case.size.bytes()) {
            if addr != case.target {
                search.from((base.module, (addr - base.region.start) as u32), &[addr], &[]);
            }
        }
    }
    search.out
}

fn engine(threads: usize) -> Engine {
    let dir = stopar_testprogs::run::dir().join("pointers");
    Engine::new(Arc::new(Disk::new(dir, 1 << 30)), threads)
}

fn query(bases: &[Base], target: u64, depth: usize, reach: Reach) -> PathQuery<'_> {
    PathQuery { target, bases, depth, reach, last: None, max_paths: u64::MAX, memory: 1 << 30 }
}

fn all(set: &PathSet) -> Vec<Path> {
    set.rows(0, usize::MAX)
}

fn find(engine: &Engine, case: &Case, query: &PathQuery, reach: Reach) -> PathSet {
    let control = Control::default();
    let leads_to = [&case.regions[..], &[Region { start: case.target, end: case.target + 1 }]].concat();
    let (map, _) =
        engine.map_pointers(&case.memory, case.regions.clone(), &leads_to, case.size, reach, &control).unwrap();
    let (set, limit) = engine.find_paths(&map, query, &control).unwrap();
    assert_eq!(limit, None);
    assert!((control.progress() - 1.).abs() < 0.01 || set.is_empty(), "{}", control.progress());
    set
}

#[test]
fn finds_the_same_paths_as_the_reference() {
    let (mut total, mut negative, mut deep) = (0, 0, 0);
    for seed in 0..400 {
        let mut random = Random(seed);
        let size = random.pick(&[PointerSize::Four, PointerSize::Eight]);
        let case = case(&mut random, size);
        let reach = random.pick(&[(16, 0), (40, 0), (24, 16), (0, 8), (40, 32)]);
        let reach = Reach { ahead: reach.0, behind: reach.1 };
        let depth = 1 + random.below(5);
        let modules = random.pick(&[&[(GAME, 2), (LIBRARY, 1)][..], &[(GAME, 2)], &[(LIBRARY, 1)]]);
        let bases = bases(modules);
        let expected = reference(&case, &bases, depth, reach);
        // A map made for longer offsets must give the same.
        let wider = Reach { ahead: reach.ahead + random.below(100) as u32, behind: reach.behind + 8 };
        let set = find(&engine(1 + random.below(8)), &case, &query(&bases, case.target, depth, reach), wider);
        let found = all(&set);
        assert!(found.is_sorted_by_key(|p| p.offsets.len()), "seed {seed}: shorter paths come first");
        assert_eq!(found.len() as u64, set.len());
        let unique: BTreeSet<Path> = found.iter().cloned().collect();
        assert_eq!(unique.len(), found.len(), "seed {seed}: some path is there twice");
        assert!(
            unique == expected,
            "seed {seed}: missing {:?}, extra {:?}",
            expected.difference(&unique).next(),
            unique.difference(&expected).next()
        );
        for path in &found {
            let through = follow(&case.memory, bases[usize::from(path.module)].region.start, path, size);
            assert_eq!(through.last(), Some(&case.target));
            assert_eq!(through.len(), path.offsets.len() + 1);
        }
        for length in 0..=depth {
            assert_eq!(set.up_to(length), found.iter().filter(|p| p.offsets.len() <= length).count() as u64);
        }
        total += found.len();
        negative += found.iter().filter(|p| p.offsets.iter().any(|o| *o < 0)).count();
        deep += found.iter().filter(|p| p.offsets.len() >= 4).count();
    }
    assert!(total > 5000 && negative > 500 && deep > 1000, "too little was tested: {total}, {negative}, {deep}");
}

/// With the last offset known, exactly the paths that end with it are left, even when it is larger than the
/// others may be.
#[test]
fn a_known_last_offset_leaves_only_paths_with_it() {
    let (mut total, mut far) = (0, 0);
    for seed in 1000..1200 {
        let mut random = Random(seed);
        let size = random.pick(&[PointerSize::Four, PointerSize::Eight]);
        let case = case(&mut random, size);
        let bases = bases(&[(GAME, 2), (LIBRARY, 1)]);
        let (reach, wide) = (Reach { ahead: 16, behind: 0 }, Reach { ahead: 48, behind: 16 });
        let depth = 1 + random.below(4);
        let everything = reference(&case, &bases, depth, wide);
        for last in everything.iter().map(|p| *p.offsets.last().unwrap()).collect::<BTreeSet<_>>() {
            let query = PathQuery { last: Some(last), ..query(&bases, case.target, depth, reach) };
            let found: BTreeSet<Path> = all(&find(&engine(4), &case, &query, wide)).into_iter().collect();
            let fits = |p: &&Path| {
                let (end, others) = p.offsets.split_last().unwrap();
                *end == last && others.iter().all(|o| (0..=16).contains(o))
            };
            let expected: BTreeSet<Path> = everything.iter().filter(fits).cloned().collect();
            assert!(found == expected, "seed {seed}, {last}: {} paths, not {}", found.len(), expected.len());
            total += found.len();
            far += if (0..=16).contains(&last) { 0 } else { found.len() };
        }
    }
    assert!(total > 1000 && far > 300, "too little was tested: {total}, {far}");
}

const DEEP: usize = 9;

/// The case with the most paths among a few, for tests that need many.
fn rich() -> (Case, Vec<Base>, Reach, PathSet) {
    let bases = bases(&[(GAME, 2), (LIBRARY, 1)]);
    let reach = Reach { ahead: 56, behind: 48 };
    let cases = (100..500).map(|seed| {
        let case = case(&mut Random(seed), PointerSize::Eight);
        let set = find(&engine(4), &case, &query(&bases, case.target, DEEP, reach), reach);
        (case, set)
    });
    let (case, set) = cases.max_by_key(|(_, set)| set.len()).unwrap();
    assert!(set.len() > 9000, "{}", set.len());
    (case, bases, reach, set)
}

#[test]
fn check_keeps_what_still_leads_to_the_target() {
    let (case, bases, _, set) = rich();
    let engine = engine(4);
    let control = Control::default();
    // After a restart the modules and the heap lie elsewhere, and some pointers lead to other places.
    let slide = |addr: u64| match addr {
        a if a >= HEAP => a + 0x1234_0000,
        a if a >= LIBRARY => a + 0x70_0000,
        a => a + 0x10_0000,
    };
    let mut random = Random(5);
    let mut pages = Pages(BTreeMap::new());
    {
        let old = case.memory.0.read().unwrap();
        for page in old.0.keys() {
            let mut data = Vec::new();
            for word in old.0[page].chunks(8) {
                let value = u64::from_le_bytes(word.try_into().unwrap());
                let moved = if (GAME..1 << 32).contains(&value) { slide(value) } else { value };
                let moved = if random.below(20) == 0 { moved + 8 } else { moved };
                data.extend(moved.to_le_bytes());
            }
            pages.0.insert(slide(page * PAGE) / PAGE, data);
        }
        // Memory that can no longer be read.
        pages.0.remove(&(slide(HEAP + 4 * PAGE) / PAGE));
    }
    let memory = Fake(RwLock::new(pages));
    let target = slide(case.target);
    let modules: Vec<Option<u64>> = bases.iter().map(|b| Some(slide(b.region.start))).collect();
    let end = |path: &Path, modules: &[Option<u64>]| {
        let through = follow(&memory, modules[usize::from(path.module)]?, path, case.size);
        (through.len() == path.offsets.len() + 1).then(|| *through.last().unwrap())
    };
    for modules in [&modules[..], &[modules[0], None], &[None, None]] {
        let (good, bad) = engine.check_paths(&memory, &set, modules, case.size, target, &control).unwrap();
        let (expected, others): (Vec<Path>, Vec<Path>) =
            all(&set).into_iter().partition(|path| end(path, modules) == Some(target));
        assert!(all(&good) == expected && all(&bad) == others, "{} {}", good.len(), expected.len());
        assert!(modules[0].is_none() || !good.is_empty() && !bad.is_empty());

        let mut counts = BTreeMap::new();
        all(&set).iter().filter_map(|p| end(p, modules)).for_each(|addr| *counts.entry(addr).or_insert(0u64) += 1);
        let ends = engine.count_ends(&memory, &set, modules, case.size, &control).unwrap();
        assert!(ends.is_sorted_by_key(|(_, count)| std::cmp::Reverse(*count)));
        assert_eq!(ends.into_iter().collect::<BTreeMap<_, _>>(), counts);
    }
}

#[test]
fn limits_are_kept_and_reported() {
    let (case, bases, reach, set) = rich();
    let control = Control::default();
    let engine = engine(4);
    let leads_to = &case.regions;
    let (map, stats) =
        engine.map_pointers(&case.memory, leads_to.clone(), leads_to, case.size, reach, &control).unwrap();
    assert!(stats.bytes_read == 6 * PAGE && map.len() > 100 && map.disk_size() > 0);
    let all_paths: BTreeSet<Path> = all(&set).into_iter().collect();
    let base_query = query(&bases, case.target, DEEP, reach);
    for max_paths in [1, 7, 5000, set.len() - 1] {
        let (few, limit) = engine.find_paths(&map, &PathQuery { max_paths, ..base_query }, &control).unwrap();
        let limit = limit.expect("a limit");
        assert_eq!((few.len(), limit.what), (max_paths, Limited::Paths));
        let rows = all(&few);
        assert_eq!(rows.len() as u64, max_paths);
        assert!(rows.iter().all(|p| all_paths.contains(p)) && rows.is_sorted_by_key(|p| p.offsets.len()));
        assert_eq!(few.up_to(limit.complete), set.up_to(limit.complete), "shorter paths are complete");
        assert_eq!(few.up_to(MAX_DEPTH), max_paths);
    }
    let (few, limit) = engine.find_paths(&map, &PathQuery { memory: 2000, ..base_query }, &control).unwrap();
    let limit = limit.expect("a limit");
    assert_eq!(limit.what, Limited::Memory);
    assert!(limit.complete < DEEP && few.len() == set.up_to(limit.complete), "{limit:?} {}", few.len());

    let used = engine.disk.used();
    engine.disk.set_limit(used + 2000);
    let (few, limit) = engine.find_paths(&map, &base_query, &control).unwrap();
    let limit = limit.expect("a limit");
    assert!(limit.what == Limited::Disk && few.len() == set.up_to(limit.complete), "{limit:?}");
    drop(few);
    assert_eq!(engine.disk.used(), used, "the space is given back");

    control.cancel();
    assert!(matches!(engine.find_paths(&map, &base_query, &control), Err(Error::Cancelled)));
}

#[test]
fn rows_filter_and_files() {
    let (_, _, _, set) = rich();
    let rows = all(&set);
    let mut random = Random(9);
    for _ in 0..50 {
        let (offset, limit) = (random.below(rows.len() + 10), random.below(9000));
        let expected = &rows[offset.min(rows.len())..(offset + limit).min(rows.len())];
        assert_eq!(set.rows(offset as u64, limit), expected);
    }
    let short = |p: &Path| p.offsets.len() == 4 && p.module == 1;
    let found = set.filter(500, &Control::default(), short).unwrap();
    let expected: Vec<u64> = (0..).zip(&rows).filter(|(_, p)| short(p)).map(|(i, _)| i).take(500).collect();
    assert_eq!(found, expected);

    let mut file = Vec::new();
    set.save(&mut file).unwrap();
    let disk = &engine(1).disk;
    let loaded = PathSet::load(&mut &file[..], 2, disk).unwrap();
    assert!(all(&loaded) == rows && loaded.depth() == set.depth());
    assert_eq!(loaded.up_to(3), set.up_to(3));
    // A path in a module that is not listed, and files with random damage: an error, or paths that are valid.
    assert!(PathSet::load(&mut &file[..], 1, disk).is_err());
    assert!(PathSet::load(&mut &file[..file.len() - 1], 2, disk).is_err());
    for _ in 0..300 {
        let mut damaged = file.clone();
        for _ in 0..1 + random.below(3) {
            // Mostly at the start, where the sizes are.
            let at = if random.below(2) == 0 { random.below(40) } else { random.below(file.len()) };
            damaged[at] = random.next() as u8;
        }
        if let Ok(set) = PathSet::load(&mut &damaged[..], 2, disk) {
            assert!(all(&set).iter().all(|p| p.module < 2 && (1..=set.depth()).contains(&p.offsets.len())));
        }
    }
}

/// Memory that changes while it is read must not lead to a crash.
#[test]
fn memory_that_disappears() {
    struct Failing(Fake, std::sync::atomic::AtomicU32);
    impl Source for Failing {
        fn read(&self, addr: u64, buf: &mut [u8]) -> usize {
            let n = self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n % 3 == 0 { 0 } else { self.0.read(addr, buf) }
        }
    }
    let (case, bases, reach, set) = rich();
    let engine = engine(4);
    let memory = Failing(case.memory, 0.into());
    let control = Control::default();
    let (map, stats) =
        engine.map_pointers(&memory, case.regions.clone(), &case.regions, case.size, reach, &control).unwrap();
    assert!(stats.bytes_failed > 0);
    engine.find_paths(&map, &query(&bases, case.target, DEEP, reach), &control).unwrap();
    let modules = [Some(GAME), Some(LIBRARY)];
    let (good, bad) = engine.check_paths(&memory, &set, &modules, case.size, case.target, &control).unwrap();
    assert_eq!(good.len() + bad.len(), set.len());
}
