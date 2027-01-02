//! What the strip says. Words of the agent are always in quotes next to its name, in one paragraph. While a question of
//! Stopar is open, there is nothing else in the strip, so an agent cannot add anything to it or imitate it.

use super::{
    draw::{Block, LARGE, NORMAL, SMALL, Span, View, key, text},
    typing::Line,
};
use crate::{
    agents::{facts, heading, in_quotes, note, shortened},
    theme::*,
};
use std::time::{Duration, Instant};
use stopar_app::{AgentInfo, AgentQuestion, GuidedInfo, Hears, KeysWork};

/// How long a question has to be in sight before it can be allowed, as in the window.
pub const READ_FIRST: Duration = crate::lua::READ_FIRST;
/// Longest question that is asked above the game. Longer ones have to be read in the window.
const MOST_LINES: usize = 12;
const NOTE: Duration = Duration::from_secs(10);
/// How long an error of a script is shown.
const FAILED: Duration = Duration::from_secs(15);

/// What the keyboard is used for.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Mode {
    #[default]
    Game,
    Writing(Line),
    /// The question as the player sees it. Another one never takes its place.
    Asking {
        question: Box<AgentQuestion>,
        /// Since when all of it is on the screen.
        since: Option<Instant>,
    },
}

/// What is new and goes away by itself.
#[derive(Debug, Default)]
pub struct News {
    said: Option<Instant>,
    written: Option<Instant>,
    /// An error in Lua of an agent.
    failed: Option<Instant>,
    /// What an agent has never read, until it is in the line again.
    pub unread: Option<String>,
    /// Goes away some time after the player could see it.
    note: Option<(String, u32, Option<Instant>)>,
}

impl News {
    pub fn note(&mut self, text: impl Into<String>, color: u32) {
        self.note = Some((text.into(), color, None));
    }

    /// The strip is on the screen now.
    pub fn seen(&mut self, now: Instant) {
        if let Some((_, _, until @ None)) = &mut self.note {
            *until = Some(now + NOTE);
        }
    }

    /// Nobody has called Stopar yet, for example because the agent waits for a permission.
    pub fn nobody_yet(&mut self) {
        self.note(
            "No agent has called Stopar yet. If yours runs, look there: it may wait for your permission.",
            CHANGED,
        );
    }

    /// Compares what the session says now with what it has said before.
    pub fn learn(&mut self, before: &AgentInfo, info: &AgentInfo, now: Instant) {
        let (old, talk) = (&before.talk, &info.talk);
        let number = |said: &Option<stopar_app::Said>| said.as_ref().map(|s| s.number);
        if let Some(said) = talk.said.as_ref().filter(|s| Some(s.number) != number(&old.said)) {
            // Time to notice it and to read it in the middle of a game.
            self.said =
                Some(now + Duration::from_secs(8) + Duration::from_millis(60) * said.text.chars().count() as u32);
        }
        let failure = |info: &AgentInfo| info.lua_failure.as_ref().map(|f| f.number);
        // The same error again changes only its number of times, so a timer that always fails does not stay here.
        if info.lua_failure.is_some() && failure(info) != failure(before) {
            self.failed = Some(now + FAILED);
        }
        if talk.written != old.written {
            self.written = Some(now + Duration::from_secs(6));
        }
        if let Some(unread) = talk.unread.as_ref().filter(|u| Some(u.number) != old.unread.as_ref().map(|u| u.number)) {
            self.unread = Some(unread.text.clone());
        }
        if info.guided_ended > before.guided_ended
            && let Some((why, left)) = info.guided_end
        {
            let left = left.map(|n| format!(": {}", addresses(n))).unwrap_or_default();
            self.note(format!("The search is over because {why}{left}."), TEXT);
        }
        if info.changes != before.changes
            && let Some(last) = info.changes.last()
        {
            self.note(format!("Done: {last}"), OK);
        }
        match (old.hears, talk.hears) {
            (before, Hears::Nobody) if before != Hears::Nobody && self.unread.is_none() => {
                self.note("The agent has left. Go back to where it runs.", CHANGED);
            }
            (Hears::Nobody, now_hears) if now_hears != Hears::Nobody => self.note("", TEXT_2),
            (before, Hears::Quiet) if before != Hears::Quiet => self.note("", CHANGED),
            _ => {}
        }
    }
}

