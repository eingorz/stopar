//! The speed of time in the game: the button in the title bar and its dialog.

use crate::{
    dialogs::{Modal, focus_all, text_input},
    picker::dialog_foot,
    theme::*,
    widgets::*,
    window::{Main, sentence},
};
use gpui_kit::{component::input::InputState, prelude::*, *};
use std::time::Duration;
use stopar_app::{Command, Heard, SPEEDS, SpeedInfo, SpeedState};

/// Offered at once, and the steps of the shortcuts.
const QUICK: [(f64, &str, &str); 5] = [
    (0.25, "speed-0.25", "0.25×"),
    (0.5, "speed-0.5", "0.5×"),
    (1., "speed-1", "1×"),
    (2., "speed-2", "2×"),
    (5., "speed-5", "5×"),
];

pub struct SpeedForm {
    pub focus: FocusHandle,
    input: Entity<InputState>,
    error: Option<SharedString>,
}

/// `1.00×`, or as many places as a small speed needs.
fn times(speed: f64) -> String {
    let short = format!("{speed:.2}");
    let same = short.parse::<f64>().is_ok_and(|s| (s - speed).abs() < 1e-9);
    if same { format!("{short}×") } else { format!("{speed:.3}×") }
}

fn lasting(time: Duration) -> String {
    match time.as_secs() {
        s if s < 60 => format!("{} s", s + 1),
        s if s < 3600 => format!("{} min", s.div_ceil(60)),
        s => format!("{:.1} h", s as f64 / 3600.),
    }
}

/// A speed as people write it.
fn parse(text: &str) -> Result<f64, SharedString> {
    let text = text.trim().trim_end_matches(['×', 'x', 'X']).trim_end().replace(',', ".");
    let speed = match text.strip_suffix('%') {
        Some(percent) => percent.trim_end().parse::<f64>().map(|p| p / 100.),
        None => text.parse::<f64>(),
    };
    match speed {
        Ok(speed) if SPEEDS.contains(&speed) => Ok(speed),
        Ok(_) => Err(format!("The speed can be from {} to {}.", SPEEDS.start(), SPEEDS.end()).into()),
        Err(_) => Err("Type a number, for example 1.5.".into()),
    }
}

impl Main {
    /// Distance of the dialog from the right edge, so that it hangs under the button.
    pub fn speed_place(window: &Window) -> Pixels {
        let frame = if matches!(window.window_decorations(), Decorations::Client { .. }) { 100. } else { 0. };
        px(if window.viewport_size().width < NARROW { 50. } else { 288. } + frame)
    }

    fn turning_off(&self) -> bool {
        matches!(self.speed.state, SpeedState::Returning { .. } | SpeedState::Listening)
    }

