//! Comparisons: what the user asked for, translated for each value type, and the loops that check it.

use crate::value::{InputError, Kind, Number, Pattern, ValueType};
use std::{fmt, time::Duration};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compare {
    Exact(String),
    Bigger(String),
    Smaller(String),
    /// Both ends included.
    Between(String, String),
    /// Unknown initial value: keeps every address.
    Unknown,
    /// Keeps all that can be read, with the values there are now. Later scans compare with them.
    Now,
    Increased,
    Decreased,
    IncreasedBy(String),
    DecreasedBy(String),
    Changed,
    Unchanged,
    /// Same as after the previous scan, and stays the same while being watched.
    UnchangedFor(Duration),
}

impl fmt::Display for Compare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Compare::Exact(v) => write!(f, "Exact {v}"),
            Compare::Bigger(v) => write!(f, "Bigger than {v}"),
            Compare::Smaller(v) => write!(f, "Smaller than {v}"),
            Compare::Between(a, b) => write!(f, "Between {a} and {b}"),
            Compare::Unknown => write!(f, "Unknown value"),
            Compare::Increased => write!(f, "Increased"),
            Compare::Decreased => write!(f, "Decreased"),
            Compare::IncreasedBy(v) => write!(f, "Increased by {v}"),
            Compare::DecreasedBy(v) => write!(f, "Decreased by {v}"),
            Compare::Now => write!(f, "Values now"),
            Compare::Changed => write!(f, "Changed"),
            Compare::Unchanged => write!(f, "Unchanged"),
            Compare::UnchangedFor(time) => write!(f, "Unchanged for {} s", time.as_secs_f64()),
        }
    }
}

/// How a typed number matches a stored float.
///
/// `Rounded` and `Truncated` skip subnormal floats: nearly all of them are small integers that
/// would otherwise flood a search for 0.
///
/// "Increased by" and "decreased by" match the difference the same way. They also accept a value
/// that is exactly the old one plus the number in the arithmetic of its type, because large floats
/// cannot hold every sum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FloatMatch {
    /// Rounds to the typed number at its decimal places: `87` finds 86.5 up to 87.5.
    #[default]
    Rounded,
    /// Shows the typed number when further decimals are cut off: `87` finds 87 up to 88.
    Truncated,
    /// The float nearest to the typed number, nothing else.
    Exact,
}

/// A comparison prepared for one type.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Test {
    Any,
    /// `value - lo <= span`, all unsigned and wrapping; covers signed ranges as well.
    Int {
        lo: u64,
        span: u64,
    },
    /// Both ends included.
    Float {
        lo: f64,
        hi: f64,
        subnormal: bool,
    },
    Pattern(Pattern),
    Changed,
    Unchanged,
    Increased,
    Decreased,
    IntDelta {
        diff: u64,
        up: bool,
    },
    FloatDelta {
        lo: f64,
        hi: f64,
        by: f64,
    },
}

/// Prepares `compare` for each type the scan covers. `None` marks a type that cannot hold the
/// value; the result has at least one other.
pub(crate) fn prepare(
    value_type: &ValueType,
    kinds: &[Kind],
    compare: &Compare,
    float_match: FloatMatch,
    first: bool,
) -> Result<Vec<Option<Test>>, InputError> {
    match compare {
        Compare::Unknown if !first => return Err(InputError::OnlyFirst),
        Compare::Unknown | Compare::Exact(_) | Compare::Bigger(_) | Compare::Smaller(_) | Compare::Between(..) => {}
        _ if first => return Err(InputError::NeedsPrevious),
        _ => {}
    }
    let pattern = |make: &dyn Fn(&str) -> Result<Pattern, InputError>| match compare {
        Compare::Exact(text) => Ok(vec![Some(Test::Pattern(make(text)?))]),
        Compare::Changed => Ok(vec![Some(Test::Changed)]),
        Compare::Unchanged | Compare::UnchangedFor(_) => Ok(vec![Some(Test::Unchanged)]),
        _ => Err(InputError::NotForType),
    };
    match value_type {
        ValueType::Text { encoding, ignore_case } => pattern(&|t| Pattern::text(t, *encoding, *ignore_case)),
        ValueType::Bytes => pattern(&Pattern::hex),
        ValueType::Number(kind) => Ok(vec![Some(number(*kind, compare, float_match)?)]),
        ValueType::All => {
            let mut tests = Vec::new();
            for kind in kinds {
                tests.push(match number(*kind, compare, float_match) {
                    Ok(test) => Some(test),
                    Err(InputError::NotWhole(_) | InputError::OutOfRange(_) | InputError::HexForFraction(_)) => None,
                    Err(e) => return Err(e),
                });
            }
            if tests.iter().all(Option::is_none) {
                return Err(InputError::NoPossibleType);
            }
            Ok(tests)
        }
    }
}

