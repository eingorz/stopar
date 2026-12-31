//! Lua scripts of the table: the question before they run, their state with Stop, their output, and messages they
//! show. A script never draws anything itself, and what it says is always marked as coming from a script.

use crate::{
    dialogs::Modal,
    keys::{Combination, Grabber, Reach},
    picker::dialog_foot,
    script::{MAX_COLORED, color, numbered},
    table::file_name,
    theme::*,
    widgets::*,
    window::{Main, View, sentence},
};
use gpui_kit::{prelude::*, *};
use std::ops::Range;
use stopar_app::{
    Ability, Command, Key, LineKind, LuaInfo, LuaKeys, LuaMessage, LuaQuestion, LuaState, LuaToken, LuaUses, Origin,
    Reply, is_lua_function, lua_tokens, paint,
};

/// Most lines of the output that are in sight below the address table.
const OUTPUT: usize = 6;
const LINE_HEIGHT: f32 = 19.;

#[derive(Default)]
pub struct LuaPane {
    pub info: LuaInfo,
    /// The user has closed the output. It comes back with the next error, or by a click on the state.
    hidden: bool,
    scroll: UniformListScrollHandle,
    grabber: Option<Grabber>,
    /// Keys that another program has taken, or that this keyboard does not have.
    taken: Vec<u32>,
    reach: Option<Reach>,
}

/// The question before Lua of a table runs.
pub struct LuaConsent {
    pub focus: FocusHandle,
    pub first: FocusHandle,
    pub question: LuaQuestion,
    pub remember: bool,
    /// Which of the scripts is on the right.
    shown: usize,
    scroll: UniformListScrollHandle,
    /// The entry to turn on once Lua runs.
    then: Option<Key>,
}

fn title(ability: Ability) -> &'static str {
    match ability {
        Ability::Read => "Reads game memory",
        Ability::Write => "Writes game memory",
        Ability::Code => "Adds code to the game",
        Ability::Speed => "Changes the speed of the game",
        Ability::Toggle => "Turns entries of the table on and off",
        Ability::Table => "Uses and changes the table",
        Ability::Search => "Searches game memory",
        Ability::Names => "Looks up and names addresses",
        Ability::Process => "Attaches to a process",
        Ability::Repeat => "Runs repeatedly",
        Ability::Keys => "Reacts to keys",
        Ability::Messages => "Shows messages",
    }
}

/// The list on the left of the question: what scripts do, with the names that say so.
fn uses_shown(uses: &LuaUses) -> Vec<(&'static str, Vec<String>)> {
    let names = |a| uses.abilities.get(&a).cloned();
    let mut out = Vec::new();
    // Code comes first, because nothing limits it.
    out.extend(names(Ability::Code).map(|n| (title(Ability::Code), n)));
    match (names(Ability::Read), names(Ability::Write)) {
        (Some(mut read), Some(write)) => {
            read.extend(write.into_iter().filter(|w| !uses.abilities[&Ability::Read].contains(w)));
            out.push(("Reads and writes game memory", read));
        }
        (read, write) => {
            out.extend(read.map(|n| (title(Ability::Read), n)));
            out.extend(write.map(|n| (title(Ability::Write), n)));
        }
    }
    let rest = Ability::ALL.into_iter().filter(|a| ![Ability::Code, Ability::Read, Ability::Write].contains(a));
    out.extend(rest.filter_map(|a| Some((title(a), names(a)?))));
    out
}

/// What scripts may do besides, when they make names only while they run.
fn possible(uses: &LuaUses) -> Vec<&'static str> {
    if uses.hidden.is_empty() {
        return Vec::new();
    }
    let mut missing: Vec<Ability> = Ability::ALL.into_iter().filter(|a| !uses.abilities.contains_key(a)).collect();
    missing.sort_by_key(|a| *a != Ability::Code);
    missing.into_iter().map(title).collect()
}

