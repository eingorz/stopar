//! Types of values in a table, their text form, and bytes for what the user types in.

use std::fmt;
use stopar_core::{InputError, Kind};

/// Longest text or array of bytes shown as one value.
pub const MAX_LEN: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueKind {
    Number(Kind),
    /// Length in characters; `wide` is UTF-16.
    Text {
        len: usize,
        wide: bool,
    },
    Bytes(usize),
    /// Some bits of a number, "Binary" in tables.
    Bits {
        start: u8,
        len: u8,
    },
}

impl fmt::Display for ValueKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            ValueKind::Number(kind) => kind.fmt(f),
            ValueKind::Text { len, wide: false } => write!(f, "String[{len}]"),
            ValueKind::Text { len, wide: true } => write!(f, "Unicode[{len}]"),
            ValueKind::Bytes(len) => write!(f, "Bytes[{len}]"),
            ValueKind::Bits { start, len: 1 } => write!(f, "Bit {start}"),
            ValueKind::Bits { start, len } => write!(f, "Bits {start}-{}", start + len - 1),
        }
    }
}

/// How numbers are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub hex: bool,
    /// By default a byte is unsigned and longer integers are signed.
    pub signed: Option<bool>,
}

impl ValueKind {
    /// Bytes to read.
    pub fn size(self) -> usize {
        match self {
            ValueKind::Number(kind) => kind.size(),
            ValueKind::Text { len, wide } => len * if wide { 2 } else { 1 },
            ValueKind::Bytes(len) => len,
            ValueKind::Bits { start, len } => (usize::from(start) + usize::from(len)).div_ceil(8),
        }
    }

    /// `bytes` must have [`size`](Self::size) bytes.
    pub fn show(self, bytes: &[u8], style: Style) -> String {
        match self {
            ValueKind::Number(kind) if kind.is_float() => kind.decode(bytes).to_string(),
            ValueKind::Number(kind) => {
                let raw = little_endian(bytes);
                let shift = 64 - 8 * bytes.len() as u32;
                match (style.hex, style.signed.unwrap_or(kind != Kind::Byte)) {
                    (true, _) => format!("{raw:0width$X}", width = 2 * bytes.len()),
                    (false, true) => ((raw << shift) as i64 >> shift).to_string(),
                    (false, false) => raw.to_string(),
                }
            }
            ValueKind::Text { wide: false, .. } => {
                let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
                String::from_utf8_lossy(&bytes[..end]).into_owned()
            }
            ValueKind::Text { wide: true, .. } => {
                let units = bytes.as_chunks::<2>().0.iter().map(|u| u16::from_le_bytes(*u));
                let units: Vec<u16> = units.take_while(|u| *u != 0).collect();
                String::from_utf16_lossy(&units)
            }
            ValueKind::Bytes(_) => stopar_core::Value::Bytes(bytes.to_vec()).to_string(),
            ValueKind::Bits { start, len } => (little_endian(bytes) >> start & bit_mask(len)).to_string(),
        }
    }

    /// Bytes of a typed value. `now` are the bytes in memory; what the value does not cover stays.
    pub fn parse(self, text: &str, style: Style, now: &[u8]) -> Result<Vec<u8>, InputError> {
        match self {
            ValueKind::Number(kind) if style.hex && !kind.is_float() => {
                let digits = text.trim().trim_start_matches("0x");
                kind.encode(&format!("0x{digits}")).map_err(|e| match e {
                    InputError::NotANumber(_) => InputError::NotANumber(text.trim().to_owned()),
                    e => e,
                })
            }
            ValueKind::Number(kind) => kind.encode(text),
            ValueKind::Text { len, wide } => {
                let mut bytes: Vec<u8> = if wide {
                    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
                } else {
                    text.as_bytes().to_vec()
                };
                let size = self.size();
                if bytes.len() > size {
                    return Err(InputError::TooLongFor(len));
                }
                // The terminator, if there is room for it.
                bytes.resize(size.min(bytes.len() + if wide { 2 } else { 1 }), 0);
                Ok(bytes)
            }
            ValueKind::Bytes(len) => {
                let words: Vec<&str> = text.split_whitespace().collect();
                if words.is_empty() {
                    return Err(InputError::Empty);
                }
                if words.len() > len {
                    return Err(InputError::TooLongFor(len));
                }
                let byte = |(i, word): (usize, &&str)| match *word {
                    "?" | "??" => now.get(i).copied(),
                    _ => (word.len() <= 2 && !word.starts_with('+')).then(|| u8::from_str_radix(word, 16).ok())?,
                };
                let bad = |i: usize| InputError::BadBytes(words[i].to_owned());
                words.iter().enumerate().map(|(i, w)| byte((i, w)).ok_or_else(|| bad(i))).collect()
            }
            ValueKind::Bits { start, len } => {
                let text = text.trim();
                let value: u64 = text.parse().map_err(|_| InputError::NotANumber(text.to_owned()))?;
                if value > bit_mask(len) {
                    return Err(InputError::TooLongFor(len.into()));
                }
                let kept = little_endian(now) & !(bit_mask(len) << start);
                Ok((kept | value << start).to_le_bytes()[..self.size()].to_vec())
            }
        }
    }
}

