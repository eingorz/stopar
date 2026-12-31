//! The text of an Auto Assembler script as lines with commands and instructions. Nothing here needs a process.

use crate::{
    encode::{self, Prefix, Reach},
    expr::{Expr, Result, Term, number},
};
use iced_x86::{Mnemonic, Register};
use std::collections::{BTreeSet, HashMap};

/// Longest script, also after `define` has replaced its names.
pub const MAX_SCRIPT: usize = 1 << 20;
const MAX_EXPANDED: usize = 2 << 20;
/// Most memory for one `alloc`, and most bytes of `resb`, `nop` and the like.
pub const MAX_SPACE: u64 = 1 << 20;
/// Most allocations and most patterns in one part of a script. Each pattern means a search of the game.
const MAX_ALLOCS: usize = 256;
const MAX_SCANS: usize = 512;
const MAX_SYMBOLS: usize = 4096;
/// Longest pattern of `aobscan`.
const MAX_PATTERN: usize = 4096;
/// Most messages for one script; the rest would only repeat them.
pub const MAX_PROBLEMS: usize = 100;

/// What is wrong on a line, counted from one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Problem {
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Memory {
    pub size: Option<usize>,
    pub segment: Register,
    pub at: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Argument {
    Register(Register),
    Memory(Memory),
    Value(Expr),
    /// `@f` and `@b`.
    Anonymous {
        forward: bool,
    },
}

/// Plain numbers are by far the most common and take no memory of their own.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Number(u64),
    Expr(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Statement {
    /// `name:` is a label, or the address where the following lines go.
    At(Expr),
    /// `@@:`
    Anonymous,
    Instruction {
        prefix: Option<Prefix>,
        mnemonic: Mnemonic,
        arguments: Vec<Argument>,
        /// From `jmp short` and `jmp far`.
        reach: Option<Reach>,
    },
    Data {
        size: usize,
        values: Vec<Value>,
    },
    /// The same byte again and again. It is written out only when the script is translated, where the size of the
    /// result is limited; a short line may ask for a lot.
    Fill {
        byte: u8,
        count: usize,
    },
    Align {
        to: u64,
        fill: Option<u8>,
    },
    /// The instruction that is at the address now, moved here.
    Reassemble(Expr),
    /// Bytes that are at the address now.
    ReadMemory(Expr, usize),
}

/// Bytes to look for; the second of each pair says which bits matter.
pub type Pattern = Vec<(u8, u8)>;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Where {
    Everywhere,
    Module(String),
    Between(Expr, Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Command {
    Alloc {
        name: String,
        size: u64,
        near: Option<Expr>,
        global: bool,
    },
    Scan {
        name: String,
        place: Where,
        pattern: Pattern,
    },
    Assert(Expr, Pattern),
    Register(String),
    /// `None` means all.
    Unregister(Option<String>),
    Dealloc(Option<String>),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Section {
    pub commands: Vec<(usize, Command)>,
    /// In lower case, like all names.
    pub labels: BTreeSet<String>,
    pub code: Vec<(usize, Statement)>,
}

/// A script that has been read. Whether it fits a game turns out only when it is resolved.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Script {
    pub(crate) enable: Section,
    pub(crate) disable: Section,
}

impl Script {
    /// Reads a script, or says what is wrong with it.
    pub fn parse(source: &str) -> std::result::Result<Self, Vec<Problem>> {
        if source.len() > MAX_SCRIPT {
            return Err(vec![Problem { line: 1, text: format!("the script is longer than {} kB", MAX_SCRIPT >> 10) }]);
        }
        let mut reader = Reader::default();
        let lines = strip_comments(source, &mut reader.problems);
        reader.read(&lines);
        let mut problems = reader.problems;
        if problems.is_empty() {
            return Ok(reader.script);
        }
        problems.sort();
        problems.dedup();
        problems.truncate(MAX_PROBLEMS);
        Err(problems)
    }
}

/// Removes comments. What is left keeps its line.
fn strip_comments(source: &str, problems: &mut Vec<Problem>) -> Vec<String> {
    let mut lines = Vec::new();
    let mut inside: Option<(&str, usize)> = None;
    // Lua and C, until the script returns to assembler.
    let mut foreign = false;
    for (number, line) in source.lines().enumerate() {
        if problems.len() > MAX_PROBLEMS {
            break;
        }
        let number = number + 1;
        let mut out = String::new();
        let mut rest = line;
        let mut quote = None;
        while !rest.is_empty() {
            if let Some((end, _)) = inside {
                match rest.find(end) {
                    Some(at) => rest = &rest[at + end.len()..],
                    None => break,
                }
                inside = None;
                out.push(' ');
                continue;
            }
            if quote.is_none()
                && rest.starts_with("{$")
                && let Some((directive, after)) = rest[2..].split_once('}')
            {
                let name = directive.trim().to_ascii_lowercase();
                rest = after;
                let language = match name.as_str() {
                    "asm" | "strict" => {
                        foreign &= name != "asm";
                        continue;
                    }
                    "lua" | "luacode" => "Lua is not supported yet",
                    "c" | "ccode" => "C code is not supported",
                    _ => {
                        problems.push(Problem { line: number, text: format!("{{${name}}} is not supported") });
                        continue;
                    }
                };
                foreign = true;
                problems.push(Problem { line: number, text: language.into() });
                continue;
            }
            if foreign {
                let skip = rest.chars().next().map_or(0, char::len_utf8);
                rest = rest[skip..].find("{$").map_or("", |at| &rest[skip + at..]);
                continue;
            }
            if quote.is_none() {
                if rest.starts_with("//") {
                    break;
                }
                let comment = [("/*", "*/"), ("{", "}")].into_iter().find(|(start, _)| rest.starts_with(start));
                if let Some((start, end)) = comment {
                    inside = Some((end, number));
                    rest = &rest[start.len()..];
                    continue;
                }
            }
            let c = rest.chars().next().unwrap_or_default();
            if c == '\'' || c == '"' {
                quote = match quote {
                    None => Some(c),
                    Some(open) if open == c => None,
                    open => open,
                };
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
        lines.push(out);
    }
    if let Some((_, line)) = inside {
        problems.push(Problem { line, text: "the comment is not closed".into() });
    }
    lines
}

#[derive(Default)]
struct Reader {
    script: Script,
    problems: Vec<Problem>,
    /// Which part the lines belong to; `None` before the first one means both.
    enabling: Option<bool>,
    /// Texts by name, separately for both parts.
    defines: [HashMap<String, String>; 2],
    expanded: usize,
}

impl Reader {
    fn read(&mut self, lines: &[String]) {
        for (i, line) in lines.iter().enumerate() {
            let line = line.trim();
            if self.problems.len() > MAX_PROBLEMS {
                return;
            }
            if line.is_empty() {
                continue;
            }
            match line.to_ascii_lowercase().as_str() {
                "[enable]" => self.enabling = Some(true),
                "[disable]" => self.enabling = Some(false),
                _ => {
                    let parts = [(0, self.enabling != Some(false)), (1, self.enabling != Some(true))];
                    for (part, _) in parts.into_iter().filter(|(_, applies)| *applies) {
                        if let Err(text) = self.line(i + 1, line, part) {
                            self.problems.push(Problem { line: i + 1, text });
                        }
                    }
                }
            }
        }
    }

    fn line(&mut self, number: usize, line: &str, part: usize) -> Result<()> {
        let is_define = command(line).is_some_and(|(name, _)| name.eq_ignore_ascii_case("define"));
        let line = if is_define { line.to_owned() } else { self.expand(line, part)? };
        let line = line.trim();
        let common = self.enabling.is_none();
        if let Some((name, inside)) = command(line) {
            let inside = inside.trim();
            if is_define {
                let (name, text) = inside.split_once(',').ok_or("write define(name,text)")?;
                let (name, text) = (identifier(name)?, self.expand(text.trim(), part)?);
                if text.len() > MAX_PATTERN * 4 {
                    return Err("the text is too long".into());
                }
                self.defines[part].insert(name, text);
                return Ok(());
            }
            let section = if part == 0 { &mut self.script.enable } else { &mut self.script.disable };
            return section.command(number, &name.to_ascii_lowercase(), inside, part == 1, common);
        }
        let section = if part == 0 { &mut self.script.enable } else { &mut self.script.disable };
        section.statement(number, line)
    }

    /// Replaces names from `define` by their texts, whole words only.
    fn expand(&mut self, line: &str, part: usize) -> Result<String> {
        let defines = &self.defines[part];
        let mut out = String::new();
        let mut rest = line;
        let mut quoted = false;
        while let Some(c) = rest.chars().next() {
            let len = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
            if len == 0 {
                quoted ^= c == '\'';
                out.push(c);
                rest = &rest[c.len_utf8()..];
                continue;
            }
            let word = &rest[..len];
            let named = !quoted && !defines.is_empty();
            let found = named.then(|| defines.get(&word.to_ascii_lowercase())).flatten();
            out.push_str(found.map_or(word, String::as_str));
            rest = &rest[len..];
            if out.len() > MAX_EXPANDED {
                return Err("the line is too long".into());
            }
        }
        self.expanded += out.len();
        if self.expanded > MAX_EXPANDED { Err("define makes the script too long".into()) } else { Ok(out) }
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || "_.$".contains(c)
}

/// `name(inside)`. A size or a type in brackets is no command.
fn command(line: &str) -> Option<(&str, &str)> {
    let (name, rest) = line.split_once('(')?;
    let name = name.trim_end();
    let plain = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let data = ["db", "dw", "dd", "dq"].iter().any(|d| name.eq_ignore_ascii_case(d));
    (plain && !data).then(|| (name, rest.trim_end().strip_suffix(')').unwrap_or(rest)))
}

/// A name of a label, an allocation and the like, in lower case.
fn identifier(text: &str) -> Result<String> {
    let text = text.trim();
    let text = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(text);
    let valid = |c: char| c.is_alphanumeric() || "_.$:@!?#".contains(c);
    if text.is_empty() || text.len() > 200 || !text.chars().all(valid) {
        return Err(format!("\"{}\" is not a name", text.chars().take(40).collect::<String>()));
    }
    Ok(text.to_ascii_lowercase())
}

/// Sizes are decimal, unlike numbers in code.
fn size(text: &str) -> Result<u64> {
    let text = text.trim();
    let hex = text.strip_prefix('$').or_else(|| text.strip_prefix("0x"));
    let value = hex.map_or_else(|| text.parse().ok(), |hex| u64::from_str_radix(hex, 16).ok());
    match value {
        Some(size) if (1..=MAX_SPACE).contains(&size) => Ok(size),
        Some(_) => Err(format!("the size has to be from 1 to {MAX_SPACE}")),
        None => Err(format!("\"{text}\" is not a size")),
    }
}

/// `48 8B ?? 05`, `488B`, with `?`, `??`, `*` or `x` for bytes that may be anything and `4?` for half of one.
pub(crate) fn pattern(text: &str) -> Result<Pattern> {
    let mut out = Pattern::new();
    let any = |c: char| "?*xX".contains(c);
    for token in text.split([' ', '\t', ',']).filter(|t| !t.is_empty()) {
        let bad = || format!("\"{}\" is not a byte", token.chars().take(20).collect::<String>());
        if token.chars().count() == 1 {
            out.push(match token.chars().next() {
                Some(c) if any(c) => (0, 0),
                c => (c.and_then(|c| c.to_digit(16)).ok_or_else(bad)? as u8, 0xff),
            });
            continue;
        }
        if !token.is_ascii() || token.len() % 2 != 0 {
            return Err(bad());
        }
        for pair in token.as_bytes().as_chunks::<2>().0 {
            let mut byte = (0, 0);
            for c in pair.map(char::from) {
                let half = if any(c) { (0, 0) } else { (c.to_digit(16).ok_or_else(bad)? as u8, 0xf) };
                byte = (byte.0 << 4 | half.0, byte.1 << 4 | half.1);
            }
            out.push(byte);
        }
        if out.len() > MAX_PATTERN {
            return Err("the pattern is too long".into());
        }
    }
    if out.iter().all(|(_, mask)| *mask == 0) {
        return Err("the pattern needs at least one known byte".into());
    }
    Ok(out)
}

impl Section {
    fn command(&mut self, line: usize, name: &str, inside: &str, disabling: bool, common: bool) -> Result<()> {
        let parts: Vec<&str> = inside.split(',').map(str::trim).collect();
        let wrong = |usage: &str| Err(format!("write {usage}"));
        // Several names may be in one command.
        let names = || inside.split([',', ' ']).filter(|n| !n.is_empty()).map(identifier).collect::<Result<Vec<_>>>();
        let mut push = |command| {
            let kind = std::mem::discriminant(&command);
            let limit = match command {
                Command::Scan { .. } => Some((MAX_SCANS, "too many patterns")),
                Command::Alloc { .. } => Some((MAX_ALLOCS, "too many allocations")),
                Command::Register(_) => Some((MAX_SYMBOLS, "too many symbols")),
                _ => None,
            };
            if let Some((most, why)) = limit
                && self.commands.iter().filter(|(_, c)| std::mem::discriminant(c) == kind).count() >= most
            {
                return Err(why.into());
            }
            self.commands.push((line, command));
            Ok(())
        };
        match name {
            "alloc" | "globalalloc" => {
                let global = name == "globalalloc";
                let (name, bytes, near) = match parts.as_slice() {
                    [name, bytes] => (*name, *bytes, None),
                    [name, bytes, near] => (*name, *bytes, Some(Expr::parse(near)?)),
                    _ => return wrong("alloc(name,size,near)"),
                };
                if disabling && !common {
                    return Err("memory cannot be allocated in [DISABLE]".into());
                }
                if disabling {
                    return Ok(());
                }
                push(Command::Alloc { name: identifier(name)?, size: size(bytes)?, near, global })
            }
            "dealloc" | "unregistersymbol" => {
                if !disabling && name == "dealloc" && !common {
                    return Err("memory is freed in [DISABLE]".into());
                }
                let all = if inside == "*" { vec![None] } else { names()?.into_iter().map(Some).collect() };
                for one in all {
                    push(if name == "dealloc" { Command::Dealloc(one) } else { Command::Unregister(one) })?;
                }
                Ok(())
            }
            "label" => {
                self.labels.extend(names()?);
                Ok(())
            }
            "registersymbol" => {
                for name in names()? {
                    push(Command::Register(name))?;
                }
                Ok(())
            }
            "aobscan" => {
                let Some((name, bytes)) = inside.split_once(',') else { return wrong("aobscan(name,bytes)") };
                push(Command::Scan { name: identifier(name)?, place: Where::Everywhere, pattern: pattern(bytes)? })
            }
            "aobscanmodule" => {
                let mut parts = inside.splitn(3, ',');
                let (Some(name), Some(module), Some(bytes)) = (parts.next(), parts.next(), parts.next()) else {
                    return wrong("aobscanmodule(name,module,bytes)");
                };
                let module = module.trim().trim_matches('"').to_owned();
                push(Command::Scan { name: identifier(name)?, place: Where::Module(module), pattern: pattern(bytes)? })
            }
            "aobscanregion" => {
                let mut parts = inside.splitn(4, ',');
                let (Some(name), Some(from), Some(to), Some(bytes)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    return wrong("aobscanregion(name,start,end,bytes)");
                };
                let place = Where::Between(Expr::parse(from)?, Expr::parse(to)?);
                push(Command::Scan { name: identifier(name)?, place, pattern: pattern(bytes)? })
            }
            "assert" => {
                let Some((at, bytes)) = inside.split_once(',') else { return wrong("assert(address,bytes)") };
                push(Command::Assert(Expr::parse(at)?, pattern(bytes)?))
            }
            "readmem" => {
                let [at, bytes] = parts.as_slice() else { return wrong("readmem(address,size)") };
                self.code.push((line, Statement::ReadMemory(Expr::parse(at)?, size(bytes)? as usize)));
                Ok(())
            }
            "reassemble" => {
                self.code.push((line, Statement::Reassemble(Expr::parse(inside)?)));
                Ok(())
            }
            "createthread" | "createthreadandwait" => {
                Err(format!("the command {name} is not supported: a crash of the new thread would end the game"))
            }
            "luacall" => Err("Lua is not supported yet".into()),
            _ => Err(format!("the command {} is not supported", name.chars().take(40).collect::<String>())),
        }
    }

    fn statement(&mut self, line: usize, text: &str) -> Result<()> {
        if let Some(at) = text.strip_suffix(':') {
            let statement = if at.trim() == "@@" { Statement::Anonymous } else { Statement::At(Expr::parse(at)?) };
            self.code.push((line, statement));
            return Ok(());
        }
        let (mut word, mut rest) = first_word(text);
        let mut prefix = None;
        loop {
            prefix = match word.as_str() {
                "lock" => Some(Prefix::Lock),
                "rep" | "repe" | "repz" => Some(Prefix::Rep),
                "repne" | "repnz" => Some(Prefix::Repne),
                _ => break,
            };
            (word, rest) = first_word(rest);
        }
        let statement = match word.as_str() {
            "db" => data(1, rest)?,
            "dw" => data(2, rest)?,
            "dd" => data(4, rest)?,
            "dq" => data(8, rest)?,
            "resb" | "resw" | "resd" | "resq" => {
                let unit = [("resb", 1), ("resw", 2), ("resd", 4), ("resq", 8)];
                let unit = unit.iter().find(|(n, _)| *n == word).map_or(1, |(_, u)| *u);
                let count = number(rest).filter(|n| *n <= MAX_SPACE / unit);
                Statement::Fill { byte: 0, count: (count.ok_or("this is not a size")? * unit) as usize }
            }
            "align" => {
                let mut parts = rest.split([' ', ',']).filter(|p| !p.is_empty()).map(number);
                let to = parts.next().flatten().filter(|n| n.is_power_of_two() && *n <= 0x1000);
                let fill = parts.next().map(|f| f.and_then(|f| u8::try_from(f).ok()).ok_or("this is not a byte"));
                Statement::Align { to: to.ok_or("write align and a power of two")?, fill: fill.transpose()? }
            }
            "nop" if !rest.is_empty() && number(rest).is_some() => {
                let count = number(rest).filter(|n| *n <= MAX_SPACE);
                Statement::Fill { byte: 0x90, count: count.ok_or("too many bytes")? as usize }
            }
            "int" if number(rest) == Some(3) => Statement::Fill { byte: 0xcc, count: 1 },
            _ => instruction(prefix, &word, rest)?,
        };
        if prefix.is_some() && !matches!(statement, Statement::Instruction { .. }) {
            return Err("a prefix can be only before an instruction".into());
        }
        self.code.push((line, statement));
        Ok(())
    }
}

fn first_word(text: &str) -> (String, &str) {
    let text = text.trim();
    let (word, rest) = text.split_once([' ', '\t']).unwrap_or((text, ""));
    // `nop, 5` is written as well.
    (word.strip_suffix(',').unwrap_or(word).to_ascii_lowercase(), rest.trim())
}

fn data(size: usize, text: &str) -> Result<Statement> {
    let mut values = Vec::new();
    for item in items(text)? {
        if let Some(text) = item.strip_prefix('\'').and_then(|t| t.strip_suffix('\''))
            && size <= 2
        {
            match size {
                1 => values.extend(text.bytes().map(|b| Value::Number(b.into()))),
                _ => values.extend(text.encode_utf16().map(|b| Value::Number(b.into()))),
            }
        } else {
            let value = Expr::parse(&item)?;
            values.push(match value.terms.as_slice() {
                [(false, factors)] if matches!(factors.as_slice(), [Term::Number(_)]) => match factors[0] {
                    Term::Number(number) => Value::Number(number),
                    _ => Value::Expr(Box::new(value)),
                },
                _ => Value::Expr(Box::new(value)),
            });
        }
    }
    if values.is_empty() { Err("the values are missing".into()) } else { Ok(Statement::Data { size, values }) }
}

/// Values separated by commas or spaces. A space next to an operator or behind a type does not separate.
fn items(text: &str) -> Result<Vec<String>> {
    let mut out = vec![String::new()];
    let mut quote = None;
    let mut brackets = 0i32;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match quote {
            Some(open) => {
                if c == open {
                    quote = None;
                }
            }
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == ',' && brackets == 0 => {
                out.push(String::new());
                continue;
            }
            None if c.is_whitespace() && brackets == 0 => {
                while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
                let before = text[..at].chars().next_back().unwrap_or(' ');
                let next = chars.peek().map_or(' ', |(_, c)| *c);
                let after_next = chars.peek().and_then(|(at, _)| text[*at..].chars().nth(1)).unwrap_or(' ');
                let joins = "+*-)".contains(before) || "+*".contains(next) || next == '-' && after_next == ' ';
                if !joins && !out.last().is_some_and(String::is_empty) {
                    out.push(String::new());
                }
                continue;
            }
            None => brackets += i32::from("([".contains(c)) - i32::from(")]".contains(c)),
        }
        if let Some(last) = out.last_mut() {
            last.push(c);
        }
    }
    if quote.is_some() {
        return Err("the quote is not closed".into());
    }
    // `1, 2` leaves nothing between the comma and the space, but `1,,2` is a mistake.
    let empty = out.iter().position(String::is_empty).filter(|at| at + 1 < out.len());
    if empty.is_some() {
        return Err("a value is missing between two commas".into());
    }
    out.retain(|i| !i.is_empty());
    Ok(out)
}

fn instruction(prefix: Option<Prefix>, name: &str, rest: &str) -> Result<Statement> {
    let shown = || name.chars().take(40).collect::<String>();
    let mnemonic = encode::mnemonic(name).ok_or_else(|| format!("there is no instruction {}", shown()))?;
    let mut rest = rest;
    let mut reach = None;
    if matches!(mnemonic, Mnemonic::Jmp | Mnemonic::Call) || name.starts_with('j') {
        let (word, after) = first_word(rest);
        reach = match word.as_str() {
            "short" => Some(Reach::Short),
            "near" | "long" => Some(Reach::Near),
            "far" => Some(Reach::Far),
            _ => None,
        };
        if reach.is_some() {
            rest = after;
        }
    }
    let mut arguments = Vec::new();
    // `fadd to st(1)`: the result goes there.
    let to = first_word(rest);
    if name.starts_with('f') && to.0 == "to" {
        arguments.extend([argument(to.1)?, Argument::Register(Register::ST0)]);
        rest = "";
    }
    if !rest.is_empty() {
        let read = |parts: Vec<&str>| parts.into_iter().map(|p| argument(p.trim())).collect::<Result<Vec<_>>>();
        let strict = read(split_operands(rest, false));
        // Many scripts leave out the comma, as in `cmp eax [hp]`.
        arguments.extend(strict.or_else(|e| read(split_operands(rest, true)).map_err(|_| e))?);
    }
    if arguments.len() > 5 {
        return Err("too many operands".into());
    }
    Ok(Statement::Instruction { prefix, mnemonic, arguments, reach })
}

/// Parts between commas; with `spaces` also between words that cannot belong together.
fn split_operands(text: &str, spaces: bool) -> Vec<&str> {
    let (mut quote, mut start, mut depth, mut out) = (None, 0, 0, Vec::new());
    for (at, c) in text.char_indices() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == ',' => {
                out.push(&text[start..at]);
                start = at + 1;
            }
            None if spaces && c == ' ' && depth == 0 => {
                let (before, after) = (text[start..at].trim(), text[at..].trim_start());
                let word = before.rsplit(' ').next().unwrap_or_default().to_ascii_lowercase();
                let size = word == "ptr" || word.ends_with("word") || word.ends_with("byte");
                let operator = |c: char| "+-*,:".contains(c);
                if !before.is_empty() && !size && !before.ends_with(operator) && !after.starts_with(operator) {
                    out.push(before);
                    start = at + 1;
                }
            }
            None => depth += i32::from(c == '[') - i32::from(c == ']'),
        }
    }
    out.push(&text[start..]);
    out
}

fn argument(text: &str) -> Result<Argument> {
    let lower = text.to_ascii_lowercase();
    match lower.as_str() {
        "@f" => return Ok(Argument::Anonymous { forward: true }),
        "@b" => return Ok(Argument::Anonymous { forward: false }),
        _ => {}
    }
    let sizes = [
        ("byte", 1),
        ("word", 2),
        ("dword", 4),
        ("fword", 6),
        ("qword", 8),
        ("tbyte", 10),
        ("tword", 10),
        ("xmmword", 16),
        ("dqword", 16),
        ("oword", 16),
        ("ymmword", 32),
        ("yword", 32),
    ];
    let mut rest = text;
    let mut size = None;
    if let Some((word, bytes)) =
        sizes.iter().find(|(w, _)| lower.strip_prefix(w).is_some_and(|r| r.starts_with([' ', '[', '\t'])))
    {
        size = Some(*bytes);
        rest = rest[word.len()..].trim_start();
        let after = rest.get(..3).filter(|p| p.eq_ignore_ascii_case("ptr")).map(|_| rest[3..].trim_start());
        rest = after.unwrap_or(rest);
    }
    let mut segment = Register::None;
    let mut take_segment = |text: &mut &str| {
        let found = text.split_once(':').and_then(|(name, after)| {
            let register = encode::register(&name.trim().to_ascii_lowercase())?;
            register.is_segment_register().then_some((register, after.trim_start()))
        });
        if let Some((register, after)) = found {
            (segment, *text) = (register, after);
        }
    };
    take_segment(&mut rest);
    if let Some(inside) = rest.strip_prefix('[') {
        // `[[a]+b]` is memory at `[a]+b`, but the brackets of `[a]+b` do not span all of it.
        let mut depth = 1;
        let end = inside.char_indices().find(|(_, c)| {
            depth += i32::from(*c == '[') - i32::from(*c == ']');
            depth == 0
        });
        let (end, _) = end.ok_or("a bracket is not closed")?;
        if !inside[end + 1..].trim().is_empty() {
            let rest: String = inside[end + 1..].trim().chars().take(20).collect();
            return Err(format!("\"{rest}\" does not belong here"));
        }
        let mut at = &inside[..end];
        take_segment(&mut at);
        return Ok(Argument::Memory(Memory { size, segment, at: Expr::parse(at)? }));
    }
    if segment != Register::None {
        return Ok(Argument::Memory(Memory { size, segment, at: Expr::parse(rest)? }));
    }
    if size.is_some() {
        return Err("brackets around the address are missing".into());
    }
    if let Some(inside) = lower.strip_prefix("st(").and_then(|t| t.strip_suffix(')')) {
        let register = encode::register(&format!("st{}", inside.trim()));
        return register.map(Argument::Register).ok_or_else(|| "there are only st(0) to st(7)".into());
    }
    let value = Expr::parse(text)?;
    Ok(value.as_register().map_or(Argument::Value(value), Argument::Register))
}
