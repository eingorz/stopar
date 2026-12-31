//! Results of a scan. They stay on disk; only the rows asked for are unpacked.

use crate::{
    Error,
    cell::{self, BUFFER, CELL, Cover},
    engine::{Control, Region, Worker, cover},
    store::{Blob, Record},
    value::{Encoding, Kind, Value, ValueType},
};
use std::{ops::Range, sync::Arc};

/// Results of one type within a scan. A scan for all types has several.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Lane {
    /// `None` for texts and byte patterns.
    pub kind: Option<Kind>,
    pub step: usize,
    pub width: usize,
}

impl Lane {
    fn len(&self) -> usize {
        CELL / self.step / 64
    }

    /// Words of the bit set of one cell for all lanes together.
    pub fn words(lanes: &[Lane]) -> usize {
        lanes.iter().map(Lane::len).sum()
    }

    /// Each lane with its part of the bit set.
    pub fn ranges(lanes: &[Lane]) -> impl Iterator<Item = (&Lane, Range<usize>)> {
        let mut start = 0;
        lanes.iter().map(move |lane| {
            let range = start..start + lane.len();
            start = range.end;
            (lane, range)
        })
    }
}

/// Results within one cell: which addresses, and the bytes of their values.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Piece {
    pub base: u64,
    pub file: u32,
    pub count: u32,
    pub bits: Record,
    pub data: Record,
}

/// Results that change on their own, in the same order as the pieces they belong to.
#[derive(Debug)]
pub(crate) struct Marks {
    pieces: Vec<Mark>,
    blobs: Arc<Vec<Blob>>,
}

#[derive(Debug)]
pub(crate) struct Mark {
    file: u32,
    count: u32,
    bits: Record,
}

fn unpack(blob: &Blob, record: Record, words: usize, raw: &mut Vec<u8>, bits: &mut Vec<u64>) {
    raw.resize(raw.len().max(words * 8), 0);
    let len = blob.read(record, raw);
    bits.clear();
    bits.extend(raw[..len].as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)));
}

impl Marks {
    pub fn new(pieces: Vec<Mark>, blobs: Arc<Vec<Blob>>) -> Self {
        Self { pieces, blobs }
    }

    /// Writes the marks in `worker.other`.
    pub fn write(worker: &mut Worker) -> Result<Mark, Error> {
        worker.raw.clear();
        worker.raw.extend(worker.other.iter().flat_map(|w| w.to_le_bytes()));
        let count = crate::cell::count(&worker.other) as u32;
        Ok(Mark { file: worker.file as u32, count, bits: worker.writer.append(&worker.raw)? })
    }

    pub fn load(&self, index: usize, raw: &mut Vec<u8>, bits: &mut Vec<u64>) {
        let mark = &self.pieces[index];
        unpack(&self.blobs[mark.file as usize], mark.bits, mark.bits.raw_len() / 8, raw, bits);
    }

    fn count(&self) -> u64 {
        self.pieces.iter().map(|m| u64::from(m.count)).sum()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub addr: u64,
    /// `None` for texts and byte patterns.
    pub kind: Option<Kind>,
    /// Bytes the value takes.
    pub width: usize,
    /// The value at the time of the scan.
    pub value: Value,
    /// Marked as changing on its own.
    pub self_changing: bool,
}

/// Results of one scan. Cloning is cheap, the files are shared.
#[derive(Debug, Clone)]
pub struct ResultSet {
    pub(crate) value_type: ValueType,
    pub(crate) lanes: Vec<Lane>,
    pub(crate) pieces: Arc<Vec<Piece>>,
    pub(crate) blobs: Arc<Vec<Blob>>,
    pub(crate) noise: Option<Arc<Marks>>,
    pub(crate) count: u64,
}

impl ResultSet {
    pub(crate) fn new(
        value_type: ValueType,
        lanes: Vec<Lane>,
        pieces: Vec<Piece>,
        blobs: Arc<Vec<Blob>>,
        noise: Option<Arc<Marks>>,
    ) -> Self {
        let count = pieces.iter().map(|p| u64::from(p.count)).sum();
        Self { value_type, lanes, pieces: Arc::new(pieces), blobs, noise, count }
    }

    pub fn value_type(&self) -> ValueType {
        self.value_type
    }