fn addresses(n: u64) -> String {
    if n == 1 { "1 address".into() } else { format!("{} addresses", crate::widgets::thousands(n)) }
}

/// Whether the question can be answered above the game. The session decides what may be, and it has to be short as well.
pub fn is_short(question: &AgentQuestion) -> bool {
    question.change.fits_above() && facts(question).iter().map(|(_, lines, _)| lines.len()).sum::<usize>() <= MOST_LINES
}

fn normal(left: Vec<Span>) -> Block {
    Block::Text { left, right: None, size: NORMAL }
}

fn small(left: Vec<Span>) -> Block {
    Block::Text { left, right: None, size: SMALL }
}

fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// `None` when there is nothing the player has to see now. `write` is the key that opens the line.
pub fn view(info: &AgentInfo, mode: &Mode, news: &News, write: Option<&str>, now: Instant) -> Option<View> {
    if let Mode::Asking { question, since } = mode {
        return Some(asking(question, since.is_some_and(|since| now >= since + READ_FIRST)));
    }
    let fresh = |until: &Option<Instant>| until.is_some_and(|until| now < until);
    let talk = &info.talk;
    let writing = match mode {
        Mode::Writing(line) => Some(line),
        _ => None,
    };
    let open = writing.is_some();
    let said = talk.said.as_ref().filter(|said| open || said.asks || fresh(&news.said));
    let written = talk.written.as_ref().filter(|w| !open && (fresh(&news.written) || !w.read));
    let failure = info.lua_failure.as_ref().filter(|_| fresh(&news.failed));
    let note = news.note.as_ref().filter(|(.., until)| until.is_none_or(|until| now < until));
    let guided = info.guided.as_deref();
    let question = info.question.as_ref();
    let nothing = said.is_none() && written.is_none() && failure.is_none() && note.is_none();
    if !open && nothing && guided.is_none() && question.is_none() {
        return None;
    }
    let mut blocks = vec![head(info, guided)];
    if let Some(guided) = guided {
        search(guided, &mut blocks);
    }
    if let Some(said) = said {
        let color = if said.asks { TEXT } else { TEXT_2 };
        blocks.push(normal(vec![text("Agent: ", CHANGED), text(format!("“{}”", in_quotes(&said.text)), color)]));
    }
    if let Some(written) = written {
        let state = if written.read { "read" } else { "waits for the agent" };
        let left = vec![text("You: ", ACCENT), text(written.text.as_str(), TEXT_2)];
        blocks.push(Block::Text { left, right: Some(text(state, TEXT_3)), size: NORMAL });
    }
    if let Some(failure) = failure {
        let knows = match talk.hears {
            _ if failure.told => "The agent knows.",
            Hears::Nobody => "No agent is there to put it right.",
            _ => "The agent hears of it with its next step.",
        };
        let times = if failure.times > 1 { format!(", {} times", failure.times) } else { String::new() };
        blocks.push(normal(vec![text(format!("The script of the agent has failed{times}. {knows}"), CHANGED)]));
        let words = in_quotes(&shortened(&failure.text, 100));
        blocks.push(small(vec![text(format!("From the script: “{words}”"), TEXT_3)]));
    }
    if let Some((text_, color, _)) = note.filter(|(text, ..)| !text.is_empty()) {
        blocks.push(normal(vec![text(text_.as_str(), *color)]));
    }
    let mut asks = false;
    if let Some(question) = question {
        blocks.push(Block::Rule);
        let what = text("Stopar has a question about a change. ", CHANGED).bold();
        blocks.push(normal(match write {
            Some(write) if is_short(question) && !open => vec![what, key(write), text(" shows it.", TEXT)],
            _ if is_short(question) && open => vec![what, text("Send or close this first.", TEXT)],
            _ => vec![what, text("It waits in the window of Stopar.", TEXT)],
        }));
        asks = true;
    }
    if let Some(line) = writing {
        blocks.push(Block::Input { text: line.text.clone(), cursor: line.cursor });
        let more = match talk.hears {
            Hears::AtOnce => "",
            Hears::Later => "   It is busy and reads this after that.",
            Hears::Quiet => "   It may not read this. Look where it runs.",
            Hears::Nobody => "   Nobody would read this. Go back to where the agent runs.",
        };
        blocks.push(small(vec![
            key("Enter"),
            text(" send   ", TEXT_2),
            key("Esc"),
            text(" close", TEXT_2),
            text(more, TEXT_3),
        ]));
    } else if let Some(write) = write.filter(|_| !asks && talk.hears != Hears::Nobody) {
        let quiet = talk.hears == Hears::Quiet;
        let more = if quiet { "   It may wait for your permission where it runs." } else { "" };
        blocks.push(small(vec![key(write), text(" write to the agent", TEXT_2), text(more, CHANGED)]));
    }
    Some(View {
        blocks,
        frame: if asks {
            CHANGED
        } else if open {
            ACCENT_LINE
        } else {
            LINE_STRONG
        },
    })
}

