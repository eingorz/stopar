//! A search for a value that the player leads with two keys, without leaving the game. The agent only says what to look
//! for; the rounds are done here, right after each key.
//!
//! **What each round compares.** The player does something, presses a key and waits for the sound. The scan begins after
//! the key was pressed, so all it reads is from after what the player has done. Two things could spoil that, and both are
//! recognized by the next key: it comes while the scan still runs, or less than [`HUMAN`] after its end, so what the
//! player did for it may have happened while the scan was reading. Such a round is thrown away, and both keys are joined
//! into one comparison with the values from before it, for example "decreased" twice is still "decreased". So no key is
//! lost, and no value is compared that was read in the middle of a change.

use crate::{
    Command, Error, JobState, Origin, Rule, Selection, Session,
    core::{Compare, FloatMatch, ValueType},
};
use std::{
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

/// Longest time from what the player does to the key that tells about it.
const HUMAN: Duration = Duration::from_millis(1000);
/// Rounds in a row that hardly narrow the results down, after which going on makes no sense.
const STALLED: usize = 4;
/// Rounds that are kept for the answer and for the window.
const MAX_ROUNDS: usize = 100;

/// The two keys of the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerKey {
    /// The value has changed, in the way the agent has asked for.
    Changed,
    /// Nothing has happened to it.
    Same,
}

/// Where the keys of the player work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeysWork {
    InGame,
    /// Only buttons in the window of Stopar, for example because the game has a Wayland window of its own.
    #[default]
    OnlyButtons,
}

/// As the user has chosen them, for texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerKeys {
    pub changed: String,
    pub same: String,
    pub work: KeysWork,
}

impl Default for PlayerKeys {
    fn default() -> Self {
        Self { changed: "Home".into(), same: "End".into(), work: KeysWork::default() }
    }
}

/// What the agent wants.
#[derive(Debug, Clone)]
pub(super) struct Plan {
    pub instruction: String,
    /// What the key for a change means.
    pub change: Relation,
    pub value_type: ValueType,
    /// The number the game shows now, if there is one.
    pub value: Option<String>,
    pub until: u64,
    pub time: Duration,
}

/// How a value is now, compared with an earlier one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Relation {
    Same,
    Changed,
    Decreased,
    Increased,
    /// After two changes in unknown directions it can be anything.
    Any,
}

impl Relation {
    /// How it is after both, one after the other.
    fn then(self, next: Self) -> Self {
        match (self, next) {
            (Self::Same, other) | (other, Self::Same) => other,
            (Self::Decreased, Self::Decreased) => Self::Decreased,
            (Self::Increased, Self::Increased) => Self::Increased,
            _ => Self::Any,
        }
    }

    fn compare(self) -> Compare {
        match self {
            Self::Same => Compare::Unchanged,
            Self::Changed => Compare::Changed,
            Self::Decreased => Compare::Decreased,
            Self::Increased => Compare::Increased,
            Self::Any => Compare::Now,
        }
    }
}

/// Why a search has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    Found,
    Nothing,
    Stalled,
    Time,
    User,
    /// The agent has gone, or does not wait any more.
    Agent,
    Game,
}