/// A hexadecimal number, for example an address, stands for bytes as they are in memory. So it is for whole numbers only,
/// and one that the type cannot hold is a mistake in every comparison, also where a decimal one would just be a limit
/// beyond all values.
fn check_hex(kind: Kind, compare: &Compare) -> Result<(), InputError> {
    let operands: &[&String] = match compare {
        Compare::Exact(v) | Compare::Bigger(v) | Compare::Smaller(v) => &[v],
        Compare::IncreasedBy(v) | Compare::DecreasedBy(v) => &[v],
        Compare::Between(a, b) => &[a, b],
        _ => &[],
    };
    for text in operands {
        let number = Number::parse(text)?;
        if number.hex && kind.is_float() {
            return Err(InputError::HexForFraction(kind));
        }
        if number.hex {
            kind.encode(text)?;
        }
    }
    Ok(())
}

fn number(kind: Kind, compare: &Compare, float_match: FloatMatch) -> Result<Test, InputError> {
    check_hex(kind, compare)?;
    let delta = |by: Number| match kind {
        Kind::Float => float_delta::<f32>(kind, by, float_match),
        Kind::Double => float_delta::<f64>(kind, by, float_match),
        _ => int_delta(kind, by),
    };
    match compare {
        Compare::Unknown | Compare::Now => Ok(Test::Any),
        Compare::Increased => Ok(Test::Increased),
        Compare::Decreased => Ok(Test::Decreased),
        Compare::Changed => Ok(Test::Changed),
        Compare::Unchanged | Compare::UnchangedFor(_) => Ok(Test::Unchanged),
        Compare::IncreasedBy(v) => delta(Number::parse(v)?),
        Compare::DecreasedBy(v) => delta(Number::parse(v)?.negated()),
        _ => match kind {
            Kind::Float => float_range::<f32>(kind, compare, float_match),
            Kind::Double => float_range::<f64>(kind, compare, float_match),
            _ => int_range(kind, compare),
        },
    }
}

fn int_range(kind: Kind, compare: &Compare) -> Result<Test, InputError> {
    let bits = kind.size() as u32 * 8;
    let (umax, smax, smin) = ((1i128 << bits) - 1, (1i128 << (bits - 1)) - 1, -(1i128 << (bits - 1)));
    // Values are compared the way they are shown, unless the typed number needs the other sign.
    let limits = |operands: &[&Number]| {
        if operands.iter().any(|n| n.floor() < 0) {
            (smin, smax)
        } else if kind == Kind::Byte || operands.iter().any(|n| n.floor() > smax) {
            (0, umax)
        } else {
            (smin, smax)
        }
    };
    let (lo, hi, (min, max)) = match compare {
        Compare::Exact(v) => {
            let v = Number::parse(v)?.int.ok_or(InputError::NotWhole(kind))?;
            // Both 200 and -56 are the same byte.
            (v, v, (smin, umax))
        }
        Compare::Bigger(v) => {
            let v = Number::parse(v)?;
            (v.floor().saturating_add(1), i128::MAX, limits(&[&v]))
        }
        Compare::Smaller(v) => {
            let v = Number::parse(v)?;
            (i128::MIN, v.ceil().saturating_sub(1), limits(&[&v]))
        }
        Compare::Between(a, b) => {
            let (a, b) = ordered(a, b)?;
            (a.ceil(), b.floor(), limits(&[&a, &b]))
        }
        _ => unreachable!("handled by the caller"),
    };
    let (lo, hi) = (lo.max(min), hi.min(max));
    if lo > hi {
        return Err(InputError::OutOfRange(kind));
    }
    Ok(Test::Int { lo: (lo & umax) as u64, span: (hi - lo) as u64 })
}

