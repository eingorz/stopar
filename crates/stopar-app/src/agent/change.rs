//! Changes of the game that an agent wants. The session works out exactly what would happen and the window shows it.
//! After the user has agreed, it is worked out again: only when nothing differs is it done, otherwise the user is asked
//! again about what would happen now.

use super::{Access, AgentQuestion};
use crate::{
    Command, Error, Frozen, HistoryEntry, Key, LuaUses, Origin, Reply, ScriptUses, Session, SpeedState,
    freeze::{self, Holder},
    holds_only_data,
    memory::CodeLine,
    speed::{SPEEDS, Speed},
    worker::Message,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};
use stopar_agent::{Freeze, SetSpeed, SetValue, ToggleScript, WriteBytes};
use stopar_table::{Style, ValueKind};
use stopar_target::maps;

/// How long the same change, or any after several refusals, is refused without asking the user.
const PAUSE: Duration = Duration::from_secs(120);
const REFUSALS: u32 = 3;
/// So many changes of a value under a question are not by the hand of the player any more.
const CHANGING: u32 = 3;
/// Most bytes at once outside of code.
const MAX_BYTES: usize = 256;

/// What the user sees. Texts are as they are in the table and in the game.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentChange {
    Value {
        /// The description of its entry in the table.
        name: Option<String>,
        addr: u64,
        /// Module and offset, when it lies in one.
        place: Option<String>,
        kind: String,
        old: String,
        new: String,
        /// The memory holds code, so the helper changes it.
        code: bool,
        /// The entry is frozen, so the new value will be kept.
        frozen: bool,
        /// The memory can run, also where the value is written like any other.
        runs: bool,
        /// It may be allowed above the game, see [`AgentChange::fits_above`].
        above: bool,
    },
    Freeze {
        name: String,
        addr: u64,
        place: Option<String>,
        kind: String,
        old: String,
        kept: String,
        /// How the address is found, when it can lead elsewhere later.
        path: Option<String>,
        runs: bool,
        above: bool,
    },
    Release {
        name: String,
        /// Who has frozen it.
        holder: Holder,
    },
    Script {
        name: String,
        on: bool,
        text: String,
        uses: ScriptUses,
    },
    /// Turning on a script of an agent with Lua. What is in `uses` is all that Stopar lets it do.
    Lua {
        name: String,
        text: String,
        uses: Box<LuaUses>,
        /// As in [`LuaQuestion::values_run`](crate::LuaQuestion::values_run).
        values_run: bool,
    },
    Bytes {
        addr: u64,
        place: Option<String>,
        old: Vec<u8>,
        new: Vec<u8>,
        code: bool,
        /// Instructions before and after, for code.
        was: Vec<String>,
        will_be: Vec<String>,
    },
    Speed {
        from: f64,
        to: f64,
        /// Code is added to the game for it, the first time or again.
        adds_code: bool,
    },
    SpeedOff {
        from: f64,
    },
}

impl AgentChange {
    /// Whether the player may allow it in the strip: only a value in memory that holds nothing but data, and releasing
    /// what an agent has frozen. Bytes, code, scripts, the speed, and what the user has frozen are for the window, which
    /// says more about them.
    pub fn fits_above(&self) -> bool {
        match self {
            Self::Value { above, .. } | Self::Freeze { above, .. } => *above,
            Self::Release { holder, .. } => holder.is_agent(),
            Self::Script { .. }
            | Self::Lua { .. }
            | Self::Bytes { .. }
            | Self::Speed { .. }
            | Self::SpeedOff { .. } => false,
        }
    }
}

/// What an agent asked for, in its words. The addresses in it are looked up again before it is done.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Wish {
    Value(SetValue),
    Freeze(Freeze),
    Script(ToggleScript),
    Bytes(WriteBytes),
    Speed(SetSpeed),
    SpeedOff,
}

#[derive(Debug, Clone, PartialEq)]
enum Act {
    /// `shown` is for the list of changes.
    Write {
        addr: u64,
        old: Vec<u8>,
        new: Vec<u8>,
        code: bool,
        /// The memory held only data when the user was asked, so it has to do so now.
        data: bool,
        shown: String,
    },
    Freeze {
        key: Key,
        path: freeze::Path,
        kind: ValueKind,
        addr: u64,
        old: Vec<u8>,
        kept: Vec<u8>,
        data: bool,
        shown: String,
    },
    Release {
        key: Key,
    },
    Script {
        key: Key,
        on: bool,
        text: String,
    },
    Lua {
        key: Key,
        text: String,
        uses: Box<LuaUses>,
    },
    Speed(f64),
    SpeedOff,
}

/// A change without what is there before, to recognize one that was refused.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Goal {
    /// The same bytes at the same place, whichever tool writes or keeps them there.
    Bytes {
        addr: u64,
        new: Vec<u8>,
    },
    Release {
        key: Key,
    },
    Script {
        key: Key,
        on: bool,
        text: String,
    },
    /// The same text in another entry is the same.
    Lua {
        text: String,
    },
    Speed(f64),
    SpeedOff,
}

impl Plan {
    /// What the user agrees to. For a value, the one that is there before is only information: the address, the type
    /// and the new value count.
    fn promise(&self) -> Self {
        let mut out = self.clone();
        match (&mut out.change, &mut out.act) {
            (AgentChange::Value { old: shown, .. }, Act::Write { old, new, shown: list, .. }) => {
                shown.clear();
                list.clear();
                old.clear();
                // Bits next to those that change. What is shown as new says the rest.
                new.clear();
            }
            (AgentChange::Freeze { old: shown, .. }, Act::Freeze { old, kept, .. }) => {
                shown.clear();
                old.clear();
                kept.clear();
            }
            _ => {}
        }
        out
    }
}

