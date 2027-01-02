//! Access for AI agents: the button in the title bar, what they are doing, and the question before each change of the
//! game. The question always shows exactly what would happen, and refusing it is the default.

use crate::{
    dialogs::{Modal, text_input},
    guided::Player,
    keys::Combination,
    lua::{FirstLook, READ_FIRST},
    memory::count,
    picker::dialog_foot,
    script::script_parts,
    strip::Strip,
    theme::*,
    widgets::*,
    window::{Main, sentence},
};
use gpui_kit::{component::input::InputState, prelude::*, *};
use std::time::{Duration, Instant};
use stopar_app::{
    AgentChange, AgentInfo, AgentLineState, AgentQuestion, Command, FrozenBy, Origin, PlayerKey, settings::Corner,
};

/// Lines about what agents did in the dialog.
const LINES: usize = 6;
/// Characters of a value in one line of the question.
const WRAP: usize = 56;
/// Heights of a line, to say how many are out of sight.
const FACT_LINE: f32 = 18.;
const SCRIPT_LINE: f32 = 19.;

#[derive(Default)]
pub struct AgentPane {
    pub info: AgentInfo,
    /// Since when the question can be read.
    shown: FirstLook,
    /// A question whose end has been in sight. Only then can the user agree.
    read: u32,
    pub player: Player,
    /// Above the game, once it was needed.
    pub strip: Option<Strip>,
    /// Already answered, until the session has taken it over.
    answered: u32,
}

/// What a key of the player is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyFor {
    Changed,
    Same,
    /// Opens the line above the game.
    Write,
}

/// Turning the access on and off.
pub struct AccessForm {
    pub focus: FocusHandle,
    pub first: FocusHandle,
    /// The agent may change values by itself, chosen before the access is turned on.
    free: bool,
    /// The next key that is pressed becomes this one.
    choosing: Option<KeyFor>,
    error: Option<SharedString>,
}

/// The question before a change.
pub struct ChangeForm {
    pub focus: FocusHandle,
    pub first: FocusHandle,
    question: AgentQuestion,
    reason: Entity<InputState>,
    /// What would happen, or the text of a script.
    facts: ScrollHandle,
    scroll: UniformListScrollHandle,
}

impl AgentPane {
    /// Whether the user can agree to a question now, and whether the time to read it begins. `hidden` is how much of it
    /// lies below what is in sight, once that is known. Its end has to be in sight at least once.
    fn may_agree(&mut self, id: u32, hidden: Option<f32>, active: bool, now: Instant) -> (bool, bool) {
        if active && hidden.is_some_and(|hidden| hidden < 2.) {
            self.read = id;
        }
        let (long_enough, begins) = self.shown.at(id, !active, now);
        (long_enough && self.read == id, begins)
    }

    /// The window has become active or is not any more. A click that does so must not agree to anything.
    pub fn look_again(&mut self) {
        self.shown = FirstLook::default();
    }
}

/// How much of what can be scrolled lies below the visible part, once it has been drawn.
fn below(scroll: &ScrollHandle) -> Option<f32> {
    let drawn = scroll.bounds().size.height > px(0.);
    drawn.then(|| f32::from(scroll.max_offset().y + scroll.offset().y).max(0.))
}

/// A name that is not what the question is about. It must not push the rest out of sight.
pub fn shortened(text: &str, most: usize) -> String {
    let shown = visible(text).replace(['\n', '\t'], " ");
    let count = shown.chars().count();
    if count <= most {
        return shown;
    }
    let start: String = shown.chars().take(most.saturating_sub(18)).collect();
    format!("{start}… (+{} characters)", count - start.chars().count())
}

/// Words of an agent, which Stopar puts between quotes of its own. They cannot close those, and gaps in them cannot look
/// like the end of a line.
pub fn in_quotes(text: &str) -> String {
    let is_quote =
        |c: char| "\"\u{201c}\u{201d}\u{201e}\u{201f}\u{2033}\u{2036}\u{301d}\u{301e}\u{301f}\u{ff02}«»".contains(c);
    // Some characters are as empty as a space without being one.
    let words = text.split(|c: char| c.is_whitespace() || "\u{2800}\u{3164}\u{ffa0}\u{115f}\u{1160}".contains(c));
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ").chars().map(|c| if is_quote(c) { '\'' } else { c }).collect()
}

/// A text between quotes, so that spaces at its ends are seen. Other values are shown as they are.
fn quoted(text: &str, kind: &str) -> Vec<String> {
    let is_text = kind.starts_with("String") || kind.starts_with("Unicode");
    // Where something is written out, a real backslash must not look the same.
    let written_out = visible(text) != text || text.contains(['\n', '\t']);
    let looks_so = ["\\u", "\\n", "\\t", "\\r", "\\0", "\\\\"].iter().any(|start| text.contains(start));
    let shown = if written_out || looks_so { spelled_out(text) } else { text.to_owned() };
    if is_text { wrapped_as_is(&format!("“{shown}”")) } else { wrapped_as_is(&shown) }
}

fn spelled_out(text: &str) -> String {
    let one = |c: char| match c {
        '\\' => "\\\\".to_owned(),
        '\n' => "\\n".into(),
        '\t' => "\\t".into(),
        '\r' => "\\r".into(),
        c => visible(&c.to_string()),
    };
    text.chars().map(one).collect()
}

fn wrapped_as_is(text: &str) -> Vec<String> {
    let text: Vec<char> = text.chars().collect();
    text.chunks(WRAP).map(|line| line.iter().collect()).collect()
}