    fn can_set_speed(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.running)
    }

    pub fn open_speed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || !self.can_set_speed() {
            return;
        }
        let now = self.speed.speed.to_string();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(now));
        let form = SpeedForm { focus: cx.focus_handle(), input: input.clone(), error: None };
        self.open_modal(Modal::Speed(form), window, cx);
        focus_all(&input, window, cx);
    }

    /// The speed typed into the dialog.
    pub fn set_typed_speed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Speed(form)) = &mut self.modal else { return };
        match parse(&form.input.read(cx).value()) {
            Ok(speed) => self.set_speed(speed, window, cx),
            Err(e) => {
                form.error = Some(e);
                cx.notify();
            }
        }
    }

    pub fn set_speed(&mut self, speed: f64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_set_speed() {
            return;
        }
        self.change_speed(Command::SetSpeed { speed }, window, cx);
        if let Some(Modal::Speed(form)) = &self.modal {
            form.input.clone().update(cx, |input, cx| input.set_value(speed.to_string(), window, cx));
        }
    }

    pub fn stop_speed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.change_speed(Command::StopSpeed, window, cx);
    }

    fn change_speed(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        self.attempt(command, window, cx, |this, reply, _, cx| {
            let error = reply.err().map(|e| sentence(&e.to_string()));
            match (&mut this.modal, error) {
                (Some(Modal::Speed(form)), error) => form.error = error.map(Into::into),
                (_, Some(error)) => this.warn(error, cx),
                _ => {}
            }
        });
    }

    /// The next speed that is offered in this direction.
    pub fn step_speed(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.speed.speed;
        let mut all = QUICK.iter().map(|(speed, ..)| *speed);
        let next = if up { all.find(|s| *s > now) } else { all.rev().find(|s| *s < now) };
        if let Some(speed) = next {
            self.set_speed(speed, window, cx);
        }
    }

    /// Takes over what the session says. Tells once when the speed has no effect.
    pub fn accept_speed(&mut self, speed: SpeedInfo, cx: &mut Context<Self>) -> bool {
        // How far time is changes all the time, and only the dialog shows it.
        let shown = matches!(self.modal, Some(Modal::Speed(_))) || matches!(speed.state, SpeedState::Returning { .. });
        let same =
            self.speed.state == speed.state && self.speed.speed == speed.speed && self.speed.heard == speed.heard;
        let deaf = speed.heard == Heard::Never && self.speed.heard != Heard::Never;
        let problem = speed.problem.as_ref().filter(|p| self.speed.problem.as_ref() != Some(p)).cloned();
        self.speed = speed;
        if let Some(problem) = problem {
            self.warn(sentence(&problem), cx);
        } else if deaf && !matches!(self.modal, Some(Modal::Speed(_))) {
            self.warn(DEAF, cx);
        }
        shown || !same
    }

    /// `short` leaves out the word, for a window without much room.
    pub fn speed_button(&self, short: bool, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.at_start() {
            return None;
        }
        let enabled = self.can_set_speed();
        let speed = &self.speed;
        let returning = self.turning_off();
        let changed = enabled && (speed.speed != 1. || returning);
        let (text, value) = match () {
            () if changed => (CHANGED, CHANGED),
            () if enabled => (TEXT_2, TEXT_2),
            () => (DISABLED, DISABLED),
        };
        let shown = match speed.state {
            _ if !enabled => times(1.),
            SpeedState::Returning { left } => format!("off in {}", lasting(left)),
            SpeedState::Listening => "turning off".into(),
            _ => times(speed.speed),
        };
        let label = format!("Speed {shown}");
        let button = row()
            .id("speed")
            .role(Role::Button)
            .aria_label(label)
            .flex_shrink_0()
            .h(px(28.))
            .px(px(8.))
            .gap(px(7.))
            .border_1()
            .border_color(if changed { Rgba { a: 0.45, ..rgb(CHANGED) } } else { transparent() })
            .rounded(px(5.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(text))
            .whitespace_nowrap()
            .when(changed, |this| this.bg(Rgba { a: 0.08, ..rgb(CHANGED) }))
            .child(
                icon(if speed.heard == Heard::Never && changed { "triangle-alert" } else { "gauge" })
                    .text_color(rgb(text)),
            )
            .when(!short, |this| this.child("Speed"))
            .child(mono(shown).text_color(rgb(value)))
            .when(enabled, |this| {
                this.hover(|s| s.bg(rgb(RAISED)))
                    .when(self.tab(), |this| this.tab_index(0).focus_visible(|s| s.shadow(ring())))
                    .on_click(cx.listener(|this, _, window, cx| this.open_speed(window, cx)))
            });
        Some(div().flex_shrink_0().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(button))
    }

    pub fn speed_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Speed(form)) = &self.modal else { return div() };
        let now = self.speed.speed;
        let on = self.speed.state != SpeedState::Off;
        let title = match self.speed.state {
            SpeedState::Returning { .. } | SpeedState::Listening => "turning off".into(),
            _ => times(now),
        };
        let quick = QUICK.iter().map(|(speed, id, label)| {
            let chosen = *speed == now && !self.turning_off();
            let speed = *speed;
            row()
                .id(*id)
                .role(Role::RadioButton)
                .aria_label(*label)
                .flex_1()
                .h(px(30.))
                .justify_center()
                .border_1()
                .border_color(rgb(if chosen { ACCENT } else { LINE_STRONG }))
                .rounded(px(5.))
                .bg(rgb(if chosen { SELECTED } else { RAISED }))
                .hover(|s| s.border_color(rgb(BOX_LINE)))
                .tab_index(0)
                .focus_visible(|s| s.shadow(ring()))
                .child(mono(*label))
                .on_click(cx.listener(move |this, _, window, cx| this.set_speed(speed, window, cx)))
        });
        let (symbol, color, text) = self.speed_state();
        let state = row()
            .items_start()
            .gap(px(8.))
            .child(icon(symbol).mt(px(2.)).text_color(rgb(color)))
            .child(div().flex_1().min_w_0().text_color(rgb(TEXT_2)).child(text));
        let ahead = self.speed.ahead;
        let distance = (on && ahead.abs() >= 0.1 && self.speed.heard == Heard::Yes).then(|| {
            let way = if ahead > 0. { "ahead of" } else { "behind" };
            format!("The time of the game is {:.1} s {way} the real one.", ahead.abs())
        });
        let input = text_input(&form.input, "Speed", true, window, cx)
            .w(px(110.))
            .child(div().flex_shrink_0().text_color(rgb(TEXT_3)).child("×"));
        let range = format!("{} to {}", SPEEDS.start(), SPEEDS.end());
        let error = form.error.clone();
        column()
            .key_context("Form")
            .w(px(440.))
            .child(Self::head("Speed of the game", Some(title)))
            .child(
                column()
                    .p(px(14.))
                    .gap(px(12.))
                    .child(row().gap(px(6.)).children(quick))
                    .child(
                        row()
                            .gap(px(10.))
                            .child(input)
                            .child(div().text_color(rgb(TEXT_3)).child(range))
                            .child(space())
                            .child(
                                Button::new("set-speed", "Set")
                                    .primary()
                                    .keys("Enter")
                                    .build(cx.listener(|this, _, window, cx| this.set_typed_speed(window, cx))),
                            ),
                    )
                    .children(error.map(|e| div().text_color(rgb(ERROR)).child(e)))
                    .child(state)
                    .children(distance.map(|text| div().pl(px(22.)).text_color(rgb(TEXT_3)).child(text))),
            )
            .child(
                dialog_foot()
                    .child(
                        Button::new("stop-speed", "Turn off")
                            .ghost()
                            .enabled(self.speed.state == SpeedState::On)
                            .build(cx.listener(|this, _, window, cx| this.stop_speed(window, cx))),
                    )
                    .child(space())
                    .child(
                        Button::new("close-speed", "Close")
                            .keys("Esc")
                            .build(cx.listener(|this, _, window, cx| this.close_modal(window, cx))),
                    ),
            )
    }

    /// What is going on, with an icon and its color.
    fn speed_state(&self) -> (&'static str, u32, String) {
        let speed = &self.speed;
        match (speed.state, speed.heard) {
            (SpeedState::Off, _) => (
                "gauge",
                TEXT_3,
                "Stopar adds a bit of code to the game for this. Sound, and time from a server, keep their pace."
                    .into(),
            ),
            (SpeedState::Returning { left }, _) => {
                let how = if speed.ahead > 0. { "half" } else { "twice" };
                let text = format!(
                    "Time returns to the real one at {how} the speed, another {}. Then the original code comes back.",
                    lasting(left)
                );
                ("undo-2", CHANGED, text)
            }
            (SpeedState::Listening, _) => ("undo-2", CHANGED, LISTENING.into()),
            (SpeedState::On, Heard::Never) => ("triangle-alert", CHANGED, DEAF.into()),
            (SpeedState::On, Heard::Waiting) => ("gauge", TEXT_3, "Waiting for the game to ask for the time.".into()),
            (SpeedState::On, Heard::Yes) => {
                let off = match speed.ahead {
                    ahead if ahead.abs() < 0.1 => String::new(),
                    // While it returns, half a second is gained in each one, or a whole one.
                    ahead => {
                        let time = Duration::from_secs_f64(if ahead > 0. { 2. * ahead } else { -ahead });
                        format!(" Turning it off takes {}, so that time does not jump.", lasting(time))
                    }
                };
                ("check", OK, format!("The game asks for the time and gets the changed one.{off}"))
            }
        }
    }
}

const LISTENING: &str = "Waiting for the game to ask for the time once more. Only then is it certain that time will not \
                         jump, and the original code comes back. If the game is paused, let it run.";
const DEAF: &str = "The game does not ask the system for the time, so the speed has no effect. It may read the counter \
                    of the processor itself or take its time from a server.";

#[cfg(test)]
mod tests {
    use super::{lasting, parse, times};
    use std::time::Duration;

    #[test]
    fn speeds_are_read_as_people_write_them() {
        for (text, speed) in [("2", 2.), (" 0,5 ", 0.5), ("1.5×", 1.5), ("3x", 3.), ("150 %", 1.5), ("10", 10.)] {
            assert_eq!(parse(text), Ok(speed), "{text}");
        }
        for text in ["", "fast", "0", "0.09", "10.1", "-1", "nan", "inf", "1e9"] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn speeds_and_times_are_short() {
        assert_eq!((times(1.), times(0.25), times(0.125)), ("1.00×".into(), "0.25×".into(), "0.125×".into()));
        assert_eq!(lasting(Duration::from_millis(300)), "1 s");
        assert_eq!(
            (lasting(Duration::from_secs(61)), lasting(Duration::from_secs(5400))),
            ("2 min".into(), "1.5 h".into())
        );
    }
}