    /// Number of results, including those that change on their own.
    pub fn len(&self) -> u64 {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Number of results marked as changing on their own.
    pub fn self_changing(&self) -> u64 {
        self.noise.as_ref().map_or(0, |marks| marks.count())
    }

    /// The same results without marks.
    pub fn without_marks(&self) -> Self {
        Self { noise: None, ..self.clone() }
    }

    pub fn disk_size(&self) -> u64 {
        let own = |blobs: &Arc<Vec<Blob>>| blobs.iter().map(Blob::size).sum::<u64>();
        let marks = self.noise.as_ref().filter(|m| !Arc::ptr_eq(&m.blobs, &self.blobs));
        own(&self.blobs) + marks.map_or(0, |m| own(&m.blobs))
    }

    pub(crate) fn load_bits(&self, piece: &Piece, raw: &mut Vec<u8>, bits: &mut Vec<u64>) {
        unpack(&self.blobs[piece.file as usize], piece.bits, Lane::words(&self.lanes), raw, bits);
    }

    /// Puts values of the candidates in `worker.bits` to their offsets in `worker.old`. The bits
    /// must be those of this piece.
    pub(crate) fn load_data(&self, piece: &Piece, worker: &mut Worker) {
        let Worker { cover, bits, spans, raw, old, .. } = worker;
        self.scatter(piece, bits, cover, spans, raw, old);
    }

    fn scatter(
        &self,
        piece: &Piece,
        bits: &[u64],
        covered: &mut Cover,
        spans: &mut Vec<(u32, u32)>,
        raw: &mut Vec<u8>,
        out: &mut [u8],
    ) {
        cover(covered, &self.lanes, bits);
        covered.spans(1, spans);
        raw.resize(raw.len().max(BUFFER), 0);
        self.blobs[piece.file as usize].read(piece.data, raw);
        let mut at = 0;
        for &(from, to) in spans.iter() {
            let len = (to - from) as usize;
            out[from as usize..to as usize].copy_from_slice(&raw[at..at + len]);
            at += len;
        }
    }

    /// Rows `offset..offset + limit`, sorted by address and then by type.
    pub fn rows(&self, hide_self_changing: bool, offset: u64, limit: usize) -> Vec<Row> {
        let mut out = Vec::new();
        let mut skip = offset;
        let mut reader = Reader::default();
        for (index, piece) in self.pieces.iter().enumerate() {
            if out.len() >= limit {
                break;
            }
            let marks = self.noise.as_ref();
            let hidden = if hide_self_changing { marks.map_or(0, |m| m.pieces[index].count) } else { 0 };
            let visible = u64::from(piece.count - hidden);
            if skip >= visible {
                skip -= visible;
                continue;
            }
            reader.open(self, index);
            for (position, lane) in reader.positions(&self.lanes, hide_self_changing) {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                if out.len() >= limit {
                    break;
                }
                out.push(self.row(&reader, piece.base, position, lane));
            }
        }
        out
    }

    /// Number of results in the regions, which are sorted and do not overlap.
    pub fn count_in(&self, regions: &[Region]) -> u64 {
        let mut count = 0;
        self.visit(regions, false, &mut |_, _, _| {
            count += 1;
            true
        });
        count
    }

    /// Which of the [`rows`](Self::rows) is the first one at the address.
    pub fn position(&self, hide_self_changing: bool, addr: u64) -> Option<u64> {
        let end = addr.checked_add(1)?;
        let (mut before, mut found) = (0, false);
        self.visit(&[Region { start: 0, end }], hide_self_changing, &mut |_, base, (position, _)| {
            found = base + position as u64 == addr;
            before += u64::from(!found);
            !found
        });
        found.then_some(before)
    }

    /// Rows in the regions that `keep` accepts, at most `limit` of them. `None` if it was cancelled.
    pub fn filter(
        &self,
        regions: &[Region],
        hide_self_changing: bool,
        limit: usize,
        control: &Control,
        mut keep: impl FnMut(&Row) -> bool,
    ) -> Option<Vec<Row>> {
        let (mut out, mut seen) = (Vec::new(), 0u32);
        self.visit(regions, hide_self_changing, &mut |reader, base, (position, lane)| {
            seen = seen.wrapping_add(1);
            let row = self.row(reader, base, position, lane);
            if keep(&row) {
                out.push(row);
            }
            // Asking for each row would cost more than the rows.
            out.len() < limit && !(seen.is_multiple_of(4096) && control.is_cancelled())
        });
        (!control.is_cancelled()).then_some(out)
    }

    /// Calls `each` for results in the regions until it returns `false`.
    fn visit(&self, regions: &[Region], hide: bool, each: &mut Visitor) {
        let mut reader = Reader::default();
        for (index, piece) in self.pieces.iter().enumerate() {
            let mut inside = cell::wanted(regions, piece.base, 0).into_iter().peekable();
            if inside.peek().is_none() {
                continue;
            }
            reader.open(self, index);
            for (position, lane) in reader.positions(&self.lanes, hide) {
                while inside.next_if(|(_, end)| *end as usize <= position).is_some() {}
                let Some((start, _)) = inside.peek() else { break };
                if *start as usize <= position && !each(&reader, piece.base, (position, lane)) {
                    return;
                }
            }
        }
    }

    fn row(&self, reader: &Reader, base: u64, position: usize, lane: usize) -> Row {
        Row {
            addr: base + position as u64,
            kind: self.lanes[lane].kind,
            width: self.lanes[lane].width,
            value: self.value(lane, &reader.data[position..]),
            self_changing: reader.marked(&self.lanes, position, lane),
        }
    }

    fn value(&self, lane: usize, data: &[u8]) -> Value {
        let lane = &self.lanes[lane];
        decode(self.value_type, lane.kind, &data[..lane.width])
    }

    /// Values this scan stored for rows of a later one; `None` where it has no such result.
    pub fn values_at(&self, rows: &[Row]) -> Vec<Option<Value>> {
        let mut reader = Reader::default();
        let mut open = None;
        rows.iter()
            .map(|row| {
                let base = row.addr / CELL as u64 * CELL as u64;
                let index = self.pieces.binary_search_by_key(&base, |p| p.base).ok()?;
                if open != Some(index) {
                    reader.open(self, index);
                    open = Some(index);
                }
                let at = (row.addr - base) as usize;
                let (lane, (found, range)) =
                    Lane::ranges(&self.lanes).enumerate().find(|(_, (l, _))| l.kind == row.kind)?;
                let bit = at.is_multiple_of(found.step).then_some(at / found.step)?;
                (reader.bits[range.start + bit / 64] >> (bit % 64) & 1 == 1)
                    .then(|| self.value(lane, &reader.data[at..]))
            })
            .collect()
    }
}

/// Turns bytes into a value of the type searched for.
pub(crate) fn decode(value_type: ValueType, kind: Option<Kind>, bytes: &[u8]) -> Value {
    match (kind, value_type) {
        (Some(kind), _) => kind.decode(bytes),
        (None, ValueType::Text { encoding: Encoding::Utf8, .. }) => {
            Value::Text(String::from_utf8_lossy(bytes).into_owned())
        }
        (None, ValueType::Text { encoding: Encoding::Utf16, .. }) => {
            let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect();
            Value::Text(String::from_utf16_lossy(&units))
        }
        _ => Value::Bytes(bytes.to_vec()),
    }
}

impl Row {
    /// Turns bytes read later from the same address into a value of the same type.
    pub fn decode(&self, value_type: ValueType, bytes: &[u8]) -> Option<Value> {
        (bytes.len() == self.width).then(|| decode(value_type, self.kind, bytes))
    }
}

/// Gets the piece, its base, and the offset and lane of a result; returns whether to go on.
type Visitor<'a> = dyn FnMut(&Reader, u64, (usize, usize)) -> bool + 'a;

/// One unpacked piece.
#[derive(Default)]
struct Reader {
    bits: Vec<u64>,
    marks: Vec<u64>,
    data: Vec<u8>,
    raw: Vec<u8>,
    spans: Vec<(u32, u32)>,
}

impl Reader {
    fn open(&mut self, set: &ResultSet, index: usize) {
        let piece = &set.pieces[index];
        self.data.resize(BUFFER, 0);
        set.load_bits(piece, &mut self.raw, &mut self.bits);
        set.scatter(piece, &self.bits, &mut Cover::new(), &mut self.spans, &mut self.raw, &mut self.data);
        match &set.noise {
            Some(marks) => marks.load(index, &mut self.raw, &mut self.marks),
            None => {
                self.marks.clear();
                self.marks.resize(self.bits.len(), 0);
            }
        }
    }