/// How bytes are shown, if that says all about them: whoever types it gets exactly these bytes, and nothing in it is
/// invisible.
fn faithful(kind: ValueKind, style: Style, bytes: &[u8]) -> Result<String, Error> {
    let text = kind.show(bytes, style);
    let same = kind.parse(&text, style, bytes).is_ok_and(|again| again == bytes);
    if same && text.chars().all(|c| c == ' ' || !c.is_whitespace() && super::is_seen(&c)) {
        return Ok(text);
    }
    let why = "this value contains something that Stopar could not show to the user, such as a zero byte, a line break \
               or an invisible character. Use a plain value, or write_bytes";
    Err(Error::Agent(why.into()))
}

impl Act {
    fn goal(&self) -> Goal {
        match self.clone() {
            Act::Write { addr, new, .. } | Act::Freeze { addr, kept: new, .. } => Goal::Bytes { addr, new },
            Act::Release { key } => Goal::Release { key },
            Act::Script { key, on, text } => Goal::Script { key, on, text },
            Act::Lua { text, .. } => Goal::Lua { text },
            Act::Speed(speed) => Goal::Speed(speed),
            Act::SpeedOff => Goal::SpeedOff,
        }
    }
}

/// What is shown, and exactly what is done. The game itself belongs to it too.
#[derive(Debug, Clone, PartialEq)]
struct Plan {
    change: AgentChange,
    act: Act,
}

enum Planned {
    Plan(Box<Plan>),
    /// It is so already.
    Done(&'static str),
}

/// How a question ended, for the thread that waits for it.
#[derive(Debug)]
pub(super) enum Outcome {
    Done(Value),
    Failed(String),
    Refused(String),
}

pub(super) struct Question {
    id: u32,
    /// Stays the same when the question is asked again.
    ticket: u32,
    pub client: u32,
    from: String,
    wish: Wish,
    plan: Plan,
    again: bool,
    until: Instant,
    /// How many times the value was another one than before, while the question was open.
    changes: u32,
    answer: Sender<Outcome>,
}

impl Question {
    pub fn show(&self, names: &HashSet<Key>) -> AgentQuestion {
        let key = match (&self.wish, &self.plan.act) {
            (Wish::Value(wish), _) => wish.entry.map(Key::from_number),
            (_, Act::Freeze { key, .. } | Act::Release { key } | Act::Script { key, .. } | Act::Lua { key, .. }) => {
                Some(*key)
            }
            _ => None,
        };
        AgentQuestion {
            id: self.id,
            from: self.from.clone(),
            change: self.plan.change.clone(),
            again: self.again,
            changing: self.changes >= CHANGING,
            named_by_agent: key.is_some_and(|key| names.contains(&key)),
            left: self.until.saturating_duration_since(Instant::now()).as_secs(),
        }
    }

    pub fn is_late(&self) -> bool {
        Instant::now() >= self.until
    }

    pub fn timed_out(self, patience: Duration) {
        let _ = self.answer.send(Outcome::Refused(format!(
            "The user has not answered within {} s, so nothing has changed. They are probably in the game. Tell them \
             what you want to change and that Stopar will ask, and try it once more after they reply.",
            patience.as_secs()
        )));
    }

    pub fn game_changed(self) {
        let _ = self.answer.send(Outcome::Refused(
            "The user has opened a game anew, so addresses from before are no longer valid and nothing has changed. \
             Look at `status` first."
                .into(),
        ));
    }
}

fn texts(lines: &[CodeLine]) -> Vec<String> {
    lines.iter().map(CodeLine::text).collect()
}

impl Session {
    fn place_of(&self, addr: u64) -> Option<String> {
        self.target.as_ref()?.places.module(addr).map(|(name, offset)| format!("{name}+{offset:X}"))
    }

    fn plan(&mut self, wish: &Wish) -> Result<Planned, Error> {
        if !self.target()?.memory.is_alive() {
            return Err(stopar_target::Error::Gone.into());
        }
        let plan = match wish {
            Wish::Value(wish) => self.plan_value(wish)?,
            Wish::Freeze(wish) => return self.plan_freeze(wish),
            Wish::Script(wish) => return self.plan_script(wish),
            Wish::Bytes(wish) => self.plan_bytes(wish)?,
            Wish::Speed(SetSpeed { speed }) => {
                if !SPEEDS.contains(speed) {
                    return Err(Error::BadSpeed);
                }
                let (from, on) = self.speed_now();
                if from == *speed && on {
                    return Ok(Planned::Done("The game runs at this speed already."));
                }
                // After it was turned off, the original code is back, so it has to be added once more.
                let adds_code = self.speed.as_ref().is_none_or(Speed::needs_helper);
                let change = AgentChange::Speed { from, to: *speed, adds_code };
                Plan { change, act: Act::Speed(*speed) }
            }
            Wish::SpeedOff => {
                let (from, on) = self.speed_now();
                if !on {
                    return Ok(Planned::Done("The speed control is off already."));
                }
                Plan { change: AgentChange::SpeedOff { from }, act: Act::SpeedOff }
            }
        };
        Ok(Planned::Plan(plan.into()))
    }

    fn speed_now(&self) -> (f64, bool) {
        self.speed.as_ref().map_or((1., false), |s| (s.info().speed, s.info().state == SpeedState::On))
    }

