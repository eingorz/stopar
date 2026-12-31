//! Compares scans with a slow and simple implementation, on random memory with a fixed seed.

use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock, atomic::AtomicU32, atomic::Ordering::Relaxed},
    time::Duration,
};
use stopar_core::{
    Compare::{self, *},
    Control, Disk, Encoding, Engine, Error, FloatMatch, Kind, Query, Region, Relation, ResultSet, Row, Source, Stats,
    Value, ValueType, merge_regions,
};

const CELL: u64 = 256 << 10;
const PAGE: u64 = 4096;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

/// Memory by pages; missing pages cannot be read.
#[derive(Clone)]
struct Pages(BTreeMap<u64, Vec<u8>>);

impl Pages {
    fn byte(&self, addr: u64) -> Option<u8> {
        Some(self.0.get(&(addr / PAGE))?[(addr % PAGE) as usize])
    }

    fn bytes(&self, addr: u64, len: usize) -> Option<Vec<u8>> {
        (addr..addr + len as u64).map(|a| self.byte(a)).collect()
    }

    /// Up to eight bytes, the rest is zero.
    fn number(&self, addr: u64, len: usize) -> Option<[u8; 8]> {
        let mut out = [0; 8];
        let at = (addr % PAGE) as usize;
        if at + len <= PAGE as usize {
            out[..len].copy_from_slice(&self.0.get(&(addr / PAGE))?[at..at + len]);
        } else {
            out[..len].copy_from_slice(&self.bytes(addr, len)?);
        }
        Some(out)
    }

    fn put(&mut self, addr: u64, bytes: &[u8]) {
        for (addr, byte) in (addr..).zip(bytes) {
            if let Some(page) = self.0.get_mut(&(addr / PAGE)) {
                page[(addr % PAGE) as usize] = *byte;
            }
        }
    }
}

struct Fake(RwLock<Pages>);

impl Source for Fake {
    fn read(&self, addr: u64, buf: &mut [u8]) -> usize {
        let pages = self.0.read().unwrap();
        let mut done = 0;
        while done < buf.len() {
            let at = addr + done as u64;
            let Some(page) = pages.0.get(&(at / PAGE)) else { break };
            let part = &page[(at % PAGE) as usize..];
            let len = part.len().min(buf.len() - done);
            buf[done..done + len].copy_from_slice(&part[..len]);
            done += len;
        }
        done
    }
}

/// Two regions that touch, a gap, a region within one cell, holes, and all borders of cells.
fn regions() -> Vec<Region> {
    let r = |start, end| Region { start, end };
    vec![
        r(10 * CELL - 2 * PAGE, 11 * CELL + 3 * PAGE),
        r(11 * CELL + 3 * PAGE, 12 * CELL + PAGE),
        r(20 * CELL + PAGE, 20 * CELL + 2 * PAGE),
        r(20 * CELL + 5 * PAGE, 20 * CELL + 6 * PAGE),
    ]
}

const FLOATS: [f64; 14] =
    [0.0, -0.0, 87.0, 86.5, 87.5, 86.4999, 100.0, 1.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e-42, -87.2, 5e300];

fn put_random_value(random: &mut Random, pages: &mut Pages) {
    let r = random.pick(&merge_regions(regions()));
    let mut addr = r.start + random.next() % (r.end - r.start);
    if random.below(4) == 0 {
        // Values that cross a page or a cell.
        addr = (addr / PAGE * PAGE).max(r.start + PAGE) - random.next() % 8;
    }
    let float = random.pick(&FLOATS);
    match random.below(6) {
        0 => pages.put(addr, &(float as f32).to_le_bytes()),
        1 => pages.put(addr, &float.to_le_bytes()),
        2 => pages.put(addr, &random.pick(&[87i32, 100, -5, 300, i32::MAX, i32::MIN]).to_le_bytes()),
        3 => pages.put(addr, &random.pick(&[87i64, 100, -5, 1 << 40, i64::MIN]).to_le_bytes()),
        4 => pages.put(addr, b"PlayerHealth"),
        _ => pages.put(addr, &"Player".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()),
    }
}

