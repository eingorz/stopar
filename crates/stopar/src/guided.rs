//! A search that the player leads with two keys, without leaving the game: the overview in the window, taking the keys
//! from the X server, and a sound after each round.

use crate::{
    dialogs::Modal,
    game_keys::{GameKeys, has_x_window},
    keys::Combination,
    picker::dialog_foot,
    sound::Sound,
    strip::{Strip, Wanted},
    theme::*,
    widgets::*,
    window::Main,
};
use gpui_kit::{prelude::*, *};
use std::time::{Duration, Instant};
use stopar_app::{Command, GuidedInfo, KeysWork, LuaKeys, Origin, PlayerKey, PlayerKeys};

/// How often it is looked up whether the game has a window on the X server.
const LOOK: Duration = Duration::from_secs(3);
/// Rounds in the overview.
const ROUNDS: usize = 6;

pub struct GuidedForm {
    pub focus: FocusHandle,
}

/// The keys of the player and whether they work.
#[derive(Default)]
pub struct Player {
    grabber: Option<GameKeys>,
    /// What the keys were taken for. As soon as something is different, they are taken anew.
    asked: Option<Asked>,
    /// Another program has one of the keys, or the keyboard does not have it.
    taken: bool,
    /// The keys are taken from all windows.
    everywhere: bool,
    /// On Wayland: whether the game can be reached, and when it was looked up.
    reached: Option<(i32, Instant, bool)>,
    told: Option<PlayerKeys>,
    /// The user has closed the overview of this search.
    pub hidden: bool,
    /// Why the keys do not work in the game.
    pub problem: Option<&'static str>,
}

/// The process of the game, the keys of the player, and those that Lua has already.
#[derive(PartialEq)]
struct Asked {
    pid: i32,
    keys: Vec<LuaKeys>,
    of_lua: Vec<LuaKeys>,
}

fn index(key: PlayerKey) -> usize {
    match key {
        PlayerKey::Changed => 0,
        PlayerKey::Same => 1,
    }
}

impl Main {
    pub fn player_key(&self, key: PlayerKey) -> Option<Combination> {
        // One in a damaged file of settings must not take keys of writing.
        Combination::of(&self.settings.agent_keys[index(key)]).filter(|c| !c.is_writing())
    }

    /// Tells the session which keys the player has and whether they work, so that an agent can say it before a search.
    fn tell_keys(&mut self, cx: &mut Context<Self>) {
        let wayland = cx.compositor_name().eq_ignore_ascii_case("wayland");
        let game = self.status.as_ref().filter(|s| s.running).map(|s| s.process.pid);
        let by_lua = self.lua_has_player_key(&self.keys_of_lua());
        let player = &mut self.agents.player;
        if let Some(pid) = game.filter(|_| wayland)
            && player.reached.is_none_or(|(of, at, _)| of != pid || at.elapsed() > LOOK)
        {
            player.reached = Some((pid, Instant::now(), has_x_window(pid as u32)));
        }
        let reached = !wayland || player.reached.is_some_and(|(.., reached)| reached);
        player.problem = match () {
            () if std::env::var_os("DISPLAY").is_none() => Some("there is no X server"),
            () if !reached => Some("the game has a Wayland window, whose keys Stopar cannot see"),
            () if by_lua => Some("Lua of the table uses one of them"),
            () if player.taken => Some("another program uses one of them"),
            () => None,
        };
        let work = if player.problem.is_none() { KeysWork::InGame } else { KeysWork::OnlyButtons };
        let has_server = std::env::var_os("DISPLAY").is_some();
        self.follow_strip(game.filter(|_| reached && has_server));
        let text = |key| self.player_key(key).map_or("no key".to_owned(), Combination::text);
        let keys = PlayerKeys { changed: text(PlayerKey::Changed), same: text(PlayerKey::Same), work };
        if self.agents.player.told.as_ref() != Some(&keys) {
            self.agents.player.told = Some(keys.clone());
            self.worker.send(Origin::User, Command::AgentKeys(keys), |_| {});
        }
    }

    pub fn write_key(&self) -> Option<Combination> {
        Combination::of(&self.settings.agent_write_key).filter(|c| !c.is_writing())
    }

    /// The strip above this game, or none.
    fn follow_strip(&mut self, game: Option<i32>) {
        let wanted = game.filter(|_| self.settings.agent_strip).and_then(|pid| {
            let corner = self.settings.agent_strip_corner;
            Some(Wanted { pid: pid as u32, key: self.write_key()?, of_lua: self.keys_of_lua(), corner })
        });
        if wanted.is_some() && self.agents.strip.is_none() {
            self.agents.strip = Some(Strip::start(None, self.worker.sender()));
        }
        if let Some(strip) = &mut self.agents.strip {
            strip.set(wanted);
        }
    }

