//! Turning Auto Assembler scripts on and off: all of a script, or nothing.
//!
//! A script is first read and translated for made-up addresses of its memory, which takes long because of the
//! patterns and changes nothing. Only then memory is allocated, filled, and at last the helper replaces all
//! bytes of the game at once while the game stands still. The helper also puts them back, together, when the
//! script is turned off and when Stopar or the helper itself ends.

use crate::{
    memory::asm_bits,
    places::{Owner, Places, Symbol},
    selection::is_device,
};
use memchr::memmem;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use stopar_asm::{Alloc, Area, Chunk, Expanded, Game, Known, Linked, Pattern, Problem, Resolved, Script};
use stopar_helper::{
    Client,
    protocol::{Change, FailKind, MAX_ALLOC, MAX_CHANGE, MAX_CHANGES, MAX_PATCH},
};
use stopar_table::{Key, Lookup};
use stopar_target::{Bits, Mapping, Memory, maps};

/// How long to wait for threads of the game to leave code that is to be changed.
const LEAVE_CODE: Duration = Duration::from_millis(500);
/// Two addresses this close can share memory that jumps reach from both of them.
const CLOSE: u64 = 1 << 30;
const PAGE: u64 = 0x1000;
/// Most comparisons of bytes before a search looks whether it was cancelled: a millisecond or so.
const COMPARED_AT_ONCE: usize = 1 << 20;
/// Most places of one pattern that are remembered while a unique one is looked for.
pub(crate) const MANY: usize = 100_000;

/// The game as a script sees it.
#[derive(Clone)]
pub(crate) struct View {
    pub memory: Arc<Memory>,
    pub places: Arc<Places>,
    pub maps: Arc<Vec<Mapping>>,
    pub bits: Bits,
    pub threads: usize,
    /// Memory of other scripts, which often holds copies of code of the game.
    pub hidden: Vec<Range<u64>>,
    /// Code that the speed control has replaced.
    pub speed: Vec<Range<u64>>,
    /// What belongs to the user, for a script of Lua of an agent: values they have frozen and memory of other scripts.
    pub of_user: Vec<Range<u64>>,
    /// Set when nobody waits for the result any more, for example after Lua was stopped.
    pub cancel: Arc<AtomicBool>,
}

impl View {
    /// Readable memory of the area without gaps where there are none.
    fn regions(&self, area: &Area) -> Result<Vec<Range<u64>>, String> {
        let within = match area {
            Area::Everywhere => 0..u64::MAX,
            Area::Between(from, to) if from < to => *from..*to,
            Area::Between(from, to) => return Err(format!("{to:X} is not behind {from:X}")),
            Area::Module(name) => {
                let module = self.places.module_named(name).ok_or_else(|| format!("{name} is not loaded"))?;
                module.base..module.base.saturating_add(module.size)
            }
        };
        let mut out: Vec<Range<u64>> = Vec::new();
        for m in self.maps.iter().filter(|m| m.read && !is_device(m)) {
            let (start, end) = (m.start.max(within.start), m.end.min(within.end));
            if start >= end || self.hidden.iter().any(|h| h.start < end && start < h.end) {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.end == start => last.end = end,
                _ => out.push(start..end),
            }
        }
        Ok(out)
    }