fn memory(random: &mut Random) -> Pages {
    let mut pages = Pages(BTreeMap::new());
    for region in regions() {
        for page in region.start / PAGE..region.end / PAGE {
            let fill = match random.below(3) {
                0 => vec![0; PAGE as usize],
                1 => (0..PAGE).map(|_| random.next() as u8).collect(),
                _ => (0..PAGE).map(|_| random.pick(&[0, 0, 87, 100, 255])).collect(),
            };
            if random.below(12) != 0 {
                pages.0.insert(page, fill);
            }
        }
    }
    for _ in 0..4000 {
        put_random_value(random, &mut pages);
    }
    pages
}

/// The game moves on: values change and a page disappears.
fn advance(random: &mut Random, pages: &mut Pages) {
    let used: Vec<u64> = pages.0.keys().copied().collect();
    for _ in 0..8 {
        let page = pages.0.get_mut(&random.pick(&used)).unwrap();
        for at in (0..PAGE as usize).step_by(4) {
            let old = i32::from_le_bytes(page[at..at + 4].try_into().unwrap());
            let new = old.wrapping_add(random.pick(&[-10, 0, 10]));
            page[at..at + 4].copy_from_slice(&new.to_le_bytes());
        }
    }
    let floats: Vec<(u64, f32)> = {
        let any = |random: &mut Random| random.pick(&used) * PAGE + random.next() % PAGE;
        (0..2000)
            .map(|_| any(random) & !3)
            .map(|a| (a, f32::from_le_bytes(pages.bytes(a, 4).unwrap().try_into().unwrap())))
            .collect()
    };
    for (addr, old) in floats {
        pages.put(addr, &(old + random.pick(&[10.0, 9.7, -10.0])).to_le_bytes());
    }
    for _ in 0..500 {
        put_random_value(random, pages);
    }
    pages.0.remove(&random.pick(&used));
}

/// A number as the reference sees it: either exact or a float that is a NaN or infinite.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Num {
    Int(i128),
    Float(f64),
}

fn load(kind: Kind, bytes: &[u8]) -> Num {
    match kind.decode(bytes) {
        Value::Int(v) => Num::Int(v.into()),
        Value::Float(v) => Num::Float(v.into()),
        Value::Double(v) => Num::Float(v),
        _ => unreachable!(),
    }
}

fn typed(text: &str) -> (f64, usize) {
    (text.parse().unwrap(), text.split_once('.').map_or(0, |(_, d)| d.len()))
}

/// Rounded matching, half away from zero.
fn rounds_to(v: f64, text: &str) -> bool {
    let (wanted, decimals) = typed(text);
    let half = 0.5 / 10f64.powi(decimals as i32);
    let (v, wanted) = if wanted < 0.0 { (-v, -wanted) } else { (v, wanted) };
    if wanted == 0.0 { v.abs() < half } else { v >= wanted - half && v < wanted + half }
}

fn subnormal(kind: Kind, v: f64) -> bool {
    let smallest = if kind == Kind::Float { f32::MIN_POSITIVE.into() } else { f64::MIN_POSITIVE };
    v != 0.0 && v.abs() < smallest
}

/// Typed numbers in these tests are whole or have an exact binary form.
fn number_matches(kind: Kind, compare: &Compare, new: &[u8], old: Option<&[u8]>) -> bool {
    let size = kind.size();
    let same_bits = old.map(|old| new[..size] == old[..size]);
    let old = old.map(|old| load(kind, old));
    // Bytes are unsigned until the user types a negative number.
    let negative = |t: &String| kind == Kind::Byte && typed(t).0 < 0.0;
    let signed = match compare {
        Bigger(t) | Smaller(t) => negative(t),
        Between(a, b) => negative(a) || negative(b),
        _ => false,
    };
    let value = if signed { Num::Int((new[0] as i8).into()) } else { load(kind, new) };
    match (compare, value) {
        (Unknown, _) => true,
        (Exact(t), Num::Int(v)) => {
            let bits = 8 * size as u32;
            let wanted = typed(t).0;
            wanted.fract() == 0.0 && (v - wanted as i128).rem_euclid(1 << bits) == 0 && {
                let w = wanted as i128;
                w >= -(1 << (bits - 1)) && w < 1 << bits
            }
        }
        (Exact(t), Num::Float(v)) => rounds_to(v, t) && !subnormal(kind, v),
        (Bigger(t), Num::Int(v)) => v as f64 > typed(t).0,
        (Bigger(t), Num::Float(v)) => v > typed(t).0 && !subnormal(kind, v),
        (Smaller(t), Num::Int(v)) => (v as f64) < typed(t).0,
        (Smaller(t), Num::Float(v)) => v < typed(t).0 && !subnormal(kind, v),
        (Between(a, b), Num::Int(v)) => v as f64 >= typed(a).0 && v as f64 <= typed(b).0,
        (Between(a, b), Num::Float(v)) => v >= typed(a).0 && v <= typed(b).0 && !subnormal(kind, v),
        (Changed, v) => Some(v) != old && same_bits == Some(false),
        (Unchanged, v) => Some(v) == old || same_bits == Some(true),
        (Increased, v) => difference(v, old.unwrap()) > Some(0.0),
        (Decreased, v) => difference(v, old.unwrap()) < Some(0.0) && difference(v, old.unwrap()).is_some(),
        (IncreasedBy(t), v) => by(v, old.unwrap(), t) || adds_up(kind, old.unwrap(), typed(t).0, v),
        (DecreasedBy(t), v) => by(old.unwrap(), v, t) || adds_up(kind, old.unwrap(), -typed(t).0, v),
        (UnchangedFor(_), _) => unreachable!(),
    }
}