fn ordered(a: &str, b: &str) -> Result<(Number, Number), InputError> {
    let (a, b) = (Number::parse(a)?, Number::parse(b)?);
    Ok(if a.float > b.float { (b, a) } else { (a, b) })
}

fn int_delta(kind: Kind, by: Number) -> Result<Test, InputError> {
    let by = by.int.ok_or(InputError::NotWhole(kind))?;
    let max = (1i128 << (kind.size() * 8)) - 1;
    if by.abs() > max {
        return Err(InputError::OutOfRange(kind));
    }
    Ok(Test::IntDelta { diff: (by & max) as u64, up: by >= 0 })
}

/// The part of `f32` and `f64` needed to turn typed numbers into limits.
trait Float: Copy {
    fn nearest(v: f64) -> Self;
    fn wide(self) -> f64;
    fn up(self) -> Self;
    fn down(self) -> Self;
    fn subnormal(self) -> bool;
    const MAX: f64;
}

macro_rules! float {
    ($t:ty) => {
        impl Float for $t {
            fn nearest(v: f64) -> Self {
                v as $t
            }
            fn wide(self) -> f64 {
                self.into()
            }
            fn up(self) -> Self {
                self.next_up()
            }
            fn down(self) -> Self {
                self.next_down()
            }
            fn subnormal(self) -> bool {
                self.is_subnormal()
            }
            const MAX: f64 = <$t>::MAX as f64;
        }
    };
}
float!(f32);
float!(f64);

fn representable<T: Float>(kind: Kind, v: f64) -> Result<T, InputError> {
    let nearest = T::nearest(v);
    let lost = nearest.wide() == 0.0 && v != 0.0;
    if lost || nearest.wide().is_infinite() { Err(InputError::OutOfRange(kind)) } else { Ok(nearest) }
}

/// Numbers that count as `v` typed with some decimal places, as an inclusive range of `T`.
/// Halves round away from zero.
fn typed_range<T: Float>(v: Number, nearest: T, float_match: FloatMatch) -> (f64, f64) {
    let unit = 10f64.powi(-v.decimals);
    let (toward_zero, away) = match float_match {
        FloatMatch::Exact => return (nearest.wide(), nearest.wide()),
        FloatMatch::Rounded => (unit / 2.0, unit / 2.0),
        FloatMatch::Truncated => (0.0, unit),
    };
    let size = v.float.abs();
    // The end away from zero is not included.
    let mut end = T::nearest(size + away);
    if end.wide() >= size + away {
        end = end.down();
    }
    let mut start = T::nearest(size - toward_zero);
    if start.wide() < size - toward_zero {
        start = start.up();
    }
    // With more decimals than the type can hold, the nearest float still counts.
    let nearest = nearest.wide().abs();
    let (start, end) = (start.wide().min(nearest), end.wide().max(nearest));
    match v.float {
        0.0 => (-end, end),
        v if v < 0.0 => (-end, -start),
        _ => (start, end),
    }
}

fn float_range<T: Float>(kind: Kind, compare: &Compare, float_match: FloatMatch) -> Result<Test, InputError> {
    let exact = float_match == FloatMatch::Exact;
    let clamp = |v: f64| v.clamp(-T::MAX, T::MAX);
    let (lo, hi, subnormal) = match compare {
        Compare::Exact(v) => {
            let v = Number::parse(v)?;
            let nearest: T = representable(kind, v.float)?;
            let (lo, hi) = typed_range(v, nearest, float_match);
            (lo, hi, exact || nearest.subnormal())
        }
        Compare::Bigger(v) => {
            let v = T::nearest(Number::parse(v)?.float).up().wide();
            (if v == f64::INFINITY { f64::NAN } else { v }, f64::INFINITY, exact)
        }
        Compare::Smaller(v) => {
            let v = T::nearest(Number::parse(v)?.float).down().wide();
            (f64::NEG_INFINITY, if v == f64::NEG_INFINITY { f64::NAN } else { v }, exact)
        }
        Compare::Between(a, b) => {
            let (a, b) = ordered(a, b)?;
            if a.float > T::MAX || b.float < -T::MAX {
                return Err(InputError::OutOfRange(kind));
            }
            (T::nearest(clamp(a.float)).wide(), T::nearest(clamp(b.float)).wide(), exact)
        }
        _ => unreachable!("handled by the caller"),
    };
    // NaN: nothing lies beyond the limit.
    if lo.is_nan() || hi.is_nan() {
        return Err(InputError::OutOfRange(kind));
    }
    Ok(Test::Float { lo, hi, subnormal })
}