fn little_endian(bytes: &[u8]) -> u64 {
    bytes.iter().take(8).rev().fold(0, |n, b| n << 8 | u64::from(*b))
}

fn bit_mask(len: u8) -> u64 {
    u64::MAX >> (64 - u32::from(len.clamp(1, 64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Style = Style { hex: false, signed: None };

    #[test]
    fn numbers() {
        let four = ValueKind::Number(Kind::Bytes4);
        let bytes = (-2i32).to_le_bytes();
        assert_eq!(four.show(&bytes, PLAIN), "-2");
        assert_eq!(four.show(&bytes, Style { signed: Some(false), ..PLAIN }), "4294967294");
        assert_eq!(four.show(&bytes, Style { hex: true, ..PLAIN }), "FFFFFFFE");
        assert_eq!(four.parse("4294967294", PLAIN, &[]), Ok(bytes.to_vec()));
        assert_eq!(four.parse("fffffffe", Style { hex: true, ..PLAIN }, &[]), Ok(bytes.to_vec()));
        assert_eq!(four.parse("1.5", PLAIN, &[]), Err(InputError::NotWhole(Kind::Bytes4)));
        assert_eq!(four.parse("4294967296", PLAIN, &[]), Err(InputError::OutOfRange(Kind::Bytes4)));
        let byte = ValueKind::Number(Kind::Byte);
        assert_eq!(byte.show(&[200], PLAIN), "200");
        assert_eq!(byte.show(&[200], Style { signed: Some(true), ..PLAIN }), "-56");
        assert_eq!(byte.parse("-56", PLAIN, &[]), Ok(vec![200]));
        let float = ValueKind::Number(Kind::Float);
        assert_eq!(float.show(&42.5f32.to_le_bytes(), PLAIN), "42.5");
        assert_eq!(float.parse("42.5", PLAIN, &[]), Ok(42.5f32.to_le_bytes().to_vec()));
        let eight = ValueKind::Number(Kind::Bytes8);
        assert_eq!(eight.show(&u64::MAX.to_le_bytes(), PLAIN), "-1");
    }

    #[test]
    fn texts_bytes_and_bits() {
        let text = ValueKind::Text { len: 4, wide: false };
        assert_eq!(text.show(b"ab\0x", PLAIN), "ab");
        assert_eq!(text.parse("abc", PLAIN, &[]), Ok(b"abc\0".to_vec()));
        assert_eq!(text.parse("abcd", PLAIN, &[]), Ok(b"abcd".to_vec()));
        assert_eq!(text.parse("abcde", PLAIN, &[]), Err(InputError::TooLongFor(4)));
        let wide = ValueKind::Text { len: 3, wide: true };
        assert_eq!(wide.show(b"a\0\0\0b\0", PLAIN), "a");
        assert_eq!(wide.parse("ab", PLAIN, &[]), Ok(b"a\0b\0\0\0".to_vec()));
        let bytes = ValueKind::Bytes(3);
        assert_eq!(bytes.show(&[1, 0xab, 0], PLAIN), "01 AB 00");
        assert_eq!(bytes.parse("90 ?? ff", PLAIN, &[1, 2, 3]), Ok(vec![0x90, 2, 0xff]));
        assert_eq!(bytes.parse("90 +1", PLAIN, &[1, 2, 3]), Err(InputError::BadBytes("+1".into())));
        let bits = ValueKind::Bits { start: 6, len: 3 };
        assert_eq!(bits.size(), 2);
        assert_eq!(bits.show(&[0b0100_0000, 1], PLAIN), "5");
        assert_eq!(bits.parse("2", PLAIN, &[0b0100_0001, 3]), Ok(vec![0b1000_0001, 2]));
        assert!(bits.parse("8", PLAIN, &[0, 0]).is_err());
    }
}