    fn plan_value(&mut self, wish: &SetValue) -> Result<Plan, Error> {
        let only_one = || Error::Agent("give either `entry`, or `address` and `type`".into());
        let (name, addr, kind, style, key) = match (wish.entry, &wish.address, wish.value_type) {
            (Some(entry), None, None) => {
                let key = Key::from_number(entry);
                let (kind, entry) = self.table.kind_of(key).ok_or(stopar_table::Error::NoEntry)?;
                let (name, style) = (entry.description.clone(), entry.style);
                (Some(name), self.entry_address(key)?, kind, style, Some(key))
            }
            (None, Some(address), Some(kind)) => {
                let addr = super::tools::resolve(self, address)?;
                let most = wish.value.split_whitespace().count().clamp(1, MAX_BYTES);
                // A text covers what was typed and its end.
                let len = match kind {
                    stopar_agent::ValueType::Bytes => most,
                    stopar_agent::ValueType::TextUtf16 => wish.value.encode_utf16().count() + 1,
                    _ => wish.value.len() + 1,
                };
                (None, addr, super::tools::kind(kind, len.min(MAX_BYTES)), Style::default(), None)
            }
            _ => return Err(only_one()),
        };
        if matches!(kind, ValueKind::Bytes(_)) && wish.value.contains('?') {
            return Err(Error::Agent("write out all of the bytes".into()));
        }
        let old = self.read_value(addr, kind)?;
        let new = kind.parse(&wish.value, style, &old)?;
        let shown = faithful(kind, style, &new)?;
        let code = self.is_code(Origin::Agent, addr, new.len())?;
        if code {
            self.check_code(addr, new.len())?;
        }
        let (data, runs) = (self.only_data(addr, new.len()), self.has_code(addr, new.len(), true));
        let above = data && !matches!(kind, ValueKind::Bytes(_));
        let frozen = key.is_some_and(|key| self.target.as_ref().is_some_and(|t| t.freezer.keys().contains(&key)));
        let listed = format!("{} → {shown}", kind.show(&old, style));
        let change = AgentChange::Value {
            name,
            addr,
            place: self.place_of(addr),
            kind: kind.to_string(),
            old: kind.show(&old, style),
            new: shown,
            code,
            frozen,
            runs,
            above,
        };
        Ok(Plan { change, act: Act::Write { addr, old, new, code, data, shown: listed } })
    }

    fn plan_freeze(&mut self, wish: &Freeze) -> Result<Planned, Error> {
        let key = Key::from_number(wish.entry);
        let (kind, entry) = self.table.kind_of(key).ok_or(stopar_table::Error::NoEntry)?;
        let (name, style) = (entry.description.clone(), entry.style);
        if self.needs_lua(&Command::Freeze { key, on: wish.on }) {
            return Err(with_lua());
        }
        if !wish.on {
            let Some(held) = self.target()?.freezer.held(key) else {
                return Ok(Planned::Done("The entry is not frozen."));
            };
            return Ok(Planned::Plan(Box::new(Plan {
                change: AgentChange::Release { name, holder: held.holder },
                act: Act::Release { key },
            })));
        }
        let addr = self.entry_address(key)?;
        if self.is_code(Origin::Agent, addr, kind.size())? {
            return Err(Error::FrozenCode);
        }
        let path = self.table.path_of(key).ok_or(stopar_table::Error::NoEntry)?;
        let old = self.read_value(addr, kind)?;
        let kept = match &wish.value {
            Some(value) if matches!(kind, ValueKind::Bytes(_)) && value.contains('?') => {
                return Err(Error::Agent("write out all of the bytes".into()));
            }
            Some(value) => kind.parse(value, style, &old)?,
            // Of a text only what belongs to it. What lies behind its end would not be shown.
            None => match kind.parse(&kind.show(&old, style), style, &old) {
                Ok(kept) if matches!(kind, ValueKind::Text { .. }) && old.starts_with(&kept) => kept,
                _ => old.clone(),
            },
        };
        let shown = faithful(kind, style, &kept)?;
        let (data, runs) = (self.only_data(addr, kept.len()), self.has_code(addr, kept.len(), true));
        let above = data && !matches!(kind, ValueKind::Bytes(_));
        let change = AgentChange::Freeze {
            name,
            addr,
            place: self.place_of(addr),
            kind: kind.to_string(),
            old: kind.show(&old, style),
            kept: shown.clone(),
            path: self.moving_path(&path, addr),
            runs,
            above,
        };
        Ok(Planned::Plan(Box::new(Plan { change, act: Act::Freeze { key, path, kind, addr, old, kept, data, shown } })))
    }

    fn plan_script(&mut self, wish: &ToggleScript) -> Result<Planned, Error> {
        let (key, on) = (Key::from_number(wish.entry), wish.on);
        let mut text = self.table.table.script(key).ok_or(stopar_table::Error::NoEntry)?;
        let enabled = self.scripts.enabled.iter().find(|e| e.key == crate::places::Owner::Entry(key));
        if enabled.is_some() == on {
            return Ok(Planned::Done(if on { "The script is on already." } else { "The script is off already." }));
        }
        if let Some(enabled) = enabled {
            // What was turned on is what is turned off, even if the text has changed since.
            text = enabled.source.clone();
        }
        let command = if on { Command::EnableScript { key } } else { Command::DisableScript { key } };
        let has_lua = stopar_table::contains_lua(&text);
        let name = self.table.table.entry(key).map(|e| e.description.clone()).unwrap_or_default();
        if has_lua && on && self.agents.is_author(key) {
            return self.plan_lua(key, name, text);
        }
        if has_lua || self.needs_lua(&command) {
            return Err(with_lua());
        }
        let problems = self.script_problems(&text);
        if on && !problems.is_empty() {
            return Err(Error::Script(problems));
        }
        let uses = stopar_asm::Script::parse(&text).map(|s| s.uses()).unwrap_or_default();
        let change = AgentChange::Script { name, on, text: text.clone(), uses };
        Ok(Planned::Plan(Box::new(Plan { change, act: Act::Script { key, on, text } })))
    }

