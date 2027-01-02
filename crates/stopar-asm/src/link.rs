//! From a script that has been read to bytes at addresses in a game.
//!
//! First [`Script::resolve`] looks up patterns and says how much memory the script needs. Then
//! [`Resolved::link`] translates it for given addresses of that memory. Neither of them writes anything.

use crate::{
    Bits,
    encode::{self, Operand, Reach},
    expr::{Expr, Names},
    first,
    parse::{Argument, Command, MAX_PROBLEMS, Pattern, Problem, Script, Section, Statement, Value, Where},
};
use iced_x86::{FlowControl, Instruction, Mnemonic};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

/// Most bytes one part of a script may write.
const MAX_OUTPUT: usize = 8 << 20;
/// Most separate places one part of a script may write to.
const MAX_CHUNKS: usize = 4096;
/// Jumps get longer until all of them reach; after this many rounds all of them get long.
const MAX_ROUNDS: usize = 16;
/// Characters of modules and of functions in them, which are no labels unless declared.
const EXTERNAL: [char; 4] = ['.', ' ', '$', ':'];

/// Memory to look for a pattern in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Area {
    Everywhere,
    Module(String),
    Between(u64, u64),
}

/// The game a script is translated for.
pub trait Game {
    fn bits(&self) -> Bits;
    /// Address of a module or of a symbol, whatever the case. `$process` is the program itself.
    fn name(&self, name: &str) -> Option<u64>;
    fn read(&self, addr: u64, len: usize) -> Option<Vec<u8>>;
    /// Whether the address is in code, and not in memory for values.
    fn is_code(&self, addr: u64) -> bool;
    /// Where the pattern is; two places are enough to know that it is not the only one.
    fn scan(&self, area: &Area, pattern: &Pattern) -> Result<Vec<u64>, String>;
}

/// Memory the script asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alloc {
    pub name: String,
    pub size: u64,
    /// Jumps have to reach from here.
    pub near: Option<u64>,
    /// Shared by all scripts and never freed.
    pub global: bool,
}

/// Bytes to write, without gaps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub line: usize,
    pub addr: u64,
    pub bytes: Vec<u8>,
    /// Written only as numbers of more than one byte, such as `dd` and `(float)`, so it is not meant as code.
    pub values: bool,
}

impl Chunk {
    pub fn range(&self) -> Range<u64> {
        self.addr..self.addr.saturating_add(self.bytes.len() as u64)
    }
}

/// All names a script uses, in lower case, with their addresses.
pub type Known = HashMap<String, u64>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Linked {
    /// Sorted by address, without overlaps.
    pub chunks: Vec<Chunk>,
    /// Symbols for other scripts and for the address table.
    pub registered: Vec<(String, u64)>,
    /// Names of symbols that are to disappear; `None` stands for all of the script.
    pub unregistered: Vec<Option<String>>,
    pub deallocated: Vec<Option<String>>,
    pub known: Known,
    /// The memory of the script may contain a call, so another function may return there.
    pub has_calls: bool,
}

/// A part of a script with its patterns found.
#[derive(Debug, Clone)]
pub struct Resolved {
    section: Arc<Section>,
    known: Known,
    pub allocs: Vec<Alloc>,
}

struct Scope<'a> {
    known: &'a Known,
    game: &'a dyn Game,
    /// Labels that have no place yet, and what to take instead: an address nearby.
    guess: Option<(&'a HashSet<String>, u64)>,
}

impl<'a> Scope<'a> {
    fn new(known: &'a Known, game: &'a dyn Game) -> Self {
        Self { known, game, guess: None }
    }
}

impl Names for Scope<'_> {
    fn name(&self, name: &str) -> Option<u64> {
        self.own_name(name).or_else(|| self.game.name(name))
    }

    fn own_name(&self, name: &str) -> Option<u64> {
        let lower = name.to_ascii_lowercase();
        let guess = self.guess.filter(|(labels, _)| labels.contains(&lower)).map(|(_, here)| here);
        guess.or_else(|| self.known.get(&lower).copied())
    }

    fn pointer(&self, addr: u64) -> Option<u64> {
        let bytes = self.game.read(addr, self.game.bits().pointer() as usize)?;
        Some(bytes.iter().rev().fold(0, |value, b| value << 8 | u64::from(*b)))
    }
}

