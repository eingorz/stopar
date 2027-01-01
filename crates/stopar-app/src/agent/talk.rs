//! What the player and an agent tell each other while the player stays in the game. The window shows it in a strip above
//! the game, and only what the player has typed there gets here as their message.
//!
//! An agent can hear only through the answers to its calls. A message therefore waits until there is one: at once when
//! the agent waits for the player, otherwise with whatever it calls next. It is given to one agent only once.

use super::guided::{End, Summary};
use crate::Error;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

/// Longest text of an agent in the strip, in characters. It has to be read in the middle of a game.
pub(super) const MOST_SAID: usize = 240;
/// Longest message of the player, in characters.
pub const MOST_WRITTEN: usize = 500;
/// Messages that wait for the agent.
const MOST_WAITING: usize = 20;
/// An agent without a call for so long may have ended its turn. It can also be thinking, which cannot be told apart.
const QUIET: Duration = Duration::from_secs(45);

/// Whether the agent will hear the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Hears {
    /// No agent is connected.
    #[default]
    Nobody,
    /// It waits for the player, so it gets a message at once.
    AtOnce,
    /// It does something else and gets it after that.
    Later,
    /// It has not called anything for a while. It may wait for the user where it runs.
    Quiet,
}

/// Something an agent has told the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    /// Grows with each one.
    pub number: u64,
    pub text: String,
    /// The agent waits for the answer.
    pub asks: bool,
}

/// The last message of the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub number: u64,
    pub text: String,
    /// An agent has got it.
    pub read: bool,
}

/// Messages that the agent has never read, because it has left. Nobody else gets them, so the player can send them again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    /// Grows with each one.
    pub number: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Talk {
    /// The name of the agent the player talks to.
    pub with: Option<String>,
    pub hears: Hears,
    pub said: Option<Said>,
    pub written: Option<Written>,
    pub unread: Option<Unread>,
    /// The key that opens the line for writing, as agents are told.
    pub key: Option<String>,
}

/// Calls of one agent.
#[derive(Default)]
struct Calls {
    open: u32,
    /// Those of them that end as soon as the player says something.
    hear: u32,
    last: Option<Instant>,
}

/// A search with the player that goes on although its call has ended, because there was a message first.
pub(super) struct Left {
    pub client: u32,
    pub keys: Value,
    pub answer: Receiver<Result<Summary, Error>>,
}

struct Message {
    text: String,
    /// The agent the player has written it to.
    to: Option<u32>,
    sent: Instant,
    begun: Instant,
}

#[derive(Default)]
pub(crate) struct Channel {
    /// The key that opens the line for writing. `None` while there is no strip.
    pub key: Option<String>,
    /// The agent that has spoken to the player last, or else the first one.
    with: Option<u32>,
    waiting: VecDeque<Message>,
    /// When the first of the messages was sent that an agent has got last, and when the player has begun to write it. A
    /// number in them was true then.
    pub(super) heard: Option<(Instant, Instant)>,
    said: Option<Said>,
    written: Option<Written>,
    unread: Option<Unread>,
    number: u64,
    calls: HashMap<u32, Calls>,
    pub(super) left: Option<Left>,
}

impl Channel {
    pub fn joined(&mut self, client: u32) {
        self.with.get_or_insert(client);
        self.calls.entry(client).or_default().last = Some(Instant::now());
    }

    /// `next` is another agent that is still there.
    pub fn gone(&mut self, client: u32, next: Option<u32>) {
        self.calls.remove(&client);
        self.left.take_if(|left| left.client == client);
        let (lost, rest): (Vec<Message>, _) =
            std::mem::take(&mut self.waiting).into_iter().partition(|m| m.to == Some(client));
        self.waiting = rest.into();
        if !lost.is_empty() {
            self.number += 1;
            let text = lost.into_iter().map(|m| m.text).collect::<Vec<_>>().join(" ");
            self.unread = Some(Unread { number: self.number, text });
            if self.waiting.is_empty() {
                // It does not wait for anybody.
                self.written = None;
            }
        }
        if self.with == Some(client) {
            self.with = next;
            if let Some(said) = &mut self.said {
                said.asks = false;
            }
        }
    }

    /// The access has ended, so nothing of it is about what comes next. The strip goes away with it, and tells its key
    /// again when it comes back.
    pub fn clear(&mut self) {
        *self = Self { number: self.number, ..Self::default() };
    }

    /// What was said about another game does not belong to this one. The agents stay.
    pub fn game_changed(&mut self) {
        self.waiting.clear();
        self.heard = None;
        (self.said, self.written, self.unread) = (None, None, None);
    }

    pub fn begin(&mut self, client: u32, hears: bool) {
        let calls = self.calls.entry(client).or_default();
        calls.open += 1;
        calls.hear += u32::from(hears);
        calls.last = Some(Instant::now());
        if hears {
            self.with = Some(client);
        }
    }

    pub fn end(&mut self, client: u32, hears: bool) {
        // It may have left meanwhile.
        let Some(calls) = self.calls.get_mut(&client) else { return };
        calls.open = calls.open.saturating_sub(1);
        calls.hear = calls.hear.saturating_sub(u32::from(hears));
        calls.last = Some(Instant::now());
    }

    pub fn say(&mut self, client: u32, text: String, asks: bool) {
        self.number += 1;
        self.with = Some(client);
        self.said = Some(Said { number: self.number, text, asks });
    }

