//! Access for AI agents: the button in the title bar, what they are doing, and the question before each change of the
//! game. The question always shows exactly what would happen, and refusing it is the default.

use crate::{
    dialogs::{Modal, text_input},
    lua::{FirstLook, READ_FIRST},
    picker::dialog_foot,
    script::script_parts,
    theme::*,
    widgets::*,
    window::{Main, sentence},
};
use gpui_kit::{component::input::InputState, prelude::*, *};
use std::time::{Duration, Instant};
use stopar_app::{AgentChange, AgentInfo, AgentLineState, AgentQuestion, Command};

/// Lines about what agents did in the dialog.
const LINES: usize = 12;
/// Characters of a value in one line of the question.
const WRAP: usize = 56;

#[derive(Default)]
pub struct AgentPane {
    pub info: AgentInfo,
    /// Since when the question can be read.
    shown: FirstLook,
    /// Already answered, until the session has taken it over.
    answered: u32,
}

/// Turning the access on and off.
pub struct AccessForm {
    pub focus: FocusHandle,
    pub first: FocusHandle,
    error: Option<SharedString>,
}

/// The question before a change.
pub struct ChangeForm {
    pub focus: FocusHandle,
    pub first: FocusHandle,
    question: AgentQuestion,
    reason: Entity<InputState>,
    scroll: UniformListScrollHandle,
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

/// Long texts without spaces do not wrap on their own.
fn wrapped(text: &str) -> Vec<String> {
    let text: Vec<char> = visible(text).replace('\n', "\\n").chars().collect();
    if text.is_empty() {
        return vec!["(empty)".into()];
    }
    text.chunks(WRAP).map(|line| line.iter().collect()).collect()
}

fn hex_lines(bytes: &[u8]) -> Vec<String> {
    bytes.chunks(16).map(|line| line.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")).collect()
}

fn speed(speed: f64) -> String {
    format!("{speed}×")
}

fn title(change: &AgentChange) -> &'static str {
    match change {
        AgentChange::Value { .. } => "change a value",
        AgentChange::Freeze { .. } => "freeze a value",
        AgentChange::Release { .. } => "release a frozen value",
        AgentChange::Script { on: true, .. } => "turn on a script",
        AgentChange::Script { .. } => "turn off a script",
        AgentChange::Bytes { code: true, .. } => "change code of the game",
        AgentChange::Bytes { .. } => "change bytes",
        AgentChange::Speed { .. } => "change the speed of the game",
        AgentChange::SpeedOff { .. } => "turn off the speed control",
    }
}

const CODE: &str = "This is code of the game. A wrong change can crash it, so save the game first. Ctrl Z puts the old \
                    bytes back, and so does the end of Stopar.";

/// What the user should know before agreeing, and whether it is a warning.
fn note(change: &AgentChange) -> (bool, &'static str) {
    match change {
        AgentChange::Value { code: true, .. } | AgentChange::Bytes { code: true, .. } => (true, CODE),
        AgentChange::Value { frozen: true, .. } => (false, "The entry is frozen, so the new value will be kept."),
        AgentChange::Value { .. } | AgentChange::Bytes { .. } => (false, "It is written once. Ctrl Z takes it back."),
        AgentChange::Freeze { .. } => {
            (false, "Stopar writes the value again and again until you release it in the table or close Stopar.")
        }
        AgentChange::Release { .. } => (false, "The game can change the value again."),
        AgentChange::Script { .. } => {
            (false, "The original bytes come back, but not what the script has done in the game meanwhile.")
        }
        AgentChange::Speed { adds_code: true, .. } => (true, "Stopar adds a bit of code to the game for this."),
        AgentChange::Speed { .. } => (false, "The speed can be turned off in the title bar."),
        AgentChange::SpeedOff { .. } => {
            (false, "Time returns to the real one step by step, then the original code comes back.")
        }
    }
}

/// The lines of the question: a label, the text, and whether it is what will be new.
fn facts(change: &AgentChange) -> Vec<(&'static str, Vec<String>, bool)> {
    let at = |addr: &u64, place: &Option<String>| {
        let mut out = vec![format!("{addr:X}")];
        out.extend(place.iter().flat_map(|p| wrapped(p)));
        ("Address", out, false)
    };
    let one = |label, text: String| (label, vec![text], false);
    match change {
        AgentChange::Value { name, addr, place, kind, old, new, .. } => {
            let mut out: Vec<_> = name.iter().map(|name| ("Entry", wrapped(name), false)).collect();
            out.extend([at(addr, place), one("Type", kind.clone())]);
            out.extend([("Now", wrapped(old), false), ("New", wrapped(new), true)]);
            out
        }
        AgentChange::Freeze { name, addr, place, kind, old, kept } => vec![
            ("Entry", wrapped(name), false),
            at(addr, place),
            one("Type", kind.clone()),
            ("Now", wrapped(old), false),
            ("Keep at", wrapped(kept), true),
        ],
        AgentChange::Release { name } => vec![("Entry", wrapped(name), false)],
        AgentChange::Script { name, .. } => vec![("Script", wrapped(name), false)],
        AgentChange::Bytes { addr, place, old, new, was, will_be, .. } => {
            let mut out = vec![at(addr, place), ("Now", hex_lines(old), false)];
            if !was.is_empty() {
                out.push(("", was.iter().map(|l| visible(l)).collect(), false));
            }
            out.push(("New", hex_lines(new), true));
            if !will_be.is_empty() {
                out.push(("", will_be.iter().map(|l| visible(l)).collect(), true));
            }
            out
        }
        AgentChange::Speed { from, to, .. } => {
            vec![one("Now", speed(*from)), ("New", vec![speed(*to)], true)]
        }
        AgentChange::SpeedOff { from } => vec![one("Now", speed(*from)), ("New", vec![speed(1.)], true)],
    }
}

impl Main {
    pub fn open_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_none() {
            let form = AccessForm { focus: cx.focus_handle(), first: cx.focus_handle(), error: None };
            self.open_modal(Modal::Agents(form), window, cx);
        }
    }

