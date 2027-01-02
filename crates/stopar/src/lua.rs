//! Lua scripts of the table: the question before they run, their state with Stop, their output, and messages they
//! show. A script never draws anything itself, and what it says is always marked as coming from a script.

use crate::{
    dialogs::Modal,
    keys::{Combination, Grabber, Held, Reach},
    memory::count,
    picker::dialog_foot,
    script::{MAX_COLORED, color, numbered},
    table::file_name,
    theme::*,
    widgets::*,
    window::{Main, MenuOf, View, sentence},
};
use gpui_kit::{prelude::*, *};
use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use stopar_app::{
    Ability, Command, Key, LineKind, LuaInfo, LuaKeys, LuaLink, LuaMenuItem, LuaMessage, LuaQuestion, LuaState,
    LuaToken, LuaUses, Origin, Reply, SharedKeyboard, is_lua_function, lua_keys, lua_tokens, paint,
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
    /// Whether a key pressed now is meant for a script and not for a text field, see [`Main::is_free`].
    free: Arc<AtomicBool>,
    /// When the message or the link that is on the screen has appeared.
    shown: FirstLook,
    /// Keys that another program has taken, or that this keyboard does not have.
    taken: Vec<u32>,
    /// Keys that the player needs for a search by an agent, or to write to it.
    waits: Vec<u32>,
    reach: Option<Reach>,
    /// Where it can be seen whether a key is held down.
    held: Option<Reach>,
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
        Ability::KeyState => "Checks whether keys are held down",
        Ability::Menu => "Adds items to a menu of its own",
        Ability::Links => "Asks to open web pages",
    }
}

