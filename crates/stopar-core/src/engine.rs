//! Runs scans on several threads and writes their results to temporary files.

use crate::{
    Error, Source,
    cell::{self, Amount, BUFFER, Cover, Span},
    compare::{Compare, FloatMatch, Test, keep_matching, keep_patterns, prepare},
    results::{Lane, Marks, Piece, ResultSet},
    store::{Blob, Disk, Writer},
    value::{InputError, Kind, ValueType},
};
use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub start: u64,
    pub end: u64,
}

/// Sorts regions and joins those that touch, so that values across their border are found.
pub fn merge_regions(mut regions: Vec<Region>) -> Vec<Region> {
    regions.retain(|r| r.start < r.end);
    regions.sort_by_key(|r| r.start);
    let mut out: Vec<Region> = Vec::new();
    for region in regions {
        match out.last_mut() {
            Some(last) if region.start <= last.end => last.end = last.end.max(region.end),
            _ => out.push(region),
        }
    }
    out
}

/// Progress of a running scan and its cancel switch, shared with whoever started it.
#[derive(Debug, Default)]
pub struct Control {
    cancelled: Mutex<bool>,
    wake: Condvar,
    stop: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
    found: AtomicU64,
    /// Which part of the whole the running step is, for work that has several.
    part: Mutex<Option<(f32, f32)>>,
}

impl Control {
    /// What runs next moves the progress only between these two values.
    pub fn part(&self, from: f32, to: f32) {
        // Emptied first, so that the progress never jumps ahead.
        self.done.store(0, Relaxed);
        *self.part.lock().unwrap() = Some((from, to));
    }

    pub fn cancel(&self) {
        *self.cancelled.lock().unwrap() = true;
        self.stop.store(true, Relaxed);
        self.wake.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.stop.load(Relaxed)
    }

    /// From 0 to 1.
    pub fn progress(&self) -> f32 {
        let total = self.total.load(Relaxed);
        let done = if total == 0 { 0.0 } else { (self.done.load(Relaxed) as f32 / total as f32).min(1.0) };
        let (from, to) = self.part.lock().unwrap().unwrap_or((0.0, 1.0));
        from + (to - from) * done
    }

    pub(crate) fn advance(&self, by: u64) {
        self.done.fetch_add(by, Relaxed);
    }

    pub(crate) fn reach(&self, done: u64) {
        self.done.fetch_max(done, Relaxed);
    }

    pub(crate) fn add_found(&self, count: u64) {
        self.found.fetch_add(count, Relaxed);
    }

    /// Results found so far.
    pub fn found(&self) -> u64 {
        self.found.load(Relaxed)
    }

    fn begin(&self, total: u64) {
        self.done.store(0, Relaxed);
        self.total.store(total, Relaxed);
        self.found.store(0, Relaxed);
    }

    /// Sleeps, but not past a cancellation.
    fn sleep(&self, time: Duration) -> Result<(), Error> {
        let guard = self.cancelled.lock().unwrap();
        let (guard, _) = self.wake.wait_timeout_while(guard, time, |cancelled| !*cancelled).unwrap();
        if *guard { Err(Error::Cancelled) } else { Ok(()) }
    }
}

/// What a scan read. A target that keeps running may unmap memory at any time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub bytes_read: u64,
    pub bytes_failed: u64,
    /// The first few ranges that could not be read.
    pub failed: Vec<Region>,
    /// Earlier results dropped because their memory cannot be read any more.
    pub lost: u64,
}

const LISTED_FAILURES: usize = 16;

impl Stats {
    fn fail(&mut self, start: u64, end: u64) {
        if let Some(last) = self.failed.last_mut().filter(|last| last.end == start) {
            last.end = end;
        } else if self.failed.len() < LISTED_FAILURES {
            self.failed.push(Region { start, end });
        }
    }

    fn add(&mut self, amount: Amount) {
        self.bytes_read += amount.read;
        self.bytes_failed += amount.failed;
    }

    fn merge(&mut self, other: Stats) {
        self.bytes_read += other.bytes_read;
        self.bytes_failed += other.bytes_failed;
        self.lost += other.lost;
        self.failed = merge_regions([std::mem::take(&mut self.failed), other.failed].concat());
        self.failed.truncate(LISTED_FAILURES);
    }
}

/// A checked and prepared comparison.
#[derive(Debug, Clone)]
pub struct Query {
    value_type: ValueType,
    lanes: Vec<Lane>,
    /// One for each lane; `None` drops all results of that type.
    tests: Vec<Option<Test>>,
    unchanged_for: Option<Duration>,
}