    /// Whether the key is one of the player's, which Stopar keeps for a search now, with whatever modifiers.
    pub fn player_holds(&self, combination: Combination) -> bool {
        let keys = [PlayerKey::Changed, PlayerKey::Same];
        let for_search = self.agents.player.grabber.is_some()
            && keys.into_iter().any(|key| self.player_key(key).is_some_and(|own| own.key == combination.key));
        let writes = self.agents.strip.as_ref().is_some_and(Strip::has_key)
            && self.write_key().is_some_and(|own| own.key == combination.key);
        for_search || writes
    }

    fn lua_has_player_key(&self, of_lua: &[LuaKeys]) -> bool {
        let has = |own: Combination| of_lua.iter().any(|k| Combination::of(&k.keys) == Some(own));
        [PlayerKey::Changed, PlayerKey::Same].into_iter().filter_map(|key| self.player_key(key)).any(has)
    }

    /// Takes the two keys while a search runs, and gives them back with its end.
    fn watch_player(&mut self, runs: bool, cx: &mut Context<Self>) {
        let game = self.status.as_ref().filter(|s| s.running && runs).map(|s| s.process.pid);
        let Some(pid) = game else {
            let had = self.agents.player.grabber.take().is_some();
            self.agents.player.asked = None;
            (self.agents.player.taken, self.agents.player.everywhere) = (false, false);
            if had {
                self.keys_are_free(cx);
            }
            return;
        };
        let keys: Vec<LuaKeys> = [PlayerKey::Changed, PlayerKey::Same]
            .into_iter()
            .filter_map(|key| Some(LuaKeys { id: index(key) as u32, keys: self.player_key(key)?.numbers() }))
            .collect();
        let asked = Asked { pid, keys, of_lua: self.keys_of_lua() };
        if let Some(grabber) = &self.agents.player.grabber {
            self.agents.player.everywhere = grabber.is_everywhere();
        }
        if self.agents.player.asked.as_ref() == Some(&asked) {
            return;
        }
        let same_game = self.agents.player.asked.as_ref().is_some_and(|a| a.pid == pid);
        let worker = self.worker.sender();
        let press = move |id| {
            let key = if id == 0 { PlayerKey::Changed } else { PlayerKey::Same };
            worker.send(Origin::User, Command::PressAgentKey(key), |_| {});
        };
        let known = self.agents.player.grabber.take().filter(|_| same_game);
        // Both or none, so that it is clear what works.
        let free = asked.keys.len() == 2 && !self.lua_has_player_key(&asked.of_lua);
        let grabber = if free { known.or_else(|| GameKeys::start(None, pid as u32, press)) } else { None };
        let grabber = grabber.filter(|g| g.set(&asked.keys, &asked.of_lua));
        let player = &mut self.agents.player;
        player.taken = grabber.is_none();
        player.everywhere = grabber.as_ref().is_some_and(GameKeys::is_everywhere);
        (player.grabber, player.asked) = (grabber, Some(asked));
        self.keys_are_free(cx);
    }

    /// The user has chosen another key, which counts at once.
    pub fn player_keys_changed(&mut self, cx: &mut Context<Self>) {
        if self.agents.info.on {
            self.watch_player(self.agents.info.guided.is_some(), cx);
            self.tell_keys(cx);
        }
    }

    /// Called with each state of the session: keys, sounds and the overview.
    pub fn accept_guided(
        &mut self,
        before: Option<&GuidedInfo>,
        ended: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = self.agents.info.guided.clone();
        if self.agents.info.on {
            self.watch_player(now.is_some(), cx);
            self.tell_keys(cx);
        } else {
            self.watch_player(false, cx);
            if self.agents.strip.take().is_some_and(|strip| strip.has_key()) {
                self.keys_are_free(cx);
            }
        }
        let sound = self.settings.agent_sound;
        if self.agents.info.guided_ended > ended {
            if sound {
                Sound::End.play();
            }
            if matches!(self.modal, Some(Modal::Guided(_))) {
                self.close_modal(window, cx);
            }
            let left = self.info.as_ref().map_or(0, |i| i.results);
            let left = if left == 1 { "1 address is".to_owned() } else { format!("{} addresses are", thousands(left)) };
            self.say(format!("The search with the player has ended, {left} left."), cx);
        } else if let Some(now) = &now
            && now.done > before.map_or(0, |b| b.done)
            && sound
        {
            Sound::Round.play();
        }
        if now.is_none() {
            self.agents.player.hidden = false;
        }
        let free = self.modal.is_none() && self.menu.is_none() && self.editing.is_none();
        if now.is_some() && free && !self.agents.player.hidden {
            self.open_modal(Modal::Guided(GuidedForm { focus: cx.focus_handle() }), window, cx);
        }
    }

