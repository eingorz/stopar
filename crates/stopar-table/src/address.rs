//! Address expressions as written in tables: `game.exe+6A1B240`, `"My Game.exe"+10`,
//! `[[game.exe+10]+20]+8`, `+1A0` relative to the parent. Numbers are hexadecimal.

use std::fmt;

const MAX_LEN: usize = 4096;
const MAX_DEPTH: usize = 32;

/// What an expression may refer to.
pub trait Lookup {
    /// Address of a module or a symbol; case does not matter.
    fn name(&self, name: &str) -> Option<u64>;
    /// The longest known name `text` starts with and its length. Needed for names with `-` or spaces
    /// written without quotes.
    fn prefix(&self, text: &str) -> Option<(usize, u64)>;
    /// A name is missing. Returns whether others may be known now, for example because a module has just been loaded.
    fn renew(&self) -> bool {
        false
    }
    fn pointer(&self, addr: u64) -> Option<u64>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressError {
    Empty,
    /// Text that makes no sense at this place.
    Syntax(String),
    /// A module that is not loaded or a symbol that a script would define.
    UnknownName(String),
    /// A pointer that cannot be followed.
    BadPointer(u64),
    /// A relative address, but the parent has none.
    NoParent,
}

impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AddressError::Empty => write!(f, "enter an address"),
            AddressError::Syntax(text) if text.is_empty() => write!(f, "the address is not complete"),
            AddressError::Syntax(text) => write!(f, "\"{text}\" is not an address"),
            AddressError::UnknownName(name) => write!(f, "{name} is not loaded"),
            AddressError::BadPointer(addr) => write!(f, "no valid pointer at {addr:X}"),
            AddressError::NoParent => write!(f, "the parent has no address"),
        }
    }
}

impl std::error::Error for AddressError {}

type Result<T> = std::result::Result<T, AddressError>;

/// Whether the address counts from that of the parent.
pub fn is_relative(text: &str) -> bool {
    text.trim_start().starts_with(['+', '-'])
}

/// Address of an entry: the expression and then the offsets. As in the file, the last offset is
/// applied first.
pub fn resolve(text: &str, offsets: &[String], parent: Option<u64>, lookup: &dyn Lookup) -> Result<u64> {
    let mut at = evaluate(text, parent, lookup)?;
    for offset in offsets.iter().rev() {
        let target = lookup.pointer(at).filter(|target| *target != 0).ok_or(AddressError::BadPointer(at))?;
        at = evaluate(offset, Some(0), lookup)?.wrapping_add(target);
    }
    Ok(at)
}

fn evaluate(text: &str, parent: Option<u64>, lookup: &dyn Lookup) -> Result<u64> {
    let text = text.trim();
    if text.is_empty() {
        return Err(AddressError::Empty);
    }
    if text.len() > MAX_LEN {
        return Err(AddressError::Syntax(text.chars().take(20).collect()));
    }
    let mut parser = Parser { rest: text, depth: 0, lookup };
    let start = if is_relative(text) { parent.ok_or(AddressError::NoParent)? } else { 0 };
    let value = parser.sum(start)?;
    if parser.rest.is_empty() { Ok(value) } else { Err(parser.unexpected()) }
}

struct Parser<'a> {
    rest: &'a str,
    depth: usize,
    lookup: &'a dyn Lookup,
}

impl<'a> Parser<'a> {
    fn unexpected(&self) -> AddressError {
        AddressError::Syntax(self.rest.chars().take(20).collect())
    }

    fn eat(&mut self, c: char) -> bool {
        let rest = self.rest.trim_start();
        let found = rest.strip_prefix(c);
        self.rest = found.unwrap_or(rest).trim_start();
        found.is_some()
    }

    fn sum(&mut self, start: u64) -> Result<u64> {
        let mut value = if self.rest.starts_with(['+', '-']) { start } else { self.product()? };
        loop {
            if self.eat('+') {
                value = value.wrapping_add(self.product()?);
            } else if self.eat('-') {
                value = value.wrapping_sub(self.product()?);
            } else {
                return Ok(value);
            }
        }
    }

    fn product(&mut self) -> Result<u64> {
        let mut value = self.term()?;
        while self.eat('*') {
            value = value.wrapping_mul(self.term()?);
        }
        Ok(value)
    }

    fn term(&mut self) -> Result<u64> {
        if self.eat('[') {
            if self.depth == MAX_DEPTH {
                return Err(self.unexpected());
            }
            self.depth += 1;
            let at = self.sum(0)?;
            self.depth -= 1;
            if !self.eat(']') {
                return Err(self.unexpected());
            }
            return self.lookup.pointer(at).filter(|t| *t != 0).ok_or(AddressError::BadPointer(at));
        }
        if let Some(rest) = self.rest.strip_prefix('"') {
            let (name, rest) = rest.split_once('"').ok_or_else(|| self.unexpected())?;
            self.rest = rest;
            let again = || if self.lookup.renew() { self.lookup.name(name) } else { None };
            return self.lookup.name(name).or_else(again).ok_or_else(|| AddressError::UnknownName(name.to_owned()));
        }
        if let Some(addr) = self.known() {
            return Ok(addr);
        }
        let word = self.word();
        if word.is_empty() {
            return Err(self.unexpected());
        }
        if let Some(value) = number(word) {
            self.rest = &self.rest[word.len()..];
            return Ok(value);
        }
        if word.chars().all(|c| c.is_alphanumeric() || " _.-$@!?:'()&,".contains(c)) {
            if self.lookup.renew()
                && let Some(addr) = self.known()
            {
                return Ok(addr);
            }
            return Err(AddressError::UnknownName(word.to_owned()));
        }
        Err(self.unexpected())
    }