fn check<T>(problems: &mut Vec<Problem>, line: usize, result: Result<T, String>) -> Option<T> {
    result.map_err(|text| problems.push(Problem { line, text })).ok()
}

fn matches(pattern: &Pattern, bytes: &[u8]) -> bool {
    pattern.len() == bytes.len() && pattern.iter().zip(bytes).all(|((byte, mask), b)| b & mask == *byte)
}

/// What a script does, for showing it before it is turned on. Names are as in the script.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Uses {
    /// Memory for its own code and values.
    pub allocated: Vec<String>,
    pub patterns: Vec<String>,
    pub registered: Vec<String>,
    /// Places that belong to the game or to another script.
    pub changed: Vec<String>,
}

impl Script {
    pub fn uses(&self) -> Uses {
        let mut out = Uses::default();
        for (_, command) in self.enable.commands.iter().chain(&self.disable.commands) {
            let (list, name) = match command {
                Command::Alloc { name, .. } => (&mut out.allocated, name),
                Command::Scan { name, .. } => (&mut out.patterns, name),
                Command::Register(name) => (&mut out.registered, name),
                _ => continue,
            };
            if !list.contains(name) {
                list.push(name.clone());
            }
        }
        for (i, (_, statement)) in self.enable.code.iter().enumerate() {
            let Statement::At(at) = statement else { continue };
            let own = at.as_name().is_some_and(|(name, number)| {
                let lower = name.to_ascii_lowercase();
                let label = self.enable.labels.contains(&lower);
                // One that is not declared is a label too, unless nothing is before it.
                label
                    || out.allocated.contains(&lower)
                    || !number && i > 0 && !out.patterns.contains(&lower) && !name.contains(EXTERNAL)
            });
            let text = at.to_string();
            if !own && !out.changed.contains(&text) {
                out.changed.push(text);
            }
        }
        out
    }

    /// Whether there is anything to do for turning the script off.
    pub fn has_disable(&self) -> bool {
        !self.disable.code.is_empty() || !self.disable.commands.is_empty()
    }

    /// Prepares `[ENABLE]`, or `[DISABLE]` with the names that enabling has left behind.
    pub fn resolve(&self, enable: bool, known: &Known, game: &dyn Game) -> Result<Resolved, Vec<Problem>> {
        let section = if enable { &self.enable } else { &self.disable };
        let (mut known, mut problems, mut allocs) = (known.clone(), Vec::new(), Vec::new());
        for (line, command) in &section.commands {
            let scope = Scope::new(&known, game);
            match command {
                Command::Scan { name, place, pattern } => {
                    if section.labels.contains(name) {
                        problems.push(Problem { line: *line, text: format!("the name {name} is a label as well") });
                        continue;
                    }
                    let area = match place {
                        Where::Everywhere => Ok(Area::Everywhere),
                        Where::Module(module) => Ok(Area::Module(module.clone())),
                        Where::Between(from, to) => {
                            from.value(&scope).and_then(|from| Ok(Area::Between(from, to.value(&scope)?)))
                        }
                    };
                    let found = area.and_then(|area| match game.scan(&area, pattern)?.as_slice() {
                        [] => Err(match area {
                            Area::Everywhere => "the pattern was not found".into(),
                            Area::Module(module) if module.eq_ignore_ascii_case("$process") => {
                                "the pattern was not found in the game".into()
                            }
                            Area::Module(module) => format!("the pattern was not found in {module}"),
                            Area::Between(from, to) => format!("the pattern was not found from {from:X} to {to:X}"),
                        }),
                        [one] => Ok(*one),
                        _ => Err("the pattern is in more places, so it is not clear which one is meant".into()),
                    });
                    if let Some(addr) = check(&mut problems, *line, found) {
                        known.insert(name.clone(), addr);
                    }
                }
                Command::Assert(at, pattern) => {
                    let result = at.value(&scope).and_then(|at| {
                        let bytes = game.read(at, pattern.len());
                        let same = bytes.is_some_and(|b| matches(pattern, &b));
                        if same { Ok(()) } else { Err(format!("the bytes at {at:X} are different")) }
                    });
                    check(&mut problems, *line, result);
                }
                _ => {}
            }
        }
        // Only now, because memory may be wanted near a pattern that is looked for later.
        for (line, command) in &section.commands {
            let Command::Alloc { name, size, near, global } = command else { continue };
            let near = near.as_ref().map(|near| near.value(&Scope::new(&known, game))).transpose();
            let Some(near) = check(&mut problems, *line, near) else { continue };
            if allocs.iter().any(|a: &Alloc| a.name == *name) || section.labels.contains(name) {
                problems.push(Problem { line: *line, text: format!("the name {name} is there twice") });
                continue;
            }
            allocs.push(Alloc { name: name.clone(), size: *size, near, global: *global });
        }
        if problems.is_empty() {
            Ok(Resolved { section: Arc::new(section.clone()), known, allocs })
        } else {
            Err(finish(problems))
        }
    }
}

