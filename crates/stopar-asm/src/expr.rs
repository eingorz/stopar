//! Numbers, names and sums of them, as Auto Assembler scripts write them. Numbers are hexadecimal.

use iced_x86::Register;
use std::fmt;

const MAX_LEN: usize = 4096;
const MAX_TERMS: usize = 64;
const MAX_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Term {
    Number(u64),
    Register(Register),
    /// A label, a symbol or a module.
    Name(String),
    /// Such as `dead`: a number, unless the script gives this name to something.
    Either(String, u64),
    /// The pointer stored at an address.
    Pointer(Box<Expr>),
}

/// A sum of products.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Expr {
    /// Whether the product is subtracted, and its factors.
    pub terms: Vec<(bool, Vec<Term>)>,
}

/// What names stand for.
pub(crate) trait Names {
    fn name(&self, name: &str) -> Option<u64>;
    /// Only names from the script itself.
    fn own_name(&self, name: &str) -> Option<u64>;
    fn pointer(&self, addr: u64) -> Option<u64>;
}

/// An expression with registers left as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Linear {
    pub base: Register,
    pub index: Register,
    pub scale: u32,
    pub value: u64,
}

pub(crate) type Result<T> = std::result::Result<T, String>;

impl Expr {
    pub fn parse(text: &str) -> Result<Self> {
        if text.len() > MAX_LEN {
            return Err("this is too long".into());
        }
        let mut parser = Parser { rest: text.trim(), depth: 0 };
        if parser.rest.is_empty() {
            return Err("something is missing here".into());
        }
        let expr = parser.sum()?;
        if parser.rest.is_empty() { Ok(expr) } else { Err(parser.unexpected()) }
    }