impl End {
    pub fn text(self) -> &'static str {
        match self {
            End::Found => "few enough results are left",
            End::Nothing => "nothing is left",
            End::Stalled => "the last rounds hardly narrowed the results down",
            End::Time => "the time is over",
            End::User => "the user has ended it",
            End::Agent => "the agent does not wait for it any more",
            End::Game => "the game has ended or another one was opened",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuidedRound {
    /// The keys it is about. More of them were pressed too fast to be told apart.
    pub keys: Vec<PlayerKey>,
    /// What was compared, for example `Decreased`.
    pub what: String,
    pub results: u64,
}

/// The search as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuidedInfo {
    /// The name of the agent.
    pub from: String,
    /// What the player is to do, in the words of the agent.
    pub instruction: String,
    pub keys: PlayerKeys,
    /// For the button and the key for a change: "It changed", "It went down" or "It went up".
    pub change: &'static str,
    /// Memory is being read. The player should wait until that is over.
    pub reading: bool,
    /// `None` before the first values are read.
    pub results: Option<u64>,
    pub rounds: Vec<GuidedRound>,
    /// Rounds that have ended, for a sound after each.
    pub done: u64,
    /// Seconds.
    pub left: u64,
}

/// What came of it, for the agent.
#[derive(Debug, Clone)]
pub(super) struct Summary {
    pub end: End,
    pub rounds: Vec<GuidedRound>,
    /// How long the first scan took, and what it takes on the disk.
    pub first: Option<(Duration, u64, u64)>,
}

struct Round {
    keys: Vec<PlayerKey>,
    relation: Relation,
}

pub(crate) struct Guided {
    pub client: u32,
    from: String,
    plan: Plan,
    keys: PlayerKeys,
    until: Instant,
    /// The scan that runs now. For the first one, there are no keys.
    running: Option<Round>,
    /// The last round that has ended, and when. The next key may show that it was spoiled.
    last: Option<(Round, Instant)>,
    /// The first values are there.
    begun: bool,
    /// When they were read, for as long as a key can still show that they were read at a wrong time. Only after that the
    /// player hears the sound, so whoever waits for it is never too early.
    first_ended: Option<Instant>,
    first: Option<(Duration, u64, u64)>,
    rounds: Vec<GuidedRound>,
    done: u64,
    results: Option<u64>,
    stalled: usize,
    answer: Sender<Result<Summary, Error>>,
}

impl Guided {
    pub fn show(&self) -> GuidedInfo {
        GuidedInfo {
            from: self.from.clone(),
            instruction: self.plan.instruction.clone(),
            keys: self.keys.clone(),
            change: match self.plan.change {
                Relation::Decreased => "It went down",
                Relation::Increased => "It went up",
                _ => "It changed",
            },
            reading: self.running.is_some() || self.first_ended.is_some(),
            results: self.results.filter(|_| self.first_ended.is_none()),
            rounds: self.rounds.clone(),
            done: self.done,
            left: self.until.saturating_duration_since(Instant::now()).as_secs(),
        }
    }
}

impl super::Agents {
    /// Whether the keys work can turn out only once they are taken from the X server.
    pub fn set_keys(&mut self, keys: PlayerKeys) {
        if let Some(guided) = &mut self.guided {
            guided.keys = keys.clone();
        }
        self.keys = keys;
    }

    pub fn end_guided(&mut self, end: End) {
        if let Some(guided) = self.guided.take() {
            self.guided_ended += 1;
            let _ = guided.answer.send(Ok(Summary { end, rounds: guided.rounds, first: guided.first }));
        }
    }
}

impl Session {
    pub(super) fn begin_guided(
        &mut self,
        client: u32,
        plan: Plan,
        answer: Sender<Result<Summary, Error>>,
    ) -> Result<(), Error> {
        if self.agents.guided.is_some() {
            return Err(Error::Agent("a search with the player is running already".into()));
        }
        self.scan.idle()?;
        let (from, keys) = (self.agents.name(client), self.agents.keys.clone());
        let until = Instant::now() + plan.time;
        let mut guided = Guided {
            client,
            from,
            plan,
            keys,
            until,
            running: None,
            last: None,
            begun: false,
            first_ended: None,
            first: None,
            rounds: Vec::new(),
            done: 0,
            results: None,
            stalled: 0,
            answer,
        };
        self.first_guided_scan(&mut guided)?;
        self.agents.guided = Some(guided);
        Ok(())
    }