fn finish(mut problems: Vec<Problem>) -> Vec<Problem> {
    problems.sort();
    problems.dedup();
    problems.truncate(MAX_PROBLEMS);
    problems
}

/// What one round of the translation leaves for the next.
#[derive(Clone, PartialEq)]
struct State {
    known: Known,
    /// Labels that have no place yet.
    guess: HashSet<String>,
    reach: Vec<Reach>,
    /// Places of `@@:`, once there was a round.
    anonymous: Option<Vec<u64>>,
}

/// One line of code with the address where it ended up.
struct Placed<'a> {
    line: usize,
    addr: u64,
    /// Starts a new chunk.
    jump: bool,
    bytes: Vec<u8>,
    statement: &'a Statement,
}

impl Resolved {
    /// Without `near`, memory should be close to the first code that the script changes.
    pub fn hint(&self, game: &dyn Game) -> Option<u64> {
        let scope = Scope::new(&self.known, game);
        let places = self.section.code.iter().filter_map(|(_, s)| match s {
            Statement::At(at) if !self.is_label(at, game) => at.value(&scope).ok(),
            _ => None,
        });
        let mut places = places.filter(|at| game.is_code(*at));
        places.next()
    }

    /// Whether `name:` puts a label here, instead of going to an address.
    fn is_label(&self, at: &Expr, game: &dyn Game) -> bool {
        let Some((name, number)) = at.as_name() else { return false };
        let lower = name.to_ascii_lowercase();
        if self.known.contains_key(&lower) || self.allocs.iter().any(|a| a.name == lower) {
            return false;
        }
        self.section.labels.contains(&lower) || !number && !name.contains(EXTERNAL) && game.name(name).is_none()
    }

    /// Translates the code. `allocated` has the address of each allocation.
    pub fn link(&self, allocated: &Known, game: &dyn Game) -> Result<Linked, Vec<Problem>> {
        self.translate(allocated, game, true)
    }