fn difference(new: Num, old: Num) -> Option<f64> {
    match (new, old) {
        (Num::Int(a), Num::Int(b)) => Some((a - b) as f64),
        (Num::Float(a), Num::Float(b)) if a.is_nan() || b.is_nan() => None,
        // Avoids infinity minus infinity.
        (Num::Float(a), Num::Float(b)) => a.partial_cmp(&b).map(|o| o as i32 as f64),
        _ => unreachable!(),
    }
}

fn by(high: Num, low: Num, text: &str) -> bool {
    match (high, low) {
        (Num::Int(a), Num::Int(b)) => a - b == typed(text).0 as i128,
        (Num::Float(a), Num::Float(b)) => (a - b).is_finite() && rounds_to(a - b, text),
        _ => unreachable!(),
    }
}

/// The game computed `old + by` in its own type. With large floats that is not a difference of `by`.
fn adds_up(kind: Kind, old: Num, by: f64, new: Num) -> bool {
    let (Num::Float(old), Num::Float(new)) = (old, new) else { return false };
    let in_type = |v: f64| if kind == Kind::Float { f64::from(v as f32) } else { v };
    (new - old).is_finite() && new != old && (in_type(old + by) == new || in_type(new - old) == by)
}

/// Address, index of the type and the value, sorted.
type Found = Vec<((u64, usize), [u8; 8])>;

struct Reference {
    kinds: Vec<Kind>,
    step: Option<u64>,
}

impl Reference {
    fn first(&self, pages: &Pages, compare: &Compare) -> Found {
        let mut out = Found::new();
        for region in merge_regions(regions()) {
            for addr in region.start..region.end {
                for (index, kind) in self.kinds.iter().enumerate() {
                    let step = self.step.unwrap_or(kind.default_step() as u64);
                    if addr % step != 0 || addr + kind.size() as u64 > region.end {
                        continue;
                    }
                    let Some(bytes) = pages.number(addr, kind.size()) else { continue };
                    if number_matches(*kind, compare, &bytes, None) {
                        out.push(((addr, index), bytes));
                    }
                }
            }
        }
        out
    }

    fn next(&self, pages: &Pages, found: &Found, compare: &Compare) -> Found {
        let live = found.iter().filter_map(|(key, old)| {
            let kind = self.kinds[key.1];
            let new = pages.number(key.0, kind.size())?;
            number_matches(kind, compare, &new, Some(old)).then_some((*key, new))
        });
        live.collect()
    }
}