    fn plan_lua(&mut self, key: Key, name: String, text: String) -> Result<Planned, Error> {
        if self.lua.is_running() {
            let why = if self.lua.of_agent().is_some() {
                "other Lua of an agent is running, and only one can at a time. Turn that off first, or write one script \
                 that does both"
            } else {
                "Lua of the user is running, and yours never runs beside it. Ask them whether they want to stop it"
            };
            return Err(Error::Agent(why.into()));
        }
        // The user may have changed the text in the table since it was added.
        super::tools::check_text(&text)?;
        let problems = self.lua_problems(&text);
        if !problems.is_empty() {
            return Err(Error::Script(problems));
        }
        let uses = Box::new(self.uses_of_agent(key, &name, &text));
        let change =
            AgentChange::Lua { name, text: text.clone(), uses: uses.clone(), values_run: self.all_memory_runs() };
        Ok(Planned::Plan(Box::new(Plan { change, act: Act::Lua { key, text, uses } })))
    }

    fn plan_bytes(&mut self, wish: &WriteBytes) -> Result<Plan, Error> {
        let addr = super::tools::resolve(self, &wish.address)?;
        let count = wish.bytes.split_whitespace().count();
        if count > MAX_BYTES {
            return Err(Error::Agent(format!("at most {MAX_BYTES} bytes can be changed at once")));
        }
        let new = ValueKind::Bytes(count.max(1));
        // `??` would hide what is written.
        if wish.bytes.contains('?') {
            return Err(Error::Agent("write out all of the bytes".into()));
        }
        let new = new.parse(&wish.bytes, Style::default(), &[])?;
        faithful(ValueKind::Bytes(new.len()), Style::default(), &new)?;
        let old = self.read_value(addr, ValueKind::Bytes(new.len()))?;
        let code = self.has_code(addr, new.len(), true);
        let (mut was, mut will_be) = (Vec::new(), Vec::new());
        if code {
            self.check_code(addr, new.len())?;
            let mapped = self.mapped()?;
            (was, will_be) = (texts(&mapped.view().preview(addr, &old)), texts(&mapped.view().preview(addr, &new)));
        }
        let place = self.place_of(addr);
        let change = AgentChange::Bytes { addr, place, old: old.clone(), new: new.clone(), code, was, will_be };
        let shown = format!("{} bytes", new.len());
        let data = self.only_data(addr, new.len());
        Ok(Plan { change, act: Act::Write { addr, old, new, code, data, shown } })
    }

    /// Puts a question before the user. Its end comes through `answer`, at once if there is nothing to ask about.
    /// Returns the ticket with which it can be withdrawn.
    pub(super) fn ask_user(&mut self, client: u32, mut wish: Wish, answer: Sender<Outcome>) -> u32 {
        let end = |outcome| {
            let _ = answer.send(outcome);
            0
        };
        // Lua of an agent may be stopped by agents at any time. It puts back what it has changed.
        if let Wish::Script(ToggleScript { entry, on: false }) = &wish
            && let key = Key::from_number(*entry)
            && self.lua.of_agent() == Some(key)
        {
            if let Err(e) = self.toggle_lua(client, key, None, answer.clone()) {
                return end(Outcome::Failed(super::tools::tell(&e)));
            }
            return 0;
        }
        if self.agents.question.is_some() {
            let text = "The user is still deciding about another change. Wait for the answer to that one first.";
            return end(Outcome::Failed(text.into()));
        }
        let plan = match self.plan(&wish) {
            Ok(Planned::Plan(plan)) => *plan,
            Ok(Planned::Done(text)) => return end(Outcome::Done(json!({ "done": true, "note": text }))),
            Err(e) => return end(Outcome::Failed(super::tools::tell(&e))),
        };
        // From now on it is about this value, whatever the game does with it meanwhile.
        if let (Wish::Freeze(wish), AgentChange::Freeze { kept, .. }) = (&mut wish, &plan.change) {
            wish.value = Some(kept.clone());
        }
        let agents = &mut self.agents;
        agents.refused.retain(|(_, when)| when.elapsed() < PAUSE);
        if agents.in_a_row.1.elapsed() >= PAUSE {
            agents.in_a_row.0 = 0;
        }
        if agents.in_a_row.0 >= REFUSALS {
            return end(Outcome::Refused(format!(
                "The user has refused or not answered {REFUSALS} questions in a row, so Stopar does not ask for {} minutes. \
                 Talk to them.",
                PAUSE.as_secs() / 60
            )));
        }
        if let Some(left) = agents.quiet.and_then(|until| until.checked_duration_since(Instant::now())) {
            return end(Outcome::Failed(format!(
                "Nobody has answered the last question, so Stopar does not ask again for {} s. Talk to the user first.",
                left.as_secs() + 1
            )));
        }
        let goal = plan.act.goal();
        let refused_before = agents.refused.iter().any(|(refused, _)| *refused == goal);
        // Bytes ask each time, also where they would be a value.
        let is_value = matches!(wish, Wish::Value(_) | Wish::Freeze(_));
        if is_value && !refused_before && self.may_do_alone(client, &plan.act) {
            let result = self.act(client, plan.act, Holder::AgentAlone);
            return end(match result {
                Ok(value) => Outcome::Done(value),
                Err(e) => Outcome::Failed(super::tools::tell(&e)),
            });
        }
        let agents = &mut self.agents;
        if agents.refused.iter().any(|(refused, _)| *refused == goal) {
            return end(Outcome::Refused(
                "The user has refused exactly this a moment ago, so Stopar has not asked again. Talk to them, or try \
                 something else."
                    .into(),
            ));
        }
        let from = agents.name(client);
        self.show_question(client, from, wish, plan, None, answer)
    }