fn float_delta<T: Float>(kind: Kind, by: Number, float_match: FloatMatch) -> Result<Test, InputError> {
    let nearest: T = representable(kind, by.float)?;
    // The difference is computed in f64 and rounded there. `Exact` relies on `by` alone.
    let (lo, hi) =
        if float_match == FloatMatch::Exact { (1.0, -1.0) } else { typed_range::<f64>(by, by.float, float_match) };
    Ok(Test::FloatDelta { lo, hi, by: nearest.wide() })
}

/// Room behind a cell that makes every read of a candidate stay inside the buffer.
pub(crate) const GUARD: usize = 16;

/// Reads `N` bytes at `at`.
///
/// # Safety
/// `at + N` must not exceed the length of `data`.
#[inline(always)]
unsafe fn load<const N: usize>(data: &[u8], at: usize) -> [u8; N] {
    debug_assert!(at + N <= data.len());
    // SAFETY: promised by the caller; arrays of bytes have no alignment.
    unsafe { data.as_ptr().add(at).cast::<[u8; N]>().read() }
}

/// Clears every bit whose value does not pass `keep`, which gets the offset of the value.
#[inline(always)]
fn filter(bits: &mut [u64], step: usize, keep: impl Fn(usize) -> bool) {
    #[inline(always)]
    fn run(bits: &mut [u64], step: usize, keep: impl Fn(usize) -> bool) {
        for (index, word) in bits.iter_mut().enumerate() {
            let at = index * 64 * step;
            if *word == 0 {
                continue;
            }
            if word.count_ones() < 8 {
                let mut left = *word;
                while left != 0 {
                    let i = left.trailing_zeros() as usize;
                    left &= left - 1;
                    if !keep(at + i * step) {
                        *word &= !(1 << i);
                    }
                }
                continue;
            }
            let mut flags = [0u8; 64];
            for (i, flag) in flags.iter_mut().enumerate() {
                *flag = keep(at + i * step).into();
            }
            let mut passed = 0;
            for (i, eight) in flags.as_chunks::<8>().0.iter().enumerate() {
                // Gathers the lowest bits of eight bytes into one byte.
                let packed = u64::from_le_bytes(*eight).wrapping_mul(0x0102_0408_1020_4080) >> 56;
                passed |= packed << (i * 8);
            }
            *word &= passed;
        }
    }
    // A known step lets the compiler use vector instructions.
    match step {
        1 => run(bits, 1, keep),
        2 => run(bits, 2, keep),
        4 => run(bits, 4, keep),
        8 => run(bits, 8, keep),
        step => run(bits, step, keep),
    }
}

macro_rules! int_filter {
    ($unsigned:ty, $shown:ty, $test:expr, $new:expr, $old:expr, $bits:expr, $step:expr) => {{
        const N: usize = size_of::<$unsigned>();
        let (new, old) = ($new, $old);
        // SAFETY: `keep_matching` checked that all candidates lie inside both buffers.
        let n = |at| <$unsigned>::from_le_bytes(unsafe { load::<N>(new, at) });
        // SAFETY: as above.
        let o = |at| <$unsigned>::from_le_bytes(unsafe { load::<N>(old, at) });
        let shown = |v: $unsigned| v as $shown;
        match *$test {
            Test::Int { lo, span } => {
                let (lo, span) = (lo as $unsigned, span as $unsigned);
                filter($bits, $step, |at| n(at).wrapping_sub(lo) <= span)
            }
            Test::Changed => filter($bits, $step, |at| n(at) != o(at)),
            Test::Unchanged => filter($bits, $step, |at| n(at) == o(at)),
            Test::Increased => filter($bits, $step, |at| shown(n(at)) > shown(o(at))),
            Test::Decreased => filter($bits, $step, |at| shown(n(at)) < shown(o(at))),
            Test::IntDelta { diff, up } => {
                let diff = diff as $unsigned;
                filter($bits, $step, |at| {
                    let (n, o) = (n(at), o(at));
                    n.wrapping_sub(o) == diff && if up { shown(n) >= shown(o) } else { shown(n) <= shown(o) }
                })
            }
            ref other => unreachable!("{other:?} is not for integers"),
        }
    }};
}