    /// `edges` checks that the code of the game goes on where one of its instructions starts.
    fn translate(&self, allocated: &Known, game: &dyn Game, edges: bool) -> Result<Linked, Vec<Problem>> {
        let mut known = self.known.clone();
        known.extend(allocated.iter().map(|(name, addr)| (name.clone(), *addr)));
        let mut problems = Vec::new();
        let mut labels = HashSet::new();
        let mut names = Vec::new();
        for (line, statement) in &self.section.code {
            let label = match statement {
                Statement::At(at) if self.is_label(at, game) => at.as_name().map(|(name, _)| name),
                _ => None,
            };
            if let Some(name) = label
                && !labels.insert(name.to_ascii_lowercase())
            {
                problems.push(Problem { line: *line, text: format!("the label {name} is there twice") });
            }
            names.push(label.map(str::to_ascii_lowercase));
        }
        if !problems.is_empty() {
            return Err(finish(problems));
        }

        // Until a label has its place, its address is only guessed.
        let mut state = State {
            known,
            guess: names.iter().flatten().cloned().collect(),
            reach: vec![Reach::Short; self.section.code.len()],
            anonymous: None,
        };
        let (mut placed, mut settled) = (Vec::new(), false);
        for round in 0..2 * MAX_ROUNDS {
            let before = state.clone();
            if round == MAX_ROUNDS {
                state.reach.iter_mut().for_each(|r| *r = (*r).max(Reach::Near));
            }
            // In the round before, addresses were only guessed, so the messages may not be true.
            problems.clear();
            placed = self.pass(&mut state, &names, game, &mut problems);
            settled = before == state;
            if settled {
                break;
            }
        }
        if !settled {
            problems.push(Problem { line: 1, text: "the addresses in this script depend on each other".into() });
        }
        let known = state.known;
        if !problems.is_empty() {
            return Err(finish(problems));
        }
        let chunks = self.chunks(&placed, &known, game, &mut problems);
        if edges {
            self.check_edges(&placed, &chunks, game, &mut problems);
        }

        let mut out = Linked { chunks, ..Linked::default() };
        for (line, command) in &self.section.commands {
            match command {
                Command::Register(name) => match known.get(name).copied().or_else(|| game.name(name)) {
                    Some(addr) => out.registered.push((name.clone(), addr)),
                    None => problems.push(Problem { line: *line, text: format!("the name {name} has no address") }),
                },
                Command::Unregister(name) => out.unregistered.push(name.clone()),
                Command::Dealloc(name) => out.deallocated.push(name.clone()),
                _ => {}
            }
        }
        let own: Vec<Range<u64>> = self
            .allocs
            .iter()
            .filter_map(|a| known.get(&a.name).map(|start| *start..start.saturating_add(a.size)))
            .collect();
        let is_call = |p: &Placed| match p.statement {
            _ if !own.iter().any(|o| o.contains(&p.addr)) => false,
            Statement::Instruction { mnemonic, .. } => *mnemonic == Mnemonic::Call,
            // Bytes may be anything, so look at what could be a call in them.
            _ => p.bytes.iter().any(|b| matches!(b, 0xe8 | 0xff | 0x9a)),
        };
        out.has_calls = placed.iter().any(is_call);
        out.known = known;
        if problems.is_empty() { Ok(out) } else { Err(finish(problems)) }
    }

