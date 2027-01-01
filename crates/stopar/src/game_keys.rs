//! The two keys of the player, taken from the X server while a search by an agent runs.
//!
//! They are taken only from the windows of the game: the X server gives them to Stopar when the game has the focus, and
//! to everybody else as always. Only when no window belongs to the process of the game, for example because another
//! process draws it, are they taken everywhere. A player often holds Shift, Ctrl or Alt to run or to crouch, so a key
//! without a modifier counts with them as well, unless another program uses that combination.
//!
//! The game does not get the key being pressed. Tried in Wine and Proton, 64-bit and 32-bit: there is no message about
//! it, the state of the key stays up, there is no raw input and the game keeps the focus. Everything after the press
//! goes to the game again, or it would not learn that the player has let go of another key meanwhile. That includes the
//! release of this one, which means nothing without a press. A native game that reads the keyboard past the X server
//! would see the key.

use crate::keys::{Combination, LOCKS, codes_of, keysym};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    thread,
    time::Duration,
};
use stopar_app::LuaKeys;
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{AtomEnum, ConnectionExt, GrabMode, MapState, ModMask, Window, WindowClass},
    },
    rust_connection::RustConnection,
};

/// How often new windows of the game are looked for. Some make another one when they go to the whole screen.
const LOOK: Duration = Duration::from_secs(1);
/// How often it is looked up whether a pressed key is still down.
const DOWN: Duration = Duration::from_millis(10);
/// Most windows that are looked at in one depth.
const MOST: usize = 4000;
/// What may be held together with a key. The last one is the right Alt of keyboards on which it writes letters.
const HELD: [u16; 4] = [1, 1 << 2, 1 << 3, 1 << 7];

/// The code of a key with the modifiers that are held.
type Pressed = (u8, u16);

#[derive(Default)]
struct State {
    windows: Vec<Window>,
    /// The keys are taken from all windows, because that of the game is not known.
    everywhere: bool,
    /// Which number each of them has.
    ids: HashMap<Pressed, u32>,
    ended: bool,
}

struct Shared {
    connection: RustConnection,
    root: Window,
    pid: u32,
    state: Mutex<State>,
}

/// The keys return when it is dropped, and also when Stopar crashes.
pub struct GameKeys {
    shared: Arc<Shared>,
    /// Only its end matters, which ends the thread that looks for windows.
    _end: Sender<()>,
}

impl GameKeys {
    /// `None` without an X server.
    pub fn start(display: Option<&str>, pid: u32, pressed: impl Fn(u32) + Send + 'static) -> Option<Self> {
        let (connection, screen) = x11rb::connect(display).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        let shared = Arc::new(Shared { connection, root, pid, state: Mutex::default() });
        {
            let mut state = shared.state.lock().unwrap();
            state.windows = windows_of(&shared.connection, root, pid).unwrap_or_default();
            state.everywhere = state.windows.is_empty();
        }
        let listens = shared.clone();
        thread::Builder::new().name("keys".into()).spawn(move || listens.listen(pressed)).ok()?;
        let (end, ended) = channel();
        let follows = shared.clone();
        let follow = move || {
            while ended.recv_timeout(LOOK) == Err(RecvTimeoutError::Timeout) {
                follows.look();
            }
        };
        thread::Builder::new().name("windows".into()).spawn(follow).ok()?;
        Some(Self { shared, _end: end })
    }