/// Known functions and comments; in an entry also the commands of Auto Assembler.
fn colors(text: &str, entry: bool) -> Vec<(Range<usize>, u32)> {
    if text.len() > MAX_COLORED {
        return Vec::new();
    }
    let mut out: Vec<(Range<usize>, u32)> =
        if entry { paint(text).into_iter().map(|(range, p)| (range, color(p))).collect() } else { Vec::new() };
    for (range, token) in lua_tokens(text) {
        let color = match token {
            LuaToken::Name if is_lua_function(&text[range.clone()]) => ACCENT,
            LuaToken::Comment if !entry => TEXT_3,
            _ => continue,
        };
        if !out.iter().any(|(r, _)| r.start < range.end && range.start < r.end) {
            out.push((range, color));
        }
    }
    out.sort_by_key(|(range, _)| range.start);
    out
}

fn button_name(button: u8) -> &'static str {
    const NAMES: [&str; 12] =
        ["Yes", "No", "OK", "Cancel", "Abort", "Retry", "Ignore", "All", "No to all", "Yes to all", "Help", "Close"];
    NAMES.get(usize::from(button)).copied().unwrap_or("OK")
}

impl Main {
    pub fn lua_runs(&self) -> bool {
        self.lua.info.state != LuaState::Off
    }