    fn show_question(
        &mut self,
        client: u32,
        from: String,
        wish: Wish,
        plan: Plan,
        again: Option<u32>,
        answer: Sender<Outcome>,
    ) -> u32 {
        self.agents.next_question += 1;
        let (id, until) = (self.agents.next_question, Instant::now() + self.agents.patience);
        let (ticket, again) = (again.unwrap_or(id), again.is_some());
        self.agents.question =
            Some(Question { id, ticket, client, from, wish, plan, again, until, changes: 0, answer });
        ticket
    }

    /// The agent does not wait for the answer any more. Returns `false` when the question is over already.
    pub(super) fn withdraw_question(&mut self, ticket: u32) -> bool {
        let withdrawn = self.agents.question.take_if(|q| q.ticket == ticket).is_some();
        if withdrawn {
            self.agents.nobody_answered();
        }
        withdrawn
    }

    /// Shows the value as it is now. Agreeing does not depend on it.
    pub(crate) fn refresh_question(&mut self) {
        let Some(mut question) = self.agents.question.take() else { return };
        if matches!(question.wish, Wish::Value(_) | Wish::Freeze(_))
            && let Ok(Planned::Plan(plan)) = self.plan(&question.wish)
            && *plan != question.plan
            && plan.promise() == question.plan.promise()
        {
            question.changes += 1;
            question.plan = *plan;
        }
        self.agents.question = Some(question);
    }

    /// The entry and the pointers through which a value is found, unless its address always stays the same.
    fn moving_path(&self, path: &freeze::Path, addr: u64) -> Option<String> {
        if let [(address, offsets)] = path.as_slice() {
            let module = self.target.as_ref()?.places.module(addr).map(|(name, _)| name.to_lowercase());
            let plain = address.trim().trim_start_matches("0x");
            let is_number = plain.chars().all(|c| c.is_ascii_hexdigit());
            let in_module = module.is_some_and(|name| address.to_lowercase().contains(&name));
            if offsets.is_empty() && !address.contains('[') && (is_number || in_module) {
                return None;
            }
        }
        let steps = path.iter().flat_map(|(address, offsets)| {
            // The last offset in the file is applied first.
            std::iter::once(address.clone()).chain(offsets.iter().rev().map(|o| format!("+{o}")))
        });
        Some(steps.collect::<Vec<_>>().join(" → "))
    }

    /// Whether the bytes lie in memory that can be written and cannot run, as it is now.
    fn only_data(&self, addr: u64, len: usize) -> bool {
        let maps = self.target.as_ref().and_then(|t| maps::read(t.memory.pid()).ok());
        maps.is_some_and(|maps| holds_only_data(&maps, addr, len))
    }

    /// `above` is an answer from the strip above the game, which does not count for everything.
    pub(crate) fn answer_agent(&mut self, id: u32, allow: bool, reason: &str, above: bool) -> Result<(), Error> {
        let late = || Error::Agent("this question is no longer open".into());
        let fits = |q: &Question| !above || !allow || q.plan.change.fits_above();
        if self.agents.question.as_ref().is_some_and(|q| q.id == id && !fits(q)) {
            return Err(Error::Agent("this can be allowed only in the window of Stopar".into()));
        }
        let question = self.agents.question.take_if(|q| q.id == id).ok_or_else(late)?;
        if !allow {
            self.agents.refused.push((question.plan.act.goal(), Instant::now()));
            self.agents.in_a_row = (self.agents.in_a_row.0 + 1, Instant::now());
            let reason = super::plain(reason.trim(), 500);
            let why = if reason.is_empty() { ".".to_owned() } else { format!(": “{reason}”.") };
            let text = format!("The user has refused this{why} Nothing has changed. Do not ask for the same again.");
            let _ = question.answer.send(Outcome::Refused(text));
            return Ok(());
        }
        let act = match self.plan(&question.wish) {
            // What is done is what was worked out now, so that the history gets the value that was really there.
            Ok(Planned::Plan(plan)) if plan.promise() == question.plan.promise() => plan.act,
            Ok(Planned::Plan(plan)) => {
                let again = Some(question.ticket);
                self.show_question(question.client, question.from, question.wish, *plan, again, question.answer);
                return Ok(());
            }
            Ok(Planned::Done(text)) => {
                let _ = question.answer.send(Outcome::Done(json!({ "done": true, "note": text })));
                return Ok(());
            }
            Err(e) => {
                let _ = question.answer.send(Outcome::Failed(super::tools::tell(&e)));
                return Err(e);
            }
        };
        self.agents.in_a_row.0 = 0;
        let act = match act {
            Act::Script { key, on, text } => {
                return self.toggle_for_agent(question.client, key, on, &text, question.answer);
            }
            Act::Lua { key, text, uses } => {
                return self.toggle_lua(question.client, key, Some((text, *uses)), question.answer);
            }
            act => act,
        };
        let result = self.act(question.client, act, Holder::AgentAsked { data: false });
        let outcome = match &result {
            Ok(value) => Outcome::Done(value.clone()),
            Err(e) => Outcome::Failed(super::tools::tell(e)),
        };
        self.agents.note(&outcome);
        let _ = question.answer.send(outcome);
        result.map(drop)
    }