fn engine(name: &str) -> Engine {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = format!("{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
    Engine::new(Arc::new(Disk::new(stopar_testprogs::run::dir().join(dir), 1 << 30)), 4)
}

fn first(engine: &Engine, fake: &Fake, ty: ValueType, step: Option<usize>, c: &Compare) -> (ResultSet, Stats) {
    let query = Query::first(ty, step, c, FloatMatch::Rounded).unwrap();
    engine.first(fake, regions(), &query, &Control::default()).unwrap()
}

fn next(engine: &Engine, fake: &Fake, set: &ResultSet, c: &Compare) -> (ResultSet, Stats) {
    let query = Query::next(set, c, FloatMatch::Rounded).unwrap();
    engine.next(fake, set, &query, &Control::default()).unwrap()
}

fn assert_same(what: &str, set: &ResultSet, kinds: &[Kind], expected: &Found) {
    let rows = set.rows(false, 0, usize::MAX);
    assert_eq!(rows.len() as u64, set.len(), "{what}: count");
    let key = |r: &Row| (r.addr, kinds.iter().position(|k| Some(*k) == r.kind).unwrap());
    let got: Vec<_> = rows.iter().map(key).collect();
    let wanted: Vec<_> = expected.iter().map(|(key, _)| *key).collect();
    let differs = got.iter().zip(&wanted).position(|(a, b)| a != b);
    assert!(
        differs.is_none() && got.len() == wanted.len(),
        "{what}: {} results, expected {}, first difference {:x?}",
        got.len(),
        wanted.len(),
        differs.map(|i| (got[i], wanted[i], pretty(&expected[i].1)))
    );
    for (row, (key, bytes)) in rows.iter().zip(expected) {
        // Compared as text, because NaN differs from itself.
        assert_eq!(row.value.to_string(), kinds[key.1].decode(bytes).to_string(), "{what}: value at {:x}", key.0);
    }
}

fn pretty(bytes: &[u8]) -> String {
    Value::Bytes(bytes.to_vec()).to_string()
}

fn s(text: &str) -> String {
    text.to_owned()
}

fn scans_match_the_reference(ty: ValueType, kinds: &[Kind]) {
    let mut random = Random(1000 + kinds.len() as u64 * 10 + kinds[0] as u64);
    for round in 0..3 {
        let step = [None, Some(1), Some(8)][round];
        let reference = Reference { kinds: kinds.to_vec(), step: step.map(|s| s as u64) };
        let start = memory(&mut random);
        let engine = engine("numeric");
        let fractional = kinds.iter().any(|k| k.is_float());
        let exact = if fractional { "86.5" } else { "87" };
        let firsts = [
            Unknown,
            Exact(s("87")),
            Exact(s(exact)),
            Exact(s("0")),
            Bigger(s("86")),
            // No byte is below zero, which is an error tested elsewhere.
            Smaller(s(if kinds == [Kind::Byte] { "9" } else { "0" })),
            Between(s("-5"), s("100")),
        ];
        for compare in firsts {
            let what = format!("{ty} step {step:?} {compare:?}");
            let fake = Fake(RwLock::new(start.clone()));
            let mut pages = start.clone();
            let (mut set, stats) = first(&engine, &fake, ty, step, &compare);
            // Impossible types have no lane.
            let mut found = reference.first(&pages, &compare);
            assert_same(&what, &set, kinds, &found);
            let mapped: u64 = merge_regions(regions()).iter().map(|r| r.end - r.start).sum();
            assert_eq!(stats.bytes_read, pages.0.len() as u64 * PAGE, "{what}");
            assert_eq!(stats.bytes_read + stats.bytes_failed, mapped, "{what}");
            let nexts = [
                Changed,
                Unchanged,
                Increased,
                Decreased,
                IncreasedBy(s("10")),
                DecreasedBy(s("10")),
                Exact(s("87")),
                Bigger(s("5")),
            ];
            for _ in 0..3 {
                advance(&mut random, &mut pages);
                *fake.0.write().unwrap() = pages.clone();
                for compare in &nexts {
                    let what = format!("{what}, then {compare:?}");
                    assert_same(
                        &what,
                        &next(&engine, &fake, &set, compare).0,
                        kinds,
                        &reference.next(&pages, &found, compare),
                    );
                }
                // The scan goes on with one of them, so stored values are used again.
                let compare = random.pick(&[&Unchanged, &Changed, &Bigger(s("-10"))]).clone();
                let what = format!("{what}, continued with {compare:?}");
                let lost = found.iter().filter(|((a, k), _)| pages.number(*a, kinds[*k].size()).is_none()).count();
                let (narrowed, stats) = next(&engine, &fake, &set, &compare);
                assert_eq!(stats.lost, lost as u64, "{what}: lost results");
                found = reference.next(&pages, &found, &compare);
                assert_same(&what, &narrowed, kinds, &found);
                set = narrowed;
            }
        }
    }
}

macro_rules! numeric {
    ($($name:ident $kind:ident)+) => {$(
        #[test]
        fn $name() {
            scans_match_the_reference(ValueType::Number(Kind::$kind), &[Kind::$kind]);
        }
    )+};
}
numeric! { byte Byte bytes2 Bytes2 bytes4 Bytes4 bytes8 Bytes8 float Float double Double }

#[test]
fn all_types() {
    scans_match_the_reference(ValueType::All, &Kind::ALL);
}

#[test]
fn patterns_match_the_reference() {
    let mut random = Random(77);
    let engine = engine("patterns");
    let text = |encoding, ignore_case| ValueType::Text { encoding, ignore_case };
    let utf16 = |t: &str| t.encode_utf16().flat_map(u16::to_le_bytes).map(|b| (b, 0xff)).collect::<Vec<(u8, u8)>>();
    let bytes = |t: &[u8]| t.iter().map(|b| (*b, 0xff)).collect::<Vec<_>>();
    let folded: Vec<_> = b"PLAYERhealth".iter().map(|b| (*b, 0xdf)).collect();
    /// Bytes with masks.
    type Expected = Vec<(u8, u8)>;
    let cases: Vec<(ValueType, &str, Expected)> = vec![
        (text(Encoding::Utf8, false), "PlayerHealth", bytes(b"PlayerHealth")),
        (text(Encoding::Utf8, false), "playerhealth", bytes(b"playerhealth")),
        (text(Encoding::Utf8, true), "PLAYERhealth", folded),
        (text(Encoding::Utf16, false), "Player", utf16("Player")),
        (ValueType::Bytes, "50 6C ?? 79", vec![(0x50, 255), (0x6c, 255), (0, 0), (0x79, 255)]),
        (ValueType::Bytes, "?? ?? 57", vec![(0, 0), (0, 0), (0x57, 255)]),
        (ValueType::Bytes, "00 00 00", vec![(0, 255); 3]),
        (ValueType::Bytes, "5? ?7", vec![(0x50, 0xf0), (0x07, 0x0f)]),
        (ValueType::Bytes, "64", vec![(0x64, 255)]),
    ];
    for (ty, typed, pattern) in &cases {
        let mut pages = memory(&mut random);
        let fits = |data: &[u8], p: &[(u8, u8)]| data.iter().zip(p).all(|(d, (b, m))| d & m == b & m);
        let search = |pages: &Pages, p: &[(u8, u8)]| -> Vec<u64> {
            let starts = merge_regions(regions()).into_iter().flat_map(|r| r.start..r.end - p.len() as u64 + 1);
            starts.filter(|a| pages.bytes(*a, p.len()).is_some_and(|d| fits(&d, p))).collect()
        };
        let fake = Fake(RwLock::new(pages.clone()));
        let addresses = |set: &ResultSet| set.rows(false, 0, usize::MAX).iter().map(|r| r.addr).collect::<Vec<_>>();
        let (set, _) = first(&engine, &fake, *ty, None, &Exact(s(typed)));
        let found = search(&pages, pattern);
        assert_eq!(addresses(&set), found, "{typed}");
        let before = pages.clone();
        advance(&mut random, &mut pages);
        *fake.0.write().unwrap() = pages.clone();
        let len = pattern.len();
        let readable = |a: &&u64| pages.bytes(**a, len).is_some();
        let (same, changed): (Vec<u64>, Vec<u64>) =
            found.iter().filter(readable).partition(|a| pages.bytes(**a, len) == before.bytes(**a, len));
        assert_eq!(addresses(&next(&engine, &fake, &set, &Unchanged).0), same, "{typed} unchanged");
        assert_eq!(addresses(&next(&engine, &fake, &set, &Changed).0), changed, "{typed} changed");
        let still: Vec<u64> =
            found.iter().filter(readable).filter(|a| fits(&pages.bytes(**a, len).unwrap(), pattern)).copied().collect();
        assert_eq!(addresses(&next(&engine, &fake, &set, &Exact(s(typed))).0), still, "{typed} again");
    }
}

/// Patterns of the longest allowed size, right across the border of two cells.
#[test]
fn longest_pattern_crosses_cells() {
    let mut random = Random(5);
    let mut pages = memory(&mut random);
    for page in 11 * CELL / PAGE - 2..11 * CELL / PAGE + 2 {
        pages.0.insert(page, vec![0; PAGE as usize]);
    }
    let long: String = (0..4096).map(|i| char::from(b'a' + (i * i % 23) as u8)).collect();
    let addr = 11 * CELL - 1;
    pages.put(addr, long.as_bytes());
    let fake = Fake(RwLock::new(pages));
    let ty = ValueType::Text { encoding: Encoding::Utf8, ignore_case: false };
    let engine = engine("long");
    let (set, _) = first(&engine, &fake, ty, None, &Exact(long.clone()));
    let rows = set.rows(false, 0, 10);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].addr, rows[0].value.clone()), (addr, Value::Text(long.clone())));
    // A shorter and then a longer text at the same address.
    let (set, _) = next(&engine, &fake, &set, &Exact(long[..10].into()));
    assert_eq!(set.rows(false, 0, 10)[0].value, Value::Text(long[..10].into()));
    let (set, _) = next(&engine, &fake, &set, &Exact(long));
    assert_eq!(set.len(), 1);
}