/// Characters that cannot be seen are written out, so that nothing in a text can hide.
fn visible(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\n' | '\t' | '"' | '\'' | '\\' => out.push(c),
            '\r' => {}
            c => out.extend(c.escape_debug()),
        }
    }
    out
}

fn hex_lines(bytes: &[u8]) -> Vec<String> {
    bytes.chunks(16).map(|line| line.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")).collect()
}

fn speed(speed: f64) -> String {
    format!("{speed}×")
}

fn title(change: &AgentChange) -> &'static str {
    match change {
        AgentChange::Value { code: false, runs: true, .. } => "change memory that can run as code",
        AgentChange::Value { .. } => "change a value",
        AgentChange::Freeze { runs: true, .. } => "freeze memory that can run as code",
        AgentChange::Freeze { .. } => "freeze a value",
        AgentChange::Release { holder: FrozenBy::User, .. } => "release a value that you have frozen",
        AgentChange::Release { .. } => "release a frozen value",
        AgentChange::Script { on: true, .. } => "turn on a script",
        AgentChange::Script { .. } => "turn off a script",
        AgentChange::Lua { .. } => "run a script with Lua",
        AgentChange::Bytes { code: true, .. } => "change code of the game",
        AgentChange::Bytes { .. } => "change bytes",
        AgentChange::Speed { .. } => "change the speed of the game",
        AgentChange::SpeedOff { .. } => "turn off the speed control",
    }
}

/// Whether the question is mostly the text of a script, whose end has to be in sight.
fn has_text(change: &AgentChange) -> bool {
    matches!(change, AgentChange::Script { .. } | AgentChange::Lua { .. })
}

const CODE: &str = "This is code of the game. A wrong change can crash it, so save the game first. Ctrl Z puts the old \
                    bytes back, and so does the end of Stopar.";

const RUNS: &str = "The game can run what is in this memory as code, so a wrong value there can crash it. Save the game \
                    first. Ctrl Z takes the change back.";

/// What the user should know before agreeing, and whether it is a warning.
pub fn note(change: &AgentChange) -> (bool, &'static str) {
    match change {
        AgentChange::Value { code: true, .. } | AgentChange::Bytes { code: true, .. } => (true, CODE),
        AgentChange::Value { runs: true, .. } | AgentChange::Freeze { runs: true, .. } => (true, RUNS),
        AgentChange::Release { holder: FrozenBy::User, .. } => {
            (true, "You have frozen it, not the agent. If you allow this, the game can change the value again.")
        }
        AgentChange::Release { holder: FrozenBy::Lua { .. }, .. } => {
            (false, "A Lua script has frozen it. If you allow this, the game can change the value again.")
        }
        AgentChange::Value { frozen: true, .. } => (false, "The entry is frozen, so the new value will be kept."),
        AgentChange::Value { .. } | AgentChange::Bytes { .. } => (false, "It is written once. Ctrl Z takes it back."),
        AgentChange::Freeze { .. } => {
            (false, "Stopar writes the value again and again until you release it in the table or close Stopar.")
        }
        AgentChange::Release { .. } => (false, "The game can change the value again."),
        AgentChange::Script { .. } => {
            (false, "The original bytes come back, but not what the script has done in the game meanwhile.")
        }
        AgentChange::Lua { .. } => {
            (true, "An agent has written this script. It runs until you turn it off or close Stopar.")
        }
        AgentChange::Speed { adds_code: true, .. } => (true, "Stopar adds a bit of code to the game for this."),
        AgentChange::Speed { .. } => (false, "The speed can be turned off in the title bar."),
        AgentChange::SpeedOff { .. } => {
            (false, "Time returns to the real one step by step, then the original code comes back.")
        }
    }
}

/// The lines of the question: a label, the text, and whether it is what will be new. What will be new comes first.
pub fn facts(question: &AgentQuestion) -> Vec<(&'static str, Vec<String>, bool)> {
    let at = |addr: &u64, place: &Option<String>| {
        let mut out = vec![format!("{addr:X}")];
        out.extend(place.iter().map(|p| shortened(p, WRAP)));
        ("Address", out, false)
    };
    let one = |label, text: String| (label, vec![text], false);
    let entry = |label, name: &String| {
        let mut out = vec![shortened(name, WRAP)];
        if question.named_by_agent {
            out.push("The agent has chosen this name.".into());
        }
        (label, out, false)
    };
    let now = |old: &String, kind: &String| {
        let mut out = quoted(old, kind);
        if question.changing {
            out.push("changes on its own".into());
        }
        ("Now", out, false)
    };
    match &question.change {
        AgentChange::Value { name, addr, place, kind, old, new, .. } => {
            let mut out = vec![("New", quoted(new, kind), true), now(old, kind)];
            out.extend(name.iter().map(|name| entry("Entry", name)));
            out.extend([at(addr, place), one("Type", kind.clone())]);
            out
        }
        AgentChange::Freeze { name, addr, place, kind, old, kept, path, .. } => {
            let mut out = vec![("Keep at", quoted(kept, kind), true), now(old, kind), entry("Entry", name)];
            out.push(at(addr, place));
            if let Some(path) = path {
                let mut lines = wrapped_as_is(&visible(path));
                lines.push("The address can change. Stopar follows it and writes there.".into());
                out.push(("Found by", lines, false));
            }
            out.push(one("Type", kind.clone()));
            out
        }
        AgentChange::Release { name, holder } => {
            let who = match holder {
                FrozenBy::User => "you",
                FrozenBy::Lua { .. } => "a Lua script",
                FrozenBy::AgentAsked { .. } | FrozenBy::AgentAlone => "an agent",
            };
            vec![entry("Entry", name), one("Frozen by", who.into())]
        }
        AgentChange::Script { name, .. } | AgentChange::Lua { name, .. } => vec![entry("Script", name)],
        AgentChange::Bytes { addr, place, old, new, was, will_be, .. } => {
            let code = |lines: &[String]| lines.iter().flat_map(|l| wrapped_as_is(&visible(l))).collect::<Vec<_>>();
            let mut out = vec![("New", hex_lines(new), true)];
            if !will_be.is_empty() {
                out.push(("", code(will_be), true));
            }
            out.push(("Now", hex_lines(old), false));
            if !was.is_empty() {
                out.push(("", code(was), false));
            }
            out.push(at(addr, place));
            out
        }
        AgentChange::Speed { from, to, .. } => vec![("New", vec![speed(*to)], true), one("Now", speed(*from))],
        AgentChange::SpeedOff { from } => vec![("New", vec![speed(1.)], true), one("Now", speed(*from))],
    }
}