    /// The address of the known name that comes next.
    fn known(&mut self) -> Option<u64> {
        let (len, addr) = self.lookup.prefix(self.rest).filter(|(len, _)| ends_name(&self.rest[*len..]))?;
        self.rest = &self.rest[len..];
        Some(addr)
    }

    /// Up to the next operator. The name of a program that is not loaded may contain `-`.
    fn word(&self) -> &'a str {
        let lower = self.rest.to_ascii_lowercase();
        let end = [".exe", ".dll"].iter().filter_map(|e| lower.find(e).map(|at| at + 4)).min();
        let name = end.map(|end| &self.rest[..end]).filter(|n| !n.contains(['+', '*', '[', ']', '"']));
        name.unwrap_or_else(|| self.rest.split(['+', '-', '*', '[', ']', '"']).next().unwrap_or("").trim_end())
    }
}

fn ends_name(rest: &str) -> bool {
    let rest = rest.trim_start();
    rest.is_empty() || rest.starts_with(['+', '-', '*', ']'])
}

fn number(word: &str) -> Option<u64> {
    if let Some(decimal) = word.strip_prefix('#') {
        return decimal.bytes().all(|b| b.is_ascii_digit()).then(|| decimal.parse().ok())?;
    }
    let hex = ["0x", "0X", "$"].iter().find_map(|p| word.strip_prefix(p)).unwrap_or(word);
    hex.bytes().all(|b| b.is_ascii_hexdigit()).then(|| u64::from_str_radix(hex, 16).ok())?
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Game;

    impl Lookup for Game {
        fn name(&self, name: &str) -> Option<u64> {
            let all = [("game.exe", 0x40_0000), ("My-Game Win64.exe", 0x1_4000_0000), ("abc.dll", 0x1000)];
            all.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, a)| *a)
        }

        fn prefix(&self, text: &str) -> Option<(usize, u64)> {
            (1..=text.len()).rev().filter(|l| text.is_char_boundary(*l)).find_map(|l| Some((l, self.name(&text[..l])?)))
        }

        fn pointer(&self, addr: u64) -> Option<u64> {
            match addr {
                0x40_0010 => Some(0x2000),
                0x2020 => Some(0x3000),
                0x40_0050 => Some(0),
                _ => None,
            }
        }
    }

    fn at(text: &str) -> Result<u64> {
        resolve(text, &[], Some(0x500), &Game)
    }

    #[test]
    fn expressions() {
        for (text, expected) in [
            ("1F4A", 0x1f4a),
            ("0x1f4a", 0x1f4a),
            ("#100", 100),
            ("game.exe+10", 0x40_0010),
            ("\"GAME.exe\"+0000C574", 0x40_c574),
            ("game.exe + 10 - 8", 0x40_0008),
            ("My-Game Win64.exe+6A", 0x1_4000_006a),
            ("[game.exe+10]+20", 0x2020),
            ("[[game.exe+10]+20]+8", 0x3008),
            ("+1A8*8", 0x500 + 0x1a8 * 8),
            ("+15F+5", 0x500 + 0x164),
            ("-8", 0x4f8),
        ] {
            assert_eq!(at(text), Ok(expected), "{text}");
        }
    }

    #[test]
    fn the_last_offset_is_applied_first() {
        let offsets = ["8".to_owned(), "4*8".to_owned()];
        assert_eq!(resolve("game.exe+10", &offsets, None, &Game), Ok(0x3008));
        let negative = ["-10".to_owned()];
        assert_eq!(resolve("game.exe+10", &negative, None, &Game), Ok(0x1ff0));
    }

    #[test]
    fn errors_say_what_is_wrong() {
        let unknown = |n: &str| Err(AddressError::UnknownName(n.into()));
        let syntax = |n: &str| Err(AddressError::Syntax(n.into()));
        assert_eq!(at("health_base+8"), unknown("health_base"));
        assert_eq!(at("Other-Game.exe+8"), unknown("Other-Game.exe"));
        assert_eq!(at("\"x y\"+8"), unknown("x y"));
        assert_eq!(at("game.exe+50"), Ok(0x40_0050));
        assert_eq!(at("[game.exe+50]"), Err(AddressError::BadPointer(0x40_0050)));
        assert_eq!(at("[game.exe+10"), syntax(""));
        assert_eq!(at("10+"), syntax(""));
        assert_eq!(at("10]"), syntax("]"));
        assert_eq!(at("  "), Err(AddressError::Empty));
        assert_eq!(resolve("+10", &[], None, &Game), Err(AddressError::NoParent));
        assert!(at(&"[".repeat(100_000)).is_err() && at(&"[".repeat(1000)).is_err());
    }
}