    /// Whether the user lets this agent do it without a question: only values in data of the game, and none that the
    /// user has frozen or changed.
    fn may_do_alone(&mut self, client: u32, act: &Act) -> bool {
        if !self.agents.may_change(client) {
            return false;
        }
        let (range, freezes) = match act {
            Act::Write { addr, new, code: false, .. } => (*addr..addr.saturating_add(new.len() as u64), None),
            Act::Freeze { key, addr, kept, .. } => (*addr..addr.saturating_add(kept.len() as u64), Some(*key)),
            // Released is only a value whose place is known, otherwise the user could have changed it.
            Act::Release { key } => match self.entry_place(*key) {
                Some((addr, len)) => (addr..addr.saturating_add(len as u64), Some(*key)),
                None => return false,
            },
            _ => return false,
        };
        let Ok(target) = self.target() else { return false };
        let of_others = target.freezer.keys_but_of_agents();
        if freezes.is_some_and(|key| of_others.contains(&key)) {
            return false;
        }
        let maps = maps::read(target.memory.pid());
        let writes = !matches!(act, Act::Release { .. });
        if writes && !maps.is_ok_and(|maps| holds_only_data(&maps, range.start, (range.end - range.start) as usize)) {
            return false;
        }
        let overlaps = |start: u64, len: usize| start < range.end && range.start < start.saturating_add(len as u64);
        let by_user = self.history.iter().any(|h| h.origin == Origin::User && overlaps(h.addr, h.after.len()));
        // One whose address is not known now could be anywhere.
        let frozen =
            of_others.into_iter().any(|key| self.entry_place(key).is_none_or(|(addr, len)| overlaps(addr, len)));
        !by_user && !frozen && self.agents.count_change()
    }

    /// For the list of what agents have changed.
    fn list_change(&mut self, client: u32, what: Result<u64, Key>, text: &str) {
        let name = match what {
            Ok(addr) => {
                let name = self.names().into_iter().find(|(at, _)| *at == addr).map(|(_, name)| name);
                name.unwrap_or_else(|| format!("{addr:X}"))
            }
            Err(key) => self.table.table.entry(key).map(|e| e.description.clone()).unwrap_or_default(),
        };
        let from =
            if self.agents.clients.len() > 1 { format!("{}: ", self.agents.name(client)) } else { String::new() };
        self.agents.changed(format!("{from}{}: {}", super::plain(&name, 40), super::plain(text, 80)));
    }

    /// `holder` is the agent with or without a question. What the user was told about the memory has to be so until the
    /// last moment.
    fn act(&mut self, client: u32, act: Act, holder: Holder) -> Result<Value, Error> {
        match act {
            Act::Write { addr, new, code, old, data, shown } => {
                let _ = old;
                if data && !self.only_data(addr, new.len()) {
                    return Err(no_data());
                }
                if code {
                    self.write_code(Origin::Agent, addr, new)?;
                } else {
                    // What the user has agreed to change stays as it was held. A change without them has to be checked.
                    let by = Some(holder).filter(|h| *h == Holder::AgentAlone);
                    self.write_as(Origin::Agent, by, addr, new)?;
                }
                self.list_change(client, Ok(addr), &shown);
                return Ok(json!({ "done": true, "note": "The user can take it back with Ctrl Z." }));
            }
            Act::Freeze { key, path, kind, kept, addr, old, data, shown } => {
                if data && !self.only_data(addr, kept.len()) {
                    return Err(no_data());
                }
                let holder = if holder == Holder::AgentAlone { holder } else { Holder::AgentAsked { data } };
                let target = self.target.as_mut().ok_or(Error::NotAttached)?;
                let was = target.freezer.held(key);
                let held = target.freezer.freeze(key, path, kind, kept.clone(), holder);
                let freeze = Some(Frozen { key, before: was, after: Some(held) });
                let mut before = old;
                before.truncate(kept.len());
                let (origin, after) = (Origin::Agent, kept);
                self.remember(HistoryEntry { origin, addr, before, after, patch: None, freeze, taken: Vec::new() });
                self.list_change(client, Err(key), &format!("frozen at {shown}"));
                return Ok(json!({ "done": true, "note": "The user can take it back with Ctrl Z." }));
            }
            Act::Release { key } => {
                let before = self.target()?.freezer.held(key);
                self.target()?.freezer.release(key);
                let freeze = Some(Frozen { key, before, after: None });
                // A pointer may lead nowhere just now. Nothing is written for it anyway.
                let addr = self.entry_address(key).unwrap_or_default();
                let (origin, before, after) = (Origin::Agent, Vec::new(), Vec::new());
                self.remember(HistoryEntry { origin, addr, before, after, patch: None, freeze, taken: Vec::new() });
                self.list_change(client, Err(key), "released");
                return Ok(json!({ "done": true, "note": "The user can take it back with Ctrl Z." }));
            }
            Act::Speed(speed) => {
                self.set_speed(speed)?;
                self.lua.speed = false;
            }
            Act::SpeedOff => {
                self.lua.speed = false;
                self.speed.iter_mut().for_each(Speed::stop);
                let note = "Time returns to the real one step by step, then the original code comes back.";
                return Ok(json!({ "done": true, "note": note }));
            }
            Act::Script { .. } | Act::Lua { .. } => return Err(Error::Internal),
        }
        Ok(json!({ "done": true }))
    }