    pub fn press_player_key(&mut self, key: PlayerKey, window: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::PressAgentKey(key), window, cx, |_, _, _, _| {});
    }

    pub fn guided_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(info) = self.agents.info.guided.as_deref() else { return div() };
        let small = |text: &'static str| div().text_size(px(12.)).text_color(rgb(TEXT_2)).child(text);
        let work = info.keys.work == KeysWork::InGame;
        let left = match info.results {
            None => "…".to_owned(),
            Some(n) => thousands(n),
        };
        let state = match (info.reading, info.results) {
            (false, Some(0)) => "Nothing is left. If the last key was a mistake, take it back.",
            (true, None) => "Reading the first values. Wait for the sound.",
            (true, _) => "Comparing. Wait for the sound.",
            (false, _) => "Ready for the next key.",
        };
        let key = |id: &'static str, key: PlayerKey, name: &str, does: &'static str| {
            column()
                .id(id)
                .role(Role::Button)
                .aria_label(does)
                .flex_1()
                .items_center()
                .gap(px(8.))
                .py(px(14.))
                .border_1()
                .border_color(rgb(LINE_STRONG))
                .rounded(px(6.))
                .bg(rgb(RAISED))
                .hover(|s| s.bg(rgb(0x212327)))
                .tab_index(0)
                .focus_visible(|s| s.shadow(ring()))
                .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(name.to_owned()))
                .child(div().text_color(rgb(TEXT_2)).child(does))
                .on_click(cx.listener(move |this, _, window, cx| this.press_player_key(key, window, cx)))
        };
        let note = match self.agents.player.problem {
            _ if work && self.agents.player.everywhere => {
                "Stopar cannot tell which window belongs to the game, so until the search ends, the keys count in all \
                 windows and no program gets them."
                    .into()
            }
            _ if work => {
                "The keys work in the game, also with Shift, Ctrl or Alt held, and the game does not get them. In other \
                 windows they are as always."
                    .into()
            }
            Some(why) => format!("The keys do not work in the game, because {why}. Click them here instead."),
            None => "Click the keys here.".to_owned(),
        };
        let skip = info.rounds.len().saturating_sub(ROUNDS);
        let rounds = info.rounds.iter().enumerate().skip(skip).map(|(i, round)| {
            row()
                .h(px(22.))
                .gap(px(10.))
                .child(div().w(px(20.)).text_color(rgb(TEXT_3)).child((i + 1).to_string()))
                .child(line(round.what.clone()).flex_1())
                .when(round.keys.len() > 1, |this| {
                    this.child(div().text_color(rgb(TEXT_3)).child(format!("{} keys at once", round.keys.len())))
                })
                .child(mono(thousands(round.results)))
        });
        let who = crate::agents::shortened(&info.from, 28);
        column()
            .w(px(560.))
            .child(Self::head(
                format!("Search with agent “{who}”"),
                Some(format!("{}:{:02} left", info.left / 60, info.left % 60)),
            ))
            .child(
                column()
                    .p(px(14.))
                    .gap(px(14.))
                    .child(
                        column()
                            .gap(px(4.))
                            .child(small("The agent says"))
                            .child(div().text_color(rgb(TEXT)).child(format!("“{}”", info.instruction))),
                    )
                    .child(
                        column()
                            .items_center()
                            .gap(px(2.))
                            .child(div().text_size(px(44.)).line_height(px(50.)).font_family(MONO).child(left))
                            .child(small("addresses left"))
                            .child(div().text_color(rgb(if info.reading { CHANGED } else { OK })).child(state)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(10.))
                            .child(key("player-changed", PlayerKey::Changed, &info.keys.changed, info.change))
                            .child(key("player-same", PlayerKey::Same, &info.keys.same, "Nothing happened")),
                    )
                    .child(
                        row().justify_center().child(
                            Button::new("take-key-back", "I pressed the last key by mistake")
                                .small()
                                .enabled(info.can_take_back)
                                .build(cx.listener(|this, _, window, cx| {
                                    this.run(Command::TakeBackAgentKey, window, cx, |_, _, _, _| {});
                                })),
                        ),
                    )
                    .child(div().text_size(px(12.)).text_color(rgb(if work { TEXT_3 } else { CHANGED })).child(note))
                    .when(!info.rounds.is_empty(), |this| this.child(column().child(small("Rounds")).children(rounds))),
            )
            .child(
                dialog_foot()
                    .child(Button::new("hide-guided", "Hide").ghost().keys("Esc").build(cx.listener(
                        |this, _, window, cx| {
                            this.agents.player.hidden = true;
                            this.close_modal(window, cx);
                        },
                    )))
                    .child(space())
                    .child(Button::new("stop-guided", "Stop the search").icon("square").build(
                        cx.listener(|this, _, window, cx| this.run(Command::EndGuided, window, cx, |_, _, _, _| {})),
                    )),
            )
    }
}