    /// Asks before Lua of the open table runs, unless the user has allowed exactly this content before.
    pub fn ask_lua(&mut self, then: Option<Key>, window: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::LuaQuestion, window, cx, move |this, reply, window, cx| {
            let Reply::Question(question) = reply else { return };
            if question.scripts.is_empty() {
                return;
            }
            if question.remembered {
                this.run_lua(question.mark, true, then, window, cx);
                return;
            }
            let consent = LuaConsent {
                focus: cx.focus_handle(),
                first: cx.focus_handle(),
                question: *question,
                remember: false,
                shown: 0,
                scroll: UniformListScrollHandle::new(),
                then,
            };
            this.open_modal(Modal::Lua(consent), window, cx);
        });
    }

    fn run_lua(
        &mut self,
        mark: String,
        remember: bool,
        then: Option<Key>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lua.hidden = false;
        self.run(Command::RunLua { mark, remember }, window, cx, move |this, _, window, cx| {
            if let Some(key) = then {
                this.toggle_script(key, window, cx);
            }
        });
    }

    fn allow_lua(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Lua(consent)) = &self.modal else { return };
        let (mark, remember, then) = (consent.question.mark.clone(), consent.remember, consent.then);
        self.close_modal(window, cx);
        self.run_lua(mark, remember, then, window, cx);
    }

    pub fn stop_lua(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::StopLua, window, cx, |this, _, _, cx| {
            this.say("Lua is stopped, with all that it held in the game.", cx);
        });
    }

    /// Takes over what the session says about Lua. Returns whether something is different.
    pub fn accept_lua(&mut self, info: LuaInfo, _: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.lua.info == info {
            return false;
        }
        let errors = |i: &LuaInfo| i.lines.iter().filter(|l| l.kind == LineKind::Error).count();
        let failed = errors(&info) > errors(&self.lua.info);
        if self.lua.info.keys != info.keys {
            self.watch_keys(&info.keys, cx);
        }
        let more = self.lua.info.lines != info.lines;
        self.lua.info = info;
        if more {
            let last = self.lua.info.lines.len().saturating_sub(1);
            self.lua.scroll.scroll_to_item(last, ScrollStrategy::Bottom);
        }
        if failed {
            self.lua.hidden = false;
            // The output is only below the address table.
            if self.view != View::Scan
                && let Some(line) = self.lua.info.lines.iter().rev().find(|l| l.kind == LineKind::Error)
            {
                let text = format!("Lua: {}", sentence(&line.text));
                self.warn(text, cx);
            }
        }
        true
    }

    // Keys

    fn watch_keys(&mut self, keys: &[LuaKeys], cx: &mut Context<Self>) {
        self.lua.taken.clear();
        if keys.is_empty() {
            self.lua.grabber = None;
            return;
        }
        let native = !cx.compositor_name().eq_ignore_ascii_case("wayland");
        if self.lua.grabber.is_none() {
            let worker = self.worker.sender();
            let press = move |id| worker.send(Origin::User, Command::PressHotkey { id }, |_| {});
            self.lua.grabber = Grabber::start(Box::new(press));
        }
        self.lua.reach = Some(match &self.lua.grabber {
            Some(_) if native => Reach::Everywhere,
            Some(_) => Reach::XWindows,
            None => Reach::OnlyHere,
        });
        if let Some(grabber) = &self.lua.grabber {
            self.lua.taken = grabber.set(keys);
        }
    }

    /// A key pressed in the window of Stopar.
    pub fn lua_key(&mut self, pressed: &Keystroke) {
        for wanted in &self.lua.info.keys {
            // The X server has told about it already.
            let told = self.lua.reach == Some(Reach::Everywhere) && !self.lua.taken.contains(&wanted.id);
            let Some(combination) = Combination::of(&wanted.keys) else { continue };
            if (!told || combination.is_writing()) && combination.is(pressed) {
                self.worker.send(Origin::User, Command::PressHotkey { id: wanted.id }, |_| {});
            }
        }
    }

    /// The keys scripts wait for, and where they work.
    fn keys_text(&self) -> Option<String> {
        let keys = &self.lua.info.keys;
        if keys.is_empty() {
            return None;
        }
        let of = |k: &LuaKeys| Combination::of(&k.keys);
        let join = |wanted: &dyn Fn(&LuaKeys) -> bool| {
            let mut all: Vec<String> = keys.iter().filter(|k| wanted(k)).filter_map(|k| Some(of(k)?.text())).collect();
            all.dedup();
            all.join(", ")
        };
        let taken = |k: &LuaKeys| self.lua.taken.contains(&k.id);
        let writes = |k: &LuaKeys| of(k).is_some_and(Combination::is_writing);
        let free = join(&|k| !taken(k) && !writes(k));
        let (blocked, written) = (join(&|k| taken(k)), join(&|k| !taken(k) && writes(k)));
        let mut out = Vec::new();
        if !free.is_empty() {
            let place = match self.lua.reach {
                Some(Reach::Everywhere) => "in the game too",
                Some(Reach::XWindows) => "in Stopar and in games that run through X, not in Wayland windows",
                _ => "only while the window of Stopar is active",
            };
            let work = if free.contains(", ") { "work" } else { "works" };
            out.push(format!("{free} {work} {place}"));
        }
        if !blocked.is_empty() {
            out.push(format!("{blocked} only in Stopar, because another program uses the same"));
        }
        if !written.is_empty() {
            out.push(format!("{written} only in Stopar, because it would read what you write elsewhere"));
        }
        if keys.iter().any(|k| of(k).is_none()) {
            out.push("some keys of the script cannot be used here".into());
        }
        Some(out.join("; "))
    }

    // The game the table is for

    /// A program from `getAutoAttachList`, when no game is open.
    pub fn lua_wants_a_game(&self) -> bool {
        !self.lua.info.wanted.is_empty() && !self.status.as_ref().is_some_and(|s| s.running)
    }

    fn wanted_game(&self) -> Option<stopar_app::Details> {
        if !self.lua_wants_a_game() {
            return None;
        }
        let wanted = |d: &&stopar_app::Details| self.lua.info.wanted.iter().any(|w| w.eq_ignore_ascii_case(&d.file));
        self.processes.as_ref()?.iter().find(wanted).cloned()
    }

    // Drawing

    /// Next to the name of the table: whether Lua runs, and a way to stop or start it.
    pub fn lua_state(&self, narrow: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tab = self.tab();
        let table = self.table.as_ref();
        let runs = self.lua_runs();
        if !runs && !table.is_some_and(|t| t.has_lua) {
            return Vec::new();
        }
        let has_output = !self.lua.info.lines.is_empty() || !self.lua.info.keys.is_empty();
        let text = if runs { "Lua running" } else { "Lua is off" };
        let state = div()
            .id("lua-state")
            .flex_shrink_0()
            .ml(px(8.))
            .px(px(2.))
            .rounded(px(3.))
            .text_color(rgb(TEXT_2))
            .child(text)
            .when(has_output, |this| {
                this.role(Role::Button)
                    .aria_label("Show or hide the output of Lua")
                    .hover(|s| s.text_color(rgb(TEXT)))
                    .when(tab, |this| this.tab_index(0).focus_visible(|s| s.shadow(ring())))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.lua.hidden = !this.lua.hidden;
                        cx.notify();
                    }))
            });
        let button = if runs {
            Button::new("stop-lua", "Stop")
                .ghost()
                .small()
                .icon("square")
                .tab(tab)
                .build(cx.listener(|this, _, window, cx| this.stop_lua(window, cx)))
        } else {
            Button::new("run-lua", "Run")
                .ghost()
                .small()
                .tab(tab)
                .build(cx.listener(|this, _, window, cx| this.ask_lua(None, window, cx)))
        };
        let mut out = Vec::new();
        if runs || !narrow {
            out.push(state.into_any_element());
        }
        out.push(button.into_any_element());
        out
    }

    /// What scripts have printed and what went wrong, below the address table.
    pub fn lua_output(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let info = &self.lua.info;
        let (keys, game) = (self.keys_text(), self.wanted_game());
        if self.lua.hidden || info.lines.is_empty() && keys.is_none() && game.is_none() {
            return None;
        }
        let tab = self.tab();
        let lines = info.lines.clone();
        let list = uniform_list("lua-lines", lines.len(), move |range, _, _| {
            let row_of = |i: usize| {
                let line = &lines[i];
                let color = match line.kind {
                    LineKind::Print => TEXT,
                    LineKind::Error => ERROR,
                    LineKind::Note => TEXT_2,
                };
                let text = line.text.replace(['\n', '\t', '\r'], " ");
                row()
                    .h(px(LINE_HEIGHT))
                    .gap(px(8.))
                    .whitespace_nowrap()
                    .text_color(rgb(color))
                    .when(line.kind == LineKind::Print, |this| this.font_family(MONO).text_size(px(12.)))
                    .child(text)
                    .when(line.times > 1, |this| {
                        this.child(div().text_color(rgb(TEXT_3)).child(format!("{}×", thousands(line.times as u64))))
                    })
            };
            range.map(row_of).collect::<Vec<_>>()
        })
        .track_scroll(&self.lua.scroll)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .size_full();
        let head = row()
            .flex_shrink_0()
            .h(px(26.))
            .pl(px(12.))
            .pr(px(6.))
            .gap(px(8.))
            .child(div().flex_shrink_0().text_size(px(12.)).text_color(rgb(TEXT_2)).child("Lua output"))
            .child(line(keys.unwrap_or_default()).flex_1().text_size(px(12.)).text_color(rgb(TEXT_3)))
            .child(Button::new("clear-lua", "Clear").ghost().small().tab(tab).enabled(!info.lines.is_empty()).build(
                cx.listener(|this, _, window, cx| {
                    this.run(Command::ClearLuaOutput, window, cx, |_, _, _, _| {});
                }),
            ))
            .child(Button::new("hide-lua", "Hide").ghost().small().tab(tab).build(cx.listener(|this, _, _, cx| {
                this.lua.hidden = true;
                cx.notify();
            })));
        let game = game.map(|details| {
            let text = format!("The table is made for {}, which is running.", details.file);
            row().flex_shrink_0().h(px(30.)).px(px(12.)).gap(px(8.)).child(line(text)).child(
                Button::new("open-wanted", "Open it")
                    .small()
                    .tab(tab)
                    .build(cx.listener(move |this, _, window, cx| this.attach(details.clone(), window, cx))),
            )
        });
        let height = Some(info.lines.len().min(OUTPUT)).filter(|n| *n > 0).map(|n| px(n as f32 * LINE_HEIGHT + 8.));
        Some(
            column()
                .flex_shrink_0()
                .border_t_1()
                .border_color(rgb(LINE))
                .child(head)
                .children(game)
                .when_some(height, |this, height| this.child(div().h(height).pl(px(12.)).pb(px(6.)).child(list))),
        )
    }

    fn answer_lua(&mut self, message: &LuaMessage, button: Option<u8>, window: &mut Window, cx: &mut Context<Self>) {
        // Gone at once, the next round of reading would bring it back only if it is still there.

        self.lua.info.messages.retain(|m| m.id != message.id);
        self.run(Command::AnswerLua { id: message.id, button }, window, cx, |_, _, _, _| {});
        if let Some(pid) = message.open.filter(|_| button == Some(0)) {
            // The same way as when the user picks the game, with all warnings.
            self.run(Command::DescribeProcesses, window, cx, move |this, reply, window, cx| {
                let Reply::Descriptions(all) = reply else { return };
                match all.into_iter().find(|d| d.pid == pid) {
                    Some(details) => this.attach(details, window, cx),
                    None => this.warn("The game has ended meanwhile.", cx),
                }
            });
        }
        cx.notify();
    }

    /// A message of a script. It lies in the corner, never takes the focus, and stays below all dialogs.
    pub fn lua_message(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let message = self.lua.info.messages.last()?.clone();
        let more = self.lua.info.messages.len() - 1;
        let table = self.table.as_ref().and_then(|t| t.path.as_deref()).map(file_name).unwrap_or_default();
        let tab = self.tab();
        let buttons: Vec<(u8, &str)> = match message.open {
            Some(_) => vec![(0, "Open the game"), (1, "Do not open")],
            None => message.buttons.iter().map(|b| (*b, button_name(*b))).collect(),
        };
        let strip = row()
            .h(px(28.))
            .px(px(12.))
            .gap(px(8.))
            .bg(rgb(RAISED))
            .border_b_1()
            .border_color(rgb(LINE))
            .text_size(px(12.))
            .text_color(rgb(TEXT_2))
            .child(icon("code-xml").text_color(rgb(CHANGED)))
            .child(div().flex_shrink_0().child("Script window"))
            .child(space())
            .child(mono(table).text_color(rgb(TEXT_3)))
            .child(
                div()
                    .id("close-script-window")
                    .role(Role::Button)
                    .aria_label("Close the message of the script")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(20.))
                    .flex_shrink_0()
                    .rounded(px(4.))
                    .hover(|s| s.bg(rgb(LINE)))
                    .child(icon("x").text_color(rgb(TEXT_2)))
                    .on_click({
                        let message = message.clone();
                        cx.listener(move |this, _, window, cx| this.answer_lua(&message, None, window, cx))
                    }),
            );
        let body = column()
            .id("script-message")
            .max_h(px(240.))
            .overflow_y_scroll()
            .p(px(12.))
            .gap(px(6.))
            .children(message.title.clone().map(|title| div().font_weight(FontWeight::SEMIBOLD).child(title)))
            .children(message.text.split('\n').take(200).map(|text| div().min_h(px(18.)).child(text.to_owned())));
        let foot = row()
            .flex_wrap()
            .justify_end()
            .gap(px(8.))
            .px(px(12.))
            .pb(px(12.))
            .when(more > 0, |this| {
                let text = format!("{more} more");
                this.child(div().text_color(rgb(TEXT_3)).child(text)).child(space())
            })
            .children(buttons.into_iter().map(|(button, name)| {
                let message = message.clone();
                Button::new(name_id(button), name)
                    .small()
                    .tab(tab)
                    .build(cx.listener(move |this, _, window, cx| this.answer_lua(&message, Some(button), window, cx)))
            }));
        let card = column()
            .id("script-window")
            .role(Role::Group)
            .aria_label("Script window")
            .occlude()
            .w(px(380.))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(CHANGED))
            .rounded(px(6.))
            .overflow_hidden()
            .child(strip)
            .child(body)
            .child(foot);
        let place = div().absolute().right(px(16.)).bottom(px(40.)).child(card);
        Some(deferred(place).with_priority(5).into_any_element())
    }

    pub fn lua_consent_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Lua(consent)) = &self.modal else { return div() };
        let (question, uses) = (&consent.question, &consent.question.uses);
        let file = self.table.as_ref().and_then(|t| t.path.as_deref()).map(file_name);
        let small = |text: &'static str| div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(text);
        let names = |names: &[String]| {
            const SHOWN: usize = 6;
            let mut text = names.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
            if names.len() > SHOWN {
                text.push_str(&format!(" and {} more", names.len() - SHOWN));
            }
            div().font_family(MONO).text_size(px(12.)).text_color(rgb(TEXT_3)).child(text)
        };
        let missing = |blocked: bool| -> Vec<String> {
            let of = uses.missing.iter().filter(|(_, why, _)| why.is_blocked() == blocked);
            of.map(|(name, ..)| name.clone()).collect()
        };
        let (blocked, unsupported) = (missing(true), missing(false));
        let possible = possible(uses);
        let shown_uses = uses_shown(uses);
        // Long lists of names take two lines.
        let of_use = |(_, names): &(_, Vec<String>)| if names.join(", ").len() > 36 { 65. } else { 47. };
        let list_height = 50.
            + shown_uses.iter().map(of_use).sum::<f32>()
            + if possible.is_empty() { 0. } else { 55. + 22. * possible.len() as f32 }
            + if unsupported.is_empty() { 0. } else { 58. };
        let blocked_height = if blocked.is_empty() { 60. } else { 80. };
        let lines = question.scripts.iter().map(|s| s.text.matches('\n').count() + 1).max().unwrap_or(1);
        let wanted = (lines as f32 * 19. + 60.).max(list_height + blocked_height).max(230.);
        // Around it are the title bar, and the head and the foot of the dialog.
        let height = (f32::from(window.viewport_size().height) - 300.).clamp(140., 560.).min(wanted);
        let is_cut = list_height + blocked_height > height;
        let list = column()
            .id("lua-uses")
            .flex_1()
            .min_h_0()
            .p(px(12.))
            .gap(px(10.))
            .overflow_y_scroll()
            .child(
                row()
                    .child(small("What the scripts use"))
                    .child(space())
                    // The user must not miss that there is more.
                    .when(is_cut, |this| {
                        let all = shown_uses.len() + possible.len();
                        let text = format!("scroll to see all {all}");
                        this.child(div().text_size(px(12.)).text_color(rgb(CHANGED)).child(text))
                    }),
            )
            .children(uses_shown(uses).iter().map(|(title, all)| column().gap(px(1.)).child(*title).child(names(all))))
            .when(uses_shown(uses).is_empty() && possible.is_empty(), |this| {
                this.child(div().text_color(rgb(TEXT_2)).child("Nothing in the game"))
            })
            .when(!possible.is_empty(), |this| {
                this.child(
                    column()
                        .gap(px(4.))
                        .child(small("Also possible"))
                        .children(possible.iter().map(|title| div().text_color(rgb(CHANGED)).child(*title)))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(TEXT_3))
                                .child(format!("Hidden by {}", uses.hidden.join(", "))),
                        ),
                )
            })
            .when(!unsupported.is_empty(), |this| {
                this.child(
                    column().gap(px(4.)).child(small("Not supported, a script stops there")).child(names(&unsupported)),
                )
            });
        // Always in sight, however long the list above is.
        let below = column()
            .flex_shrink_0()
            .gap(px(3.))
            .px(px(12.))
            .py(px(10.))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(small("Blocked"))
            .child(div().text_color(rgb(TEXT_2)).child("Files, network and system commands"))
            .when(!blocked.is_empty(), |this| this.child(names(&blocked)));
        let left = column()
            .w(px(300.))
            .flex_shrink_0()
            .min_h_0()
            .border_r_1()
            .border_color(rgb(LINE))
            .child(list)
            .child(below);
        let count = question.scripts.len();
        let shown = consent.shown.min(count.saturating_sub(1));
        let Some(script) = question.scripts.get(shown) else { return div() };
        let step = |id: &'static str, name: &'static str, label: &'static str, to: Option<usize>| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .rounded(px(3.))
                .child(icon(name).text_color(rgb(if to.is_some() { TEXT_2 } else { DISABLED })))
                .when_some(to, |this, to| {
                    this.tab_index(0).focus_visible(|s| s.shadow(ring())).hover(|s| s.bg(rgb(HOVER))).on_click(
                        cx.listener(move |this, _, _, cx| {
                            if let Some(Modal::Lua(consent)) = &mut this.modal {
                                consent.shown = to;
                                consent.scroll = UniformListScrollHandle::new();
                            }
                            cx.notify();
                        }),
                    )
                })
        };
        let name = if script.entry.is_none() { "Table script".to_owned() } else { format!("“{}”", script.name) };
        let head = row().gap(px(6.)).child(line(name).text_size(px(12.)).text_color(rgb(TEXT_2))).child(space()).when(
            count > 1,
            |this| {
                this.child(step("earlier-script", "arrow-left", "Previous script", shown.checked_sub(1)))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.))
                            .text_color(rgb(TEXT_3))
                            .child(format!("{} of {count}", shown + 1)),
                    )
                    .child(step("later-script", "arrow-right", "Next script", Some(shown + 1).filter(|n| *n < count)))
            },
        );
        let code = numbered("lua-code", &script.text, colors(&script.text, script.entry.is_some()), &consent.scroll);
        let right =
            column().flex_1().min_w_0().p(px(12.)).gap(px(8.)).child(head).child(div().flex_1().min_h_0().child(code));
        let warning = if uses.may(Ability::Code) {
            "Code added to the game is not blocked. It can do anything your account can, so run only tables you trust."
        } else {
            "The scripts work with the game, so it may crash. Run only tables you trust."
        };
        let (first, remember) = (consent.first.clone(), consent.remember);
        column()
            .w(px(820.))
            .child(Self::head("Run Lua scripts from this table?", file))
            .child(div().flex().h(px(height)).child(left).child(right))
            .child(
                row()
                    .items_start()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(icon("triangle-alert").mt(px(2.)).text_color(rgb(CHANGED)))
                    .child(div().flex_1().min_w_0().child(warning)),
            )
            .child(
                dialog_foot()
                    .child(checkbox(
                        "remember-lua",
                        "Remember until the file changes",
                        remember,
                        true,
                        true,
                        cx.listener(|this, _, _, cx| {
                            if let Some(Modal::Lua(consent)) = &mut this.modal {
                                consent.remember = !consent.remember;
                            }
                            cx.notify();
                        }),
                    ))
                    .child(space())
                    .child(
                        Button::new("allow-lua", "Run scripts")
                            .build(cx.listener(|this, _, window, cx| this.allow_lua(window, cx))),
                    )
                    .child(
                        Button::new("without-lua", "Open without Lua")
                            .primary()
                            .keys("Enter")
                            .focus(&first)
                            .build(cx.listener(|this, _, window, cx| this.close_modal(window, cx))),
                    ),
            )
    }
}