    /// Places of a pattern, sorted. It stops soon after there are `most` of them.
    pub fn find(&self, area: &Area, pattern: &Pattern, most: usize) -> Result<Vec<u64>, String> {
        const BLOCK: u64 = 4 << 20;
        // The longest part without gaps finds candidates.
        let (mut best, mut at) = (0..0, 0);
        for part in pattern.split(|(_, mask)| *mask != 0xff) {
            if part.len() > best.len() {
                best = at..at + part.len();
            }
            at += part.len() + 1;
        }
        let known: Vec<u8> = pattern[best.clone()].iter().map(|(b, _)| *b).collect();
        let finder = memmem::Finder::new(&known);
        let blocks: Vec<(Range<u64>, u64)> = self
            .regions(area)?
            .into_iter()
            .flat_map(|r| (r.start..r.end).step_by(BLOCK as usize).map(move |at| (at..r.end.min(at + BLOCK), r.end)))
            .collect();
        let next = AtomicUsize::new(0);
        let found = Mutex::new(Vec::new());
        let search = || {
            let mut buffer = Vec::new();
            while let Some((block, end)) = blocks.get(next.fetch_add(1, Ordering::Relaxed)) {
                if found.lock().unwrap().len() >= most || self.is_cancelled() {
                    return;
                }
                // A match may cross into the next block, but starts in this one.
                let len = ((*end).min(block.end + pattern.len() as u64 - 1) - block.start) as usize;
                buffer.resize(len, 0);
                let got = self.memory.read_partial(block.start, &mut buffer);
                let bytes = &buffer[..got];
                let mut hits = Vec::new();
                let mut tried = 0usize;
                let mut check = |start: usize| {
                    // One block can take long when a long pattern almost fits everywhere, so it counts comparisons.
                    tried += pattern.len();
                    if tried >= COMPARED_AT_ONCE {
                        tried = 0;
                        if self.is_cancelled() {
                            return false;
                        }
                    }
                    #[cfg(test)]
                    tests::compares(self, pattern.len());
                    let window = bytes.get(start..start + pattern.len());
                    let fits = window.is_some_and(|w| w.iter().zip(pattern).all(|(b, (p, mask))| b & mask == *p));
                    if fits && (start as u64) < block.end - block.start {
                        hits.push(block.start + start as u64);
                    }
                    hits.len() < most
                };
                if known.is_empty() {
                    // Only halves of bytes are known.
                    let _ = (0..got).all(&mut check);
                } else {
                    // Also those that overlap, which `find_iter` would leave out.
                    let mut from = 0;
                    while let Some(at) = finder.find(&bytes[from..]) {
                        let start = from + at;
                        if start.checked_sub(best.start).is_some_and(|start| !check(start)) {
                            break;
                        }
                        from = start + 1;
                    }
                }
                found.lock().unwrap().extend(hits);
            }
        };
        thread::scope(|scope| {
            for _ in 1..self.threads.min(blocks.len()) {
                scope.spawn(search);
            }
            search();
        });
        if self.is_cancelled() {
            return Err("the search was stopped".into());
        }
        let mut found = found.into_inner().unwrap();
        found.sort_unstable();
        Ok(found)
    }

    fn is_of_user(&self, range: &Range<u64>) -> bool {
        self.of_user.iter().any(|r| r.start < range.end && range.start < r.end)
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn mapping(&self, addr: u64) -> Option<&Mapping> {
        self.maps.get(self.maps.partition_point(|m| m.end <= addr)).filter(|m| m.contains(addr))
    }
}

impl Game for View {
    fn bits(&self) -> stopar_asm::Bits {
        asm_bits(self.bits)
    }

    fn name(&self, name: &str) -> Option<u64> {
        self.places.name(name)
    }

    fn read(&self, addr: u64, len: usize) -> Option<Vec<u8>> {
        crate::read(&self.memory, &self.maps, addr, len)
    }

    fn is_code(&self, addr: u64) -> bool {
        self.mapping(addr).is_some_and(|m| m.exec)
    }

    fn scan(&self, area: &Area, pattern: &Pattern) -> Result<Vec<u64>, String> {
        self.find(area, pattern, 2)
    }
}

const OF_USER: &str = "this belongs to the user, who has frozen the value or turned on the script there";

/// What has to be done for one script, on any thread. It changes nothing.
pub(crate) struct Job {
    pub key: Owner,
    pub name: String,
    /// The text as it is in the table.
    pub source: String,
    /// What Lua has made of it, or why it could not. `None` for a script without Lua.
    pub expanded: Option<Result<Expanded, Vec<Problem>>>,
    pub enable: bool,
    /// Lua turns it on, so it goes off together with Lua.
    pub by_lua: bool,
    /// It is the script of an agent with Lua, or that Lua turns it on.
    pub of_agent: bool,
    /// The user has allowed exactly this text, so it may change names that it has given itself before.
    pub is_seen: bool,
    /// Names from enabling, for the other part.
    pub known: Known,
    pub view: View,
}

/// A script that has been checked for this game.
pub(crate) struct Prepared {
    pub job: Job,
    /// Lines of the original script for those of the translated one.
    place: Expanded,
    pub resolved: Result<Resolved, Vec<Problem>>,
}

impl Job {
    pub fn prepare(mut self) -> Prepared {
        let expanded = self.expanded.take().unwrap_or_else(|| Ok(Expanded::plain(&self.source)));
        let (place, resolved) = match expanded {
            Err(problems) => return Prepared { place: Expanded::default(), resolved: Err(problems), job: self },
            Ok(expanded) => {
                let resolved = self.resolve(&expanded.text).map_err(|problems| expanded.place(problems));
                (expanded, resolved)
            }
        };
        Prepared { job: self, place, resolved }
    }