    /// Lua runs in a process of its own. Its end comes back here, with what it has said.
    fn toggle_lua(
        &mut self,
        client: u32,
        key: Key,
        agreed: Option<(String, LuaUses)>,
        answer: Sender<Outcome>,
    ) -> Result<(), Error> {
        let queue = self.agents.queue.clone().ok_or(Error::Internal)?;
        let access = Access { run: self.agents.run, client: Some(client) };
        let asked = agreed.is_some();
        if asked {
            self.agents.lua_of = Some(client);
        }
        let tell = move |result: Result<Reply, Error>| {
            let work = move |session: &mut Session| {
                let lua = super::tools::lua_said(session, key);
                let outcome = match result {
                    Ok(reply) => {
                        let notes = if let Reply::Disabled(notes) = reply { notes } else { Vec::new() };
                        let notes: Vec<Value> =
                            notes.iter().take(20).map(|n| super::tools::untrusted(n, 200)).collect();
                        Outcome::Done(json!({ "done": true, "notes": notes, "lua": lua }))
                    }
                    Err(e) => {
                        let error = super::tools::untrusted(&e.to_string(), 400);
                        Outcome::Failed(json!({ "error": error, "lua": lua }).to_string())
                    }
                };
                if asked {
                    session.agents.note(&outcome);
                }
                let _ = answer.send(outcome);
            };
            let _ = queue.send(Message::Agent(access, Box::new(work)));
        };
        self.toggle_lua_of_agent(key, agreed, Box::new(tell));
        Ok(())
    }