#[test]
fn rows_can_be_read_from_anywhere() {
    let mut random = Random(9);
    let fake = Fake(RwLock::new(memory(&mut random)));
    let engine = engine("rows");
    let (set, _) = first(&engine, &fake, ValueType::All, None, &Exact(s("87")));
    let all = set.rows(false, 0, usize::MAX);
    assert!(all.len() > 1000);
    assert!(all.windows(2).all(|w| (w[0].addr, w[0].kind.map(|k| k as u8)) < (w[1].addr, w[1].kind.map(|k| k as u8))));
    for _ in 0..200 {
        let (offset, limit) = (random.below(all.len() + 5), random.below(50));
        let end = (offset + limit).min(all.len());
        assert_eq!(set.rows(false, offset as u64, limit), all.get(offset..end).unwrap_or_default());
    }
    let values: Vec<_> = all.iter().map(|r| Some(r.value.clone())).collect();
    assert_eq!(set.values_at(&all), values);
    let (floats, _) = first(&engine, &fake, ValueType::Number(Kind::Float), None, &Exact(s("87")));
    assert!(floats.values_at(&all).iter().zip(&all).all(|(v, r)| v.is_some() == (r.kind == Some(Kind::Float))));
}

#[test]
fn filters_and_counts_match_the_rows() {
    let mut random = Random(11);
    let fake = Fake(RwLock::new(memory(&mut random)));
    let engine = engine("filter");
    let (set, _) = first(&engine, &fake, ValueType::All, None, &Exact(s("87")));
    let all = set.rows(false, 0, usize::MAX);
    let everything = [Region { start: 0, end: u64::MAX }];
    let control = Control::default();
    for _ in 0..50 {
        let from = 10 * CELL - 2 * PAGE + random.next() % (3 * CELL);
        let middle = from + random.next() % CELL;
        let ranges = merge_regions(vec![
            Region { start: from, end: middle },
            Region { start: middle + 100, end: middle + 100 + random.next() % CELL },
            Region { start: 20 * CELL, end: 21 * CELL },
        ]);
        let inside: Vec<_> =
            all.iter().filter(|r| ranges.iter().any(|g| (g.start..g.end).contains(&r.addr))).cloned().collect();
        assert_eq!(set.count_in(&ranges), inside.len() as u64);
        let floats = |r: &Row| r.kind == Some(Kind::Float);
        let expected: Vec<_> = inside.into_iter().filter(floats).take(40).collect();
        assert_eq!(set.filter(&ranges, false, 40, &control, floats), Some(expected));
    }
    assert_eq!(set.filter(&everything, false, usize::MAX, &control, |_| true).unwrap(), all);
    assert_eq!(set.count_in(&[]), 0);
    control.cancel();
    assert_eq!(set.filter(&everything, false, usize::MAX, &control, |_| true), None);
}