    fn resolve(&self, text: &str) -> Result<Resolved, Vec<Problem>> {
        Script::parse(text).and_then(|script| {
            let resolved = script.resolve(self.enable, &self.known, &self.view)?;
            // A trial with memory where it could be. Everything that can go wrong has to show up now.
            let hint = resolved.hint(&self.view).or_else(|| Some(self.view.places.program()?.base));
            let mut known = Known::new();
            for (i, alloc) in resolved.allocs.iter().enumerate() {
                let near = alloc.near.or(hint).unwrap_or(0x1000_0000);
                known.insert(alloc.name.clone(), (near & !0xffff).wrapping_add((i as u64 + 1) * u64::from(MAX_ALLOC)));
            }
            resolved.link(&known, &self.view)?;
            Ok(resolved)
        })
    }
}

/// Bytes the script has replaced.
#[derive(Debug, Clone)]
pub(crate) struct Replaced {
    pub addr: u64,
    pub original: Vec<u8>,
    pub code: bool,
}

/// A script that is on.
pub(crate) struct Enabled {
    pub key: Owner,
    pub by_lua: bool,
    pub name: String,
    pub source: String,
    /// The number of its changes in the helper.
    pub patch: Option<u32>,
    pub replaced: Vec<Replaced>,
    /// Memory only for this script.
    pub memory: Vec<Range<u64>>,
    /// Exactly what each `alloc` has asked for, without the rest of the pages.
    pub allocations: Vec<Range<u64>>,
    /// A function of the game may return into the memory, so it must stay.
    pub has_calls: bool,
    pub known: Known,
    /// Names of its memory.
    pub allocated: Vec<String>,
}

/// Memory that scripts share under a name.
pub(crate) type Shared = HashMap<String, Range<u64>>;

#[derive(Default)]
pub(crate) struct Scripts {
    pub enabled: Vec<Enabled>,
    pub shared: Shared,
    /// Names of those that Lua of an agent has made and nobody else uses. They stay in the game after its end.
    pub shared_of_agent: HashSet<String>,
    /// Why a script could not be turned on, until it is changed or tried again.
    pub failed: HashMap<Key, String>,
}

pub(crate) enum Failed {
    Problems(Vec<Problem>),
    /// Another script or a change by hand is in the way.
    Taken,
    /// The speed control is in the way.
    Speed,
    /// Threads of the game would not leave the code that is to be replaced.
    Busy,
    Helper(stopar_helper::Error),
    Target(stopar_target::Error),
}

impl From<stopar_helper::Error> for Failed {
    fn from(e: stopar_helper::Error) -> Self {
        match e {
            e if e.is(FailKind::Busy) => Failed::Busy,
            e if e.is(FailKind::Conflict) => Failed::Taken,
            e => Failed::Helper(e),
        }
    }
}

impl From<stopar_target::Error> for Failed {
    fn from(e: stopar_target::Error) -> Self {
        Failed::Target(e)
    }
}

/// Repeats what the helper refuses while a thread stands in the way.
pub(crate) fn when_free<T>(mut attempt: impl FnMut() -> stopar_helper::Result<T>) -> stopar_helper::Result<T> {
    let deadline = Instant::now() + LEAVE_CODE;
    loop {
        let started = Instant::now();
        match attempt() {
            // The game has stood still for a part of that, so it runs for as long now.
            Err(e) if e.is(FailKind::Busy) && Instant::now() < deadline => {
                thread::sleep(started.elapsed().max(Duration::from_millis(2)));
            }
            result => return result,
        }
    }
}

impl Scripts {
    pub fn is_on(&self, key: Owner) -> bool {
        self.enabled.iter().any(|e| e.key == key)
    }

    /// Entries of the table that are on.
    pub fn entries(&self) -> impl Iterator<Item = Key> + '_ {
        self.enabled.iter().filter_map(|e| if let Owner::Entry(key) = e.key { Some(key) } else { None })
    }