impl Query {
    /// `step` is the alignment of addresses; by default it follows from the type.
    pub fn first(
        value_type: ValueType,
        step: Option<usize>,
        compare: &Compare,
        float_match: FloatMatch,
    ) -> Result<Self, InputError> {
        let kinds = match &value_type {
            ValueType::Number(kind) => std::slice::from_ref(kind),
            _ => &Kind::ALL,
        };
        let tests = prepare(&value_type, kinds, compare, float_match, true)?;
        let mut lanes = lanes(&value_type, step)?;
        if let Some(Test::Pattern(pattern)) = &tests[0] {
            lanes[0].width = pattern.len();
        }
        // Impossible types are left out for good.
        let (lanes, tests) = lanes.into_iter().zip(tests).filter(|(_, test)| test.is_some()).unzip();
        Ok(Self { value_type, lanes, tests, unchanged_for: None })
    }

    /// A comparison that narrows down `set`.
    pub fn next(set: &ResultSet, compare: &Compare, float_match: FloatMatch) -> Result<Self, InputError> {
        let mut lanes = set.lanes.clone();
        let kinds: Vec<Kind> = lanes.iter().filter_map(|l| l.kind).collect();
        let tests = prepare(&set.value_type, &kinds, compare, float_match, false)?;
        if let Some(Test::Pattern(pattern)) = &tests[0] {
            lanes[0].width = pattern.len();
        }
        let unchanged_for = if let Compare::UnchangedFor(time) = compare { Some(*time) } else { None };
        Ok(Self { value_type: set.value_type, lanes, tests, unchanged_for })
    }
}

/// Lanes of a type before the comparison is known.
pub(crate) fn lanes(value_type: &ValueType, step: Option<usize>) -> Result<Vec<Lane>, InputError> {
    if let Some(step) = step.filter(|s| !s.is_power_of_two() || *s > 4096) {
        return Err(InputError::BadStep(step));
    }
    let lane = |kind: Kind| Lane { kind: Some(kind), step: step.unwrap_or(kind.default_step()), width: kind.size() };
    Ok(match value_type {
        ValueType::Number(kind) => vec![lane(*kind)],
        ValueType::All => Kind::ALL.map(lane).to_vec(),
        ValueType::Text { .. } | ValueType::Bytes => vec![Lane { kind: None, step: step.unwrap_or(1), width: 0 }],
    })
}

/// Applies a test to one lane of candidates.
pub(crate) fn keep(lane: &Lane, test: &Test, new: &[u8], old: &[u8], bits: &mut [u64]) {
    match lane.kind {
        Some(kind) => keep_matching(kind, test, new, old, bits, lane.step),
        None => keep_patterns(test, lane.width, new, old, bits, lane.step),
    }
}

/// Buffers of one thread, reused for every cell.
pub(crate) struct Worker {
    pub new: Vec<u8>,
    pub old: Vec<u8>,
    pub bits: Vec<u64>,
    pub other: Vec<u64>,
    pub cover: Cover,
    pub valid: Vec<Span>,
    pub spans: Vec<Span>,
    pub raw: Vec<u8>,
    pub writer: Writer,
    pub file: usize,
    pub stats: Stats,
}

impl Worker {
    fn new(disk: &Arc<Disk>, file: usize) -> Self {
        Self {
            new: vec![0; BUFFER],
            old: vec![0; BUFFER],
            bits: Vec::new(),
            other: Vec::new(),
            cover: Cover::new(),
            valid: Vec::new(),
            spans: Vec::new(),
            raw: Vec::new(),
            writer: Writer::new(disk),
            file,
            stats: Stats::default(),
        }
    }

    /// Reads `self.spans` into `self.new`.
    pub fn read(&mut self, source: &impl Source, base: u64) {
        let stats = &mut self.stats;
        let failed = |from, to| stats.fail(from, to);
        let amount = cell::read(source, base, &self.spans, &mut self.new, &mut self.valid, failed);
        self.stats.add(amount);
    }