#[test]
fn snapshots_can_be_read_back() {
    let mut random = Random(12);
    let pages = memory(&mut random);
    let engine = engine("read-back");
    let fake = Fake(RwLock::new(pages.clone()));
    let (snapshot, _) = engine.snapshot(&fake, regions(), &Control::default()).unwrap();
    let mut addresses: Vec<u64> = (0..500).map(|_| 9 * CELL + random.next() % (12 * CELL)).collect();
    // Across the border of two cells and next to missing pages.
    addresses.extend([11 * CELL - 3, 11 * CELL, 12 * CELL + PAGE - 4, 12 * CELL + PAGE - 3]);
    addresses.sort();
    let inside = |addr: u64| merge_regions(regions()).iter().any(|r| r.start <= addr && addr + 4 <= r.end);
    let expected: Vec<_> = addresses.iter().map(|&a| pages.bytes(a, 4).filter(|_| inside(a))).collect();
    assert_eq!(snapshot.read(&addresses, 4), expected);
}

#[test]
fn snapshot_groups_match_the_reference() {
    let mut random = Random(4242);
    for (before, after) in [(1, 1), (3, 2), (1, 3), (2, 1)] {
        let engine = engine("groups");
        let mut pages = memory(&mut random);
        let mut taken = Vec::new();
        for _ in 0..before + after {
            let fake = Fake(RwLock::new(pages.clone()));
            let (snapshot, stats) = engine.snapshot(&fake, regions(), &Control::default()).unwrap();
            assert_eq!(snapshot.len(), pages.0.len() as u64 * PAGE);
            assert_eq!(stats.bytes_read, snapshot.len());
            taken.push((pages.clone(), Arc::new(snapshot)));
            advance(&mut random, &mut pages);
        }
        let snapshots: Vec<_> = taken.iter().map(|(_, s)| s.clone()).collect();
        for (ty, kinds, step) in [
            (ValueType::Number(Kind::Float), vec![Kind::Float], None),
            (ValueType::Number(Kind::Double), vec![Kind::Double], Some(1)),
            (ValueType::All, Kind::ALL.to_vec(), None),
        ] {
            for (relation, compare) in
                [(Relation::Different, Changed), (Relation::Higher, Increased), (Relation::Lower, Decreased)]
            {
                let what = format!("{before}+{after} {ty} {relation:?}");
                let (left, right) = snapshots.split_at(before);
                let result = engine.compare(left, right, ty, step, relation, &Control::default()).unwrap();
                let (mut old, mut new, mut unstable) = (Found::new(), Found::new(), 0);
                let reference = Reference { kinds: kinds.clone(), step: step.map(|s| s as u64) };
                for (key, bytes) in reference.first(&taken[0].0, &Unknown) {
                    let kind = kinds[key.1];
                    let Some(values) =
                        taken.iter().map(|(p, _)| p.number(key.0, kind.size())).collect::<Option<Vec<_>>>()
                    else {
                        continue;
                    };
                    let (a, b) = values.split_at(before);
                    let same =
                        |group: &[[u8; 8]]| group.iter().all(|v| number_matches(kind, &Unchanged, v, Some(&group[0])));
                    if !same(a) || !same(b) {
                        unstable += 1;
                    } else if number_matches(kind, &compare, &b[0], Some(&a[0])) {
                        old.push((key, bytes));
                        new.push((key, b[0]));
                    }
                }
                assert_same(&what, &result.before, &kinds, &old);
                assert_same(&what, &result.after, &kinds, &new);
                assert_eq!(result.unstable, unstable, "{what}: unstable");
            }
        }
    }
}