    /// Looking for patterns takes long, so it happens on another thread, as when the user does it.
    fn toggle_for_agent(
        &mut self,
        client: u32,
        key: Key,
        on: bool,
        text: &str,
        answer: Sender<Outcome>,
    ) -> Result<(), Error> {
        let command = if on { Command::EnableScript { key } } else { Command::DisableScript { key } };
        let job = match self.script_job_seen(Origin::Agent, &command, Some(text)) {
            Ok(Some(job)) => job,
            Ok(None) => {
                let _ = answer.send(Outcome::Done(json!({ "done": true })));
                return Ok(());
            }
            Err(e) => {
                let _ = answer.send(Outcome::Failed(super::tools::tell(&e)));
                return Err(e);
            }
        };
        let queue = self.agents.queue.clone().ok_or(Error::Internal)?;
        let access = Access { run: self.agents.run, client: Some(client) };
        std::thread::Builder::new()
            .name("aside".into())
            .spawn(move || {
                let prepared = job.prepare();
                let work = move |session: &mut Session| {
                    let outcome = match session.finish_script(prepared) {
                        Ok(Reply::Disabled(notes)) => {
                            // They may quote the script and names of modules.
                            let notes: Vec<Value> =
                                notes.iter().take(20).map(|n| super::tools::untrusted(n, 200)).collect();
                            Outcome::Done(json!({ "done": true, "notes": notes }))
                        }
                        Ok(_) => Outcome::Done(json!({ "done": true })),
                        Err(e) => Outcome::Failed(super::tools::tell(&e)),
                    };
                    session.agents.note(&outcome);
                    let _ = answer.send(outcome);
                };
                let _ = queue.send(Message::Agent(access, Box::new(work)));
            })
            .map_err(|_| Error::Internal)?;
        Ok(())
    }
}

impl super::Agents {
    /// Remembers what came of a change the user has agreed to, for an agent that does not wait for it any more.
    fn note(&mut self, outcome: &Outcome) {
        self.last_change = Some(match outcome {
            Outcome::Done(_) => "The user has agreed, and it is done.".into(),
            Outcome::Failed(why) | Outcome::Refused(why) => format!("The user has agreed, but it has failed: {why}"),
        });
    }
}

fn no_data() -> Error {
    Error::Agent("the memory there is no longer only for values, so nothing was written. Try again".into())
}

fn with_lua() -> Error {
    Error::Agent(
        "this is tied to Lua of the user, which only they can turn on and off. Ask them to do it in Stopar".into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Fields, Undone, core::Kind};
    use std::{cell::UnsafeCell, sync::mpsc::channel};

    const INT: ValueKind = ValueKind::Number(Kind::Bytes4);

    /// The user with a number of this process in the table. The thread that keeps values never gets to the processor, so
    /// only what the commands write themselves is in the game.
    struct User {
        session: Session,
        value: &'static UnsafeCell<u32>,
        key: Key,
    }

    impl User {
        fn new(value: u32) -> Self {
            let value: &'static UnsafeCell<u32> = Box::leak(Box::new(UnsafeCell::new(value)));
            let mut session = Session::new(Config { allowed_scripts: None, ..Config::default() });
            session.execute(Origin::User, Command::Attach { pid: std::process::id() as i32 }).unwrap();
            session.target.as_mut().unwrap().freezer.without_thread();
            let address = format!("{:X}", value.get() as u64);
            let fields = Fields { description: "Ammo".into(), address, offsets: vec![], kind: INT };
            let add = Command::AddEntry { parent: None, fields };
            let Ok(Reply::Added(keys)) = session.execute(Origin::User, add) else { panic!("not added") };
            Self { session, value, key: keys[0] }
        }

        fn get(&self) -> u32 {
            // SAFETY: it is never freed, and only this thread writes to it, here and below.
            unsafe { self.value.get().read_volatile() }
        }

        /// The game changes it.
        fn set(&self, value: u32) {
            // SAFETY: as above.
            unsafe { self.value.get().write_volatile(value) };
        }

        fn write(&mut self, value: u32) {
            let addr = self.value.get() as u64;
            let write = Command::WriteValue { addr, kind: INT, text: value.to_string() };
            self.session.execute(Origin::User, write).unwrap();
        }

        /// An agent freezes or releases it, and the user agrees.
        fn freeze(&mut self, value: Option<u32>) {
            let (on, value) = (value.is_some(), value.map(|v| v.to_string()));
            let (sender, answer) = channel();
            self.session.ask_user(1, Wish::Freeze(Freeze { entry: self.key.number(), on, value }), sender);
            let id = self.session.agents.question.as_ref().expect("a question").id;
            self.session.answer_agent(id, true, "", false).unwrap();
            assert!(matches!(answer.recv().unwrap(), Outcome::Done(_)));
        }

        fn undo(&mut self) -> Undone {
            match self.session.execute(Origin::User, Command::UndoLast) {
                Ok(Reply::Undone(undone)) => undone,
                other => panic!("{other:?}"),
            }
        }

        fn paused(&self) -> Option<freeze::Paused> {
            self.session.target.as_ref().unwrap().freezer.states()[0].1
        }
    }

    #[test]
    fn a_frozen_value_is_in_the_game_at_once_and_so_is_each_undo() {
        let mut user = User::new(30);
        let undone = Undone::Freeze { key: user.key };
        user.freeze(Some(40));
        assert_eq!(user.get(), 40);
        user.freeze(Some(41));
        assert_eq!(user.get(), 41);
        assert_eq!((user.undo(), user.get()), (undone, 40));
        assert_eq!((user.undo(), user.get()), (undone, 30));
        // The same with a release, and without looking in between.
        user.freeze(Some(40));
        user.freeze(None);
        assert_eq!((user.undo(), user.undo(), user.get()), (undone, undone, 30));
    }

    #[test]
    fn what_the_user_writes_right_after_it_goes_back_to_the_frozen_value() {
        let mut user = User::new(30);
        user.freeze(Some(40));
        user.write(60);
        assert!(matches!(user.undo(), Undone::Write { .. }));
        assert_eq!(user.get(), 40);
        // The game takes one away in the same moment.
        user.set(39);
        user.write(60);
        user.set(59);
        assert!(matches!(user.undo(), Undone::Write { .. }));
        assert_eq!(user.get(), 40);
        user.set(39);
        assert_eq!((user.undo(), user.get()), (Undone::Freeze { key: user.key }, 30));
    }

    #[test]
    fn nothing_is_written_at_once_where_it_may_not_be_kept() {
        // SAFETY: a new mapping, which nothing runs and which stays for the rest of the test.
        let page = unsafe {
            let (data, kind) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS);
            libc::mmap(std::ptr::null_mut(), 4096, data, kind, -1, 0)
        };
        assert_ne!(page, libc::MAP_FAILED);
        let protect = |how| {
            // SAFETY: the mapping from above.
            assert_eq!(unsafe { libc::mprotect(page, 4096, how) }, 0);
        };
        let mut user = User::new(0);
        // SAFETY: as above, and aligned.
        user.value = unsafe { &*page.cast::<UnsafeCell<u32>>() };
        let fields =
            Fields { description: "x".into(), address: format!("{:X}", page as u64), offsets: vec![], kind: INT };
        user.session.execute(Origin::User, Command::EditEntry { key: user.key, fields }).unwrap();
        user.set(30);
        user.freeze(Some(40));
        user.freeze(Some(41));
        protect(libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC);
        // The user has agreed to it in memory for data. That is over, and they learn that nothing was written.
        assert_eq!(user.undo(), Undone::NotWritten { key: user.key, frozen: true });
        assert_eq!((user.get(), user.paused()), (41, Some(freeze::Paused::Code)));
        assert_eq!(user.undo(), Undone::NotWritten { key: user.key, frozen: false });
        assert_eq!(user.get(), 41);
        // A value of the user lies in the way of an agent that was not asked, and of Lua of an agent.
        protect(libc::PROT_READ | libc::PROT_WRITE);
        let user_writes = page as u64..page as u64 + 4;
        let target = user.session.target.as_mut().unwrap();
        target.freezer.set_of_user(vec![user_writes]);
        let path = vec![(format!("{:X}", page as u64), Vec::new())];
        target.freezer.freeze(user.key, path.clone(), INT, vec![9, 0, 0, 0], Holder::AgentAlone);
        assert_eq!((user.get(), user.paused()), (41, Some(freeze::Paused::OfTheUser)));
        let target = user.session.target.as_mut().unwrap();
        target.freezer.freeze(Key::from_number(900), path.clone(), INT, vec![41, 0, 0, 0], Holder::User);
        let lua = Holder::Lua { in_scripts: false, of_agent: true };
        target.freezer.freeze(Key::from_number(901), path, INT, vec![9, 0, 0, 0], lua);
        let states = target.freezer.states();
        assert_eq!((user.get(), states[2].1), (41, Some(freeze::Paused::OfTheUser)));
    }
}