    /// The agent does not wait for an answer any more.
    pub fn asks_no_more(&mut self, client: u32) {
        if self.with == Some(client)
            && let Some(said) = &mut self.said
        {
            said.asks = false;
        }
    }

    /// `begun` is when the player has opened the line for it, if that is known.
    pub fn write(&mut self, text: &str, begun: Option<Instant>) -> Result<(), Error> {
        let text = super::plain(text.trim(), MOST_WRITTEN);
        if text.is_empty() {
            return Ok(());
        }
        if self.with.is_none() {
            return Err(Error::Agent("no agent is connected".into()));
        }
        if self.waiting.len() >= MOST_WAITING {
            return Err(Error::Agent("the agent has not read the earlier messages yet".into()));
        }
        self.number += 1;
        let sent = Instant::now();
        let begun = begun.unwrap_or(sent).min(sent);
        self.waiting.push_back(Message { text: text.clone(), to: self.with, sent, begun });
        self.written = Some(Written { number: self.number, text, read: false });
        Ok(())
    }

    pub fn has_message(&self, client: u32) -> bool {
        self.with == Some(client) && !self.waiting.is_empty()
    }

    /// Messages for this agent, which has them from now on.
    pub fn take(&mut self, client: u32) -> Vec<String> {
        if !self.has_message(client) {
            return Vec::new();
        }
        if let Some(written) = &mut self.written {
            written.read = true;
        }
        self.heard = self.waiting.front().map(|m| (m.sent, m.begun));
        self.waiting.drain(..).map(|m| m.text).collect()
    }

    pub fn show(&self, name: impl Fn(u32) -> String) -> Talk {
        let hears = match self.with.map(|client| self.calls.get(&client)) {
            None => Hears::Nobody,
            Some(Some(calls)) if calls.hear > 0 => Hears::AtOnce,
            Some(Some(calls)) if calls.open > 0 || calls.last.is_some_and(|at| at.elapsed() < QUIET) => Hears::Later,
            Some(_) => Hears::Quiet,
        };
        let (said, written, unread) = (self.said.clone(), self.written.clone(), self.unread.clone());
        Talk { with: self.with.map(name), hears, said, written, unread, key: self.key.clone() }
    }

    /// How a search has ended whose call was over before.
    pub(super) fn ended(&mut self, client: u32) -> Option<(Result<Summary, Error>, Value)> {
        let left = self.left.as_ref().filter(|left| left.client == client)?;
        let end = match left.answer.try_recv() {
            Ok(end) => end,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(_) => Ok(Summary { end: End::Agent, rounds: Vec::new(), unused: None, again: None, first: None }),
        };
        self.left.take().map(|left| (end, left.keys))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_goes_to_the_agent_that_talks_and_only_once() {
        let mut talk = Channel::default();
        assert!(talk.write("lost", None).is_err(), "nobody would ever get it");
        talk.joined(1);
        talk.joined(2);
        talk.write("  find my \u{202e}ammo\n", None).unwrap();
        talk.write(" ", None).unwrap();
        assert!(talk.take(2).is_empty());
        assert_eq!(talk.show(|n| n.to_string()).written.unwrap().text, "find my ammo");
        // The second one has asked something since.
        talk.say(2, "Which gun?".into(), true);
        talk.write("the shotgun", None).unwrap();
        assert_eq!(talk.take(2), ["find my ammo", "the shotgun"]);
        assert!(talk.take(2).is_empty() && talk.take(1).is_empty());
        assert!(talk.show(|n| n.to_string()).written.unwrap().read);
        // When it goes, the other one takes over, and its question is no longer open. What it has not read comes back to
        // the player and is for nobody else, neither for the one that is there nor for one that comes later.
        talk.write("hello?", None).unwrap();
        talk.write("the red one", None).unwrap();
        talk.gone(2, Some(1));
        let now = talk.show(|n| n.to_string());
        assert!(!now.said.unwrap().asks && now.written.is_none());
        assert_eq!(now.unread.unwrap().text, "hello? the red one");
        talk.joined(3);
        assert!(talk.take(1).is_empty() && talk.take(3).is_empty());
        for n in 0..MOST_WAITING {
            talk.write(&n.to_string(), None).unwrap();
        }
        assert!(talk.write("one too many", None).is_err());
    }

    #[test]
    fn the_player_learns_whether_the_agent_hears() {
        let mut talk = Channel::default();
        let hears = |talk: &Channel| talk.show(|_| String::new()).hears;
        assert_eq!(hears(&talk), Hears::Nobody);
        talk.joined(1);
        assert_eq!(hears(&talk), Hears::Later);
        talk.begin(1, true);
        assert_eq!(hears(&talk), Hears::AtOnce);
        talk.begin(1, false);
        talk.end(1, true);
        talk.calls.get_mut(&1).unwrap().last = Instant::now().checked_sub(QUIET);
        assert_eq!(hears(&talk), Hears::Later, "a call is open");
        talk.end(1, false);
        talk.calls.get_mut(&1).unwrap().last = Instant::now().checked_sub(QUIET);
        assert_eq!(hears(&talk), Hears::Quiet);
        talk.gone(1, None);
        talk.end(1, false);
        assert_eq!(hears(&talk), Hears::Nobody);
    }
}