    /// Translates all lines with the addresses known so far.
    fn pass<'a>(
        &'a self,
        state: &mut State,
        names: &[Option<String>],
        game: &dyn Game,
        problems: &mut Vec<Problem>,
    ) -> Vec<Placed<'a>> {
        let mut out: Vec<Placed> = Vec::new();
        let mut found = Vec::new();
        let earlier = state.anonymous.take();
        let mut at: Option<u64> = None;
        let mut total = 0;
        let mut jump = true;
        for (i, (line, statement)) in self.section.code.iter().enumerate() {
            let scope = Scope { known: &state.known, game, guess: Some((&state.guess, at.unwrap_or(0))) };
            if let (Statement::At(expr), None) = (statement, &names[i]) {
                at = check(problems, *line, expr.value(&scope));
                if at.is_none() {
                    // Everything below would be a mistake as well, only without a reason of its own.
                    break;
                }
                jump = true;
                continue;
            }
            let Some(here) = at else {
                if let Some(name) = names[i].as_ref().filter(|n| !self.section.labels.contains(*n)) {
                    let text = format!("the name {name} is not known, another script may have to be turned on first");
                    problems.push(Problem { line: *line, text });
                    break;
                }
                let text = "an address is missing before this line, for example the name of the memory and a colon";
                problems.push(Problem { line: *line, text: text.into() });
                break;
            };
            let bytes = if let Some(name) = &names[i] {
                state.known.insert(name.clone(), here);
                state.guess.remove(name);
                Vec::new()
            } else if *statement == Statement::Anonymous {
                found.push(here);
                Vec::new()
            } else {
                let after = earlier.as_ref().map_or(Some(here), |all| all.get(found.len()).copied());
                let bytes = translate(statement, here, &mut state.reach[i], (found.last().copied(), after), &scope);
                check(problems, *line, bytes).unwrap_or_default()
            };
            if here.checked_add(bytes.len() as u64).is_none() {
                problems.push(Problem { line: *line, text: format!("{here:X} is at the end of all addresses") });
                break;
            }
            total += bytes.len();
            if total > MAX_OUTPUT {
                problems.push(Problem { line: *line, text: "the script writes too much".into() });
                break;
            }
            at = Some(here.wrapping_add(bytes.len() as u64));
            out.push(Placed { line: *line, addr: here, jump, bytes, statement });
            jump = false;
        }
        state.anonymous = Some(found);
        out
    }

    fn chunks(&self, placed: &[Placed], known: &Known, game: &dyn Game, problems: &mut Vec<Problem>) -> Vec<Chunk> {
        let mut chunks: Vec<Chunk> = Vec::new();
        let mut code = HashSet::new();
        let mut last = false;
        for p in placed.iter() {
            if p.bytes.is_empty() {
                last &= !p.jump;
                continue;
            }
            if !matches!(p.statement, Statement::Data { .. }) {
                code.extend([chunks.len(), chunks.len().saturating_sub(usize::from(last && !p.jump))]);
            }
            let values = matches!(p.statement, Statement::Data { size: 2.., .. });
            match chunks.last_mut() {
                Some(chunk) if last && !p.jump => {
                    chunk.bytes.extend(&p.bytes);
                    chunk.values &= values;
                }
                _ => chunks.push(Chunk { line: p.line, addr: p.addr, bytes: p.bytes.clone(), values }),
            }
            last = true;
        }
        if chunks.len() > MAX_CHUNKS {
            problems
                .push(Problem { line: chunks[MAX_CHUNKS].line, text: "the script writes to too many places".into() });
            return Vec::new();
        }
        let chunks = write_over(chunks, &code);
        for pair in chunks.windows(2) {
            if pair[0].range().end > pair[1].addr {
                let (first, second) = (pair[0].line.min(pair[1].line), pair[0].line.max(pair[1].line));
                let text = format!("this writes over the bytes from line {first}");
                problems.push(Problem { line: second, text });
            }
        }
        for chunk in &chunks {
            let range = chunk.range();
            if game.bits() == Bits::B32 && range.end > 1 << 32 {
                problems.push(Problem { line: chunk.line, text: format!("{:X} is not an address", chunk.addr) });
            }
            for alloc in &self.allocs {
                let Some(start) = known.get(&alloc.name) else { continue };
                let inside = *start..start.saturating_add(alloc.size);
                if inside.contains(&range.start) && range.end > inside.end {
                    let text = format!(
                        "the memory {} has {} bytes, but {} are needed",
                        alloc.name,
                        alloc.size,
                        range.end - inside.start
                    );
                    problems.push(Problem { line: chunk.line, text });
                }
            }
        }
        chunks
    }

    /// Code that the script replaces has to end where an instruction ends, and jumps back have to lead to the
    /// start of one. Anything else would crash the game.
    fn check_edges(&self, placed: &[Placed], chunks: &[Chunk], game: &dyn Game, problems: &mut Vec<Problem>) {
        let bits = game.bits();
        let mut by_address: Vec<&Placed> = placed.iter().filter(|p| !p.bytes.is_empty()).collect();
        by_address.sort_by_key(|p| p.addr);
        let mut jumps: Vec<(usize, u64)> = placed
            .iter()
            .filter(|p| matches!(p.statement, Statement::Instruction { .. }))
            .filter_map(|p| Some((p.line, crate::near_target(&first(&p.bytes, p.addr, bits)?)?)))
            .collect();
        jumps.sort_by_key(|(_, target)| *target);
        for chunk in chunks.iter().filter(|c| game.is_code(c.addr)) {
            let range = chunk.range();
            let from = by_address.partition_point(|p| p.addr < range.start);
            let to = by_address.partition_point(|p| p.addr < range.end);
            let inside = &by_address[from..to];
            // Bytes given as they are may well be a part of an instruction.
            let Some(last) = inside.last().filter(|p| {
                matches!(p.statement, Statement::Instruction { .. })
                    || matches!(p.statement, Statement::Fill { byte: 0x90, .. })
            }) else {
                continue;
            };
            if !matches!(inside[0].statement, Statement::Instruction { .. }) {
                continue;
            }
            let Some(original) = game.read(chunk.addr, chunk.bytes.len() + 2 * crate::MAX_LEN) else { continue };
            let mut starts = vec![chunk.addr];
            while let Some(&at) = starts.last()
                && let Some(i) = first(&original[(at - chunk.addr) as usize..], at, bits)
            {
                starts.push(at + i.len() as u64);
            }
            let known_to = starts.last().copied().unwrap_or(range.end);
            let next = starts.iter().find(|s| **s >= range.end).copied();
            let Some(next) = next else { continue };
            let middle = |line: usize, what: &str| Problem {
                line,
                text: format!(
                    "{what} the middle of an instruction of the game; replace {} more byte(s), for example with nop",
                    next - range.end
                ),
            };
            let continues = first(&last.bytes, last.addr, bits).is_none_or(|i| {
                !matches!(
                    i.flow_control(),
                    FlowControl::UnconditionalBranch | FlowControl::IndirectBranch | FlowControl::Return
                )
            });
            if continues && next != range.end {
                problems.push(middle(last.line, "the code continues in"));
            }
            let from = jumps.partition_point(|(_, target)| *target < range.end);
            for (line, target) in jumps[from..].iter().take_while(|(_, target)| *target < known_to) {
                if !starts.contains(target) {
                    problems.push(middle(*line, "this jumps into"));
                }
            }
        }
    }
}