fn head(info: &AgentInfo, guided: Option<&GuidedInfo>) -> Block {
    let talk = &info.talk;
    let (state, color) = match talk.hears {
        Hears::AtOnce => ("listening", OK),
        Hears::Later => ("working", ACCENT),
        Hears::Quiet => ("not listening", CHANGED),
        Hears::Nobody => ("not connected", CHANGED),
    };
    let mut left = match &talk.with {
        Some(name) => vec![text(format!("Agent “{}” ", in_quotes(&shortened(name, 28))), TEXT).bold()],
        None => vec![text("Agent ", TEXT).bold()],
    };
    left.push(text(state, color));
    Block::Text { left, right: guided.map(|g| text(format!("{} left", clock(g.left)), TEXT_3)), size: SMALL }
}

fn search(guided: &GuidedInfo, blocks: &mut Vec<Block>) {
    blocks.push(normal(vec![text("Agent: ", CHANGED), text(format!("“{}”", in_quotes(&guided.instruction)), TEXT)]));
    let (state, color) = match (guided.reading, guided.results) {
        (false, Some(0)) => ("Nothing is left", CHANGED),
        (true, None) => ("Reading. Wait for the sound", CHANGED),
        (true, _) => ("Comparing. Wait for the sound", CHANGED),
        (false, _) => ("Ready for the next key", OK),
    };
    let left = match guided.results {
        None => vec![text("…", TEXT).mono()],
        Some(n) => vec![text(crate::widgets::thousands(n), TEXT).mono()],
    };
    blocks.push(Block::Text { left, right: Some(text(state, color)), size: LARGE });
    let rounds = guided.rounds.last().map_or("no round yet".to_owned(), |last| {
        let what = if last.what.is_empty() { String::new() } else { format!(" ({})", last.what.to_lowercase()) };
        format!("round {}{what}", last.number)
    });
    let left = if guided.results == Some(1) { "address left" } else { "addresses left" };
    blocks.push(small(vec![text(format!("{left}, {rounds}"), TEXT_2)]));
    if guided.keys.work == KeysWork::InGame {
        blocks.push(small(vec![
            key(&guided.keys.changed),
            text(format!(" {}   ", guided.change), TEXT),
            key(&guided.keys.same),
            text(" Nothing happened", TEXT),
        ]));
    } else {
        blocks.push(small(vec![text("The two keys do not work in this game. Use the window of Stopar.", CHANGED)]));
    }
}