    /// Lua often changes the same code again, for example to put it back. The later change then replaces the
    /// earlier one, if it covers all of it.
    fn take_over(&mut self, chunks: &[Chunk], places: &Places, client: &mut Client) -> Result<(), Failed> {
        let overlaps = |r: &Replaced| {
            chunks.iter().any(|c| c.range().start < r.addr + r.original.len() as u64 && r.addr < c.range().end)
        };
        let covered = |r: &Replaced| {
            chunks.iter().any(|c| c.range().start <= r.addr && r.addr + r.original.len() as u64 <= c.range().end)
        };
        while let Some(at) =
            self.enabled.iter().position(|e| matches!(e.key, Owner::Lua(_)) && e.replaced.iter().any(overlaps))
        {
            if !self.enabled[at].replaced.iter().all(covered) {
                return Err(Failed::Taken);
            }
            if let Some(patch) = self.enabled[at].patch {
                when_free(|| client.revert(patch))?;
            }
            // Its memory stays, because names may still lead there.
            let owner = self.enabled.remove(at).key;
            places.forget_memory(|o| o == owner);
        }
        Ok(())
    }

    /// Memory of all scripts that are on.
    pub fn memory(&self) -> Vec<Range<u64>> {
        self.enabled.iter().flat_map(|e| &e.memory).chain(self.shared.values()).cloned().collect()
    }

    /// The same without what belongs to Lua of an agent, whose entry is `own`.
    pub fn memory_of_user(&self, own: Key) -> Vec<Range<u64>> {
        let others = self.enabled.iter().filter(|e| !e.by_lua && e.key != Owner::Entry(own)).flat_map(|e| &e.memory);
        let shared = self.shared.iter().filter(|(name, _)| !self.shared_of_agent.contains(*name)).map(|(_, r)| r);
        others.chain(shared).cloned().collect()
    }

    /// Makes all changes of a script, or none.
    pub fn enable(&mut self, prepared: Prepared, client: &mut Client) -> Result<(), Failed> {
        let Prepared { job, place, resolved } = prepared;
        let resolved = resolved.map_err(Failed::Problems)?;
        let mut blocks = Vec::new();
        let result = self.make(&job, &resolved, client, &mut blocks).map_err(|e| match e {
            Failed::Problems(problems) => Failed::Problems(place.place(problems)),
            e => e,
        });
        match result {
            Ok(mut enabled) => {
                enabled.memory = blocks.iter().filter(|(_, shared)| !shared).map(|(r, _)| r.clone()).collect();
                job.view.places.add_memory(enabled.key, &enabled.allocations, job.of_agent);
                self.enabled.push(enabled);
                Ok(())
            }
            Err(mut e) => {
                job.view.places.forget_memory(|owner| owner == job.key);
                for (block, _) in blocks {
                    // Nothing leads there, so it is free at once. After a crash of the helper it stays.
                    match client.free(block.start) {
                        Ok(()) => job.view.places.forget_own(block.start),
                        Err(crash)
                            if !matches!(crash, stopar_helper::Error::Failed { .. })
                                && !matches!(e, Failed::Helper(_)) =>
                        {
                            e = Failed::Helper(crash);
                        }
                        _ => {}
                    }
                    self.shared.retain(|_, r| r.start != block.start);
                }
                Err(e)
            }
        }
    }

