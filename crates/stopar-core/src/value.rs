//! Value types and the numbers, texts and byte patterns a user types in.

use std::fmt;

/// Longest text or byte pattern that can be searched for.
pub const MAX_PATTERN: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Byte,
    Bytes2,
    Bytes4,
    Bytes8,
    Float,
    Double,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Byte, Kind::Bytes2, Kind::Bytes4, Kind::Bytes8, Kind::Float, Kind::Double];

    pub fn size(self) -> usize {
        match self {
            Kind::Byte => 1,
            Kind::Bytes2 => 2,
            Kind::Bytes4 | Kind::Float => 4,
            Kind::Bytes8 | Kind::Double => 8,
        }
    }

    /// Compilers align values to their size, except that 32-bit Linux aligns 8-byte values to 4.
    pub fn default_step(self) -> usize {
        self.size().min(4)
    }

    pub fn is_float(self) -> bool {
        matches!(self, Kind::Float | Kind::Double)
    }

    /// A byte is shown as unsigned, longer integers as signed. `bytes` must hold at least `size` bytes.
    pub fn decode(self, bytes: &[u8]) -> Value {
        fn head<const N: usize>(bytes: &[u8]) -> [u8; N] {
            bytes[..N].try_into().unwrap()
        }
        match self {
            Kind::Byte => Value::Int(bytes[0].into()),
            Kind::Bytes2 => Value::Int(i16::from_le_bytes(head(bytes)).into()),
            Kind::Bytes4 => Value::Int(i32::from_le_bytes(head(bytes)).into()),
            Kind::Bytes8 => Value::Int(i64::from_le_bytes(head(bytes))),
            Kind::Float => Value::Float(f32::from_le_bytes(head(bytes))),
            Kind::Double => Value::Double(f64::from_le_bytes(head(bytes))),
        }
    }

    /// Bytes of a typed number. An integer may be written as signed or unsigned.
    pub fn encode(self, text: &str) -> Result<Vec<u8>, InputError> {
        let number = Number::parse(text)?;
        if self.is_float() {
            // Parsing the text again would round only once, but hexadecimal numbers have no such text.
            return match self {
                Kind::Float if (number.float as f32).is_infinite() => Err(InputError::OutOfRange(self)),
                Kind::Float => {
                    let value = text.trim().parse().unwrap_or(number.float as f32);
                    Ok(value.to_le_bytes().to_vec())
                }
                _ => Ok(number.float.to_le_bytes().to_vec()),
            };
        }
        let value = number.int.ok_or(InputError::NotWhole(self))?;
        let bits = 8 * self.size() as u32;
        if value < -(1i128 << (bits - 1)) || value >= 1i128 << bits {
            return Err(InputError::OutOfRange(self));
        }
        Ok(value.to_le_bytes()[..self.size()].to_vec())
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Byte => "Byte",
            Kind::Bytes2 => "2 Bytes",
            Kind::Bytes4 => "4 Bytes",
            Kind::Bytes8 => "8 Bytes",
            Kind::Float => "Float",
            Kind::Double => "Double",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoding {
    Utf8,
    /// Little endian, as used by Windows and Unity programs.
    Utf16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    Number(Kind),
    /// Every numeric type that can hold the value.
    All,
    /// `ignore_case` covers the letters A to Z.
    Text {
        encoding: Encoding,
        ignore_case: bool,
    },
    /// Array of bytes, `??` stands for any byte and `4?` for any low half.
    Bytes,
}

impl fmt::Display for ValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValueType::Number(kind) => kind.fmt(f),
            ValueType::All => f.write_str("All"),
            ValueType::Text { .. } => f.write_str("String"),
            ValueType::Bytes => f.write_str("Array of bytes"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f32),
    Double(f64),
    Text(String),
    Bytes(Vec<u8>),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plain = |size: f64| size == 0.0 || !size.is_finite() || (1e-4..1e15).contains(&size);
        match self {
            Value::Int(v) => write!(f, "{v}"),
            Value::Float(v) if plain(v.abs().into()) => write!(f, "{v}"),
            Value::Float(v) => write!(f, "{v:e}"),
            Value::Double(v) if plain(v.abs()) => write!(f, "{v}"),
            Value::Double(v) => write!(f, "{v:e}"),
            Value::Text(v) => f.write_str(v),
            Value::Bytes(v) => {
                for (i, b) in v.iter().enumerate() {
                    write!(f, "{}{b:02X}", if i > 0 { " " } else { "" })?;
                }
                Ok(())
            }
        }
    }
}