    /// Takes these keys instead of the earlier ones, but not the combinations of `others`. Returns `false` when
    /// another program has one of them or the keyboard does not. Then none is taken.
    pub fn set(&self, keys: &[LuaKeys], others: &[LuaKeys]) -> bool {
        let shared = &self.shared;
        let mut state = shared.state.lock().unwrap();
        shared.release(&state);
        state.ids.clear();
        let code = |c: Combination| codes_of(&shared.connection, &[keysym(c.key)?])?.first().copied();
        let find = |keys: &LuaKeys| {
            let combination = Combination::of(&keys.keys).filter(|c| !c.is_writing())?;
            Some((code(combination)?, u16::from(combination.mask())))
        };
        let Some(own) = keys.iter().map(find).collect::<Option<Vec<Pressed>>>() else { return false };
        // A program that has a key everywhere gets it before the game does.
        let plain: Vec<Pressed> = own.iter().flat_map(|(code, mask)| LOCKS.map(|lock| (*code, mask | lock))).collect();
        let free = shared.grab(shared.root, &plain).len() == plain.len();
        shared.ungrab(shared.root);
        if !free {
            return false;
        }
        let others: Vec<Pressed> = others.iter().filter_map(find).collect();
        for ((code, mask), id) in own.iter().zip(keys.iter().map(|k| k.id)) {
            for held in with_held(*mask) {
                let pressed = (*code, held);
                // With two that fit, such as F5 and Shift F5, the exact one counts.
                let closer = own.iter().any(|(c, m)| c == code && m & held == *m && m & mask == *mask && m != mask);
                if !closer && !others.contains(&pressed) {
                    state.ids.insert(pressed, id);
                }
            }
        }
        shared.take(&state, &if state.everywhere { vec![shared.root] } else { state.windows.clone() });
        true
    }

    /// Whether the keys are taken from other programs as well, because the window of the game is not known.
    pub fn is_everywhere(&self) -> bool {
        self.shared.state.lock().unwrap().everywhere
    }
}