/// Where it ends, whether it holds only values, and its chunks with their order in the script.
type Run = (u64, bool, Vec<(usize, Chunk)>);

/// Sorts chunks. Where values are written over other values, the later ones win; code stays as it is, so that
/// the overlap is found.
fn write_over(chunks: Vec<Chunk>, code: &HashSet<usize>) -> Vec<Chunk> {
    let mut chunks: Vec<_> = chunks.into_iter().enumerate().collect();
    chunks.sort_by_key(|(i, c)| (c.addr, *i));
    // Runs of values that touch each other, with the order in which they were written.
    let mut runs: Vec<Run> = Vec::new();
    for (i, chunk) in chunks {
        let (end, values) = (chunk.range().end, !code.contains(&i));
        match runs.last_mut() {
            Some((run_end, true, run)) if values && chunk.addr < *run_end => {
                *run_end = end.max(*run_end);
                run.push((i, chunk));
            }
            _ => runs.push((end, values, vec![(i, chunk)])),
        }
    }
    let join = |(end, _, mut run): Run| {
        let (line, addr) = (run[0].1.line, run[0].1.addr);
        let mut bytes = vec![0; (end - addr) as usize];
        let values = run.iter().all(|(_, chunk)| chunk.values);
        run.sort_by_key(|(i, _)| *i);
        for (_, chunk) in run {
            let at = (chunk.addr - addr) as usize;
            bytes[at..at + chunk.bytes.len()].copy_from_slice(&chunk.bytes);
        }
        Chunk { line, addr, bytes, values }
    };
    runs.into_iter().map(join).collect()
}