/// What is wrong with the entered search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    Empty,
    NotANumber(String),
    NotWhole(Kind),
    OutOfRange(Kind),
    /// A hexadecimal number for a type with a fraction.
    HexForFraction(Kind),
    /// No numeric type can hold the value.
    NoPossibleType,
    BadBytes(String),
    OnlyWildcards,
    TooLong,
    /// Does not fit into the length of an existing value.
    TooLongFor(usize),
    /// The alignment is not a power of two up to 4096.
    BadStep(usize),
    /// Compares with an earlier value, but there is none yet.
    NeedsPrevious,
    /// Unknown initial value is only for a first scan.
    OnlyFirst,
    NotForType,
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InputError::Empty => write!(f, "enter a value"),
            // An address, as Stopar shows it.
            InputError::NotANumber(text) if text.len() > 1 && text.bytes().all(|b| b.is_ascii_hexdigit()) => {
                write!(f, "\"{text}\" is not a number. Write a hexadecimal one as 0x{text}")
            }
            InputError::NotANumber(text) => write!(f, "\"{text}\" is not a number"),
            InputError::HexForFraction(kind) => {
                write!(f, "{kind} has no hexadecimal numbers, take a type for whole numbers such as 4 Bytes")
            }
            InputError::NotWhole(kind) => write!(f, "{kind} holds whole numbers only, try Float or Double"),
            InputError::OutOfRange(kind) => write!(f, "{kind} cannot hold such a value, try a larger type"),
            InputError::NoPossibleType => write!(f, "no value type can hold such a value"),
            InputError::BadBytes(text) => write!(f, "\"{text}\" is not a byte, use two hex digits or ??"),
            InputError::OnlyWildcards => write!(f, "the pattern matches everything, enter at least one byte"),
            InputError::TooLong => write!(f, "the pattern is longer than {MAX_PATTERN} bytes"),
            InputError::TooLongFor(len) => write!(f, "the value is too long, there is room for {len}"),
            InputError::BadStep(step) => write!(f, "alignment {step} is not a power of two up to 4096"),
            InputError::NeedsPrevious => write!(f, "this comparison needs an earlier scan"),
            InputError::OnlyFirst => write!(f, "unknown initial value can only start a new scan"),
            InputError::NotForType => write!(f, "this comparison does not work with this value type"),
        }
    }
}

impl std::error::Error for InputError {}

/// A number as typed. Decimal places matter: `87` also finds a health of 86.7.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Number {
    /// Set when the number is whole.
    pub int: Option<i128>,
    pub float: f64,
    pub decimals: i32,
    /// Written with `0x`, like an address. It then means exactly these bits of a whole number.
    pub hex: bool,
}

impl Number {
    pub fn parse(text: &str) -> Result<Self, InputError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(InputError::Empty);
        }
        let bad = || InputError::NotANumber(text.to_owned());
        let (negative, digits) = match text.as_bytes()[0] {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
            // from_str_radix would accept another sign.
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(bad());
            }
            let value = i128::from_str_radix(hex, 16).map_err(|_| bad())?;
            let value = if negative { -value } else { value };
            return Ok(Self { int: Some(value), float: value as f64, decimals: 0, hex: true });
        }
        let (mantissa, exponent) = match digits.find(['e', 'E']) {
            Some(at) => (&digits[..at], digits[at + 1..].parse::<i32>().map_err(|_| bad())?),
            None => (digits, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let numeric = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if !numeric(whole) || !numeric(fraction) || whole.len() + fraction.len() == 0 {
            return Err(bad());
        }
        let float: f64 = digits.parse().map_err(|_| bad())?;
        if !float.is_finite() {
            return Err(InputError::NoPossibleType);
        }
        let float = if negative { -float } else { float };
        let int = if exponent == 0 && fraction.bytes().all(|b| b == b'0') {
            let value: Option<i128> = if whole.is_empty() { Some(0) } else { whole.parse().ok() };
            value.map(|v| if negative { -v } else { v })
        } else {
            (float.fract() == 0.0 && float.abs() < 1e18).then_some(float as i128)
        };
        let decimals = (fraction.len() as i32).saturating_sub(exponent).max(0);
        Ok(Self { int, float, decimals, hex: false })
    }

    pub fn negated(self) -> Self {
        Self { int: self.int.map(|v| -v), float: -self.float, ..self }
    }

    pub fn floor(self) -> i128 {
        self.int.unwrap_or(self.float.floor() as i128)
    }

    pub fn ceil(self) -> i128 {
        self.int.unwrap_or(self.float.ceil() as i128)
    }
}

/// Bytes to look for; a bit cleared in `mask` may have any value and is zero in `bytes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pattern {
    pub bytes: Vec<u8>,
    pub mask: Vec<u8>,
}

impl Pattern {
    pub fn text(text: &str, encoding: Encoding, ignore_case: bool) -> Result<Self, InputError> {
        let bytes: Vec<u8> = match encoding {
            Encoding::Utf8 => text.bytes().collect(),
            Encoding::Utf16 => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        };
        // In UTF-16 only a unit with a zero high byte is an ASCII letter.
        let letter = |i: usize| {
            bytes[i].is_ascii_alphabetic()
                && (encoding == Encoding::Utf8 || (i.is_multiple_of(2) && bytes.get(i + 1) == Some(&0)))
        };
        let mask: Vec<u8> = (0..bytes.len()).map(|i| if ignore_case && letter(i) { 0xdf } else { 0xff }).collect();
        Self::new(bytes, mask)
    }