macro_rules! float_filter {
    ($t:ty, $test:expr, $new:expr, $old:expr, $bits:expr, $step:expr) => {{
        const N: usize = size_of::<$t>();
        let (new, old) = ($new, $old);
        // SAFETY: `keep_matching` checked that all candidates lie inside both buffers.
        let n = |at| <$t>::from_le_bytes(unsafe { load::<N>(new, at) });
        // SAFETY: as above.
        let o = |at| <$t>::from_le_bytes(unsafe { load::<N>(old, at) });
        // Zero equals negative zero, and a NaN equals itself.
        let same = |a: $t, b: $t| (a == b) | (a.to_bits() == b.to_bits());
        match *$test {
            Test::Float { lo, hi, subnormal } => {
                let (lo, hi) = (lo as $t, hi as $t);
                let smallest = if subnormal { 0.0 } else { <$t>::MIN_POSITIVE };
                filter($bits, $step, |at| {
                    let v = n(at);
                    (v >= lo) & (v <= hi) & ((v == 0.0) | (v.abs() >= smallest))
                })
            }
            Test::Changed => filter($bits, $step, |at| !same(n(at), o(at))),
            Test::Unchanged => filter($bits, $step, |at| same(n(at), o(at))),
            Test::Increased => filter($bits, $step, |at| n(at) > o(at)),
            Test::Decreased => filter($bits, $step, |at| n(at) < o(at)),
            Test::FloatDelta { lo, hi, by } => {
                let by_exact = by as $t;
                filter($bits, $step, |at| {
                    let (n, o) = (n(at), o(at));
                    let diff = f64::from(n) - f64::from(o);
                    let nearest = (n != o || by == 0.0) && (o + by_exact == n || n - o == by_exact);
                    diff.is_finite() && ((diff >= lo && diff <= hi) || nearest)
                })
            }
            ref other => unreachable!("{other:?} is not for floats"),
        }
    }};
}

/// Clears candidates in `bits` whose value in `new` (and `old`) does not pass the test.
/// Bit `i` stands for the value at offset `i * step`.
pub(crate) fn keep_matching(kind: Kind, test: &Test, new: &[u8], old: &[u8], bits: &mut [u64], step: usize) {
    let end = bits.len() * 64 * step + GUARD;
    assert!(new.len() >= end && old.len() >= end && step > 0);
    match (kind, test) {
        (_, Test::Any) => {}
        (Kind::Byte, _) => int_filter!(u8, u8, test, new, old, bits, step),
        (Kind::Bytes2, _) => int_filter!(u16, i16, test, new, old, bits, step),
        (Kind::Bytes4, _) => int_filter!(u32, i32, test, new, old, bits, step),
        (Kind::Bytes8, _) => int_filter!(u64, i64, test, new, old, bits, step),
        (Kind::Float, _) => float_filter!(f32, test, new, old, bits, step),
        (Kind::Double, _) => float_filter!(f64, test, new, old, bits, step),
    }
}

/// The same for texts and byte patterns that are `width` bytes long.
pub(crate) fn keep_patterns(test: &Test, width: usize, new: &[u8], old: &[u8], bits: &mut [u64], step: usize) {
    let value = |data: &[u8], at: usize| -> std::ops::Range<usize> { at..(at + width).min(data.len()) };
    match test {
        Test::Any => {}
        Test::Changed => filter(bits, step, |at| new[value(new, at)] != old[value(old, at)]),
        Test::Unchanged => filter(bits, step, |at| new[value(new, at)] == old[value(old, at)]),
        Test::Pattern(pattern) => find_pattern(pattern, new, bits, step),
        other => unreachable!("{other:?} is not for patterns"),
    }
}