    fn first_guided_scan(&mut self, guided: &mut Guided) -> Result<(), Error> {
        let compare = guided.plan.value.clone().map_or(Compare::Unknown, Compare::Exact);
        let command = Command::FirstScan {
            value_type: guided.plan.value_type,
            compare,
            float_match: FloatMatch::Rounded,
            step: None,
            selection: Selection { writable: Rule::Only, ..Selection::default() },
        };
        self.execute(Origin::Agent, command)?;
        guided.running = Some(Round { keys: Vec::new(), relation: Relation::Same });
        Ok(())
    }

    /// There is nothing to compare with yet, so the first values are read again, now from after the key. The number that
    /// the agent knows is no longer the one in the game.
    fn read_first_again(&mut self, guided: &mut Guided) -> Result<(), Error> {
        guided.plan.value = None;
        (guided.begun, guided.first_ended, guided.results) = (false, None, None);
        self.first_guided_scan(guided)
    }

    /// The player has pressed a key.
    pub(crate) fn player_pressed(&mut self, key: PlayerKey) {
        self.guide();
        let Some(mut guided) = self.agents.guided.take() else { return };
        let relation = if key == PlayerKey::Same { Relation::Same } else { guided.plan.change };
        let result = self.next_round(&mut guided, key, relation);
        self.keep_guided(guided, result);
    }

    fn next_round(&mut self, guided: &mut Guided, key: PlayerKey, relation: Relation) -> Result<(), Error> {
        let mut round = Round { keys: vec![key], relation };
        if let Some(running) = guided.running.take() {
            // The player did something while it was reading, so what it has read is of no use.
            self.scan.cancel();
            if !guided.begun {
                return self.read_first_again(guided);
            }
            round = joined(running, round);
        } else if guided.first_ended.is_some() {
            // What the player did for this key may have happened while the first values were read.
            return self.read_first_again(guided);
        } else if let Some((last, _)) = guided.last.take_if(|(_, ended)| ended.elapsed() < HUMAN) {
            self.scan.take_back()?;
            guided.rounds.pop();
            guided.stalled = guided.stalled.saturating_sub(1);
            round = joined(last, round);
        }
        guided.last = None;
        let command = Command::NextScan { compare: round.relation.compare(), float_match: FloatMatch::Rounded };
        self.execute(Origin::Agent, command)?;
        guided.running = Some(round);
        Ok(())
    }

    /// Goes on with the search: takes over a finished round, and ends the search when it is time.
    pub(crate) fn guide(&mut self) {
        let Some(mut guided) = self.agents.guided.take() else { return };
        let result = self.guide_on(&mut guided);
        self.keep_guided(guided, result);
    }

    fn keep_guided(&mut self, guided: Guided, result: Result<(), Error>) {
        match result {
            Ok(()) => self.agents.guided = Some(guided),
            Err(e) => {
                self.agents.guided_ended += 1;
                let _ = guided.answer.send(Err(e));
            }
        }
        let Some(guided) = &self.agents.guided else { return };
        let gone = self.target.as_ref().is_none_or(|t| !t.memory.is_alive());
        // The last round may still be taken back, so its end waits a moment for a key that would do so.
        let settled = guided.running.is_none()
            && guided.first_ended.is_none()
            && guided.last.as_ref().is_none_or(|(_, at)| at.elapsed() >= HUMAN);
        let after_a_round = settled && !guided.rounds.is_empty();
        let end = match guided.results {
            _ if gone => End::Game,
            Some(0) if settled => End::Nothing,
            Some(n) if after_a_round && n <= guided.plan.until => End::Found,
            _ if after_a_round && guided.stalled >= STALLED => End::Stalled,
            _ if Instant::now() >= guided.until => End::Time,
            _ => return,
        };
        self.end_guided(end);
    }

    /// Ends the search with the player. What was found stays in the scan.
    pub(crate) fn end_guided(&mut self, end: End) {
        if self.agents.guided.as_ref().is_some_and(|g| g.running.is_some()) {
            self.scan.cancel();
        }
        self.agents.end_guided(end);
    }