    pub fn hex(text: &str) -> Result<Self, InputError> {
        let (mut bytes, mut mask) = (Vec::new(), Vec::new());
        for word in text.split_whitespace() {
            let bad = || InputError::BadBytes(word.to_owned());
            let digits: Vec<(u8, u8)> = word
                .chars()
                .map(|c| match c {
                    '?' | '*' => Some((0, 0)),
                    c => c.to_digit(16).map(|d| (d as u8, 0xf)),
                })
                .collect::<Option<_>>()
                .ok_or_else(bad)?;
            if let [(0, 0)] = digits[..] {
                bytes.push(0);
                mask.push(0);
                continue;
            }
            let (pairs, rest) = digits.as_chunks::<2>();
            if !rest.is_empty() {
                return Err(bad());
            }
            for [high, low] in pairs {
                bytes.push(high.0 << 4 | low.0);
                mask.push(high.1 << 4 | low.1);
            }
        }
        Self::new(bytes, mask)
    }

    fn new(mut bytes: Vec<u8>, mask: Vec<u8>) -> Result<Self, InputError> {
        if bytes.is_empty() {
            return Err(InputError::Empty);
        }
        if bytes.len() > MAX_PATTERN {
            return Err(InputError::TooLong);
        }
        if mask.iter().all(|m| *m == 0) {
            return Err(InputError::OnlyWildcards);
        }
        bytes.iter_mut().zip(&mask).for_each(|(b, m)| *b &= m);
        Ok(Self { bytes, mask })
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn matches(&self, data: &[u8]) -> bool {
        data.len() >= self.len() && self.bytes.iter().zip(&self.mask).zip(data).all(|((b, m), d)| d & m == *b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_numbers_as_typed() {
        let n = |t: &str| Number::parse(t).unwrap();
        assert_eq!((n(" 87 ").int, n("87").decimals), (Some(87), 0));
        assert_eq!((n("-3.50").int, n("-3.50").float, n("-3.50").decimals), (None, -3.5, 2));
        assert_eq!((n("100.0").int, n("100.0").decimals), (Some(100), 1));
        assert_eq!(n("0xFFFFFFFFFFFFFFFF").int, Some(u64::MAX.into()));
        assert_eq!((n("1.25e1").float, n("1.25e1").decimals), (12.5, 1));
        assert_eq!((n("2e3").int, n("2e-3").decimals), (Some(2000), 3));
        assert_eq!((n(".5").float, n("5.").float), (0.5, 5.0));
        for bad in ["abc", "1,5", "nan", "inf", "-", "0x", "0x-1", "--1", "1e", ".", "1.2.3", "é"] {
            assert!(Number::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Number::parse("  "), Err(InputError::Empty));
        assert_eq!(Number::parse("1e999"), Err(InputError::NoPossibleType));
    }

    #[test]
    fn parses_byte_patterns() {
        let p = Pattern::hex("8B01 ?? 4? * ?F").unwrap();
        assert_eq!(p.bytes, [0x8b, 0x01, 0, 0x40, 0, 0x0f]);
        assert_eq!(p.mask, [0xff, 0xff, 0, 0xf0, 0, 0x0f]);
        assert!(p.matches(&[0x8b, 1, 9, 0x4c, 7, 0xaf]) && !p.matches(&[0x8b, 1, 9, 0x5c, 7, 0xaf]));
        assert!(!p.matches(&[0x8b, 1, 9, 0x4c, 7]));
        assert_eq!(Pattern::hex("?? *"), Err(InputError::OnlyWildcards));
        assert_eq!(Pattern::hex("8B 0"), Err(InputError::BadBytes("0".into())));
        assert_eq!(Pattern::hex("GG"), Err(InputError::BadBytes("GG".into())));
        assert_eq!(Pattern::hex(&"00".repeat(MAX_PATTERN + 1)), Err(InputError::TooLong));
    }

    #[test]
    fn text_case_applies_to_ascii_letters_only() {
        let p = Pattern::text("Hp 1", Encoding::Utf8, true).unwrap();
        assert!(p.matches(b"hP 1") && !p.matches(b"hP\x001"));
        let p = Pattern::text("aš", Encoding::Utf16, true).unwrap();
        assert!(p.matches(&[b'A', 0, 0x61, 1]) && !p.matches(&[b'A', 0, 0x41, 1]));
    }

    #[test]
    fn shows_values_readably() {
        assert_eq!(Value::Float(87.0).to_string(), "87");
        assert_eq!(Value::Double(5.27766e30).to_string(), "5.27766e30");
        assert_eq!(Value::Float(f32::NAN).to_string(), "NaN");
        assert_eq!(Value::Bytes(vec![0, 0xae, 0x42]).to_string(), "00 AE 42");
        assert_eq!(Kind::Bytes2.decode(&[0xcd, 0xcc]), Value::Int(-13107));
        assert_eq!(Kind::Byte.decode(&[0xcd]), Value::Int(205));
    }
}