    fn marked(&self, lanes: &[Lane], position: usize, lane: usize) -> bool {
        let (found, range) = Lane::ranges(lanes).nth(lane).unwrap();
        let bit = position / found.step;
        self.marks[range.start + bit / 64] >> (bit % 64) & 1 == 1
    }

    /// Offsets of results with the index of their lane, sorted by both.
    fn positions(&self, lanes: &[Lane], hide_marked: bool) -> impl Iterator<Item = (usize, usize)> {
        let mut heads: Vec<_> = Lane::ranges(lanes)
            .map(|(lane, range)| {
                let words = self.bits[range.clone()].iter().zip(&self.marks[range]);
                let step = lane.step;
                words
                    .enumerate()
                    .flat_map(move |(index, (bits, marks))| {
                        let mut left = if hide_marked { bits & !marks } else { *bits };
                        std::iter::from_fn(move || {
                            let bit = (left != 0).then(|| left.trailing_zeros() as usize)?;
                            left &= left - 1;
                            Some((index * 64 + bit) * step)
                        })
                    })
                    .peekable()
            })
            .collect();
        std::iter::from_fn(move || {
            let next = heads.iter_mut().enumerate().filter_map(|(lane, head)| Some((*head.peek()?, lane))).min()?;
            heads[next.1].next();
            Some(next)
        })
    }
}