    /// Writes candidates in `bits` with their values from `data`.
    pub fn write(&mut self, base: u64, lanes: &[Lane], data: Data) -> Result<Piece, Error> {
        let count = cell::count(&self.bits) as u32;
        self.raw.clear();
        self.raw.extend(self.bits.iter().flat_map(|w| w.to_le_bytes()));
        let bits = self.writer.append(&self.raw)?;
        cover(&mut self.cover, lanes, &self.bits);
        self.cover.spans(1, &mut self.spans);
        self.raw.clear();
        let data = if data == Data::New { &self.new } else { &self.old };
        for &(from, to) in &self.spans {
            self.raw.extend_from_slice(&data[from as usize..to as usize]);
        }
        Ok(Piece { base, file: self.file as u32, count, bits, data: self.writer.append(&self.raw)? })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Data {
    New,
    Old,
}

pub(crate) fn cover(cover: &mut Cover, lanes: &[Lane], bits: &[u64]) {
    cover.clear();
    for (lane, range) in Lane::ranges(lanes) {
        cover.add(&bits[range], lane.step, lane.width);
    }
}

/// Runs scans. The target is never stopped; it only shares the CPU with the threads used here.
#[derive(Debug, Clone)]
pub struct Engine {
    pub disk: Arc<Disk>,
    pub threads: usize,
    /// Called on each scanning thread, for example to lower its priority.
    pub thread_start: fn(),
}

/// How often values are checked while watching for changes.
const WATCH_INTERVAL: Duration = Duration::from_millis(100);

pub(crate) type Output<T> = (Vec<T>, Arc<Vec<Blob>>, Stats);

impl Engine {
    pub fn new(disk: Arc<Disk>, threads: usize) -> Self {
        Self { disk, threads: threads.max(1), thread_start: || {} }
    }

    /// Calls `work` for each index on all threads and returns the outputs in order.
    pub(crate) fn run<T: Send>(
        &self,
        control: &Control,
        count: usize,
        work: impl Fn(&mut Worker, usize) -> Result<Option<T>, Error> + Sync,
    ) -> Result<Output<T>, Error> {
        let (next, failed) = (AtomicUsize::new(0), AtomicBool::new(false));
        let one_thread = |file: usize| {
            (self.thread_start)();
            let mut worker = Worker::new(&self.disk, file);
            let mut out = Vec::new();
            let result = loop {
                if control.is_cancelled() {
                    break Err(Error::Cancelled);
                }
                let index = next.fetch_add(1, Relaxed);
                if index >= count || failed.load(Relaxed) {
                    break Ok(());
                }
                match work(&mut worker, index) {
                    Ok(item) => out.extend(item.map(|item| (index, item))),
                    Err(e) => break Err(e),
                }
            };
            if let Err(e) = result {
                failed.store(true, Relaxed);
                return Err(e);
            }
            Ok((out, worker.writer.finish()?, worker.stats))
        };
        let threads = self.threads.min(count.max(1));
        let results: Vec<_> = thread::scope(|scope| {
            let handles: Vec<_> = (0..threads).map(|file| scope.spawn(move || one_thread(file))).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
        });
        let (mut items, mut blobs, mut stats) = (Vec::new(), Vec::new(), Stats::default());
        for result in results {
            let (out, blob, part) = result?;
            items.extend(out);
            blobs.push(blob);
            stats.merge(part);
        }
        items.sort_unstable_by_key(|(index, _)| *index);
        Ok((items.into_iter().map(|(_, item)| item).collect(), Arc::new(blobs), stats))
    }

    /// First scan over `regions`.
    pub fn first(
        &self,
        source: &impl Source,
        regions: Vec<Region>,
        query: &Query,
        control: &Control,
    ) -> Result<(ResultSet, Stats), Error> {
        let regions = merge_regions(regions);
        let cells = cell::cells(&regions);
        control.begin(cells.len() as u64);
        let lanes = &query.lanes;
        let tail = lanes.iter().map(|l| l.width).max().unwrap_or(1) - 1;
        let (pieces, blobs, stats) = self.run(control, cells.len(), |w, index| {
            let base = cells[index];
            w.spans = cell::wanted(&regions, base, tail);
            w.read(source, base);
            w.bits.resize(Lane::words(lanes), 0);
            for ((lane, range), test) in Lane::ranges(lanes).zip(&query.tests) {
                let bits = &mut w.bits[range];
                cell::positions(&w.valid, lane.width, lane.step, bits);
                match test {
                    Some(test) => keep(lane, test, &w.new, &w.new, bits),
                    None => bits.fill(0),
                }
            }
            let found = cell::count(&w.bits);
            control.found.fetch_add(found, Relaxed);
            let piece = if found > 0 { Some(w.write(base, lanes, Data::New)?) } else { None };
            control.done.fetch_add(1, Relaxed);
            Ok(piece)
        })?;
        Ok((ResultSet::new(query.value_type, lanes.clone(), pieces, blobs, None), stats))
    }

    /// Narrows `set` down. Marks of self-changing values are kept.
    pub fn next(
        &self,
        source: &impl Source,
        set: &ResultSet,
        query: &Query,
        control: &Control,
    ) -> Result<(ResultSet, Stats), Error> {
        let Some(time) = query.unchanged_for else {
            control.begin(set.pieces.len() as u64);
            return self.compare_live(source, set, query, control, false);
        };
        control.begin(time.as_millis() as u64);
        let (now, stats) = self.compare_live(source, set, query, control, false)?;
        let changed = self.watch(source, &now, None, time, control)?;
        let set = self.without(&now, &changed, control)?;
        Ok((set, stats))
    }

    /// Watches the results for `time` and marks those that change on their own. The player must
    /// not do anything that changes the wanted value meanwhile. The results stay as they are.
    pub fn mark_self_changing(
        &self,
        source: &impl Source,
        set: &ResultSet,
        time: Duration,
        control: &Control,
    ) -> Result<(ResultSet, Stats), Error> {
        control.begin(time.as_millis() as u64);
        let any = Query {
            value_type: set.value_type,
            lanes: set.lanes.clone(),
            tests: vec![Some(Test::Any); set.lanes.len()],
            unchanged_for: None,
        };
        // Values may have changed since the last scan because of the player, so start afresh.
        let unmarked = ResultSet { noise: None, ..set.clone() };
        let (now, stats) = self.compare_live(source, &unmarked, &any, control, true)?;
        let marks = self.watch(source, &now, set.noise.as_deref(), time, control)?;
        // Nothing was dropped: unreadable results stay until the next scan.
        Ok((ResultSet { noise: Some(Arc::new(marks)), ..set.clone() }, Stats { lost: 0, ..stats }))
    }

    /// `keep_empty` keeps pieces without results, so that they pair up with those of `set`.
    fn compare_live(
        &self,
        source: &impl Source,
        set: &ResultSet,
        query: &Query,
        control: &Control,
        keep_empty: bool,
    ) -> Result<(ResultSet, Stats), Error> {
        let lanes = &query.lanes;
        let relative =
            |test: &Test| !matches!(test, Test::Any | Test::Int { .. } | Test::Float { .. } | Test::Pattern(_));
        let needs_old = query.tests.iter().flatten().any(relative);
        let timed = keep_empty || query.unchanged_for.is_some();
        let (out, blobs, stats) = self.run(control, set.pieces.len(), |w, index| {
            let piece = &set.pieces[index];
            set.load_bits(piece, &mut w.raw, &mut w.bits);
            if needs_old {
                set.load_data(piece, w);
            }
            for ((_, range), test) in Lane::ranges(lanes).zip(&query.tests) {
                if test.is_none() {
                    w.bits[range].fill(0);
                }
            }
            cover(&mut w.cover, lanes, &w.bits);
            // Reading a whole page at once is as fast as a few bytes of it.
            w.cover.spans(4096, &mut w.spans);
            w.read(source, piece.base);
            let before = cell::count(&w.bits);
            w.other.resize(w.bits.len(), 0);
            for (lane, range) in Lane::ranges(lanes) {
                cell::positions(&w.valid, lane.width, lane.step, &mut w.other[range]);
            }
            w.bits.iter_mut().zip(&w.other).for_each(|(bits, valid)| *bits &= valid);
            w.stats.lost += before - cell::count(&w.bits);
            for ((lane, range), test) in Lane::ranges(lanes).zip(&query.tests) {
                if let Some(test) = test {
                    keep(lane, test, &w.new, &w.old, &mut w.bits[range]);
                }
            }
            let found = cell::count(&w.bits);
            control.found.fetch_add(found, Relaxed);
            if !timed {
                control.done.fetch_add(1, Relaxed);
            }
            if found == 0 && !keep_empty {
                return Ok(None);
            }
            let out = w.write(piece.base, lanes, Data::New)?;
            let mark = match &set.noise {
                Some(marks) => {
                    marks.load(index, &mut w.raw, &mut w.other);
                    w.other.iter_mut().zip(&w.bits).for_each(|(mark, bits)| *mark &= bits);
                    Some(Marks::write(w)?)
                }
                None => None,
            };
            Ok(Some((out, mark)))
        })?;
        let (pieces, marks): (Vec<_>, Vec<_>) = out.into_iter().unzip();
        let noise =
            set.noise.is_some().then(|| Arc::new(Marks::new(marks.into_iter().flatten().collect(), blobs.clone())));
        Ok((ResultSet::new(query.value_type, lanes.clone(), pieces, blobs, noise), stats))
    }

    /// Marks results of `now` that differ from their value in it at any check within `time`.
    fn watch(
        &self,
        source: &impl Source,
        now: &ResultSet,
        known: Option<&Marks>,
        time: Duration,
        control: &Control,
    ) -> Result<Marks, Error> {
        let start = Instant::now();
        let mut marks: Option<Marks> = None;
        loop {
            let left = time.saturating_sub(start.elapsed());
            control.sleep(left.min(WATCH_INTERVAL))?;
            // Decided before the check, so the last one comes at the end of the interval.
            let last = start.elapsed() >= time;
            let earlier = marks.as_ref().or(known);
            let (out, blobs, _) = self.run(control, now.pieces.len(), |w, index| {
                let piece = &now.pieces[index];
                match earlier {
                    Some(marks) => marks.load(index, &mut w.raw, &mut w.other),
                    None => {
                        w.other.clear();
                        w.other.resize(Lane::words(&now.lanes), 0);
                    }
                }
                now.load_bits(piece, &mut w.raw, &mut w.bits);
                now.load_data(piece, w);
                w.bits.iter_mut().zip(&w.other).for_each(|(bits, mark)| *bits &= !mark);
                cover(&mut w.cover, &now.lanes, &w.bits);
                w.cover.spans(4096, &mut w.spans);
                w.read(source, piece.base);
                let known = std::mem::take(&mut w.other);
                let mut valid = vec![0; w.bits.len()];
                for (lane, range) in Lane::ranges(&now.lanes) {
                    cell::positions(&w.valid, lane.width, lane.step, &mut valid[range.clone()]);
                    let bits = &mut w.bits[range.clone()];
                    bits.iter_mut().zip(&valid[range]).for_each(|(bits, valid)| *bits &= valid);
                    // Any changed bit counts, so floats are compared as integers.
                    let raw = match lane.width {
                        _ if lane.kind.is_none() => None,
                        1 => Some(Kind::Byte),
                        2 => Some(Kind::Bytes2),
                        4 => Some(Kind::Bytes4),
                        _ => Some(Kind::Bytes8),
                    };
                    keep(&Lane { kind: raw, ..*lane }, &Test::Changed, &w.new, &w.old, bits);
                }
                w.other = known;
                w.other.iter_mut().zip(&w.bits).for_each(|(mark, bits)| *mark |= bits);
                Marks::write(w).map(Some)
            })?;
            marks = Some(Marks::new(out, blobs));
            control.done.store(start.elapsed().as_millis() as u64, Relaxed);
            if last {
                return Ok(marks.unwrap());
            }
        }
    }

    /// `set` without the marked results.
    fn without(&self, set: &ResultSet, marks: &Marks, control: &Control) -> Result<ResultSet, Error> {
        let (out, blobs, _) = self.run(control, set.pieces.len(), |w, index| {
            let piece = &set.pieces[index];
            set.load_bits(piece, &mut w.raw, &mut w.bits);
            set.load_data(piece, w);
            marks.load(index, &mut w.raw, &mut w.other);
            w.bits.iter_mut().zip(&w.other).for_each(|(bits, mark)| *bits &= !mark);
            if cell::count(&w.bits) == 0 {
                return Ok(None);
            }
            let out = w.write(piece.base, &set.lanes, Data::Old)?;
            let Some(noise) = &set.noise else { return Ok(Some((out, None))) };
            noise.load(index, &mut w.raw, &mut w.other);
            w.other.iter_mut().zip(&w.bits).for_each(|(mark, bits)| *mark &= bits);
            Ok(Some((out, Some(Marks::write(w)?))))
        })?;
        let (pieces, kept): (Vec<_>, Vec<_>) = out.into_iter().unzip();
        let noise =
            set.noise.is_some().then(|| Arc::new(Marks::new(kept.into_iter().flatten().collect(), blobs.clone())));
        Ok(ResultSet::new(set.value_type, set.lanes.clone(), pieces, blobs, noise))
    }

    pub(crate) fn begin(&self, control: &Control, total: usize) {
        control.begin(total as u64);
    }

    pub(crate) fn tick(&self, control: &Control, found: u64) {
        control.done.fetch_add(1, Relaxed);
        control.found.fetch_add(found, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_that_touch_become_one() {
        let r = |start, end| Region { start, end };
        assert_eq!(merge_regions(vec![r(30, 40), r(10, 20), r(20, 30), r(50, 50), r(60, 70)]), [r(10, 40), r(60, 70)]);
    }

    #[test]
    fn cancel_interrupts_waiting() {
        let control = Control::default();
        control.cancel();
        let start = Instant::now();
        assert!(matches!(control.sleep(Duration::from_secs(60)), Err(Error::Cancelled)));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