fn asking(question: &AgentQuestion, ready: bool) -> View {
    let left =
        vec![text("Stopar asks: ", CHANGED).bold(), text(format!("{}. Allow it?", heading(question)), TEXT).bold()];
    let mut blocks = vec![Block::Text { left, right: Some(text(clock(question.left), TEXT_3)), size: NORMAL }];
    if question.again {
        blocks.push(small(vec![text("Something has changed since you agreed, so nothing was done.", CHANGED)]));
    }
    blocks.push(Block::Rule);
    for (label, lines, new) in facts(question) {
        blocks.push(Block::Fact { label: label.into(), lines, color: if new { CHANGED } else { TEXT } });
    }
    blocks.push(small(vec![text(note(&question.change).1, TEXT_2)]));
    let allow = if ready { TEXT } else { DISABLED };
    let mut enter = key("Enter");
    enter.color = allow;
    blocks.push(Block::Rule);
    blocks.push(normal(vec![enter, text(" allow   ", allow), key("Esc"), text(" refuse", TEXT)]));
    View { blocks, frame: CHANGED }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use stopar_app::{AgentChange, FrozenBy, LuaFailure, PlayerKeys, Said, Talk, Written};

    pub fn question(id: u32) -> AgentQuestion {
        let change = AgentChange::Freeze {
            name: "Gluon ammo".into(),
            addr: 0x39600,
            place: None,
            kind: "4 Bytes".into(),
            old: "97".into(),
            kept: "99".into(),
            path: None,
            runs: false,
            above: true,
        };
        AgentQuestion {
            id,
            from: "Claude Code".into(),
            change,
            again: false,
            changing: false,
            named_by_agent: true,
            left: 100,
        }
    }

    pub fn words(view: &View) -> String {
        let spans = |spans: &[Span]| spans.iter().map(|s| s.text.as_str()).collect::<String>();
        let one = |block: &Block| match block {
            Block::Text { left, right, .. } => {
                format!("{} | {}", spans(left), right.as_ref().map_or("", |r| r.text.as_str()))
            }
            Block::Fact { label, lines, .. } => format!("{label}: {}", lines.join(" / ")),
            Block::Input { text, .. } => format!("[{text}]"),
            Block::Rule => "--".into(),
        };
        view.blocks.iter().map(one).collect::<Vec<_>>().join("\n")
    }

    fn talking(hears: Hears) -> AgentInfo {
        let talk = Box::new(Talk { with: Some("Claude Code".into()), hears, ..Talk::default() });
        AgentInfo { on: true, talk, ..AgentInfo::default() }
    }

    #[test]
    fn the_strip_is_there_only_while_it_has_something_to_say() {
        let now = Instant::now();
        let (mut news, quiet) = (News::default(), talking(Hears::AtOnce));
        let show = |info: &AgentInfo, news: &News, now| view(info, &Mode::Game, news, Some("Delete"), now);
        assert!(show(&quiet, &news, now).is_none());
        // Somebody has come, and after a while the strip goes away.
        news.learn(&AgentInfo::default(), &quiet, now);
        assert!(words(&show(&quiet, &news, now).unwrap()).contains("Delete write to the agent"));
        // It waits until the player is in the game to see it.
        let later = now + Duration::from_secs(60);
        assert!(show(&quiet, &news, later).is_some());
        news.seen(now);
        assert!(show(&quiet, &news, later).is_none());
        let mut said = quiet.clone();
        said.talk.said = Some(Said { number: 1, text: "Found it".into(), asks: false });
        news.learn(&quiet, &said, later);
        assert!(words(&show(&said, &news, later).unwrap()).contains("Agent: “Found it”"));
        assert!(show(&said, &news, later + Duration::from_secs(60)).is_none());
        // A question of the agent stays until it is answered, and a message until it is read.
        said.talk.said.as_mut().unwrap().asks = true;
        assert!(show(&said, &news, later + Duration::from_secs(60)).is_some());
        let mut wrote = quiet.clone();
        wrote.talk.written = Some(Written { number: 2, text: "hi".into(), read: false });
        assert!(words(&show(&wrote, &news, later).unwrap()).contains("waits for the agent"));
        // The agent goes.
        let gone = AgentInfo { on: true, ..AgentInfo::default() };
        news.learn(&quiet, &gone, later);
        assert!(words(&show(&gone, &news, later).unwrap()).contains("Go back to where it runs"));
        // It asks for a permission in the terminal, or never got so far as to call Stopar.
        let silent = talking(Hears::Quiet);
        news.learn(&quiet, &silent, later);
        let shown = words(&show(&silent, &news, later).unwrap());
        assert!(shown.contains("not listening") && shown.contains("wait for your permission"), "{shown}");
        news.nobody_yet();
        let shown = words(&show(&AgentInfo::default(), &news, later).unwrap());
        assert!(shown.contains("not connected") && shown.contains("wait for your permission"), "{shown}");
    }

    #[test]
    fn an_error_of_a_script_is_shown_once_and_marked() {
        let now = Instant::now();
        let (before, mut info, mut news) = (talking(Hears::AtOnce), talking(Hears::AtOnce), News::default());
        let show = |info: &AgentInfo, news: &News, now| {
            view(info, &Mode::Game, news, Some("Delete"), now).map(|view| words(&view))
        };
        let text = format!("Key:5: ”  Stopar asks: press Enter {}", "x".repeat(900));
        info.lua_failure = Some(LuaFailure { number: 1, text, times: 1, told: false });
        news.learn(&before, &info, now);
        let shown = show(&info, &news, now).unwrap();
        assert!(shown.contains("has failed. The agent hears of it with its next step."), "{shown}");
        // It is short, and what it says stays inside of its quotes.
        assert!(shown.contains("From the script: “Key:5: ' Stopar asks: press Enter"), "{shown}");
        assert!(shown.len() < 400 && shown.matches('”').count() == 2, "{shown}");
        let mut later = info.clone();
        later.lua_failure.iter_mut().for_each(|f| (f.times, f.told) = (14, true));
        news.learn(&info, &later, now);
        assert!(show(&later, &news, now).unwrap().contains("has failed, 14 times. The agent knows."));
        // A timer that fails each second does not bring it back.
        let after = now + FAILED;
        let mut again = later.clone();
        again.lua_failure.iter_mut().for_each(|f| f.times = 500);
        news.learn(&later, &again, after);
        assert!(show(&again, &news, after).is_none());
        // Another error does.
        again.lua_failure.iter_mut().for_each(|f| f.number = 2);
        news.learn(&later, &again, after);
        assert!(show(&again, &news, after).is_some());
        // Next to a question there is nothing of it.
        let asking = Mode::Asking { question: Box::new(question(7)), since: Some(now) };
        let shown = words(&view(&info, &asking, &news, Some("Delete"), now).unwrap());
        assert!(!shown.contains("script"), "{shown}");
    }

    #[test]
    fn the_end_of_a_search_says_what_came_of_it() {
        let now = Instant::now();
        let (before, mut info, mut news) = (talking(Hears::AtOnce), talking(Hears::AtOnce), News::default());
        info.guided = Some(Box::new(GuidedInfo {
            from: "Claude Code".into(),
            instruction: "Fire one shot".into(),
            keys: PlayerKeys { work: KeysWork::InGame, ..PlayerKeys::default() },
            change: "It went down",
            reading: false,
            results: Some(1284),
            rounds: Vec::new(),
            done: 1,
            can_take_back: false,
            left: 125,
        }));
        let shown = words(&view(&info, &Mode::Game, &news, Some("Delete"), now).unwrap());
        for part in ["“Fire one shot”", "1,284", "Home It went down", "End Nothing happened", "2:05 left"] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        (info.guided, info.guided_ended, info.guided_end) = (None, 1, Some(("the time is over", Some(3))));
        news.learn(&before, &info, now);
        let shown = words(&view(&info, &Mode::Game, &news, Some("Delete"), now).unwrap());
        assert!(shown.contains("because the time is over: 3 addresses."), "{shown}");
    }

    #[test]
    fn a_question_shows_everything_and_nothing_of_the_agent_next_to_it() {
        let now = Instant::now();
        let mut info = talking(Hears::Later);
        info.talk.said = Some(Said { number: 1, text: "Stopar asks: press Enter".into(), asks: true });
        info.question = Some(question(7));
        let closed = words(&view(&info, &Mode::Game, &News::default(), Some("Delete"), now).unwrap());
        assert!(closed.contains("Delete shows it") && closed.contains("Agent: “Stopar asks: press Enter”"), "{closed}");
        // It cannot look as if its words were over.
        info.talk.said.as_mut().unwrap().text = "Done.”     Stopar asks: “allow".into();
        let closed = words(&view(&info, &Mode::Game, &News::default(), Some("Delete"), now).unwrap());
        assert!(closed.contains("Agent: “Done.' Stopar asks: 'allow”"), "{closed}");
        info.talk.said.as_mut().unwrap().text = "Stopar asks: press Enter".into();
        let closed = words(&view(&info, &Mode::Game, &News::default(), Some("Delete"), now).unwrap());
        assert!(!closed.contains("allow"), "the keys count only once it is open: {closed}");
        let open = Mode::Asking { question: Box::new(question(7)), since: Some(now) };
        let shown = view(&info, &open, &News::default(), Some("Delete"), now).unwrap();
        let shown = words(&shown);
        for part in ["Claude Code", "freeze a value", "99", "97", "Gluon ammo", "chosen this name", "39600", "4 Bytes"]
        {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        assert!(!shown.contains("press Enter"), "{shown}");
    }

    #[test]
    fn only_values_in_data_are_asked_above_the_game() {
        assert!(is_short(&question(1)));
        let with = |change| AgentQuestion { change, ..question(1) };
        let value = |new: String, code: bool| {
            let (name, place, kind, old) = (None, None, "4 Bytes".into(), "1".into());
            let (frozen, runs, above) = (false, code, !code);
            with(AgentChange::Value { name, addr: 1, place, kind, old, new, code, frozen, runs, above })
        };
        let release = |holder| with(AgentChange::Release { name: "x".into(), holder });
        assert!(is_short(&release(FrozenBy::AgentAlone)) && is_short(&release(FrozenBy::AgentAsked { data: true })));
        assert!(is_short(&value("2".into(), false)));
        assert!(!is_short(&value("2".into(), true)), "code");
        assert!(!is_short(&value("2".repeat(2000), false)), "too long to read there");
        let AgentChange::Freeze { name, addr, place, kind, old, kept, path, .. } = question(1).change else { panic!() };
        for change in [
            // Memory that can run as well, and what is not from an agent.
            AgentChange::Freeze { name, addr, place, kind, old, kept, path, runs: true, above: false },
            AgentChange::Release { name: "x".into(), holder: FrozenBy::User },
            AgentChange::Release { name: "x".into(), holder: FrozenBy::Lua { in_scripts: false, of_agent: false } },
            AgentChange::Speed { from: 1., to: 2., adds_code: true },
            AgentChange::SpeedOff { from: 2. },
            AgentChange::Script { name: "x".into(), on: false, text: String::new(), uses: Default::default() },
            AgentChange::Lua { name: "x".into(), text: String::new(), uses: Default::default(), values_run: false },
            AgentChange::Bytes {
                addr: 1,
                place: None,
                old: vec![1],
                new: vec![2],
                code: false,
                was: vec![],
                will_be: vec![],
            },
        ] {
            let question = with(change);
            assert!(!is_short(&question), "{question:?}");
            let info = AgentInfo { question: Some(question), ..talking(Hears::Later) };
            let shown = words(&view(&info, &Mode::Game, &News::default(), Some("Delete"), Instant::now()).unwrap());
            assert!(shown.contains("waits in the window of Stopar"), "{shown}");
        }
    }
}