fn name_id(button: u8) -> &'static str {
    const IDS: [&str; 12] = [
        "script-yes",
        "script-no",
        "script-ok",
        "script-cancel",
        "script-abort",
        "script-retry",
        "script-ignore",
        "script-all",
        "script-no-to-all",
        "script-yes-to-all",
        "script-help",
        "script-close",
    ];
    IDS.get(usize::from(button)).copied().unwrap_or("script-ok")
}

#[cfg(test)]
mod tests {
    use super::{colors, possible, uses_shown};
    use stopar_app::{Ability, LuaUses};

    #[test]
    fn the_question_lists_everything() {
        let mut uses = LuaUses::default();
        for ability in Ability::ALL {
            uses.abilities.insert(ability, vec!["name".into()]);
        }
        // Reading and writing share a line.
        assert_eq!(uses_shown(&uses).len(), Ability::ALL.len() - 1);
        assert!(possible(&uses).is_empty());
        let hidden = LuaUses { hidden: vec!["load".into()], ..LuaUses::default() };
        assert_eq!(possible(&hidden).len(), Ability::ALL.len());
        assert_eq!(possible(&hidden)[0], "Adds code to the game");
    }

    #[test]
    fn colors_never_overlap() {
        for text in ["readInteger(1) -- readFloat", "[ENABLE]\n{$lua}\nreadInteger(1)\n{$asm}\nalloc(a,1) // x", "é'"]
        {
            for entry in [false, true] {
                let parts = colors(text, entry);
                assert!(parts.windows(2).all(|p| p[0].0.end <= p[1].0.start), "{text}: {parts:?}");
            }
        }
    }
}