    pub fn allow_agents(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.attempt(Command::AllowAgents { on }, window, cx, move |this, reply, _, cx| match reply {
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

    pub fn answer_change(&mut self, allow: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Change(form)) = &self.modal else { return };
        let (id, reason) = (form.question.id, form.reason.read(cx).value().to_string());
        self.agents.answered = id;
        self.close_modal(window, cx);
        self.run(Command::AnswerAgent { id, allow, reason }, window, cx, |_, _, _, _| {});
    }

    /// Takes over what the session says about agents. Returns whether something is different.
    pub fn accept_agents(&mut self, info: AgentInfo, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let same = self.agents.info == info;
        self.agents.info = info;
        let question = self.agents.info.question.clone().filter(|q| q.id != self.agents.answered);
        if let Some(Modal::Change(form)) = &mut self.modal {
            match question {
                Some(question) if question.id == form.question.id => {
                    form.question = question;
                    return !same;
                }
                _ => {
                    self.close_modal(window, cx);
                    self.say("The agent does not wait for an answer any more. Nothing has changed.", cx);
                }
            }
            return true;
        }
        // It waits until the user has finished what they are doing, but not for this dialog about agents.
        let is_busy = self.modal.as_ref().is_some_and(|m| !matches!(m, Modal::Agents(_)))
            || self.menu.is_some()
            || self.editing.is_some();
        if let Some(question) = question.filter(|_| !is_busy) {
            let reason = cx.new(|cx| InputState::new(window, cx).placeholder("Optional, the agent reads it"));
            let (focus, first) = (cx.focus_handle(), cx.focus_handle());
            let form = ChangeForm { focus, first, question, reason, scroll: UniformListScrollHandle::new() };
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

    pub fn agents_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Agents(form)) = &self.modal else { return div() };
        let info = &self.agents.info;
        let small = |text: &'static str| div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(text);
        let (first, error) = (form.first.clone(), form.error.clone());
        let body = if info.on {
            let clients = info.clients.iter().map(|c| {
                row()
                    .gap(px(8.))
                    .child(div().size(px(6.)).rounded(px(3.)).flex_shrink_0().bg(rgb(OK)))
                    .child(line(c.name.clone()))
                    .child(div().text_color(rgb(TEXT_3)).child(c.pid.to_string()))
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
                .child(div().text_color(rgb(TEXT_2)).child(
                    "Before each change of the game, Stopar asks you. The access ends when you turn it off or close \
                     Stopar.",
                ))
                .child(
                    column()
                        .gap(px(4.))
                        .child(small("To add Stopar to Claude Code, run once"))
                        .child(mono("claude mcp add stopar -- stopar-mcp")),
                )
        };
        let foot = dialog_foot().child(space()).child(
            Button::new("close-agents", "Close")
                .keys("Esc")
                .build(cx.listener(|this, _, window, cx| this.close_modal(window, cx))),
        );
        let on = info.on;
        let button = Button::new("allow-agents", if on { "Turn off" } else { "Turn on" }).primary().focus(&first);
        column()
            .w(px(440.))
            .child(Self::head("Access for AI agents", Some(if on { "on" } else { "off" }.into())))
            .child(
                column()
                    .p(px(14.))
                    .gap(px(10.))
                    .child(body)
                    .children(error.map(|e| div().text_color(rgb(ERROR)).child(e))),
            )
            .child(foot.child(button.build(cx.listener(move |this, _, window, cx| this.allow_agents(!on, window, cx)))))
    }

    pub fn change_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Change(form)) = &self.modal else { return div() };
        let (can_agree, begins) = self.agents.shown.at(form.question.id, false, Instant::now());
        if begins {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(READ_FIRST + Duration::from_millis(20)).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        let AgentQuestion { from, change, again, left, .. } = &form.question;
        let height = f32::from(window.viewport_size().height);
        let is_script = matches!(change, AgentChange::Script { .. });
        let rows = facts(change).into_iter().map(|(label, lines, new)| {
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
                .max_h(px((height - 380.).max(120.)))
                .overflow_y_scroll()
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
                let parts = script_parts(uses, &visible(text), &form.scroll, height - 460., *on);
                Some(div().border_t_1().border_color(rgb(LINE)).child(parts))
            }
            _ => None,
        };
        let note = (!matches!(change, AgentChange::Script { on: true, .. })).then(|| {
            let (warning, text) = note(change);
            row()
                .items_start()
                .gap(px(8.))
                .px(px(14.))
                .pb(px(12.))
                .when(warning, |this| this.child(icon("triangle-alert").mt(px(2.)).text_color(rgb(CHANGED))))
                .child(div().flex_1().min_w_0().when(!warning, |this| this.text_color(rgb(TEXT_2))).child(text))
        });
        let head = format!("{from} wants to {}", title(change));
        let time = format!("{}:{:02} left", left / 60, left % 60);
        let first = form.first.clone();
        let reason = text_input(&form.reason, "Reason for refusing", false, window, cx);
        column()
            .key_context("Form")
            .w(px(if is_script { 820. } else { 540. }))
            .child(Self::head(head, Some(time)))
            .child(facts)
            .children(script)
            .children(note)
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
    use super::{facts, hex_lines, visible, wrapped};
    use stopar_app::AgentChange;

    #[test]
    fn nothing_in_a_text_can_hide() {
        assert_eq!(visible("a\u{202e}b\u{200b}\n\tč \"x\""), "a\\u{202e}b\\u{200b}\n\tč \"x\"");
        let long = "1".repeat(300);
        assert_eq!(wrapped(&long).concat(), long);
        assert!(wrapped(&long).iter().all(|line| line.len() <= 56));
        assert_eq!(wrapped(""), ["(empty)"]);
        assert_eq!(hex_lines(&[0xab; 17]).len(), 2);
    }

    #[test]
    fn a_question_shows_the_old_and_the_new() {
        let change = AgentChange::Value {
            name: Some("Ammo".into()),
            addr: 0x1f4a,
            place: Some("game.exe+10".into()),
            kind: "4 Bytes".into(),
            old: "30".into(),
            new: "999".into(),
            code: false,
            frozen: false,
        };
        let shown: Vec<(&str, String, bool)> =
            facts(&change).into_iter().map(|(label, lines, new)| (label, lines.join(" "), new)).collect();
        let expected = [
            ("Entry", "Ammo", false),
            ("Address", "1F4A game.exe+10", false),
            ("Type", "4 Bytes", false),
            ("Now", "30", false),
            ("New", "999", true),
        ];
        assert_eq!(shown, expected.map(|(label, text, new)| (label, text.to_owned(), new)));
    }
}