    /// The name, if there is nothing else, and whether it may be a number as well.
    pub fn as_name(&self) -> Option<(&str, bool)> {
        match self.terms.as_slice() {
            [(false, factors)] => match factors.as_slice() {
                [Term::Name(name)] => Some((name, false)),
                [Term::Either(name, _)] => Some((name, true)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The register, if there is nothing else.
    pub fn as_register(&self) -> Option<Register> {
        match self.terms.as_slice() {
            [(false, factors)] => match factors.as_slice() {
                [Term::Register(r)] => Some(*r),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the value depends on more than what is written.
    pub fn is_named(&self) -> bool {
        self.terms.iter().flat_map(|(_, f)| f).any(|t| matches!(t, Term::Name(_) | Term::Pointer(_)))
    }

    /// The value of an expression without registers.
    pub fn value(&self, names: &dyn Names) -> Result<u64> {
        let linear = self.linear(names)?;
        if linear.base != Register::None || linear.index != Register::None {
            return Err("a register cannot be here".into());
        }
        Ok(linear.value)
    }

    pub fn linear(&self, names: &dyn Names) -> Result<Linear> {
        let mut out = Linear { base: Register::None, index: Register::None, scale: 1, value: 0 };
        for (negative, factors) in &self.terms {
            let (mut value, mut register) = (1u64, None);
            for factor in factors {
                let number = match factor {
                    Term::Number(n) => *n,
                    Term::Name(name) => names.name(name).ok_or_else(|| format!("the name {name} is not known"))?,
                    Term::Either(name, number) => names.own_name(name).unwrap_or(*number),
                    Term::Pointer(inside) => {
                        let at = inside.value(names)?;
                        names.pointer(at).filter(|p| *p != 0).ok_or_else(|| format!("no valid pointer at {at:X}"))?
                    }
                    Term::Register(r) => {
                        if register.replace(*r).is_some() {
                            return Err("registers cannot be multiplied".into());
                        }
                        continue;
                    }
                };
                value = value.wrapping_mul(number);
            }
            let Some(register) = register else {
                out.value = if *negative { out.value.wrapping_sub(value) } else { out.value.wrapping_add(value) };
                continue;
            };
            if *negative || !register.is_gpr32() && !register.is_gpr64() {
                return Err(format!("the register {} cannot be here", lower(register)));
            }
            match value {
                1 if out.base == Register::None => out.base = register,
                1 | 2 | 4 | 8 if out.index == Register::None => (out.index, out.scale) = (register, value as u32),
                1 | 2 | 4 | 8 => return Err("an address can have only two registers".into()),
                n => return Err(format!("a register can be multiplied by 1, 2, 4 or 8, not by {n:X}")),
            }
        }
        // The stack pointer cannot be an index.
        if matches!(out.index, Register::ESP | Register::RSP) {
            if out.scale != 1 || matches!(out.base, Register::ESP | Register::RSP) {
                return Err("the stack pointer cannot be multiplied".into());
            }
            std::mem::swap(&mut out.base, &mut out.index);
        }
        let sizes = [out.base, out.index].map(|r| (r != Register::None).then(|| r.size()));
        if let [Some(a), Some(b)] = sizes
            && a != b
        {
            return Err("both registers have to have the same size".into());
        }
        Ok(out)
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (negative, factors)) in self.terms.iter().enumerate() {
            match (negative, i) {
                (true, _) => write!(f, "-")?,
                (false, 0) => {}
                (false, _) => write!(f, "+")?,
            }
            for (i, factor) in factors.iter().enumerate() {
                if i > 0 {
                    write!(f, "*")?;
                }
                match factor {
                    Term::Number(n) => write!(f, "{n:X}")?,
                    Term::Register(r) => write!(f, "{}", lower(*r))?,
                    Term::Name(name) | Term::Either(name, _) => write!(f, "{name}")?,
                    Term::Pointer(inside) => write!(f, "[{inside}]")?,
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn lower(register: Register) -> String {
    format!("{register:?}").to_ascii_lowercase()
}

struct Parser<'a> {
    rest: &'a str,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn unexpected(&self) -> String {
        match self.rest.chars().take(20).collect::<String>() {
            text if text.is_empty() => "the line is not complete".into(),
            text => format!("\"{text}\" does not belong here"),
        }
    }

    fn eat(&mut self, c: char) -> bool {
        let rest = self.rest.trim_start();
        let found = rest.strip_prefix(c);
        self.rest = found.unwrap_or(rest).trim_start();
        found.is_some()
    }

    fn sum(&mut self) -> Result<Expr> {
        let mut terms = Vec::new();
        let mut negative = self.eat('-');
        if !negative {
            self.eat('+');
        }
        loop {
            let mut factors = vec![self.term()?];
            while self.eat('*') {
                factors.push(self.term()?);
            }
            terms.push((negative, factors));
            if terms.len() > MAX_TERMS {
                return Err("this is too long".into());
            }
            negative = self.eat('-');
            if !negative && !self.eat('+') {
                return Ok(Expr { terms });
            }
            // Such as `rbp+-8`.
            if self.eat('-') {
                negative = !negative;
            }
        }
    }

    fn term(&mut self) -> Result<Term> {
        if self.eat('[') {
            if self.depth == MAX_DEPTH {
                return Err("too many brackets".into());
            }
            self.depth += 1;
            let inside = self.sum()?;
            self.depth -= 1;
            return if self.eat(']') { Ok(Term::Pointer(Box::new(inside))) } else { Err(self.unexpected()) };
        }
        if let Some(rest) = self.rest.strip_prefix('"') {
            let (name, rest) = rest.split_once('"').ok_or("the quote is not closed")?;
            self.rest = rest.trim_start();
            return Ok(Term::Name(name.to_owned()));
        }
        if self.rest.starts_with(['\'', '(']) {
            let (value, len) = literal(self.rest)?;
            self.rest = self.rest[len..].trim_start();
            return Ok(Term::Number(value));
        }
        let word = self.word();
        if word.is_empty() || !word.chars().all(|c| c.is_alphanumeric() || " _.-$@!?:#&~".contains(c)) {
            return Err(self.unexpected());
        }
        let is_module = word.contains(".exe") || word.contains(".dll");
        if word.contains(' ') && !is_module {
            self.rest = word[word.find(' ').unwrap_or(0)..].trim_start();
            return Err(self.unexpected());
        }
        self.rest = self.rest[word.len()..].trim_start();
        if let Some(register) = crate::encode::register(&word.to_ascii_lowercase()) {
            return Ok(Term::Register(register));
        }
        Ok(match number(word) {
            None => Term::Name(word.to_owned()),
            Some(value) if word.starts_with(|c: char| c.is_ascii_alphabetic()) => Term::Either(word.to_owned(), value),
            Some(value) => Term::Number(value),
        })
    }

    /// Up to the next operator. The name of a program may contain `-`.
    fn word(&self) -> &'a str {
        let lower = self.rest.to_ascii_lowercase();
        let end = [".exe", ".dll"].iter().filter_map(|e| lower.find(e).map(|at| at + 4)).min();
        let name = end.and_then(|end| self.rest.get(..end)).filter(|n| !n.contains(['+', '*', '[', ']', '"', ',']));
        name.unwrap_or_else(|| {
            self.rest.split(['+', '-', '*', '[', ']', '"', ',', '(']).next().unwrap_or("").trim_end()
        })
    }
}

/// A plain number: hexadecimal, or decimal with `#`.
pub(crate) fn number(word: &str) -> Option<u64> {
    if let Some(decimal) = word.strip_prefix('#') {
        return decimal.bytes().all(|b| b.is_ascii_digit()).then(|| decimal.parse().ok())?;
    }
    let hex = ["0x", "0X", "$"].iter().find_map(|p| word.strip_prefix(p)).unwrap_or(word);
    (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u64::from_str_radix(hex, 16).ok())?
}

/// `(float)1.5`, `(double)-1`, `(int)100` or `'A'` at the start of the text, with its length.
fn literal(text: &str) -> Result<(u64, usize)> {
    if let Some(rest) = text.strip_prefix('\'') {
        let (inside, _) = rest.split_once('\'').ok_or("the quote is not closed")?;
        if inside.is_empty() || inside.len() > 8 {
            return Err("only 1 to 8 characters fit here".into());
        }
        let value = inside.bytes().rev().fold(0, |value, b| value << 8 | u64::from(b));
        return Ok((value, inside.len() + 2));
    }
    let close = text.find(')').ok_or("the bracket is not closed")?;
    let kind = text[1..close].trim().to_ascii_lowercase();
    let after = &text[close + 1..];
    let start = after.len() - after.trim_start().len();
    let number = &after[start..];
    let is_part = |(i, c): &(usize, char)| {
        c.is_ascii_digit()
            || *c == '.'
            || "+-".contains(*c) && (*i == 0 || number[..*i].ends_with(['e', 'E']))
            || "eE".contains(*c) && *i > 0
    };
    let len = number.char_indices().take_while(is_part).count();
    let number = &number[..len];
    let bad = || format!("\"{number}\" is not a number");
    let value = match kind.as_str() {
        "float" => number.parse::<f32>().map_err(|_| bad())?.to_bits().into(),
        "double" => number.parse::<f64>().map_err(|_| bad())?.to_bits(),
        "int" => number.parse::<i64>().map_err(|_| bad())? as u64,
        _ => return Err(format!("({kind}) is not supported, only (float), (double) and (int) are")),
    };
    Ok((value, close + 1 + start + len))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Game;

    impl Names for Game {
        fn name(&self, name: &str) -> Option<u64> {
            match name {
                "my-game x.exe" => Some(0x40_0000),
                "Stats:Mod" => Some(0x1000),
                "hook" => Some(0x2000),
                _ => None,
            }
        }

        fn own_name(&self, name: &str) -> Option<u64> {
            (name == "dead").then_some(7)
        }

        fn pointer(&self, addr: u64) -> Option<u64> {
            (addr == 0x2008).then_some(0x5000)
        }
    }

    fn value(text: &str) -> Result<u64> {
        Expr::parse(text)?.value(&Game)
    }

    #[test]
    fn values() {
        for (text, expected) in [
            ("10", 0x10),
            ("#10", 10),
            ("$1f", 0x1f),
            ("0x1F", 0x1f),
            ("-1", u64::MAX),
            ("hook+5", 0x2005),
            ("hook + 5 - 1", 0x2004),
            ("my-game x.exe+10", 0x40_0010),
            ("\"my-game x.exe\"+10*2", 0x40_0020),
            ("Stats:Mod+a0", 0x10a0),
            ("[hook+8]+10", 0x5010),
            ("(float)1", 0x3f80_0000),
            ("(float)-1.5", 0xbfc0_0000),
            ("(float)1e2", 0x42c8_0000),
            ("(double)1.0", 0x3ff0_0000_0000_0000),
            ("(int)100", 100),
            ("'AB'", 0x4241),
            ("dead+beef", 0xbeef + 7),
        ] {
            assert_eq!(value(text), Ok(expected), "{text}");
        }
    }

    #[test]
    fn errors() {
        for text in ["", "1+", "hook 5", "[hook", "hook]", "(float)x", "(bool)1", "''", "eax+1", "nothing", "[10]"] {
            assert!(value(text).is_err(), "{text}");
        }
        assert!(value(&"[".repeat(100_000)).is_err());
        assert!(value(&"1+".repeat(100_000)).is_err());
    }

    #[test]
    fn registers() {
        let linear = |text: &str| Expr::parse(text).unwrap().linear(&Game);
        let expect = |base, index, scale, value| Ok(Linear { base, index, scale, value });
        use Register::{EAX, EBP, EBX, ESP, None, RAX, RBP};
        assert_eq!(linear("ebp-28"), expect(EBP, None, 1, -0x28i64 as u64));
        assert_eq!(linear("eax+ebx*4+hook"), expect(EAX, EBX, 4, 0x2000));
        assert_eq!(linear("4*eax"), expect(None, EAX, 4, 0));
        assert_eq!(linear("eax+esp"), expect(ESP, EAX, 1, 0));
        assert_eq!(linear("rax*8+rbp"), expect(RBP, RAX, 8, 0));
        for text in ["eax*3", "eax+ebx+ecx", "-eax", "esp*2", "rax+ebx", "al+1", "eax*ebx"] {
            assert!(linear(text).is_err(), "{text}");
        }
    }
}