    fn make(
        &mut self,
        job: &Job,
        resolved: &Resolved,
        client: &mut Client,
        blocks: &mut Vec<(Range<u64>, bool)>,
    ) -> Result<Enabled, Failed> {
        let view = &job.view;
        let hint = resolved.hint(view).or_else(|| Some(view.places.program()?.base));
        let mut known = Known::new();
        for group in groups(&resolved.allocs, hint) {
            let mut take = |size: u64, shared: bool, client: &mut Client| {
                let too_large = || Failed::Problems(vec![Problem { line: 1, text: "too much memory".into() }]);
                let size = u32::try_from(size).ok().filter(|s| *s <= MAX_ALLOC).ok_or_else(too_large)?;
                let start = client.alloc(group.near, size)?;
                let range = start..start + u64::from(size).next_multiple_of(PAGE);
                blocks.push((range.clone(), shared));
                view.places.add_own(range.clone());
                Ok::<_, Failed>(range)
            };
            let own: Vec<&Alloc> = group.allocs.iter().copied().filter(|a| !a.global).collect();
            if !own.is_empty() {
                let mut offsets = Vec::new();
                let size = own.iter().fold(0u64, |at, a| {
                    offsets.push(at);
                    at + a.size.next_multiple_of(16)
                });
                let block = take(size, false, client)?;
                known.extend(own.iter().zip(offsets).map(|(a, at)| (a.name.clone(), block.start + at)));
            }
            for alloc in group.allocs.iter().filter(|a| a.global) {
                let block = match self.shared.get(&alloc.name) {
                    Some(block) if block.end - block.start >= alloc.size => block.clone(),
                    Some(_) => {
                        let text = format!("{} is shared with another script and too small", alloc.name);
                        return Err(Failed::Problems(vec![Problem { line: 1, text }]));
                    }
                    None => {
                        let block = take(alloc.size, true, client)?;
                        self.shared.insert(alloc.name.clone(), block.clone());
                        if job.of_agent {
                            self.shared_of_agent.insert(alloc.name.clone());
                        }
                        block
                    }
                };
                if !job.of_agent {
                    // From now on, a script of the user counts on it as well.
                    self.shared_of_agent.remove(&alloc.name);
                }
                known.insert(alloc.name.clone(), block.start);
            }
        }
        // Now with the real addresses. The map is new as well, for memory that has just appeared.
        let maps = Arc::new(maps::read(view.memory.pid())?);
        let view = &View { maps, ..view.clone() };
        let linked = resolved.link(&known, view).map_err(Failed::Problems)?;
        let mut replaced = Vec::new();
        let mut changes = Vec::new();
        let fresh: Vec<Range<u64>> = blocks.iter().map(|(r, _)| r.clone()).collect();
        let from_lua = matches!(job.key, Owner::Lua(_));
        // The names this script gives, and those of memory it shares.
        let shared = known.iter().filter(|(name, _)| self.shared.contains_key(*name));
        let mut names: Vec<Symbol> = shared
            .map(|(name, addr)| (None, name, addr))
            .chain(linked.registered.iter().map(|(name, addr)| (Some(job.key), name, addr)))
            .map(|(owner, name, addr)| Symbol {
                owner,
                name: name.clone(),
                addr: *addr,
                by_lua: job.by_lua || job.of_agent,
                by_agent: job.of_agent,
            })
            .collect();
        if job.by_lua || job.of_agent {
            let own = (job.is_seen || !job.by_lua).then_some(job.key);
            let mut wrong = Vec::new();
            names.retain(|s| {
                view.places.check_lua_name(&s.name, s.addr, own, job.of_agent).unwrap_or_else(|text| {
                    wrong.push(Problem { line: 1, text });
                    false
                })
            });
            if !wrong.is_empty() {
                return Err(Failed::Problems(wrong));
            }
        }
        if from_lua {
            self.take_over(&linked.chunks, &view.places, client)?;
        }
        for chunk in &linked.chunks {
            if fresh.iter().any(|b| b.contains(&chunk.addr)) {
                // Nobody uses it yet.
                view.memory.write(chunk.addr, &chunk.bytes)?;
            } else if !from_lua || view.read(chunk.addr, chunk.bytes.len()).as_ref() != Some(&chunk.bytes) {
                replace(chunk, view, &mut changes, &mut replaced)?;
            }
        }
        let most = |line, text: String| Err(Failed::Problems(vec![Problem { line, text }]));
        let sizes = linked.chunks.iter().filter(|c| !fresh.iter().any(|b| b.contains(&c.addr)));
        let mut total = 0;
        for chunk in sizes {
            total += chunk.bytes.len();
            if total > MAX_PATCH {
                return most(
                    chunk.line,
                    format!("a script can replace at most {MAX_PATCH} bytes outside of its memory"),
                );
            }
        }
        if changes.len() > MAX_CHANGES {
            let line = linked.chunks.last().map_or(1, |c| c.line);
            return most(line, format!("a script can change at most {MAX_CHANGES} places outside of its memory"));
        }
        // From now on, Lua does not take it for values.
        for chunk in linked.chunks.iter().filter(|c| replaced.iter().any(|r| r.code && c.range().contains(&r.addr))) {
            view.places.add_changed(Some(job.key), chunk.range(), chunk.values);
        }
        let patch = match changes.is_empty() {
            true => None,
            false => Some(when_free(|| client.patch_all(changes.clone())).inspect_err(|_| {
                if !is_untouched(&changes, |addr, len| view.memory.read_vec(addr, len).ok()) {
                    // A part of the changes could not be taken back, so the game may still jump to the memory.
                    blocks.clear();
                }
            })?),
        };
        names.into_iter().for_each(|symbol| view.places.add_symbol(symbol));
        let own = resolved.allocs.iter().filter(|a| !a.global);
        let allocations = own.clone().filter_map(|a| known.get(&a.name).map(|at| *at..*at + a.size)).collect();
        let allocated = own.map(|a| a.name.clone()).collect();
        Ok(Enabled {
            key: job.key,
            by_lua: job.by_lua,
            name: job.name.clone(),
            source: job.source.clone(),
            patch,
            replaced,
            memory: Vec::new(),
            allocations,
            has_calls: linked.has_calls,
            known: linked.known,
            allocated,
        })
    }