/// Bytes of one line at the address `at`.
fn translate(
    statement: &Statement,
    at: u64,
    reach: &mut Reach,
    (before, after): (Option<u64>, Option<u64>),
    scope: &Scope,
) -> Result<Vec<u8>, String> {
    let bits = scope.game.bits();
    match statement {
        Statement::At(_) | Statement::Anonymous => Ok(Vec::new()),
        Statement::Fill { byte, count } => Ok(vec![*byte; *count]),
        Statement::Align { to, fill } => {
            let count = (at.next_multiple_of(*to) - at) as usize;
            Ok(vec![fill.unwrap_or(0x90); count])
        }
        Statement::Data { size, values } => {
            let mut out = Vec::with_capacity(values.len() * size);
            for value in values {
                let value = match value {
                    Value::Number(number) => *number,
                    Value::Expr(value) => value.value(scope)?,
                };
                let bits = *size as u32 * 8;
                if bits < 64 && value >> bits != 0 && value as i64 >> (bits - 1) != -1 {
                    return Err(format!("{value:X} does not fit into {size} byte(s)"));
                }
                out.extend(&value.to_le_bytes()[..*size]);
            }
            Ok(out)
        }
        Statement::ReadMemory(from, len) => {
            let from = from.value(scope)?;
            scope.game.read(from, *len).ok_or_else(|| format!("nothing can be read at {from:X}"))
        }
        Statement::Reassemble(from) => {
            let from = from.value(scope)?;
            let code = scope.game.read(from, crate::MAX_LEN).or_else(|| {
                // At the end of readable memory, the instruction itself may still be whole.
                (1..crate::MAX_LEN).rev().find_map(|len| scope.game.read(from, len))
            });
            let original = code.and_then(|code| first(&code, from, bits));
            let original = original.ok_or_else(|| format!("there is no instruction at {from:X}"))?;
            relocate(&original, at, bits, reach)
        }
        Statement::Instruction { prefix, mnemonic, arguments, reach: wanted } => {
            let operands = arguments.iter().map(|a| operand(a, before, after, scope)).collect::<Result<Vec<_>, _>>()?;
            let Some(to) = encode::jumps_to(*mnemonic, &operands) else {
                return encode::instruction(*mnemonic, &operands, at, bits, *prefix);
            };
            *reach = (*reach).max(wanted.unwrap_or(Reach::Short));
            let (bytes, needed) = encode::branch(*mnemonic, to, at, bits, *reach, *prefix)?;
            if *wanted == Some(Reach::Short) && needed != Reach::Short {
                return Err(format!("{:X} is too far for a short jump", to.to));
            }
            *reach = needed;
            Ok(bytes)
        }
    }
}

fn operand(argument: &Argument, before: Option<u64>, after: Option<u64>, scope: &Scope) -> Result<Operand, String> {
    Ok(match argument {
        Argument::Register(r) => Operand::Register(*r),
        Argument::Value(value) => Operand::Value { value: value.value(scope)?, named: value.is_named() },
        Argument::Anonymous { forward: true } => {
            Operand::Value { value: after.ok_or("there is no @@: below")?, named: true }
        }
        Argument::Anonymous { forward: false } => {
            Operand::Value { value: before.ok_or("there is no @@: above")?, named: true }
        }
        Argument::Memory(memory) => {
            let at = memory.at.linear(scope)?;
            Operand::Memory(encode::Memory {
                size: memory.size,
                segment: memory.segment,
                base: at.base,
                index: at.index,
                scale: at.scale,
                offset: at.value,
                named: memory.at.is_named(),
                direct: false,
            })
        }
    })
}

/// The same instruction at another address: it jumps to the same place and works with the same memory.
pub(crate) fn relocate(original: &Instruction, at: u64, bits: Bits, reach: &mut Reach) -> Result<Vec<u8>, String> {
    if let Some(to) = encode::target(original) {
        let (bytes, needed) = encode::branch(original.mnemonic(), to, at, bits, *reach, None)?;
        *reach = needed;
        return Ok(bytes);
    }
    let bytes = encode::encode(original, at, bits);
    bytes.ok_or_else(|| "the memory this instruction works with is too far from its new place".into())
}

/// A game that has everything a script asks for, to check a script without one.
struct Imagined {
    bits: Bits,
    /// Names the script gives to its own places.
    own: HashSet<String>,
}

impl Game for Imagined {
    fn bits(&self) -> Bits {
        self.bits
    }