/// The modifiers together with others that the player may hold.
fn with_held(mask: u16) -> Vec<u16> {
    let mut all: Vec<u16> = (0u16..16)
        .map(|n| HELD.iter().enumerate().filter(|(i, _)| n & 1 << i != 0).fold(mask, |mask, (_, bit)| mask | bit))
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

impl Shared {
    /// Asks for all of them at once. Returns those that no other program has.
    fn grab(&self, window: Window, keys: &[Pressed]) -> Vec<Pressed> {
        // The keyboard waits until the press has been read, so that nothing that follows it is lost.
        let (pointer, keyboard) = (GrabMode::ASYNC, GrabMode::SYNC);
        let ask =
            |(code, mask): &Pressed| self.connection.grab_key(false, window, (*mask).into(), *code, pointer, keyboard);
        let asked: Vec<_> = keys.iter().map(|key| (*key, ask(key))).collect();
        let got = asked.into_iter().filter_map(|(key, asked)| asked.ok()?.check().ok().map(|()| key));
        got.collect()
    }

    fn ungrab(&self, window: Window) {
        let _ = self.connection.ungrab_key(0u8, window, ModMask::ANY);
    }

    /// Combinations that another program has stay with it.
    fn take(&self, state: &State, windows: &[Window]) {
        let all: Vec<Pressed> = state.ids.keys().flat_map(|(code, mask)| LOCKS.map(|l| (*code, mask | l))).collect();
        for window in windows {
            self.grab(*window, &all);
        }
    }

    /// The windows are free when it returns, so that somebody else can take the keys right after.
    fn release(&self, state: &State) {
        state.windows.iter().chain([&self.root]).for_each(|window| self.ungrab(*window));
        let _ = self.connection.get_input_focus().map(|reply| reply.reply());
    }

    /// Takes the keys from windows that are new.
    fn look(&self) {
        let Some(now) = windows_of(&self.connection, self.root, self.pid) else { return };
        let mut state = self.state.lock().unwrap();
        // A game that has shown a window is known, even if it has none for a moment.
        if state.ended || now.is_empty() {
            return;
        }
        let new: Vec<Window> = now.iter().filter(|window| !state.windows.contains(window)).copied().collect();
        if state.everywhere {
            self.release(&state);
            state.everywhere = false;
        }
        self.take(&state, &new);
        state.windows = now;
    }

    fn listen(&self, pressed: impl Fn(u32)) {
        let mut down: Vec<u8> = Vec::new();
        loop {
            let event = if down.is_empty() {
                self.connection.wait_for_event().map(Some)
            } else {
                self.connection.poll_for_event()
            };
            let Ok(event) = event else { return };
            match event {
                Some(Event::KeyPress(key)) => {
                    let _ = self.connection.ungrab_keyboard(key.time);
                    let _ = self.connection.flush();
                    // A held key repeats.
                    if down.contains(&key.detail) {
                        continue;
                    }
                    down.push(key.detail);
                    let held = u16::from(key.state) & 0xff & !LOCKS[3];
                    let id = self.state.lock().unwrap().ids.get(&(key.detail, held)).copied();
                    if let Some(id) = id {
                        pressed(id);
                    }
                }
                // The one that ends this thread, see `drop`.
                Some(Event::ClientMessage(_)) => return,
                Some(_) => {}
                None => {
                    thread::sleep(DOWN);
                    let keys = self.connection.query_keymap().ok().and_then(|reply| reply.reply().ok());
                    let Some(keys) = keys.map(|reply| reply.keys) else { return };
                    down.retain(|code| keys[usize::from(code / 8)] & 1 << (code % 8) != 0);
                }
            }
        }
    }
}

/// Windows of the process with what they show, the outermost ones. None when it has only such that were never shown, which
/// programs use for themselves.
fn windows_of(connection: &RustConnection, root: Window, pid: u32) -> Option<Vec<Window>> {
    let atom = |name: &[u8]| Some(connection.intern_atom(true, name).ok()?.reply().ok()?.atom);
    let (pid_atom, state_atom) = (atom(b"_NET_WM_PID")?, atom(b"WM_STATE")?);
    let (mut found, mut shown) = (Vec::new(), false);
    // Window managers put windows into frames of their own.
    let mut level = vec![root];
    for _ in 0..4 {
        // All of them are asked at once, because there can be hundreds.
        let inside: Vec<_> = level.iter().map(|window| connection.query_tree(*window)).collect();
        let inside = inside.into_iter().filter_map(|tree| Some(tree.ok()?.reply().ok()?.children));
        let inside: Vec<Window> = inside.flatten().take(MOST).collect();
        let owners: Vec<_> = inside
            .iter()
            .map(|window| connection.get_property(false, *window, pid_atom, AtomEnum::CARDINAL, 0, 1))
            .collect();
        level.clear();
        for (window, owner) in inside.into_iter().zip(owners) {
            let owner = owner.ok().and_then(|reply| reply.reply().ok()?.value32()?.next());
            if owner != Some(pid) {
                level.push(window);
                continue;
            }
            let about = connection.get_window_attributes(window).ok().and_then(|reply| reply.reply().ok());
            let Some(about) = about.filter(|a| a.class == WindowClass::INPUT_OUTPUT) else { continue };
            // A window manager marks also those that are hidden now.
            let marked = || {
                let state =
                    connection.get_property(false, window, state_atom, AtomEnum::ANY, 0, 1).ok()?.reply().ok()?;
                Some(state.type_ != u32::from(AtomEnum::NONE))
            };
            shown |= about.map_state != MapState::UNMAPPED || state_atom != 0 && marked() == Some(true);
            found.push(window);
        }
    }
    Some(if shown { found } else { Vec::new() })
}

/// Whether the X server has a window of the process. A game with a Wayland window of its own has none.
pub fn has_x_window(pid: u32) -> bool {
    let look = || {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        windows_of(&connection, root, pid)
    };
    look().is_some_and(|windows| !windows.is_empty())
}

impl Drop for GameKeys {
    fn drop(&mut self) {
        let shared = &self.shared;
        let mut state = shared.state.lock().unwrap();
        state.ended = true;
        shared.release(&state);
        // Wakes up the thread that listens. The message goes to a window of our own.
        crate::keys::wake(&shared.connection, shared.root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Grabber;
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        sync::mpsc::Receiver,
    };
    use x11rb::{
        protocol::xproto::{CreateWindowAux, EventMask, InputFocus, PropMode},
        wrapper::ConnectionExt as _,
    };

    const GAME: u32 = 1234;

    fn key(id: u32, keys: &[u8]) -> LuaKeys {
        LuaKeys { id, keys: keys.to_vec() }
    }

    /// An X server of its own, with the program that people use to press keys from scripts.
    struct Server {
        child: Child,
        display: String,
        /// The programs in it.
        x: RustConnection,
        root: Window,
        told: (Sender<u32>, Receiver<u32>),
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Server {
        fn start() -> Option<Self> {
            let server = Command::new("Xvfb")
                .args(["-displayfd", "1", "-screen", "0", "320x200x24", "-nolisten", "tcp"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            if server.is_err() || Command::new("xdotool").arg("version").output().is_err() {
                eprintln!("skipped: Xvfb or xdotool is missing");
                return None;
            }
            let mut child = server.unwrap();
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
            let display = format!(":{}", line.trim());
            let (x, screen) = x11rb::connect(Some(&display)).unwrap();
            let root = x.setup().roots[screen].root;
            Some(Self { child, display, x, root, told: channel() })
        }

        /// A window with the focus.
        fn window(&self, pid: Option<u32>) -> Window {
            let window = self.x.generate_id().unwrap();
            let mask = EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::EXPOSURE | EventMask::FOCUS_CHANGE;
            let events = CreateWindowAux::new().event_mask(mask);
            let kind = WindowClass::INPUT_OUTPUT;
            self.x.create_window(0, window, self.root, 0, 0, 99, 99, 0, kind, 0, &events).unwrap();
            if let Some(pid) = pid {
                let atom = self.x.intern_atom(false, b"_NET_WM_PID").unwrap().reply().unwrap().atom;
                self.x.change_property32(PropMode::REPLACE, window, atom, AtomEnum::CARDINAL, &[pid]).unwrap();
            }
            self.x.map_window(window).unwrap().check().unwrap();
            while !matches!(self.x.wait_for_event().unwrap(), Event::Expose(_)) {}
            self.focus(window);
            window
        }

        fn focus(&self, window: Window) {
            self.x.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME).unwrap().check().unwrap();
        }

        fn keys(&self) -> GameKeys {
            let sender = self.told.0.clone();
            GameKeys::start(Some(&self.display), GAME, move |id| sender.send(id).unwrap()).unwrap()
        }

        /// Presses keys, and returns those that Stopar was told about and the numbers of those that windows got:
        /// how many were pressed and released.
        fn press(&self, args: &[&str]) -> (Vec<u32>, usize, usize) {
            assert!(Command::new("xdotool").env("DISPLAY", &self.display).args(args).status().unwrap().success());
            thread::sleep(Duration::from_millis(150));
            self.x.sync().unwrap();
            let (mut pressed, mut released) = (0, 0);
            while let Some(event) = self.x.poll_for_event().unwrap() {
                pressed += usize::from(matches!(event, Event::KeyPress(_)));
                released += usize::from(matches!(event, Event::KeyRelease(_)));
            }
            (self.told.1.try_iter().collect(), pressed, released)
        }
    }

    #[test]
    fn keys_of_the_player_do_not_reach_the_game() {
        let Some(x) = Server::start() else { return };
        x.window(Some(GAME));
        let player = x.keys();
        assert!(player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]) && !player.is_everywhere());
        let (told, pressed, _) = x.press(&["key", "Home", "End", "a"]);
        assert_eq!((told, pressed), (vec![7, 8], 1), "only the letter reaches the game");
        // Held for a second, which is one press however often it repeats.
        let (told, pressed, _) = x.press(&["keydown", "Home", "sleep", "1", "keyup", "Home"]);
        assert_eq!((told, pressed), (vec![7], 0));
        // What the player lets go of meanwhile does not stay pressed in the game.
        let (told, pressed, released) = x
            .press(&["keydown", "w", "keydown", "Home", "sleep", "0.1", "keyup", "w", "sleep", "0.1", "keyup", "Home"]);
        assert_eq!((told, pressed), (vec![7], 1));
        assert!(released >= 1);
        // After the search they belong to the game again. Those for Lua reach both.
        drop(player);
        assert_eq!(x.press(&["key", "Home"]), (vec![], 1, 1));
        let sender = x.told.0.clone();
        let lua = Grabber::on(Some(&x.display), Box::new(move |id| sender.send(id).unwrap())).unwrap();
        assert!(lua.set(&[key(7, &[0x24])]).is_empty());
        let (told, pressed, _) = x.press(&["key", "Home"]);
        assert_eq!((told, pressed), (vec![7], 1));
    }

    /// Whoever runs or crouches holds another key.
    #[test]
    fn keys_work_with_shift_ctrl_and_alt_held() {
        let Some(x) = Server::start() else { return };
        x.window(Some(GAME));
        let player = x.keys();
        assert!(player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]));
        for held in [&["Shift_L"][..], &["Control_L"], &["Alt_L"], &["Shift_L", "Control_L", "Alt_L"]] {
            let mut args = Vec::new();
            held.iter().for_each(|k| args.extend(["keydown", k]));
            args.extend(["key", "Home", "key", "End"]);
            held.iter().for_each(|k| args.extend(["keyup", k]));
            let (told, pressed, _) = x.press(&args);
            assert_eq!((told, pressed), (vec![7, 8], held.len()), "{held:?}");
        }
        // One with a modifier is still another key than the one without.
        assert!(player.set(&[key(1, &[0x74]), key(2, &[0x10, 0x74])], &[]));
        for (args, id) in [
            (&["key", "F5"][..], 1),
            (&["key", "shift+F5"], 2),
            (&["key", "ctrl+F5"], 1),
            (&["key", "ctrl+shift+F5"], 2),
        ] {
            assert_eq!(x.press(args).0, [id], "{args:?}");
        }
    }

    /// For example a desktop, which has its shortcuts everywhere.
    #[test]
    fn a_shortcut_of_another_program_leaves_the_plain_key_alone() {
        for knows_window in [true, false] {
            let Some(x) = Server::start() else { return };
            x.window(knows_window.then_some(GAME));
            let desktop = Grabber::on(Some(&x.display), Box::new(|_| {})).unwrap();
            assert!(desktop.set(&[key(1, &[0x11, 0x24])]).is_empty());
            let player = x.keys();
            assert!(player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]), "{knows_window}");
            assert_eq!(player.is_everywhere(), !knows_window);
            assert_eq!(x.press(&["key", "Home", "shift+Home", "End"]).0, [7, 7, 8]);
            // The key itself is another thing. After that, others can be chosen.
            drop(desktop);
            let desktop = Grabber::on(Some(&x.display), Box::new(|_| {})).unwrap();
            player.set(&[], &[]);
            assert!(desktop.set(&[key(1, &[0x24])]).is_empty());
            assert!(!player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]));
            assert!(x.press(&["key", "End"]).0.is_empty(), "both or none");
            assert!(player.set(&[key(7, &[0x77]), key(8, &[0x78])], &[]));
            assert_eq!(x.press(&["key", "F8", "F9"]).0, [7, 8]);
            // Combinations of scripts are left to them.
            assert!(player.set(&[key(7, &[0x77]), key(8, &[0x78])], &[key(0, &[0x11, 0x77])]));
            let (told, pressed, _) = x.press(&["key", "ctrl+F8"]);
            assert_eq!((told, pressed), (vec![], 2));
        }
    }

    #[test]
    fn keys_count_only_in_the_game() {
        let Some(x) = Server::start() else { return };
        let other = x.window(Some(GAME + 1));
        let player = x.keys();
        assert!(player.set(&[key(7, &[0x24]), key(8, &[0x23])], &[]));
        // Nothing says which window is that of the game.
        assert!(player.is_everywhere());
        assert_eq!(x.press(&["key", "Home"]).0, [7]);
        // Once it appears, other programs have their keys back.
        let game = x.window(Some(GAME));
        thread::sleep(LOOK + Duration::from_millis(300));
        assert!(!player.is_everywhere());
        x.focus(other);
        assert_eq!(x.press(&["key", "Home", "End"]), (vec![], 2, 2));
        x.focus(game);
        let (told, pressed, _) = x.press(&["key", "Home", "End"]);
        assert_eq!((told, pressed), (vec![7, 8], 0));
        // A new window of the game, for example for the whole screen.
        x.x.destroy_window(game).unwrap().check().unwrap();
        x.window(Some(GAME));
        thread::sleep(LOOK + Duration::from_millis(300));
        let (told, pressed, _) = x.press(&["key", "End"]);
        assert_eq!((told, pressed), (vec![8], 0));
    }
}