#[test]
fn self_changing_results_are_marked_and_marks_survive_the_next_scan() {
    let base = 10 * CELL;
    let mut pages = Pages(BTreeMap::new());
    for region in regions() {
        (region.start / PAGE..region.end / PAGE).for_each(|p| drop(pages.0.insert(p, vec![0; PAGE as usize])));
    }
    let quiet = [base, base + 400, 20 * CELL + PAGE];
    let noisy = [base + 4, 11 * CELL + 8];
    for addr in quiet.iter().chain(&noisy) {
        pages.put(*addr, &100i32.to_le_bytes());
    }
    let fake = Fake(RwLock::new(pages));
    let engine = engine("noise");
    let (set, _) = first(&engine, &fake, ValueType::Number(Kind::Bytes4), None, &Exact(s("100")));
    let done = AtomicU32::new(0);
    let marked = std::thread::scope(|scope| {
        let (writer, done) = (&fake, &done);
        scope.spawn(move || {
            let mut value = 100i32;
            while done.load(Relaxed) == 0 {
                value = 100 + (value + 1) % 7;
                noisy.iter().for_each(|a| writer.0.write().unwrap().put(*a, &value.to_le_bytes()));
                std::thread::sleep(Duration::from_millis(3));
            }
            noisy.iter().for_each(|a| writer.0.write().unwrap().put(*a, &100i32.to_le_bytes()));
        });
        let time = Duration::from_millis(400);
        let marked = engine.mark_self_changing(&fake, &set, time, &Control::default()).unwrap().0;
        done.store(1, Relaxed);
        marked
    });
    let addresses = |set: &ResultSet, hide| set.rows(hide, 0, 99).iter().map(|r| r.addr).collect::<Vec<_>>();
    let everything = [quiet[0], noisy[0], quiet[1], noisy[1], quiet[2]];
    assert_eq!((marked.len(), marked.self_changing()), (5, 2));
    assert_eq!(addresses(&marked, true), quiet);
    assert_eq!(addresses(&marked, false), everything);
    assert_eq!(marked.rows(true, 1, 1)[0].addr, quiet[1]);
    // Watching again while nothing happens keeps the marks.
    let again = engine.mark_self_changing(&fake, &marked, Duration::ZERO, &Control::default()).unwrap().0;
    assert_eq!(addresses(&again, true), quiet);
    fake.0.write().unwrap().put(quiet[1], &5i32.to_le_bytes());
    let (narrowed, _) = next(&engine, &fake, &marked, &Exact(s("100")));
    assert_eq!((narrowed.len(), narrowed.self_changing()), (4, 2));
    assert_eq!(addresses(&narrowed, true), [quiet[0], quiet[2]]);
    assert_eq!(addresses(&narrowed.without_marks(), true).len(), 4);
}