    /// Puts the bytes of the game back and does what `[DISABLE]` says besides. Returns what the user should
    /// know about it.
    pub fn disable(&mut self, prepared: Prepared, client: Option<&mut Client>) -> Result<Vec<String>, Failed> {
        let Prepared { job, place, resolved } = prepared;
        let Some(at) = self.enabled.iter().position(|e| e.key == job.key) else { return Ok(Vec::new()) };
        let view = &job.view;
        // First of all, so that Lua does not write to it from now on.
        view.places.forget_memory(|owner| owner == job.key);
        let mut notes = Vec::new();
        // Whether nothing leads to its memory any more.
        let mut whole = true;
        // Before anything is put back: `[DISABLE]` may read the bytes that enabling has left.
        let link = |r: Resolved| r.link(&Known::new(), view).map_err(|problems| place.place(problems));
        let linked = match resolved.and_then(link) {
            Ok(linked) => linked,
            Err(problems) => {
                let Problem { line, text } =
                    problems.into_iter().next().unwrap_or(Problem { line: 0, text: String::new() });
                notes.push(format!(
                    "[DISABLE] could not be carried out (line {line}: {text}). Stopar has put the original bytes back."
                ));
                Linked::default()
            }
        };
        let mut client = client;
        if let (Some(patch), Some(client)) = (self.enabled[at].patch, client.as_deref_mut()) {
            match client.revert(patch) {
                Ok(()) => {}
                Err(e) if e.is(FailKind::Conflict) => {
                    // Perhaps only what lies behind a jump of ours is different.
                    whole = false;
                    notes.push("Somebody else has changed the same code, so a part of it was left as it is.".into());
                }
                Err(e) => {
                    // It is still on.
                    view.places.add_memory(job.key, &self.enabled[at].allocations, job.of_agent);
                    return Err(e.into());
                }
            }
        }
        let enabled = self.enabled.remove(at);
        for r in enabled.replaced.iter().filter(|r| r.code) {
            if view.read(r.addr, r.original.len()).is_some_and(|now| now != r.original) && notes.is_empty() {
                notes.push(format!("The code at {:X} is not the original one.", r.addr));
            }
        }
        for chunk in linked.chunks {
            if enabled.memory.iter().any(|m| m.contains(&chunk.addr)) {
                continue;
            }
            let same = view.read(chunk.addr, chunk.bytes.len()).is_some_and(|now| now == chunk.bytes);
            if same {
                continue;
            }
            if view.is_of_user(&chunk.range()) {
                notes.push(format!("[DISABLE] (line {}): {OF_USER}.", chunk.line));
                continue;
            }
            if view.mapping(chunk.addr).is_some_and(|m| m.write && !m.exec) {
                // Values are up to the script.
                view.memory.write(chunk.addr, &chunk.bytes)?;
            } else {
                notes.push(format!(
                    "[DISABLE] (line {}) writes other bytes than the game had at {:X}. The original ones stay.",
                    chunk.line, chunk.addr
                ));
            }
        }
        let all = linked.unregistered.contains(&None);
        let gone = |name: &str| all || linked.unregistered.iter().flatten().any(|n| n == name);
        view.places.keep_symbols(|s| s.owner != Some(job.key) || !gone(&s.name));
        let freed = linked.deallocated.contains(&None)
            || !enabled.allocated.is_empty()
                && enabled.allocated.iter().all(|name| linked.deallocated.iter().flatten().any(|n| n == name));
        if freed && whole && !enabled.has_calls {
            for block in &enabled.memory {
                match client.as_deref_mut().map(|c| c.free(block.start)) {
                    Some(Ok(())) => {
                        view.places.forget_own(block.start);
                        view.places.keep_symbols(|s| !block.contains(&s.addr));
                    }
                    // While a thread may still be there, the memory stays until the game ends.
                    None | Some(Err(stopar_helper::Error::Failed { .. })) => {}
                    Some(Err(crash)) => return Err(Failed::Helper(crash)),
                }
            }
        }
        Ok(notes)
    }
}