    fn guide_on(&mut self, guided: &mut Guided) -> Result<(), Error> {
        if guided.first_ended.take_if(|ended| ended.elapsed() >= HUMAN).is_some() {
            guided.done += 1;
        }
        if guided.running.is_none() {
            return Ok(());
        }
        self.scan.settle();
        let summary = match self.scan.state() {
            JobState::Running { .. } => return Ok(()),
            JobState::Finished(summary) => summary,
            JobState::Failed(e) => return Err(Error::Agent(e.to_string())),
            JobState::Idle => return Err(Error::Agent("the user has stopped the scan".into())),
        };
        let Some(round) = guided.running.take() else { return Ok(()) };
        let before = guided.results.replace(summary.results);
        if !guided.begun {
            guided.begun = true;
            guided.first_ended = Some(Instant::now());
            guided.first = Some((summary.elapsed, summary.stats.bytes_read, self.scan.info().disk_used));
            return Ok(());
        }
        guided.done += 1;
        // Less than a twentieth of the results is gone.
        let hardly = before.is_some_and(|before| summary.results.saturating_mul(20) > before.saturating_mul(19));
        guided.stalled = if hardly { guided.stalled + 1 } else { 0 };
        if guided.rounds.len() < MAX_ROUNDS {
            let what = round.relation.compare().to_string();
            guided.rounds.push(GuidedRound { keys: round.keys.clone(), what, results: summary.results });
        }
        guided.last = Some((round, Instant::now()));
        Ok(())
    }
}

fn joined(first: Round, second: Round) -> Round {
    let keys = [first.keys, second.keys].concat();
    Round { keys, relation: first.relation.then(second.relation) }
}

#[cfg(test)]
mod tests {
    use super::{
        Relation::{self, *},
        *,
    };
    use crate::Config;
    use std::sync::mpsc::channel;

    #[test]
    fn a_search_ends_when_its_time_is_over() {
        let config = Config { allowed_scripts: None, ..Config::default() };
        let mut session = Session::new(config);
        session.execute(Origin::User, Command::Attach { pid: std::process::id() as i32 }).unwrap();
        let (sender, answer) = channel();
        let plan = Plan {
            instruction: "x".into(),
            change: Changed,
            value_type: ValueType::Number(crate::core::Kind::Bytes4),
            value: None,
            until: 1,
            time: Duration::from_millis(300),
        };
        session.begin_guided(1, plan.clone(), sender.clone()).unwrap();
        assert!(session.begin_guided(1, plan, sender).is_err(), "one at a time");
        let begin = Instant::now();
        while session.agents.guided.is_some() {
            assert!(begin.elapsed() < Duration::from_secs(20));
            session.guide();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(begin.elapsed() >= Duration::from_millis(290));
        assert_eq!(answer.recv().unwrap().unwrap().end, End::Time);
        // A scan that still ran has ended with it.
        assert!(session.scan.idle().is_ok());
    }

    /// All ways of two changes of a small number: what is true after both steps has to be allowed by the joined one.
    #[test]
    fn joined_keys_never_exclude_the_value() {
        let holds = |relation: Relation, before: i32, now: i32| match relation {
            Same => before == now,
            Changed => before != now,
            Decreased => now < before,
            Increased => now > before,
            Any => true,
        };
        let all = [Same, Changed, Decreased, Increased, Any];
        for (first, second) in all.iter().flat_map(|a| all.map(|b| (*a, b))) {
            let both = first.then(second);
            for (a, b, c) in (0..27).map(|n| (n / 9, n / 3 % 3, n % 3)) {
                if holds(first, a, b) && holds(second, b, c) {
                    assert!(holds(both, a, c), "{first:?} then {second:?} for {a} {b} {c}");
                }
            }
        }
        assert_eq!((Decreased.then(Same), Same.then(Same)), (Decreased, Same));
    }
}