#[test]
fn unchanged_for_drops_values_that_change_and_return() {
    let mut pages = Pages(BTreeMap::new());
    pages.0.insert(16, vec![0; PAGE as usize]);
    let fake = Fake(RwLock::new(pages));
    let engine = engine("watch");
    let regions = vec![Region { start: 16 * PAGE, end: 17 * PAGE }];
    let query = Query::first(ValueType::Number(Kind::Bytes4), None, &Unknown, FloatMatch::Rounded).unwrap();
    let (set, _) = engine.first(&fake, regions, &query, &Control::default()).unwrap();
    let set = std::thread::scope(|scope| {
        let fake = &fake;
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            fake.0.write().unwrap().put(16 * PAGE + 8, &[1]);
            std::thread::sleep(Duration::from_millis(400));
            fake.0.write().unwrap().put(16 * PAGE + 8, &[0]);
        });
        next(&engine, fake, &set, &UnchangedFor(Duration::from_millis(1000))).0
    });
    assert_eq!(set.len(), 1023);
    assert!(set.rows(false, 0, 2000).iter().all(|r| r.addr != 16 * PAGE + 8 && r.value == Value::Int(0)));
}

#[test]
fn limit_and_cancel_leave_no_space_taken() {
    let mut random = Random(3);
    let fake = Fake(RwLock::new(memory(&mut random)));
    let engine = engine("limit");
    engine.disk.set_limit(20_000);
    let query = Query::first(ValueType::All, None, &Unknown, FloatMatch::Rounded).unwrap();
    let control = Control::default();
    let error = engine.first(&fake, regions(), &query, &control).unwrap_err();
    assert!(matches!(error, Error::DiskLimit { limit: 20_000 }), "{error}");
    assert_eq!(engine.disk.used(), 0);
    engine.disk.set_limit(1 << 30);
    let (set, _) = engine.first(&fake, regions(), &query, &control).unwrap();
    assert_eq!(control.progress(), 1.0);
    assert_eq!(engine.disk.used(), set.disk_size());
    control.cancel();
    let changed = Query::next(&set, &Changed, FloatMatch::Rounded).unwrap();
    assert!(matches!(engine.next(&fake, &set, &changed, &control), Err(Error::Cancelled)));
    assert!(matches!(engine.snapshot(&fake, regions(), &control), Err(Error::Cancelled)));
    assert_eq!(engine.disk.used(), set.disk_size());
    drop(set);
    assert_eq!(engine.disk.used(), 0);
}