/// Whether every place holds what it did before the changes.
fn is_untouched(changes: &[Change], read: impl Fn(u64, usize) -> Option<Vec<u8>>) -> bool {
    changes.iter().all(|c| read(c.addr, c.expect.len()).as_ref() == Some(&c.expect))
}

/// Splits bytes that are to be replaced into changes for the helper.
fn replace(chunk: &Chunk, view: &View, changes: &mut Vec<Change>, replaced: &mut Vec<Replaced>) -> Result<(), Failed> {
    let problem = |text: String| Failed::Problems(vec![Problem { line: chunk.line, text }]);
    let range = chunk.range();
    if view.speed.iter().any(|s| s.start < range.end && range.start < s.end) {
        return Err(Failed::Speed);
    }
    if view.is_of_user(&range) {
        return Err(problem(OF_USER.into()));
    }
    let original = view.read(chunk.addr, chunk.bytes.len());
    let original = original.ok_or_else(|| problem(format!("nothing can be read at {:X}", chunk.addr)))?;
    let code = view.is_code(chunk.addr);
    if code && chunk.bytes.len() > MAX_CHANGE {
        return Err(problem(format!("at most {MAX_CHANGE} bytes of code can be replaced in one place")));
    }
    for (i, (old, new)) in original.chunks(MAX_CHANGE).zip(chunk.bytes.chunks(MAX_CHANGE)).enumerate() {
        let addr = chunk.addr + (i * MAX_CHANGE) as u64;
        changes.push(Change { addr, expect: old.to_vec(), new: new.to_vec(), moves: Vec::new() });
    }
    replaced.push(Replaced { addr: chunk.addr, original, code });
    Ok(())
}

struct Group<'a> {
    near: Option<u64>,
    allocs: Vec<&'a Alloc>,
}