fn find_pattern(pattern: &Pattern, data: &[u8], bits: &mut [u64], step: usize) {
    let candidates: u32 = bits.iter().map(|w| w.count_ones()).sum();
    // Search for one fully known byte, preferably not zero, which is common in memory.
    let known =
        |nonzero: bool| (0..pattern.len()).find(|&i| pattern.mask[i] == 0xff && (pattern.bytes[i] != 0 || !nonzero));
    let anchor = known(true).or_else(|| known(false));
    let Some(anchor) = anchor.filter(|_| candidates as usize > bits.len() * 4) else {
        return filter(bits, step, |at| pattern.matches(&data[at..]));
    };
    let mut found = vec![0u64; bits.len()];
    let end = (bits.len() * 64 * step + pattern.len()).min(data.len());
    for hit in memchr::memchr_iter(pattern.bytes[anchor], &data[..end]) {
        let Some(at) = hit.checked_sub(anchor).filter(|at| at % step == 0) else { continue };
        let (word, bit) = (at / step / 64, at / step % 64);
        if word < bits.len() && bits[word] >> bit & 1 == 1 && pattern.matches(&data[at..]) {
            found[word] |= 1 << bit;
        }
    }
    bits.copy_from_slice(&found);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(kind: Kind, compare: Compare, float_match: FloatMatch, new: &[u8]) -> bool {
        let test = number(kind, &compare, float_match).unwrap();
        let mut data = vec![0; 64 * 8 + GUARD];
        data[..new.len()].copy_from_slice(new);
        let mut bits = [1];
        keep_matching(kind, &test, &data, &data, &mut bits, 8);
        bits[0] == 1
    }

    fn exact(typed: &str) -> Compare {
        Compare::Exact(typed.into())
    }

    #[test]
    fn typed_decimals_decide_which_floats_match() {
        let float = |typed: &str, v: f32, m| matches(Kind::Float, exact(typed), m, &v.to_le_bytes());
        use FloatMatch::*;
        for (typed, v, rounded, truncated, nearest) in [
            ("87", 87.0, true, true, true),
            ("87", 86.5, true, false, false),
            ("87", 86.49999, false, false, false),
            ("87", 87.49999, true, true, false),
            ("87", 87.5, false, true, false),
            ("87", 88.0, false, false, false),
            ("-87", -87.5, false, true, false),
            ("-87", -86.5, true, false, false),
            ("0", 0.0, true, true, true),
            ("0", -0.0, true, true, true),
            ("-0", 0.0, true, true, true),
            ("0", 0.49, true, true, false),
            ("0", -0.5, false, true, false),
            ("0.1", 0.1, true, true, true),
            ("3.14159265358979", std::f32::consts::PI, true, true, true),
            // The bits of the integer 5.
            ("0", f32::from_bits(5), false, false, false),
            ("0", f32::NAN, false, false, false),
        ] {
            assert_eq!(float(typed, v, Rounded), rounded, "rounded {typed} {v}");
            assert_eq!(float(typed, v, Truncated), truncated, "truncated {typed} {v}");
            assert_eq!(float(typed, v, Exact), nearest, "exact {typed} {v}");
        }
        assert!(matches(Kind::Double, exact("0.1"), Exact, &0.1f64.to_le_bytes()));
    }

    #[test]
    fn integers_accept_both_signs_and_reject_impossible_values() {
        let byte = |typed: &str, v: u8| matches(Kind::Byte, exact(typed), FloatMatch::Rounded, &[v]);
        assert!(byte("200", 200) && byte("-56", 200) && !byte("56", 200));
        let error = |kind, compare| number(kind, &compare, FloatMatch::Rounded).unwrap_err();
        assert_eq!(error(Kind::Byte, exact("256")), InputError::OutOfRange(Kind::Byte));
        assert_eq!(error(Kind::Byte, exact("1.5")), InputError::NotWhole(Kind::Byte));
        assert_eq!(error(Kind::Byte, Compare::Bigger("255".into())), InputError::OutOfRange(Kind::Byte));
        assert_eq!(error(Kind::Float, exact("1e39")), InputError::OutOfRange(Kind::Float));
        assert_eq!(error(Kind::Float, Compare::Bigger("1e39".into())), InputError::OutOfRange(Kind::Float));
        let i16s = |compare, v: i16| matches(Kind::Bytes2, compare, FloatMatch::Rounded, &v.to_le_bytes());
        assert!(!i16s(Compare::Bigger("5".into()), -1), "shown as -1");
        assert!(i16s(Compare::Bigger("40000".into()), -1), "65535 once the user thinks unsigned");
        assert!(i16s(Compare::Between("7.5".into(), "-3".into()), 7) && !i16s(Compare::Smaller("2.5".into()), 3));
    }

    #[test]
    fn hexadecimal_numbers_are_for_whole_types_and_never_cut() {
        let int = |compare, v: u32| matches(Kind::Bytes4, compare, FloatMatch::Rounded, &v.to_le_bytes());
        // An address, also one that is negative as a signed number.
        for (typed, v) in [("0x1EB46FB4", 0x1eb4_6fb4), ("0X1eb46fb4", 0x1eb4_6fb4), (" 0xF7390020 ", 0xf739_0020)] {
            assert!(int(exact(typed), v) && !int(exact(typed), v + 1), "{typed}");
        }
        assert!(int(exact("-0x1"), u32::MAX));
        let wide = |v: u64| matches(Kind::Bytes8, exact("0x7F668C0025B0"), FloatMatch::Rounded, &v.to_le_bytes());
        assert!(wide(0x7f66_8c00_25b0) && !wide(0x8c00_25b0));
        let between = Compare::Between("0xF7000000".into(), "0xF7FFFFFF".into());
        assert!(int(between.clone(), 0xf739_0020) && !int(between, 0x1eb4_6fb4));
        let text = |v: &str| v.to_owned();
        let too_large = text("0x1F7390020");
        for compare in [
            exact(&too_large),
            Compare::Bigger(too_large.clone()),
            Compare::Smaller(too_large.clone()),
            Compare::Between(text("0x0"), too_large.clone()),
            Compare::IncreasedBy(too_large.clone()),
            Compare::DecreasedBy(too_large),
        ] {
            let error = number(Kind::Bytes4, &compare, FloatMatch::Rounded).unwrap_err();
            assert_eq!(error, InputError::OutOfRange(Kind::Bytes4), "{compare:?}");
        }
        for kind in [Kind::Float, Kind::Double] {
            let error = number(kind, &exact("0x10"), FloatMatch::Rounded).unwrap_err();
            assert_eq!(error, InputError::HexForFraction(kind));
        }
        // All types means all that can hold these bytes.
        let tests = prepare(&ValueType::All, &Kind::ALL, &exact("0x1F7390020"), FloatMatch::Rounded, true).unwrap();
        let held: Vec<Kind> = Kind::ALL.into_iter().zip(tests).filter_map(|(k, t)| t.map(|_| k)).collect();
        assert_eq!(held, [Kind::Bytes8]);
        let hint = Number::parse("1EB46FB4").unwrap_err().to_string();
        assert!(hint.ends_with("0x1EB46FB4"), "{hint}");
    }

    #[test]
    fn all_types_skips_impossible_ones() {
        let types = |typed: &str| -> Vec<Kind> {
            let tests = prepare(&ValueType::All, &Kind::ALL, &exact(typed), FloatMatch::Rounded, true).unwrap();
            Kind::ALL.into_iter().zip(tests).filter_map(|(k, t)| t.map(|_| k)).collect()
        };
        assert_eq!(types("100"), Kind::ALL);
        assert_eq!(types("300"), Kind::ALL[1..]);
        assert_eq!(types("1.5"), [Kind::Float, Kind::Double]);
        assert_eq!(types("1e300"), [Kind::Double]);
        assert_eq!(types("-3000000000"), [Kind::Bytes8, Kind::Float, Kind::Double]);
        let error =
            |c: &Compare, first| prepare(&ValueType::All, &Kind::ALL, c, FloatMatch::Rounded, first).unwrap_err();
        assert_eq!(error(&Compare::Changed, true), InputError::NeedsPrevious);
        assert_eq!(error(&Compare::Unknown, false), InputError::OnlyFirst);
        assert_eq!(error(&exact("x"), true), InputError::NotANumber("x".into()));
    }
}