    fn name(&self, name: &str) -> Option<u64> {
        let lower = name.to_ascii_lowercase();
        let start = if self.bits == Bits::B64 { 0x1_4000_0000 } else { 0x40_0000 };
        // A place of its own for each name.
        let place = lower.bytes().fold(7u64, |hash, b| hash.wrapping_mul(0x100_0193) ^ u64::from(b)) % 0x1000;
        (!self.own.contains(&lower)).then_some(start + place * 0x1000)
    }

    fn read(&self, _: u64, len: usize) -> Option<Vec<u8>> {
        Some(vec![0x90; len])
    }

    fn is_code(&self, _: u64) -> bool {
        false
    }

    fn scan(&self, _: &Area, _: &Pattern) -> Result<Vec<u64>, String> {
        Ok(Vec::new())
    }
}

impl Script {
    /// Translates the script for a game that has everything it needs. What is wrong even then is wrong in the
    /// script itself. Whether bytes at an address are the expected ones is not checked.
    pub fn check(&self, bits: Bits) -> Result<(), Vec<Problem>> {
        let mut known = Known::new();
        for enable in [true, false] {
            let mut part = self.clone();
            let section = if enable { &mut part.enable } else { &mut part.disable };
            let mut game = Imagined { bits, own: section.labels.iter().cloned().collect() };
            let commands = std::mem::take(&mut section.commands);
            for (line, command) in commands {
                match &command {
                    Command::Scan { name, .. } => {
                        let addr = game.name(&format!("pattern {name}"));
                        known.extend(addr.map(|addr| (name.clone(), addr)));
                        continue;
                    }
                    Command::Assert(..) => continue,
                    Command::Alloc { name, .. } => drop(game.own.insert(name.clone())),
                    _ => {}
                }
                section.commands.push((line, command));
            }
            // A name behind some address is a label, the first one belongs to another script.
            let places = section.code.iter().skip(1).filter_map(|(_, statement)| match statement {
                Statement::At(at) => at.as_name().filter(|(name, number)| !number && !name.contains(EXTERNAL)),
                _ => None,
            });
            let first = section.code.first().and_then(|(_, s)| match s {
                Statement::At(at) => at.as_name().map(|(name, _)| name.to_ascii_lowercase()),
                _ => None,
            });
            // Memory near a label of its own would make no sense either.
            let nears = section.commands.iter().filter_map(|(_, command)| match command {
                Command::Alloc { near: Some(near), .. } => near.as_name().map(|(name, _)| name.to_ascii_lowercase()),
                _ => None,
            });
            let external: HashSet<String> = first.into_iter().chain(nears).collect();
            let labels = places.map(|(name, _)| name.to_ascii_lowercase());
            game.own.extend(labels.filter(|l| !external.contains(l)).collect::<Vec<_>>());
            let resolved = part.resolve(enable, &known, &game)?;
            let mut place = if bits == Bits::B64 { 0x1_3000_0000 } else { 0x200_0000 };
            let mut allocated = Known::new();
            for alloc in &resolved.allocs {
                allocated.insert(alloc.name.clone(), place);
                place += alloc.size.next_multiple_of(0x1000);
            }
            known = resolved.link(&allocated, &game)?.known;
        }
        Ok(())
    }
}

/// Translates lines of code at one address, without commands such as `alloc`.
pub fn assemble(text: &str, addr: u64, game: &dyn Game) -> Result<Vec<u8>, Vec<Problem>> {
    // The leading zero makes the address a number even if it starts with a letter.
    let script = Script::parse(&format!("0{addr:X}:\n{text}"));
    let linked = script.and_then(|s| s.resolve(true, &Known::new(), game)?.translate(&Known::new(), game, false));
    let linked = linked.map_err(|mut problems| {
        problems.iter_mut().for_each(|p| p.line = p.line.saturating_sub(1).max(1));
        problems
    })?;
    match linked.chunks.as_slice() {
        [one] if one.addr == addr => Ok(one.bytes.clone()),
        [] => Ok(Vec::new()),
        _ => Err(vec![Problem { line: 1, text: "all lines have to be at one address".into() }]),
    }
}