/// Allocations that can share memory. Those that say no place go where the script changes code.
fn groups(allocs: &[Alloc], hint: Option<u64>) -> Vec<Group<'_>> {
    let mut out: Vec<Group> = Vec::new();
    for alloc in allocs {
        let near = alloc.near.or(hint);
        let fits = |g: &&mut Group| match (g.near, near) {
            (Some(a), Some(b)) => a.abs_diff(b) < CLOSE,
            _ => true,
        };
        match out.iter_mut().find(fits) {
            Some(group) => group.allocs.push(alloc),
            None => out.push(Group { near, allocs: vec![alloc] }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn view(memory: &Arc<Memory>, places: &Arc<Places>, range: Range<u64>) -> View {
        let map = format!("{:x}-{:x} rw-p 0 0:0 0\n", range.start, range.end);
        View {
            memory: memory.clone(),
            places: places.clone(),
            maps: Arc::new(maps::parse(&map)),
            bits: Bits::B64,
            threads: 4,
            hidden: Vec::new(),
            speed: Vec::new(),
            of_user: Vec::new(),
            cancel: Arc::default(),
        }
    }

    thread_local! {
        /// Comparisons of searches on this thread, and after how many of them the search is cancelled.
        static COMPARED: Cell<(usize, usize)> = const { Cell::new((0, usize::MAX)) };
    }

    /// Called before the pattern is compared with one place.
    pub(super) fn compares(view: &View, bytes: usize) {
        COMPARED.with(|state| {
            let (done, cancel_at) = state.get();
            if done >= cancel_at {
                view.cancel.store(true, Ordering::Relaxed);
            }
            state.set((done + bytes, cancel_at));
        });
    }

    /// Counts work instead of time, so it says the same on a slow computer.
    #[test]
    fn a_search_can_be_stopped_inside_of_one_block() {
        let data = vec![0u8; 3 << 20];
        let start = (data.as_ptr() as u64).next_multiple_of(PAGE);
        let memory = Arc::new(Memory::open(std::process::id() as i32).unwrap());
        let places = Arc::new(Places::new(memory.clone(), Bits::B64, &[], ""));
        // One block and one thread, which is this one.
        let view = |size| View { threads: 1, ..view(&memory, &places, start..start + size) };
        // Everything almost fits, so each place costs as many comparisons as the pattern is long.
        let half = |len: usize| [vec![(0, 0xf0); len - 1], vec![(1, 0x0f)]].concat();
        for pattern in [half(4096), half(16), vec![(0, 0xff), (0, 0xff), (1, 0x0f)]] {
            let cancel_at = 5 * COMPARED_AT_ONCE / 2;
            COMPARED.set((0, cancel_at));
            assert!(view(2 << 20).find(&Area::Everywhere, &pattern, usize::MAX).is_err());
            let after = COMPARED.get().0 - cancel_at;
            assert!(after <= COMPARED_AT_ONCE + 2 * pattern.len(), "{after} comparisons after it was cancelled");
        }
        // Without that, the whole block is searched.
        COMPARED.set((0, usize::MAX));
        assert_eq!(view(4 * PAGE).find(&Area::Everywhere, &half(16), usize::MAX), Ok(Vec::new()));
        assert!(COMPARED.get().0 >= 4 * PAGE as usize * 16);
    }

    #[test]
    fn patterns_are_found_like_by_a_slow_search() {
        let mut state = 0x9e37_79b9u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        };
        // Few different bytes, so that there are many matches, also over borders of blocks.
        let mut data = vec![0u8; (8 << 20) + 0x3000];
        data.iter_mut().for_each(|b| *b = next() % 3);
        let border = 4 << 20;
        let start = data.as_ptr() as u64;
        let first = start.next_multiple_of(PAGE);
        let skip = (first - start) as usize;
        data[skip + border - 3..skip + border + 4].copy_from_slice(&[9, 8, 7, 6, 5, 4, 3]);
        let memory = Arc::new(Memory::open(std::process::id() as i32).unwrap());
        let places = Arc::new(Places::new(memory.clone(), Bits::B64, &[], ""));
        let len = (data.len() - skip) / 0x1000 * 0x1000;
        let view = view(&memory, &places, first..first + len as u64);
        let bytes = &data[skip..skip + len];
        let exact = |bytes: &[u8]| bytes.iter().map(|b| (*b, 0xff)).collect::<Pattern>();
        let mut patterns = vec![exact(&[9, 8, 7, 6, 5, 4, 3]), vec![(0, 0), (8, 0xff), (0, 0xf0), (6, 0xff)]];
        patterns.push(vec![(0, 0xf0); 3]);
        for _ in 0..6 {
            patterns
                .push((0..12).map(|i| if next() % 4 == 0 && i > 0 { (0, 0) } else { (next() % 3, 0xff) }).collect());
        }
        for pattern in patterns {
            let fits = |w: &[u8]| w.iter().zip(&pattern).all(|(b, (p, mask))| b & mask == *p);
            let slow: Vec<u64> = bytes
                .windows(pattern.len())
                .enumerate()
                .filter(|(_, w)| fits(w))
                .map(|(i, _)| first + i as u64)
                .collect();
            assert_eq!(view.find(&Area::Everywhere, &pattern, usize::MAX).unwrap(), slow, "{pattern:?}");
            assert_eq!(view.scan(&Area::Everywhere, &pattern).unwrap().len().min(2), slow.len().min(2));
        }
        let start = first..first + 1;
        let hidden = View { hidden: vec![start], ..view };
        assert!(hidden.scan(&Area::Everywhere, &exact(&[9, 8])).unwrap().is_empty());
        assert!(hidden.scan(&Area::Module("game.exe".into()), &exact(&[9, 8])).is_err());
    }

    #[test]
    fn a_patch_that_was_only_half_taken_back_is_noticed() {
        let change = |addr| Change { addr, expect: vec![1; 4], new: vec![2; 4], moves: Vec::new() };
        let changes = [change(0x10), change(0x20)];
        assert!(is_untouched(&changes, |_, len| Some(vec![1; len])));
        assert!(!is_untouched(&changes, |addr, len| Some(vec![if addr == 0x20 { 2 } else { 1 }; len])));
        assert!(!is_untouched(&changes, |addr, len| (addr == 0x10).then(|| vec![1; len])));
    }

    #[test]
    fn memory_goes_where_it_is_wanted() {
        let alloc = |name: &str, near| Alloc { name: name.into(), size: 8, near, global: false };
        let far = 0x7fff_0000_0000;
        let allocs = [alloc("a", None), alloc("b", Some(0x1000)), alloc("c", Some(far)), alloc("d", Some(far + 0x100))];
        let names = |hint| -> Vec<(Option<u64>, String)> {
            let name = |g: &Group| g.allocs.iter().map(|a| a.name.as_str()).collect();
            groups(&allocs, hint).iter().map(|g| (g.near, name(g))).collect()
        };
        assert_eq!(names(Some(far)), [(Some(far), "acd".into()), (Some(0x1000), "b".into())]);
        assert_eq!(names(Some(0x2000)), [(Some(0x2000), "ab".into()), (Some(far), "cd".into())]);
    }
}