/// The list on the left of the question: what scripts do, with the names that say so.
fn uses_shown(uses: &LuaUses) -> Vec<(&'static str, Vec<String>)> {
    let names = |a| match a {
        // The keys say more than the name of the function.
        // They are listed however the function is called, because the script gets exactly those.
        Ability::KeyState => (uses.abilities.contains_key(&a) || !uses.keys.is_empty()).then(|| {
            let other = (uses.other_keys || !uses.hidden.is_empty())
                .then(|| "keys the text does not name, asked about later".to_owned());
            uses.keys.iter().map(|key| lua_keys::text(*key)).chain(other).collect()
        }),
        a => uses.abilities.get(&a).cloned(),
    };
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
    let mut missing: Vec<Ability> = Ability::ALL
        .into_iter()
        .filter(|a| !uses.abilities.contains_key(a) && (*a != Ability::KeyState || uses.keys.is_empty()))
        .collect();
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

/// A question of Stopar about something a script wants cannot be agreed to sooner than this. Otherwise it could appear
/// under a click that was meant for something else.
pub const READ_FIRST: Duration = Duration::from_millis(1000);

/// Since when the user can read the question that is on the screen.
#[derive(Default)]
pub struct FirstLook {
    id: u32,
    since: Option<Instant>,
}

impl FirstLook {
    /// Whether the question was in sight long enough, and whether it came into sight just now. `covered` means that a
    /// dialog lies over it.
    pub fn at(&mut self, id: u32, covered: bool, now: Instant) -> (bool, bool) {
        if self.id != id || covered {
            *self = Self { id, since: None };
        }
        if covered {
            return (false, false);
        }
        let begins = self.since.is_none();
        (now.duration_since(*self.since.get_or_insert(now)) >= READ_FIRST, begins)
    }
}

impl LuaPane {
    /// The window has become active or is not any more. A click that does so must not agree to anything.
    pub fn look_again(&mut self) {
        self.shown = FirstLook::default();
    }

    pub fn keyboard(&mut self, wayland: bool) -> SharedKeyboard {
        let held = Held::new(self.free.clone());
        self.held = Some(match held.has_server() {
            false => Reach::OnlyHere,
            true if wayland => Reach::XWindows,
            true => Reach::Everywhere,
        });
        SharedKeyboard(Some(Arc::new(held)))
    }
}

/// The left side of a question about Lua: all that the scripts may do, and how high the question is for so many lines of
/// text in so much room.
pub fn uses_side(uses: &LuaUses, lines: usize, room: f32) -> (Div, f32) {
    let small = |text: &'static str| div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(text);
    let names = |names: &[String], all: bool| {
        const SHOWN: usize = 6;
        let shown = if all { names.len() } else { SHOWN };
        let mut text = names.iter().take(shown).cloned().collect::<Vec<_>>().join(", ");
        if names.len() > shown {
            text.push_str(&format!(" and {} more", names.len() - shown));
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
    // Each of them has to be in sight, because a script gets only those.
    let title_of_keys = title(Ability::KeyState);
    // Long lists of names take two lines.
    let of_use = |(_, names): &(_, Vec<String>)| 29. + 18. * (names.join(", ").len() as f32 / 34.).ceil();
    let list_height = 50.
        + shown_uses.iter().map(of_use).sum::<f32>()
        + if possible.is_empty() { 0. } else { 55. + 22. * possible.len() as f32 }
        + if unsupported.is_empty() { 0. } else { 58. };
    let blocked_height = if blocked.is_empty() { 60. } else { 80. };
    let wanted = (lines as f32 * 19. + 60.).max(list_height + blocked_height).max(230.);
    let height = room.clamp(140., 560.).min(wanted);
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
        .children(
            uses_shown(uses)
                .iter()
                .map(|(title, all)| column().gap(px(1.)).child(*title).child(names(all, *title == title_of_keys))),
        )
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
                column()
                    .gap(px(4.))
                    .child(small("Not supported, a script stops there"))
                    .child(names(&unsupported, false)),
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
        .when(!blocked.is_empty(), |this| this.child(names(&blocked, false)));
    let left =
        column().w(px(300.)).flex_shrink_0().min_h_0().border_r_1().border_color(rgb(LINE)).child(list).child(below);
    (left, height)
}

const WITH_CODE: &str =
    "Code added to the game is not blocked. It can do anything your account can, so run only tables you trust.";

/// Added to both questions when the game is such a one.
const VALUES_RUN: &str = "This game does not keep its data apart from its code, so a script that writes to its memory \
                              could in theory also run code of its own.";

/// The question about a script of an agent with Lua: what it may do, its whole text, and the warning.
pub fn agent_lua_parts(
    uses: &LuaUses,
    values_run: bool,
    text: &str,
    scroll: &UniformListScrollHandle,
    room: f32,
) -> Div {
    let lines = text.matches('\n').count() + 1;
    let (left, height) = uses_side(uses, lines, room);
    let small = |text: String| div().text_size(px(12.)).text_color(rgb(TEXT_3)).child(text);
    let head = row()
        .child(small("Text of the script".into()).text_color(rgb(TEXT_2)))
        .child(space())
        .child(small(count(lines, "line")));
    let code = numbered("agent-lua-code", text, colors(text, true), scroll);
    let right =
        column().flex_1().min_w_0().p(px(12.)).gap(px(8.)).child(head).child(div().flex_1().min_h_0().child(code));
    let warning = if uses.may(Ability::Code) {
        "An agent has written this. Code added to the game is not blocked, and can do anything your account can. The rest \
         of the script can do only what is on the left."
    } else {
        "An agent has written this. It can do only what is on the left, but the game may crash."
    };
    column().child(div().flex().h(px(height)).child(left).child(right)).child(
        row()
            .items_start()
            .gap(px(8.))
            .px(px(12.))
            .py(px(10.))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(icon("triangle-alert").mt(px(2.)).text_color(rgb(CHANGED)))
            .child(warned(warning, values_run)),
    )
}

fn warned(warning: &'static str, values_run: bool) -> Div {
    column().flex_1().min_w_0().gap(px(4.)).child(warning).when(values_run, |this| this.child(VALUES_RUN))
}

/// An item of the script's menu as one line, with the items it lies in.
fn item_path(menu: &[LuaMenuItem], at: usize) -> String {
    let mut path = vec![menu[at].caption.as_str()];
    let mut depth = menu[at].depth;
    for item in menu[..at].iter().rev() {
        if item.depth < depth {
            path.push(&item.caption);
            depth = item.depth;
        }
    }
    path.reverse();
    path.join(" / ")
}

impl Main {
    /// Keys go to no text field and no dialog, so a script may see those it asked for.
    pub fn is_free(&self, window: &Window) -> bool {
        let lists = [
            &self.results.focus,
            &self.entries.focus,
            &self.recent.focus,
            &self.games.focus,
            &self.paths.list.focus,
            &self.memory.hits.list.focus,
        ];
        let nothing_else = self.modal.is_none() && self.menu.is_none() && self.editing.is_none();
        window.is_window_active()
            && nothing_else
            && (self.focus.is_focused(window) || lists.iter().any(|f| f.is_focused(window)))
    }

    /// Called whenever the window is drawn or becomes active, which is whenever the focus changes.
    pub fn tell_if_free(&self, window: &Window) {
        self.lua.free.store(self.is_free(window), Ordering::Relaxed);
    }

    /// Items that can be chosen, for the menu and for the list of all commands.
    pub fn lua_items(&self) -> Vec<(u32, String, Option<String>)> {
        let menu = &self.lua.info.menu;
        let is_parent = |i: usize| menu.get(i + 1).is_some_and(|next| next.depth > menu[i].depth);
        let usable = |i: &usize| menu[*i].enabled && !menu[*i].caption.is_empty() && !is_parent(*i);
        let one = |i: usize| (menu[i].id, item_path(menu, i), self.item_keys(&menu[i]).map(Combination::text));
        (0..menu.len()).filter(usable).map(one).collect()
    }

    /// Keys of an item. Without Ctrl or Alt, letters stay letters.
    fn item_keys(&self, item: &LuaMenuItem) -> Option<Combination> {
        Combination::of(&item.keys).filter(|c| !c.is_writing())
    }

    pub fn choose_lua_item(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::ChooseLuaItem { id }, window, cx, |_, _, _, _| {});
    }

    /// Rows of the menu: text, whether it is checked, and the item to choose.
    pub fn lua_menu_rows(&self) -> Vec<(SharedString, bool, Option<u32>)> {
        let menu = &self.lua.info.menu;
        let row = |i: usize| {
            let item = &menu[i];
            let is_parent = menu.get(i + 1).is_some_and(|next| next.depth > item.depth);
            let keys = self.item_keys(item).map(|c| format!("  ({})", c.text())).unwrap_or_default();
            let caption = if item.caption.is_empty() { "–" } else { &item.caption };
            let text = format!("{}{caption}{keys}", "    ".repeat(item.depth.into()));
            let id = (item.enabled && !item.caption.is_empty() && !is_parent).then_some(item.id);
            (text.into(), item.checked, id)
        };
        (0..menu.len()).map(row).collect()
    }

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
                this.run_lua(question.mark, question.uses, true, then, window, cx);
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
        seen: LuaUses,
        remember: bool,
        then: Option<Key>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lua.hidden = false;
        self.run(Command::RunLua { mark, seen: Box::new(seen), remember }, window, cx, move |this, _, window, cx| {
            if let Some(key) = then {
                this.toggle_script(key, window, cx);
            }
        });
    }

    fn allow_lua(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Lua(consent)) = &self.modal else { return };
        let (mark, seen) = (consent.question.mark.clone(), consent.question.uses.clone());
        let (remember, then) = (consent.remember, consent.then);
        self.close_modal(window, cx);
        self.run_lua(mark, seen, remember, then, window, cx);
    }

    pub fn stop_lua(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::StopLua, window, cx, |this, _, _, cx| {
            this.say("Lua is stopped, with all that it held in the game.", cx);
        });
    }

    /// Takes over what the session says about Lua. Returns whether something is different.
    pub fn accept_lua(&mut self, info: LuaInfo, window: &mut Window, cx: &mut Context<Self>) -> bool {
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
        // It is not drawn any more, so it must not keep the focus.
        if self.lua.info.menu.is_empty() && self.menu.as_ref().is_some_and(|m| m.of == MenuOf::LuaItems) {
            self.close_menu(window, cx);
        }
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
        let (waits, keys): (Vec<LuaKeys>, Vec<LuaKeys>) =
            keys.iter().cloned().partition(|k| Combination::of(&k.keys).is_some_and(|c| self.player_holds(c)));
        self.lua.waits = waits.iter().map(|k| k.id).collect();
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
            self.lua.taken = grabber.set(&keys);
        }
    }

    /// A search by an agent has ended, or the player has chosen other keys. Scripts get what they have asked for.
    pub fn keys_are_free(&mut self, cx: &mut Context<Self>) {
        if !self.lua.waits.is_empty() {
            self.watch_keys(&self.lua.info.keys.clone(), cx);
        }
    }

    /// Keys that scripts have in all windows now.
    pub fn keys_of_lua(&self) -> Vec<LuaKeys> {
        let has = |k: &&LuaKeys| {
            let writes = Combination::of(&k.keys).is_none_or(Combination::is_writing);
            !writes && !self.lua.taken.contains(&k.id) && !self.lua.waits.contains(&k.id)
        };
        let keys = self.lua.grabber.is_some().then_some(&self.lua.info.keys);
        keys.into_iter().flatten().filter(has).cloned().collect()
    }

    /// A key pressed in the window of Stopar.
    pub fn lua_key(&mut self, pressed: &Keystroke, window: &Window) {
        let free = self.is_free(window);
        let chosen = self.lua.info.menu.iter().find(|i| i.enabled && self.item_keys(i).is_some_and(|c| c.is(pressed)));
        if let Some(item) = chosen {
            self.worker.send(Origin::User, Command::ChooseLuaItem { id: item.id }, |_| {});
        }
        for wanted in &self.lua.info.keys {
            // The X server has told about it already.
            let missing = self.lua.taken.contains(&wanted.id) || self.lua.waits.contains(&wanted.id);
            let told = self.lua.reach == Some(Reach::Everywhere) && !missing;
            let Some(combination) = Combination::of(&wanted.keys) else { continue };
            // What is typed into a text field or a dialog is not for the script.
            if combination.is_writing() && !free {
                continue;
            }
            if (!told || combination.is_writing()) && combination.is(pressed) {
                self.worker.send(Origin::User, Command::PressHotkey { id: wanted.id }, |_| {});
            }
        }
    }

    /// The keys scripts wait for, and where they work.
    fn keys_text(&self) -> Option<String> {
        let keys = &self.lua.info.keys;
        let (seen, other) = (&self.lua.info.seen_keys, &self.lua.info.other_keys);
        if !self.lua_runs() || keys.is_empty() && seen.is_empty() && other.is_empty() {
            return None;
        }
        let of = |k: &LuaKeys| Combination::of(&k.keys);
        let join = |wanted: &dyn Fn(&LuaKeys) -> bool| {
            let mut all: Vec<String> = keys.iter().filter(|k| wanted(k)).filter_map(|k| Some(of(k)?.text())).collect();
            all.dedup();
            all.join(", ")
        };
        let taken = |k: &LuaKeys| self.lua.taken.contains(&k.id);
        let waits = |k: &LuaKeys| self.lua.waits.contains(&k.id);
        let writes = |k: &LuaKeys| of(k).is_some_and(Combination::is_writing);
        let free = join(&|k| !taken(k) && !writes(k) && !waits(k));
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
        let later = join(&waits);
        if !later.is_empty() {
            out.push(format!("{later} only in Stopar as long as they are for the agent"));
        }
        if !written.is_empty() {
            out.push(format!("{written} only in Stopar, because it would read what you write elsewhere"));
        }
        let names = |all: Vec<u8>| all.into_iter().map(lua_keys::text).collect::<Vec<_>>().join(", ");
        let (written, held): (Vec<u8>, Vec<u8>) = seen.iter().partition(|k| lua_keys::is_writing(**k));
        if !held.is_empty() {
            let place = match self.lua.held {
                Some(Reach::Everywhere) => "everywhere",
                Some(Reach::XWindows) => "in games that run through X, not in Wayland windows",
                _ => "nowhere, that needs X11 or XWayland",
            };
            out.push(format!("the script sees {} held down {place}", names(held)));
        }
        if !written.is_empty() {
            out.push(format!("{} only with Ctrl or Alt, or in Stopar", names(written)));
        }
        if !other.is_empty() {
            out.push(format!("it also asked about {}, run it again to allow that", names(other.clone())));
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
        let text = match () {
            () if self.lua.info.of_agent.is_some() => "Lua of an agent running",
            () if runs => "Lua running",
            () => "Lua is off",
        };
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
                    .when(tab, |this| this.tab_index(0).focus_visible(focused))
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
        let menu = (!self.lua.info.menu.is_empty())
            .then(|| self.menu_button("lua-menu", "Script menu", MenuOf::LuaItems, cx).into_any_element());
        if runs || !narrow {
            out.push(state.into_any_element());
        }
        out.push(button.into_any_element());
        out.extend(menu);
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
        let title = match &info.of_agent {
            Some(name) => format!("Output of “{}”, from an agent", crate::agents::shortened(name, 40)),
            None => "Lua output".into(),
        };
        let head = row()
            .flex_shrink_0()
            .h(px(26.))
            .pl(px(12.))
            .pr(px(6.))
            .gap(px(8.))
            .child(div().flex_shrink_0().text_size(px(12.)).text_color(rgb(TEXT_2)).child(title))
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
        if message.open.is_some() && button == Some(0) && !self.was_read(message.id, window, cx) {
            return;
        }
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
    pub fn lua_message(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(link) = self.lua.info.link.clone() {
            return Some(self.link_view(link, window, cx));
        }
        let Some(message) = self.lua.info.messages.last().cloned() else {
            self.lua.shown = FirstLook::default();
            return None;
        };
        let more = self.lua.info.messages.len() - 1;
        let can_agree = message.open.is_none() || self.was_read(message.id, window, cx);
        let of_table = || self.table.as_ref().and_then(|t| t.path.as_deref()).map(file_name).unwrap_or_default();
        let from = if self.lua.info.of_agent.is_some() { "from an agent".into() } else { of_table() };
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
            .child(mono(from).text_color(rgb(TEXT_3)))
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
        let foot =
            row()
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
                    let wait = message.open.is_some() && button == 0 && !can_agree;
                    Button::new(name_id(button), name).small().tab(tab).enabled(!wait).build(
                        cx.listener(move |this, _, window, cx| this.answer_lua(&message, Some(button), window, cx)),
                    )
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

    /// Whether the question has been in sight long enough. If not, the window is drawn again once it has.
    fn was_read(&mut self, id: u32, window: &Window, cx: &mut Context<Self>) -> bool {
        let covered = self.modal.is_some() || !window.is_window_active();
        let (was_read, begins) = self.lua.shown.at(id, covered, Instant::now());
        if begins {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(READ_FIRST + Duration::from_millis(20)).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        was_read
    }

    fn answer_link(&mut self, id: u32, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        // The button was drawn before the window became active.
        if open && !self.was_read(id, window, cx) {
            return;
        }
        self.lua.info.link = None;
        self.run(Command::AnswerLuaLink { id, open }, window, cx, |_, _, _, _| {});
        cx.notify();
    }

    /// The question about a web page. It is one of Stopar, so it does not look like a window of a script.
    fn link_view(&mut self, link: LuaLink, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let can_agree = self.was_read(link.id, window, cx);
        let (tab, id) = (self.tab(), link.id);
        // The server is what matters, so it stands out in the whole address.
        let start = link.address.find("://").map_or(0, |at| at + 3);
        let end = link.address[start..].find(['/', '?', '#']).map_or(link.address.len(), |at| start + at);
        let part = |text: &str, color: u32| div().text_color(rgb(color)).child(text.to_owned());
        let host = part(&link.address[start..end], TEXT).font_weight(FontWeight::SEMIBOLD);
        // Text without spaces does not wrap on its own.
        let rest: Vec<char> = link.address[end..].chars().collect();
        let rest = rest.chunks(46).map(|line| part(&line.iter().collect::<String>(), TEXT_2));
        let address = column()
            .id("link-address")
            .max_h(px(220.))
            .overflow_y_scroll()
            .font_family(MONO)
            .text_size(px(12.))
            .child(div().flex().flex_wrap().child(part(&link.address[..start], TEXT_2)).child(host))
            .children(rest);
        let card =
            column()
                .id("link-question")
                .role(Role::Group)
                .aria_label("A script wants to open a web page")
                .occlude()
                .w(px(400.))
                .p(px(12.))
                .gap(px(10.))
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(LINE_STRONG))
                .rounded(px(6.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(if self.lua.info.of_agent.is_some() {
                    "A script of an agent wants to open a web page"
                } else {
                    "A script of the table wants to open a web page"
                }))
                .child(address)
                .child(div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(
                    "It opens in your browser, outside of Stopar. If you refuse, this script will not ask again.",
                ))
                .child(
                    row()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            Button::new("open-link", "Open in the browser")
                                .tab(tab)
                                .enabled(can_agree)
                                .build(cx.listener(move |this, _, window, cx| this.answer_link(id, true, window, cx))),
                        )
                        .child(
                            Button::new("refuse-link", "Do not open")
                                .primary()
                                .tab(tab)
                                .build(cx.listener(move |this, _, window, cx| this.answer_link(id, false, window, cx))),
                        ),
                );
        let place = div().absolute().right(px(16.)).bottom(px(40.)).child(card);
        deferred(place).with_priority(5).into_any_element()
    }

    pub fn lua_consent_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Modal::Lua(consent)) = &self.modal else { return div() };
        let (question, uses) = (&consent.question, &consent.question.uses);
        let file = self.table.as_ref().and_then(|t| t.path.as_deref()).map(file_name);
        let lines = question.scripts.iter().map(|s| s.text.matches('\n').count() + 1).max().unwrap_or(1);
        // Around it are the title bar, and the head and the foot of the dialog.
        let foot = if question.values_run { 340. } else { 300. };
        let (left, height) = uses_side(uses, lines, f32::from(window.viewport_size().height) - foot);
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
                    this.tab_index(0).focus_visible(focused).hover(|s| s.bg(rgb(HOVER))).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if let Some(Modal::Lua(consent)) = &mut this.modal {
                                consent.shown = to;
                                consent.scroll = UniformListScrollHandle::new();
                            }
                            cx.notify();
                        },
                    ))
                })
        };
        let name = match script.entry {
            None => "Table script".to_owned(),
            Some(_) if script.by_agent => format!("“{}”, from an agent", script.name),
            Some(_) => format!("“{}”", script.name),
        };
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
            WITH_CODE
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
                    .child(warned(warning, question.values_run)),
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
    use super::{FirstLook, colors, possible, uses_shown};
    use std::time::{Duration, Instant};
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
    fn each_question_has_to_be_in_sight_first() {
        let mut look = FirstLook::default();
        let begin = Instant::now();
        let after = |ms| begin + Duration::from_millis(ms);
        assert_eq!(look.at(7, false, begin), (false, true));
        assert_eq!((look.at(7, false, after(900)), look.at(7, false, after(1000))), ((false, false), (true, false)));
        // Another one, and one that a dialog has covered, begin again.
        assert_eq!(look.at(8, false, after(1100)), (false, true));
        assert_eq!(look.at(8, true, after(1500)), (false, false));
        assert_eq!(look.at(8, true, after(9000)), (false, false));
        assert_eq!(look.at(8, false, after(9100)), (false, true));
        assert_eq!((look.at(8, false, after(10_000)).0, look.at(8, false, after(10_100)).0), (false, true));
    }

    #[test]
    fn keys_are_listed_however_they_are_asked_for() {
        // `isKeyPressed` itself is hidden here, only the script that ran before has named the key.
        let uses = LuaUses { hidden: vec!["_G".into()], keys: [0x74].into(), ..LuaUses::default() };
        let shown = uses_shown(&uses);
        assert!(shown.len() == 1 && shown[0].1.contains(&"F5".to_owned()), "{shown:?}");
        assert!(!possible(&uses).contains(&shown[0].0), "it is listed twice");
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