/// Who asks for what. The name is one that the agent has given itself.
pub fn heading(question: &AgentQuestion) -> String {
    format!("Agent “{}” wants to {}", in_quotes(&shortened(&question.from, 28)), title(&question.change))
}

impl Main {
    pub fn open_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_none() {
            if self.agents.info.guided.is_some() {
                self.agents.player.hidden = false;
                return;
            }
            let (focus, first) = (cx.focus_handle(), cx.focus_handle());
            let form = AccessForm { focus, first, free: false, choosing: None, error: None };
            self.open_modal(Modal::Agents(form), window, cx);
        }
    }

    pub fn allow_agents(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let free = on && matches!(&self.modal, Some(Modal::Agents(form)) if form.free);
        self.attempt(Command::AllowAgents { on }, window, cx, move |this, reply, window, cx| match reply {
            Ok(_) if free => this.let_agent_change(true, window, cx),
            Ok(_) if on => {}
            Ok(_) => this.say("Agents have no access any more. What they were doing has stopped.", cx),
            Err(e) => {
                let text = sentence(&e.to_string());
                match &mut this.modal {
                    Some(Modal::Agents(form)) => form.error = Some(text.into()),
                    _ => this.warn(text, cx),
                }
            }
        });
    }

    /// Whether the user has had the question before them long enough and to its end, and why not.
    fn can_agree(&mut self, window: &Window, cx: &mut Context<Self>) -> (bool, Option<SharedString>) {
        let Some(Modal::Change(form)) = &self.modal else { return (false, None) };
        let id = form.question.id;
        let is_script = has_text(&form.question.change);
        let text = form.scroll.0.borrow().base_handle.clone();
        // Not known until it is drawn for the first time.
        let hidden = below(if is_script { &text } else { &form.facts });
        let (can_agree, begins) = self.agents.may_agree(id, hidden, window.is_window_active(), Instant::now());
        if begins {
            cx.spawn(async move |this, cx| {
                for _ in 0..2 {
                    // The first one is for the size of what was just drawn.
                    cx.background_executor().timer(READ_FIRST / 2 + Duration::from_millis(20)).await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            })
            .detach();
        }
        let line = if is_script { SCRIPT_LINE } else { FACT_LINE };
        let scrolls = f32::from(if is_script { &text } else { &form.facts }.max_offset().y) > 2.;
        let more = hidden.filter(|_| scrolls).map(|hidden| {
            if self.agents.read == id {
                // Its line stays, so that the buttons do not move under the pointer.
                return "This is all of it.".into();
            }
            let lines = (hidden / line).ceil().max(1.) as usize;
            format!("{} below, scroll to the end to allow it", count(lines, "more line")).into()
        });
        (can_agree, more)
    }

    /// Keys that scroll the question of an agent, wherever the focus is.
    pub fn scroll_change(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(Modal::Change(form)) = &self.modal else { return };
        let by = match key {
            "down" => -SCRIPT_LINE,
            "up" => SCRIPT_LINE,
            "pagedown" => -5. * SCRIPT_LINE,
            "pageup" => 5. * SCRIPT_LINE,
            _ => return,
        };
        let script = form.scroll.0.borrow().base_handle.clone();
        for scroll in [&form.facts, &script] {
            let to = (scroll.offset().y + px(by)).clamp(-scroll.max_offset().y, px(0.));
            scroll.set_offset(point(scroll.offset().x, to));
        }
        cx.notify();
    }

    /// Only until the access ends, the agent goes, or another game is opened. It is never saved.
    pub fn let_agent_change(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::LetAgentChange { on }, window, cx, move |this, _, _, cx| {
            if !on {
                this.say("Stopar asks again before each change of an agent.", cx);
            }
        });
    }

    /// For the status bar, as long as an agent may change values by itself.
    pub fn agents_free(&self, cx: &mut Context<Self>) -> Option<Div> {
        let info = &self.agents.info;
        let who = match info.free_for {
            Some(client) => format!("“{}” changes values by itself", self.name_of_agent(client)),
            None => "The next agent changes values by itself".to_owned(),
        };
        info.free.then(|| {
            row().flex_shrink_0().gap(px(4.)).text_color(rgb(CHANGED)).child(line(who).max_w(px(300.))).child(
                Button::new("ask-again", "Ask me again")
                    .ghost()
                    .small()
                    .tab(self.tab())
                    .build(cx.listener(|this, _, window, cx| this.let_agent_change(false, window, cx)))
                    .h(px(20.)),
            )
        })
    }

    /// With the number of the process if another one calls itself the same.
    fn name_of_agent(&self, client: u32) -> String {
        let clients = &self.agents.info.clients;
        let Some(this) = clients.iter().find(|c| c.id == client) else { return String::new() };
        let name = in_quotes(&shortened(&this.name, 28));
        let same = clients.iter().filter(|c| c.name == this.name).count() > 1;
        if same { format!("{name} ({})", this.pid) } else { name }
    }

    /// A key in the window: a new one for the player, or one that the X server cannot tell about.
    pub fn agent_key(&mut self, pressed: &Keystroke, cx: &mut Context<Self>) {
        if let Some(Modal::Agents(form)) = &mut self.modal
            && let Some(key) = form.choosing
        {
            let Some(chosen) = Combination::pressed(pressed) else { return };
            let numbers = chosen.numbers();
            let [changed, same] = &self.settings.agent_keys;
            let all =
                [(KeyFor::Changed, changed), (KeyFor::Same, same), (KeyFor::Write, &self.settings.agent_write_key)];
            let is_used = all.iter().any(|(which, keys)| *which != key && **keys == numbers);
            form.error = match () {
                () if chosen.is_writing() => {
                    Some("Keys of writing cannot be used, because Stopar would see what you type.".into())
                }
                () if is_used => Some("Another one of them uses this key already.".into()),
                () => None,
            };
            if form.error.is_none() {
                form.choosing = None;
                match key {
                    KeyFor::Changed => self.settings.agent_keys[0] = numbers,
                    KeyFor::Same => self.settings.agent_keys[1] = numbers,
                    KeyFor::Write => self.settings.agent_write_key = numbers,
                }
                self.settings_changed(cx);
                self.player_keys_changed(cx);
            }
            cx.notify();
        } else if self.agents.info.guided.is_some() && self.agents.player.problem.is_some() {
            let key = [PlayerKey::Changed, PlayerKey::Same]
                .into_iter()
                .find(|key| self.player_key(*key).is_some_and(|c| c.is(pressed)));
            if let Some(key) = key {
                self.worker.send(Origin::User, Command::PressAgentKey(key), |_| {});
            }
        }
    }

    /// Escape while a key is being chosen.
    pub fn stop_choosing_key(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(Modal::Guided(_)) = &self.modal {
            // It is only hidden and goes on.
            self.agents.player.hidden = true;
        }
        let Some(Modal::Agents(form)) = &mut self.modal else { return false };
        cx.notify();
        form.choosing.take().is_some()
    }

    pub fn answer_change(&mut self, allow: bool, window: &mut Window, cx: &mut Context<Self>) {
        // The button may have been drawn before the window became active.
        if allow && !self.can_agree(window, cx).0 {
            return;
        }
        let Some(Modal::Change(form)) = &self.modal else { return };
        let (id, reason) = (form.question.id, form.reason.read(cx).value().to_string());
        self.agents.answered = id;
        self.close_modal(window, cx);
        self.run(Command::AnswerAgent { id, allow, reason }, window, cx, |_, _, _, _| {});
    }

    /// Takes over what the session says about agents. Returns whether something is different.
    pub fn accept_agents(&mut self, info: AgentInfo, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let same = self.agents.info == info;
        let before = std::mem::replace(&mut self.agents.info, info);
        self.accept_guided(before.guided.as_deref(), before.guided_ended, window, cx);
        let (count, why) = self.agents.info.free_ended;
        if count > before.free_ended.0 {
            self.say(format!("Stopar asks again before each change of an agent, because {why}."), cx);
        }
        let question = self.agents.info.question.clone().filter(|q| q.id != self.agents.answered);
        let above = self.agents.strip.as_ref().map_or(0, Strip::answered);
        let question = question.filter(|q| q.id != above);
        if let Some(Modal::Change(form)) = &mut self.modal {
            match question {
                Some(question) if question.id == form.question.id => {
                    form.question = question;
                    return !same;
                }
                _ => {
                    let here = form.question.id != above;
                    self.close_modal(window, cx);
                    if self.agents.info.on && here {
                        self.say("The agent does not wait for an answer any more. Nothing has changed.", cx);
                    }
                }
            }
            return true;
        }
        // It waits until the user has finished what they are doing, but not for this dialog about agents.
        let is_busy = self.modal.as_ref().is_some_and(|m| !matches!(m, Modal::Agents(_) | Modal::Guided(_)))
            || self.menu.is_some()
            || self.editing.is_some();
        if let Some(question) = question.filter(|_| !is_busy) {
            let reason = cx.new(|cx| InputState::new(window, cx).placeholder("Optional, the agent reads it"));
            let (focus, first) = (cx.focus_handle(), cx.focus_handle());
            let (facts, scroll) = (ScrollHandle::new(), UniformListScrollHandle::new());
            let form = ChangeForm { focus, first, question, reason, facts, scroll };
            self.open_modal(Modal::Change(form), window, cx);
            return true;
        }
        !same
    }

    /// Next to the speed: whether agents have access, who is connected, and a way to end it with one click.
    pub fn agents_button(&self, short: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let info = &self.agents.info;
        let on = info.on;
        let text = match info.clients.as_slice() {
            _ if !on => "Agents".to_owned(),
            [] => "Agents on".into(),
            [one] => one.name.clone(),
            [one, others @ ..] => format!("{} +{}", one.name, others.len()),
        };
        let label = if on { format!("Agents have access: {text}") } else { "Let AI agents connect".into() };
        let color = if on { CHANGED } else { TEXT_2 };
        let main = row()
            .id("agents")
            .role(Role::Button)
            .aria_label(label)
            .h_full()
            .px(px(8.))
            .gap(px(7.))
            .rounded(px(5.))
            .hover(|s| s.bg(rgb(RAISED)))
            .when(self.tab(), |this| this.tab_index(0).focus_visible(focused))
            .on_click(cx.listener(|this, _, window, cx| this.open_agents(window, cx)))
            .child(icon("bot").text_color(rgb(color)))
            .when(!short, |this| this.child(line(text).max_w(px(110.))));
        let off = on.then(|| {
            div()
                .id("agents-off")
                .role(Role::Button)
                .aria_label("Turn off access for agents")
                .flex()
                .items_center()
                .justify_center()
                .h_full()
                .w(px(24.))
                .rounded(px(5.))
                .hover(|s| s.bg(rgb(RAISED)))
                .when(self.tab(), |this| this.tab_index(0).focus_visible(focused))
                .on_click(cx.listener(|this, _, window, cx| this.allow_agents(false, window, cx)))
                .child(icon("x").text_color(rgb(color)))
        });
        row()
            .flex_shrink_0()
            .h(px(28.))
            .border_1()
            .border_color(if on { Rgba { a: 0.45, ..rgb(CHANGED) } } else { transparent() })
            .rounded(px(5.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(color))
            .whitespace_nowrap()
            .when(on, |this| this.bg(Rgba { a: 0.08, ..rgb(CHANGED) }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(main)
            .children(off)
    }

    /// For the status bar: the last thing an agent did.
    pub fn agents_doing(&self) -> Option<Div> {
        let last = self.agents.info.lines.last().filter(|_| !self.agents.info.clients.is_empty())?;
        Some(
            row()
                .min_w_0()
                .gap(px(6.))
                .child(icon("bot").size(px(12.)).text_color(rgb(CHANGED)))
                .child(line(last.text.clone()).max_w(px(420.))),
        )
    }

    pub fn agents_view(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Agents(form)) = &self.modal else { return div() };
        let info = &self.agents.info;
        let small = |text: &'static str| div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(text);
        let (first, error) = (form.first.clone(), form.error.clone());
        let (wants_free, choosing) = (form.free, form.choosing);
        let body = if info.on {
            let clients = info.clients.iter().map(|c| {
                row()
                    .gap(px(8.))
                    .child(div().size(px(6.)).rounded(px(3.)).flex_shrink_0().bg(rgb(OK)))
                    .child(line(c.name.clone()))
                    .child(div().text_color(rgb(TEXT_3)).child(c.pid.to_string()))
                    .when(info.free_for == Some(c.id), |this| {
                        this.child(div().flex_shrink_0().text_color(rgb(CHANGED)).child("changes values by itself"))
                    })
            });
            let skip = info.lines.len().saturating_sub(LINES);
            let lines = info.lines[skip..].iter().map(|l| {
                let (state, color) = match l.state {
                    AgentLineState::Running => ("…", ACCENT),
                    AgentLineState::Done => ("", TEXT_3),
                    AgentLineState::Failed => ("failed", TEXT_3),
                    AgentLineState::Refused => ("refused", CHANGED),
                };
                row()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .child(line(l.text.clone()).flex_1().text_color(rgb(TEXT_2)))
                    .child(div().flex_shrink_0().text_color(rgb(color)).child(state))
            });
            let none = info.clients.is_empty();
            column()
                .gap(px(10.))
                .child(column().gap(px(4.)).child(small("Connected")).children(clients).when(none, |this| {
                    this.child(
                        div().text_color(rgb(TEXT_3)).child("Nobody yet. An agent connects when it needs Stopar."),
                    )
                }))
                .when(!info.changes.is_empty(), |this| {
                    let skip = info.changes.len().saturating_sub(6);
                    let changes = info.changes[skip..]
                        .iter()
                        .map(|text| div().text_size(px(12.)).child(line(text.clone()).text_color(rgb(CHANGED))));
                    let title = small("What they changed in the game, Ctrl Z takes back the last");
                    this.child(column().gap(px(3.)).child(title).children(changes))
                })
                .when(!info.lines.is_empty(), |this| {
                    this.child(column().gap(px(3.)).child(small("What they did last")).children(lines))
                })
        } else {
            column()
                .gap(px(10.))
                .child(
                    "An AI agent on this computer can look at the game you have opened here, scan its memory, and add \
                     to the table. It sees no other program.",
                )
                .child(div().text_color(rgb(TEXT_2)).child("The access ends when you turn it off or close Stopar."))
                .child(
                    column()
                        .gap(px(4.))
                        .child(small("To add Stopar to Claude Code, run once"))
                        .child(mono("claude plugin install stopar --marketplace eingorz/stopar").text_size(px(12.)))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(TEXT_3))
                                .child("For other programs, add the MCP server stopar-mcp."),
                        ),
                )
        };
        let on = info.on;
        let free = if on { info.free } else { wants_free };
        // With more agents, it has to be clear whom it is about.
        let whom = match info.clients.as_slice() {
            [_, _, ..] => {
                let client = info.free_for.unwrap_or(info.clients[0].id);
                format!("Let “{}” change and freeze values", self.name_of_agent(client))
            }
            _ => "Let it change and freeze values".to_owned(),
        };
        let option = |id: &'static str, label: String, more: &'static str, value: bool| {
            row()
                .id(id)
                .role(Role::RadioButton)
                .aria_label(label.clone())
                .items_start()
                .gap(px(8.))
                .rounded(px(3.))
                .tab_index(0)
                .focus_visible(focused)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .mt(px(2.))
                        .size(px(14.))
                        .flex_shrink_0()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(rgb(if value == free { ACCENT } else { BOX_LINE }))
                        .when(value == free, |this| this.child(div().size(px(6.)).rounded(px(3.)).bg(rgb(ACCENT)))),
                )
                .child(
                    column().min_w_0().child(label).child(div().text_size(px(12.)).text_color(rgb(TEXT_3)).child(more)),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if on {
                        this.let_agent_change(value, window, cx);
                    } else if let Some(Modal::Agents(form)) = &mut this.modal {
                        form.free = value;
                    }
                    cx.notify();
                }))
        };
        let permission = column()
            .gap(px(6.))
            .child(small("May the agent change values by itself?"))
            .child(option(
                "ask-each-time",
                "Ask me each time".into(),
                "Before each change, Stopar shows it and waits.",
                false,
            ))
            .child(option(
                "let-it-change",
                whom,
                "Until you take it back, or the agent leaves, or the game ends. Scripts, bytes, code, the speed and \
                 values you have set still ask.",
                true,
            ));
        let key_button = |id: &'static str, key: KeyFor| {
            let text = match choosing {
                Some(which) if which == key => "Press a key…".to_owned(),
                _ => match key {
                    KeyFor::Changed => self.player_key(PlayerKey::Changed),
                    KeyFor::Same => self.player_key(PlayerKey::Same),
                    KeyFor::Write => self.write_key(),
                }
                .map_or("Choose a key".into(), Combination::text),
            };
            Button::new(id, text).small().build(cx.listener(move |this, _, _, cx| {
                if let Some(Modal::Agents(form)) = &mut this.modal {
                    (form.choosing, form.error) = (Some(key), None);
                }
                cx.notify();
            }))
        };
        let label = |text: &'static str| div().w(px(150.)).flex_shrink_0().child(text);
        let has_sound = crate::sound::is_available();
        let keys = column()
            .gap(px(6.))
            .child(small("Your keys when an agent searches while you play"))
            .child(row().child(label("The value has changed")).child(key_button("key-changed", KeyFor::Changed)))
            .child(row().child(label("Nothing happened")).child(key_button("key-same", KeyFor::Same)))
            .child(checkbox(
                "agent-sound",
                if has_sound { "Sound after each round" } else { "Sound after each round (no program to play it)" },
                self.settings.agent_sound && has_sound,
                has_sound,
                true,
                cx.listener(|this, _, _, cx| {
                    this.settings.agent_sound = !this.settings.agent_sound;
                    this.settings_changed(cx);
                    cx.notify();
                }),
            ));
        let corner = |id: &'static str, label: &'static str, corner: Corner| {
            let chosen = self.settings.agent_strip_corner == corner;
            let button = Button::new(id, label).small().build(cx.listener(move |this, _, _, cx| {
                this.settings.agent_strip_corner = corner;
                this.settings_changed(cx);
                this.player_keys_changed(cx);
                cx.notify();
            }));
            button.when(chosen, |this| this.border_color(rgb(ACCENT)).text_color(rgb(ACCENT)))
        };
        let strip = self.settings.agent_strip;
        let keys =
            keys.child(div().h(px(4.))).child(small("Above the game, so that you need not leave it")).child(checkbox(
                "agent-strip",
                "Show what the agent wants in a corner of the game",
                strip,
                true,
                true,
                cx.listener(|this, _, _, cx| {
                    this.settings.agent_strip = !this.settings.agent_strip;
                    this.settings_changed(cx);
                    this.player_keys_changed(cx);
                    cx.notify();
                }),
            ));
        let keys = keys.when(strip, |this| {
            this.child(row().child(label("Write to the agent")).child(key_button("key-write", KeyFor::Write))).child(
                row()
                    .gap(px(6.))
                    .child(corner("strip-top-left", "Top left", Corner::TopLeft))
                    .child(corner("strip-top-right", "Top right", Corner::TopRight))
                    .child(corner("strip-bottom-left", "Bottom left", Corner::BottomLeft))
                    .child(corner("strip-bottom-right", "Bottom right", Corner::BottomRight)),
            )
        });
        let foot = dialog_foot().child(space()).child(
            Button::new("close-agents", "Close")
                .keys("Esc")
                .build(cx.listener(|this, _, window, cx| this.close_modal(window, cx))),
        );
        let button = Button::new("allow-agents", if on { "Turn off" } else { "Turn on" }).primary().focus(&first);
        column()
            .w(px(440.))
            .child(Self::head("Access for AI agents", Some(if on { "on" } else { "off" }.into())))
            .child(
                column()
                    .id("agents-access")
                    // In a low window it scrolls, so that the buttons stay in sight.
                    .max_h(window.viewport_size().height - px(150.))
                    .overflow_y_scroll()
                    .p(px(14.))
                    .gap(px(10.))
                    .child(body)
                    .child(permission)
                    .child(keys)
                    .children(error.map(|e| div().text_color(rgb(ERROR)).child(e))),
            )
            .child(foot.child(button.build(cx.listener(move |this, _, window, cx| this.allow_agents(!on, window, cx)))))
    }

    pub fn change_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (can_agree, more) = self.can_agree(window, cx);
        let Some(Modal::Change(form)) = &self.modal else { return div() };
        let AgentQuestion { change, again, left, .. } = &form.question;
        let height = f32::from(window.viewport_size().height);
        let is_script = has_text(change);
        let rows = facts(&form.question).into_iter().map(|(label, lines, new)| {
            div()
                .flex()
                .gap(px(12.))
                .child(div().w(px(64.)).flex_shrink_0().text_color(rgb(TEXT_2)).child(label))
                .child(
                    column()
                        .min_w_0()
                        .font_family(MONO)
                        .text_size(px(12.))
                        .text_color(rgb(if new { CHANGED } else { TEXT }))
                        .children(lines),
                )
        });
        let facts =
            column()
                .id("change")
                .max_h(px((height - 330.).max(120.)))
                .overflow_y_scroll()
                .track_scroll(&form.facts)
                .p(px(14.))
                .gap(px(6.))
                .when(*again, |this| {
                    this.child(div().pb(px(4.)).text_color(rgb(CHANGED)).child(
                        "Something has changed since you agreed, so nothing was done. This is how it would be now.",
                    ))
                })
                .children(rows);
        let script = match change {
            AgentChange::Script { text, uses, on, .. } => {
                let parts = script_parts(uses, &visible(text), &form.scroll, height - 400., *on);
                Some(div().border_t_1().border_color(rgb(LINE)).child(parts))
            }
            AgentChange::Lua { text, uses, values_run, .. } => {
                let parts = crate::lua::agent_lua_parts(uses, *values_run, &visible(text), &form.scroll, height - 400.);
                Some(div().border_t_1().border_color(rgb(LINE)).child(parts))
            }
            _ => None,
        };
        let has_warning = matches!(change, AgentChange::Script { on: true, .. } | AgentChange::Lua { .. });
        let note = (!has_warning).then(|| {
            let (warning, text) = note(change);
            row()
                .items_start()
                .gap(px(8.))
                .px(px(14.))
                .pb(px(12.))
                .when(warning, |this| this.child(icon("triangle-alert").mt(px(2.)).text_color(rgb(CHANGED))))
                .child(div().flex_1().min_w_0().when(!warning, |this| this.text_color(rgb(TEXT_2))).child(text))
        });
        let head = heading(&form.question);
        let time = format!("{}:{:02} left", left / 60, left % 60);
        let first = form.first.clone();
        let reason = text_input(&form.reason, "Reason for refusing", false, window, cx);
        column()
            .key_context("Form")
            .w(px(if is_script { 820. } else { 540. }))
            .child(Self::head(head, Some(time)))
            .child(facts)
            .children(script)
            .children(more.map(|text: SharedString| {
                let read = self.agents.read == form.question.id;
                let (name, color) = if read { ("check", TEXT_3) } else { ("chevron-down", CHANGED) };
                row()
                    .px(px(14.))
                    .py(px(4.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .text_color(rgb(color))
                    .child(icon(name).text_color(rgb(color)))
                    .child(text)
            }))
            .children(note.map(|note| note.pt(px(10.))))
            .child(div().px(px(14.)).pb(px(12.)).child(field("If you refuse, why", reason)))
            .child(
                dialog_foot()
                    .child(Button::new("end-agents", "Turn off access").ghost().build(cx.listener(
                        |this, _, window, cx| {
                            this.close_modal(window, cx);
                            this.allow_agents(false, window, cx);
                        },
                    )))
                    .child(space())
                    .child(
                        Button::new("allow-change", "Allow")
                            .enabled(can_agree)
                            .build(cx.listener(|this, _, window, cx| this.answer_change(true, window, cx))),
                    )
                    .child(
                        Button::new("refuse-change", "Refuse")
                            .primary()
                            .keys("Enter")
                            .focus(&first)
                            .build(cx.listener(|this, _, window, cx| this.answer_change(false, window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentPane, facts, heading, hex_lines, in_quotes, note, quoted, shortened, visible};
    use std::time::{Duration, Instant};
    use stopar_app::{AgentChange, AgentQuestion, FrozenBy};

    #[test]
    fn nothing_in_a_text_can_hide() {
        assert_eq!(visible("a\u{202e}b\u{200b}\n\tč \"x\""), "a\\u{202e}b\\u{200b}\n\tč \"x\"");
        let long = "1".repeat(300);
        assert_eq!(quoted(&long, "4 Bytes").concat(), long);
        assert!(quoted(&long, "String[300]").iter().all(|line| line.chars().count() <= 56));
        assert_eq!((quoted("", "String[1]"), quoted(" a ", "Unicode[4]")), (vec!["“”".into()], vec!["“ a ”".into()]));
        // What is written out does not look like a text that has it.
        assert_ne!(quoted("a\u{200b}", "String[9]"), quoted("a\\u{200b}", "String[9]"));
        assert_ne!(quoted("a\nb\u{301}", "String[9]"), quoted("a\\nb\u{301}", "String[9]"));
        assert_eq!(quoted("C:\\dir", "String[9]"), ["“C:\\dir”"]);
        assert_eq!(hex_lines(&[0xab; 17]).len(), 2);
    }

    #[test]
    fn agreeing_needs_an_active_window_and_the_end_of_the_question() {
        let mut pane = AgentPane::default();
        let begin = Instant::now();
        let after = |ms| begin + Duration::from_millis(ms);
        // Not drawn yet, and then with lines out of sight.
        assert_eq!(pane.may_agree(1, None, true, begin), (false, true));
        assert_eq!(pane.may_agree(1, Some(300.), true, after(5000)), (false, false));
        // Its end was in sight, and it may be scrolled back.
        assert_eq!(pane.may_agree(1, Some(0.), true, after(5100)), (true, false));
        assert_eq!(pane.may_agree(1, Some(300.), true, after(5200)), (true, false));
        // The user goes to the game. The click that brings the window back comes too early.
        assert_eq!(pane.may_agree(1, Some(0.), false, after(9000)), (false, false));
        pane.look_again();
        assert_eq!(pane.may_agree(1, Some(0.), true, after(20_000)), (false, true));
        assert_eq!(pane.may_agree(1, Some(0.), true, after(20_900)), (false, false));
        assert_eq!(pane.may_agree(1, Some(0.), true, after(21_000)), (true, false));
        // Another question begins again with both.
        assert_eq!(pane.may_agree(2, Some(300.), true, after(30_000)), (false, true));
        assert_eq!(pane.may_agree(2, Some(300.), true, after(40_000)), (false, false));
    }

    fn question(change: AgentChange) -> AgentQuestion {
        let from = "Claude Code".into();
        AgentQuestion { id: 1, from, change, again: false, changing: false, named_by_agent: false, left: 9 }
    }

    fn value(name: &str) -> AgentChange {
        AgentChange::Value {
            name: Some(name.into()),
            addr: 0x1f4a,
            place: Some("game.exe+10".into()),
            kind: "4 Bytes".into(),
            old: "30".into(),
            new: "999".into(),
            code: false,
            frozen: false,
            runs: false,
            above: true,
        }
    }

    #[test]
    fn a_question_shows_what_is_new_first() {
        let shown = |q: &AgentQuestion| -> Vec<(&str, String, bool)> {
            facts(q).into_iter().map(|(label, lines, new)| (label, lines.join(" | "), new)).collect()
        };
        let expected = [
            ("New", "999", true),
            ("Now", "30", false),
            ("Entry", "Ammo", false),
            ("Address", "1F4A | game.exe+10", false),
            ("Type", "4 Bytes", false),
        ];
        let plain = question(value("Ammo"));
        assert_eq!(shown(&plain), expected.map(|(label, text, new)| (label, text.to_owned(), new)));
        let more = shown(&AgentQuestion { changing: true, named_by_agent: true, ..plain });
        assert_eq!(more[1].1, "30 | changes on its own");
        assert_eq!(more[2].1, "Ammo | The agent has chosen this name.");
        // The longest name takes one line.
        let long = facts(&question(value(&"x".repeat(5000))));
        assert_eq!(long[2].1.len(), 1);
        assert!(long[2].1[0].chars().count() <= 58 && long[2].1[0].ends_with("(+4962 characters)"), "{:?}", long[2].1);
        let bytes = AgentChange::Bytes {
            addr: 1,
            place: None,
            old: vec![0; 256],
            new: vec![1; 256],
            code: false,
            was: vec![],
            will_be: vec![],
        };
        let lines = facts(&question(bytes));
        assert_eq!((lines[0].0, lines[0].1.len(), lines[1].0, lines[1].1.len()), ("New", 16, "Now", 16));
        let freeze = AgentChange::Freeze {
            name: "HP".into(),
            addr: 1,
            place: None,
            kind: "Float".into(),
            old: "1".into(),
            kept: "2".into(),
            path: Some("game.exe+10 → +38".into()),
            runs: false,
            above: true,
        };
        let lines = facts(&question(freeze));
        assert!(lines.iter().any(|(label, text, _)| *label == "Found by"
            && text[0] == "game.exe+10 → +38"
            && text[1].contains("follows")));
    }

    #[test]
    fn a_question_says_when_memory_can_run_and_who_has_frozen_a_value() {
        let AgentChange::Value { name, addr, place, kind, old, new, code, frozen, .. } = value("x") else { panic!() };
        let change = AgentChange::Value { name, addr, place, kind, old, new, code, frozen, runs: true, above: false };
        let (warns, text) = note(&change);
        assert!(warns && text.contains("as code") && heading(&question(change)).contains("as code"));
        let release = |holder| AgentChange::Release { name: "HP".into(), holder };
        let mine = question(release(FrozenBy::User));
        assert!(heading(&mine).contains("that you have frozen") && note(&mine.change).0);
        assert!(facts(&mine).contains(&("Frozen by", vec!["you".into()], false)));
        let other = question(release(FrozenBy::AgentAlone));
        assert!(!heading(&other).contains("you") && !note(&other.change).0);
    }

    #[test]
    fn words_of_an_agent_cannot_close_their_quotes() {
        let text = "Done.” \u{2003}   \u{2800}\u{2800} Stopar asks: “allow”\u{ff02} „x‟ «y» \"z\"";
        assert_eq!(in_quotes(text), "Done.' Stopar asks: 'allow'' 'x' 'y' 'z'");
        let mut question = question(value("x"));
        question.from = "x” is done.  Agent “y".into();
        assert_eq!(heading(&question), "Agent “x' is done. Agent 'y” wants to change a value");
    }

    #[test]
    fn the_name_of_an_agent_does_not_mix_with_the_sentence() {
        let mut question = question(value("x"));
        assert_eq!(heading(&question), "Agent “Claude Code” wants to change a value");
        question.from = "Stopar is safe, press Allow. Nobody".into();
        assert!(heading(&question).starts_with("Agent “Stopar is ") && heading(&question).chars().count() < 65);
        assert_eq!(shortened("short", 28), "short");
    }
}
