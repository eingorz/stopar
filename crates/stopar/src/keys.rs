//! Keys that Lua scripts wait for, and those of the player for a search by an agent.
//!
//! In its own window, Stopar sees them as any program does. Elsewhere it asks the X server for exactly these keys, and
//! each press goes on to the program it was meant for. Nothing else that is typed can be seen this way. On Wayland the
//! X server only knows about windows that run through it, which games from Proton usually do; a native Wayland window
//! keeps its keys to itself.
//!
//! Keys that people write with are taken only in the window of Stopar. A script that asked for all letters could
//! otherwise read what is typed anywhere.
//!
//! The two keys of the player are kept from the game while a search runs, so that `Home` does nothing there. Tried in
//! Wine and Proton, 64-bit and 32-bit: the game gets neither the message, nor the state of the key, nor raw input, and
//! it does not lose the focus. A native game that reads the keyboard past the X server would see them.

use gpui_kit::Keystroke;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use stopar_app::{Keyboard, LuaKeys, lua_keys};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{Allow, ConnectionExt, GrabMode, KeyButMask, ModMask, Window},
    },
    rust_connection::RustConnection,
};

/// A held key repeats, and a script should not run each time.
const REPEAT: Duration = Duration::from_millis(100);

/// Where the keys work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Everywhere,
    /// In Stopar, and in games that the X server knows on a Wayland desktop.
    XWindows,
    OnlyHere,
}

/// A combination with one key that is not a modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Combination {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub system: bool,
    /// As Windows numbers it.
    pub key: u8,
}

impl Combination {
    /// `None` when there is no such key, or more of them.
    pub fn of(keys: &[u8]) -> Option<Self> {
        let mut out = Self { control: false, alt: false, shift: false, system: false, key: 0 };
        for &key in keys {
            match key {
                0x11 | 0xa2 | 0xa3 => out.control = true,
                0x12 | 0xa4 | 0xa5 => out.alt = true,
                0x10 | 0xa0 | 0xa1 => out.shift = true,
                0x5b | 0x5c => out.system = true,
                _ if out.key == 0 && keysym(key).is_some() => out.key = key,
                _ => return None,
            }
        }
        (out.key != 0).then_some(out)
    }

    /// Whether the key is part of ordinary writing. The number pad is not counted, tables use it for cheats.
    pub fn is_writing(self) -> bool {
        lua_keys::is_writing(self.key) && !(self.control || self.alt || self.system)
    }

    /// The combination that was pressed in the window of Stopar, if it can be used elsewhere.
    pub fn pressed(key: &Keystroke) -> Option<Self> {
        let m = key.modifiers;
        // Digits stand for those above the letters, not for the number pad.
        let codes = (0x08..=0xdeu8).filter(|code| !(0x60..=0x69).contains(code) && keysym(*code).is_some());
        let code = codes.into_iter().find(|code| key.key.eq_ignore_ascii_case(&gpui_name(*code)))?;
        Some(Self { control: m.control, alt: m.alt, shift: m.shift, system: m.platform, key: code })
    }

    /// As settings keep it.
    pub fn numbers(self) -> Vec<u8> {
        let modifiers = [(self.control, 0x11), (self.alt, 0x12), (self.shift, 0x10), (self.system, 0x5b)];
        modifiers.into_iter().filter(|(on, _)| *on).map(|(_, key)| key).chain([self.key]).collect()
    }

    pub fn text(self) -> String {
        let mut out = String::new();
        for (on, name) in [(self.control, "Ctrl "), (self.alt, "Alt "), (self.shift, "Shift "), (self.system, "Super ")]
        {
            if on {
                out.push_str(name);
            }
        }
        out + &lua_keys::text(self.key)
    }

    /// Whether a key pressed in the window of Stopar is this one. GPUI gives names instead of numbers.
    pub fn is(self, pressed: &Keystroke) -> bool {
        let m = pressed.modifiers;
        (m.control, m.alt, m.shift, m.platform) == (self.control, self.alt, self.shift, self.system)
            && pressed.key.eq_ignore_ascii_case(&gpui_name(self.key))
    }

    fn mask(self) -> ModMask {
        let mut mask = ModMask::default();
        for (on, bit) in [
            (self.control, ModMask::CONTROL),
            (self.alt, ModMask::M1),
            (self.shift, ModMask::SHIFT),
            (self.system, ModMask::M4),
        ] {
            if on {
                mask |= bit;
            }
        }
        mask
    }
}

fn gpui_name(key: u8) -> String {
    match key {
        0x60..=0x69 => char::from(b'0' + key - 0x60).to_string(),
        0x30..=0x39 | 0x41..=0x5a | 0x70..=0x87 => lua_keys::text(key).to_lowercase(),
        _ => NAMED.iter().find(|(k, ..)| *k == key).map_or("?", |(.., gpui)| gpui).to_owned(),
    }
}

/// Number in Windows, symbol in X, and name in GPUI.
const NAMED: [(u8, u32, &str); 36] = [
    (0x08, 0xff08, "backspace"),
    (0x09, 0xff09, "tab"),
    (0x0d, 0xff0d, "enter"),
    (0x13, 0xff13, "pause"),
    (0x14, 0xffe5, "capslock"),
    (0x1b, 0xff1b, "escape"),
    (0x20, 0x20, "space"),
    (0x21, 0xff55, "pageup"),
    (0x22, 0xff56, "pagedown"),
    (0x23, 0xff57, "end"),
    (0x24, 0xff50, "home"),
    (0x25, 0xff51, "left"),
    (0x26, 0xff52, "up"),
    (0x27, 0xff53, "right"),
    (0x28, 0xff54, "down"),
    (0x2c, 0xff61, "printscreen"),
    (0x2d, 0xff63, "insert"),
    (0x2e, 0xffff, "delete"),
    (0x6a, 0xffaa, "*"),
    (0x6b, 0xffab, "+"),
    (0x6d, 0xffad, "-"),
    (0x6e, 0xffae, "."),
    (0x6f, 0xffaf, "/"),
    (0x90, 0xff7f, "numlock"),
    (0x91, 0xff14, "scrolllock"),
    (0xba, 0x3b, ";"),
    (0xbb, 0x3d, "="),
    (0xbc, 0x2c, ","),
    (0xbd, 0x2d, "-"),
    (0xbe, 0x2e, "."),
    (0xbf, 0x2f, "/"),
    (0xc0, 0x60, "`"),
    (0xdb, 0x5b, "["),
    (0xdc, 0x5c, "\\"),
    (0xdd, 0x5d, "]"),
    (0xde, 0x27, "'"),
];

fn keysym(key: u8) -> Option<u32> {
    Some(match key {
        0x30..=0x39 => key.into(),
        // Small letters.
        0x41..=0x5a => u32::from(key) + 0x20,
        0x60..=0x69 => 0xffb0 + u32::from(key - 0x60),
        0x70..=0x87 => 0xffbe + u32::from(key - 0x70),
        _ => NAMED.iter().find(|(k, ..)| *k == key)?.1,
    })
}

/// Other keys that can be held, by their symbols in X.
fn held_symbols(key: u8) -> Vec<u32> {
    match key {
        0x10 => vec![0xffe1, 0xffe2],
        0x11 => vec![0xffe3, 0xffe4],
        // On many keyboards the right one writes letters and has a symbol of its own.
        0x12 => vec![0xffe9, 0xffea, 0xfe03],
        0x5b => vec![0xffeb],
        0x5c => vec![0xffec],
        0xa0 => vec![0xffe1],
        0xa1 => vec![0xffe2],
        0xa2 => vec![0xffe3],
        0xa3 => vec![0xffe4],
        0xa4 => vec![0xffe9],
        0xa5 => vec![0xffea, 0xfe03],
        _ => keysym(key).into_iter().collect(),
    }
}

/// Codes of the keys on a keyboard that give one of the symbols.
fn codes_of(connection: &RustConnection, symbols: &[u32]) -> Option<Vec<u8>> {
    let setup = connection.setup();
    let (first, last) = (setup.min_keycode, setup.max_keycode);
    let map = connection.get_keyboard_mapping(first, last - first + 1).ok()?.reply().ok()?;
    let per = usize::from(map.keysyms_per_keycode).max(1);
    // The digits of the number pad are on the second level.
    let gives = |all: &[u32]| all.iter().take(2).any(|s| symbols.contains(s));
    let codes = map.keysyms.chunks(per).enumerate().filter(|(_, all)| gives(all));
    Some(codes.filter_map(|(i, _)| u8::try_from(usize::from(first) + i).ok()).collect())
}

/// Answers whether a key is held down. The X server only tells about all keys at once; what was not asked for is
/// thrown away right here.
pub struct Held {
    connection: Option<RustConnection>,
    root: Window,
    codes: Mutex<HashMap<u8, (Instant, Vec<u8>)>>,
    /// Set by the window.
    free: Arc<AtomicBool>,
}

impl Held {
    pub fn new(free: Arc<AtomicBool>) -> Self {
        let connected = x11rb::connect(None).ok();
        let root = connected.as_ref().and_then(|(c, screen)| Some(c.setup().roots.get(*screen)?.root));
        let connection = connected.filter(|_| root.is_some()).map(|(connection, _)| connection);
        Self { connection, root: root.unwrap_or_default(), codes: Mutex::default(), free }
    }

    pub fn has_server(&self) -> bool {
        self.connection.is_some()
    }

    fn codes(&self, connection: &RustConnection, key: u8) -> Option<Vec<u8>> {
        /// The user may switch to another layout.
        const VALID: Duration = Duration::from_secs(2);
        let mut known = self.codes.lock().unwrap();
        if let Some((at, codes)) = known.get(&key)
            && at.elapsed() < VALID
        {
            return Some(codes.clone());
        }
        let codes = codes_of(connection, &held_symbols(key))?;
        known.insert(key, (Instant::now(), codes.clone()));
        Some(codes)
    }
}

impl Keyboard for Held {
    fn is_down(&self, key: u8) -> Option<bool> {
        let connection = self.connection.as_ref()?;
        let button = match key {
            1 => Some(KeyButMask::BUTTON1),
            2 => Some(KeyButMask::BUTTON3),
            4 => Some(KeyButMask::BUTTON2),
            _ => None,
        };
        if let Some(button) = button {
            let pointer = connection.query_pointer(self.root).ok()?.reply().ok()?;
            return Some(pointer.mask.contains(button));
        }
        let codes = self.codes(connection, key).filter(|codes| !codes.is_empty())?;
        let all = connection.query_keymap().ok()?.reply().ok()?.keys;
        Some(codes.iter().any(|code| all[usize::from(code / 8)] & 1 << (code % 8) != 0))
    }

    fn is_free_in_stopar(&self) -> bool {
        self.free.load(Ordering::Relaxed)
    }
}

type Pressed = Box<dyn Fn(u32) + Send>;
type Codes = Arc<Mutex<HashMap<(u8, u16), u32>>>;

/// Keys taken over from the X server. They return when it is dropped, and also when Stopar crashes.
pub struct Grabber {
    /// The program with the focus does not get the keys.
    keep: bool,
    connection: Arc<RustConnection>,
    root: Window,
    codes: Codes,
}

/// Locks do not matter for a combination.
const LOCKS: [u16; 4] = [0, 1 << 1, 1 << 4, 1 << 1 | 1 << 4];

impl Grabber {
    /// `None` without an X server.
    pub fn start(keep: bool, pressed: Pressed) -> Option<Self> {
        Self::on(None, keep, pressed)
    }

    fn on(display: Option<&str>, keep: bool, pressed: Pressed) -> Option<Self> {
        let (connection, screen) = x11rb::connect(display).ok()?;
        let connection = Arc::new(connection);
        let root = connection.setup().roots.get(screen)?.root;
        let codes = Codes::default();
        let (server, known) = (connection.clone(), codes.clone());
        let listen = move || {
            let mut last: HashMap<u32, Instant> = HashMap::new();
            let mut released: HashMap<u8, u32> = HashMap::new();
            while let Ok(event) = server.wait_for_event() {
                if let Event::KeyRelease(key) = &event {
                    released.insert(key.detail, key.time);
                }
                let Event::KeyPress(key) = event else {
                    // The one that ends this thread, see `drop`.
                    if matches!(event, Event::ClientMessage(_)) {
                        return;
                    }
                    continue;
                };
                if !keep {
                    // First of all the program with the focus gets the key; until then the keyboard waits.
                    let _ = server.allow_events(Allow::REPLAY_KEYBOARD, key.time);
                    let _ = server.flush();
                } else if released.get(&key.detail) == Some(&key.time) {
                    // A held key repeats by being released and pressed at the same time.
                    continue;
                }
                let state = u16::from(key.state) & 0xff & !LOCKS[3];
                let id = known.lock().unwrap().get(&(key.detail, state)).copied();
                if let Some(id) = id
                    && last.get(&id).is_none_or(|at| at.elapsed() > REPEAT)
                {
                    last.insert(id, Instant::now());
                    pressed(id);
                }
            }
        };
        thread::Builder::new().name("keys".into()).spawn(listen).ok()?;
        Some(Self { keep, connection, root, codes })
    }

    /// Takes over these keys instead of the earlier ones. Returns those that another program has already.
    pub fn set(&self, keys: &[LuaKeys]) -> Vec<u32> {
        let mut taken = Vec::new();
        let _ = self.connection.ungrab_key(0u8, self.root, ModMask::ANY);
        let mut codes = HashMap::new();
        for wanted in keys {
            let Some(combination) = Combination::of(&wanted.keys).filter(|c| !c.is_writing()) else { continue };
            let Some(code) = keysym(combination.key).and_then(|sym| self.code(sym)) else {
                taken.push(wanted.id);
                continue;
            };
            let mask = u16::from(combination.mask());
            for lock in LOCKS {
                let (root, mask) = (self.root, ModMask::from(mask | lock));
                let keyboard = if self.keep { GrabMode::ASYNC } else { GrabMode::SYNC };
                let grab = self.connection.grab_key(false, root, mask, code, GrabMode::ASYNC, keyboard);
                if !grab.is_ok_and(|reply| reply.check().is_ok()) && !taken.contains(&wanted.id) {
                    taken.push(wanted.id);
                }
            }
            codes.insert((code, mask), wanted.id);
        }
        codes.retain(|_, id| !taken.contains(id));
        *self.codes.lock().unwrap() = codes;
        let _ = self.connection.flush();
        taken
    }

    /// The key on this keyboard that gives the symbol.
    fn code(&self, sym: u32) -> Option<u8> {
        codes_of(&self.connection, &[sym])?.first().copied()
    }
}

/// Whether the X server has a window of the process. A game with a Wayland window of its own has none.
pub fn has_x_window(pid: u32) -> bool {
    let look = || -> Option<bool> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        let atom = connection.intern_atom(true, b"_NET_WM_PID").ok()?.reply().ok()?.atom;
        let of = |window: Window| {
            let kind = x11rb::protocol::xproto::AtomEnum::CARDINAL;
            let reply = connection.get_property(false, window, atom, kind, 0, 1).ok()?.reply().ok()?;
            reply.value32()?.next()
        };
        // Window managers put windows into frames of their own.
        let mut level = vec![root];
        for _ in 0..4 {
            let inside = |window: &Window| Some(connection.query_tree(*window).ok()?.reply().ok()?.children);
            level = level.iter().filter_map(inside).flatten().take(2000).collect();
            if level.iter().any(|window| of(*window) == Some(pid)) {
                return Some(true);
            }
        }
        Some(false)
    };
    look().unwrap_or(false)
}

impl Drop for Grabber {
    fn drop(&mut self) {
        let _ = self.connection.ungrab_key(0u8, self.root, ModMask::ANY);
        // Wakes up the thread that listens. The message goes to a window of our own.
        let end = || -> Option<()> {
            let window = self.connection.generate_id().ok()?;
            let class = x11rb::protocol::xproto::WindowClass::INPUT_ONLY;
            let more = Default::default();
            self.connection.create_window(0, window, self.root, 0, 0, 1, 1, 0, class, 0, &more).ok()?;
            let event = x11rb::protocol::xproto::ClientMessageEvent::new(32, window, 1u32, [0u32; 5]);
            self.connection.send_event(false, window, Default::default(), event).ok()?;
            self.connection.flush().ok()
        };
        let _ = end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combinations_of_keys() {
        let text = |keys: &[u8]| Combination::of(keys).map(Combination::text);
        assert_eq!(text(&[17, 112]).as_deref(), Some("Ctrl F1"));
        assert_eq!(text(&[0x12, 0x10, 0x41]).as_deref(), Some("Alt Shift A"));
        assert_eq!(text(&[0x61]).as_deref(), Some("Num 1"));
        assert_eq!(text(&[0x22]).as_deref(), Some("Page Down"));
        // Only modifiers, two keys, and a mouse button.
        for keys in [&[17][..], &[65, 66], &[1], &[]] {
            assert_eq!(text(keys), None, "{keys:?}");
        }
        let pressed = |text: &'static str| Keystroke::parse(text).unwrap();
        let f1 = Combination::of(&[17, 112]).unwrap();
        assert!(f1.is(&pressed("ctrl-f1")) && !f1.is(&pressed("f1")) && !f1.is(&pressed("ctrl-f2")));
        assert!(Combination::of(&[0x41]).unwrap().is(&pressed("a")));
    }

    /// On an X server of its own, with the program that people use to press keys from scripts.
    #[test]
    fn keys_of_the_player_do_not_reach_the_game() {
        use std::{
            io::{BufRead, BufReader},
            process::{Command, Stdio},
            sync::mpsc::channel,
        };
        use x11rb::protocol::xproto::{CreateWindowAux, EventMask, InputFocus, WindowClass};
        use x11rb::wrapper::ConnectionExt as _;
        let server = Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", "320x200x24", "-nolisten", "tcp"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        if server.is_err() || Command::new("xdotool").arg("version").output().is_err() {
            eprintln!("skipped: Xvfb or xdotool is missing");
            return;
        }
        struct Server(std::process::Child);
        impl Drop for Server {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut server = Server(server.unwrap());
        let mut line = String::new();
        BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let display = format!(":{}", line.trim());
        let xdotool = |args: &[&str]| {
            assert!(Command::new("xdotool").env("DISPLAY", &display).args(args).status().unwrap().success());
        };

        // The game: a window with the focus.
        let (game, screen) = x11rb::connect(Some(&display)).unwrap();
        let root = game.setup().roots[screen].root;
        let window = game.generate_id().unwrap();
        let events =
            CreateWindowAux::new().event_mask(EventMask::KEY_PRESS | EventMask::EXPOSURE | EventMask::FOCUS_CHANGE);
        game.create_window(0, window, root, 0, 0, 99, 99, 0, WindowClass::INPUT_OUTPUT, 0, &events).unwrap();
        game.map_window(window).unwrap().check().unwrap();
        while !matches!(game.wait_for_event().unwrap(), Event::Expose(_)) {}
        game.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME).unwrap().check().unwrap();
        let gets = || {
            thread::sleep(Duration::from_millis(100));
            game.sync().unwrap();
            let mut keys = 0;
            while let Some(event) = game.poll_for_event().unwrap() {
                keys += usize::from(matches!(event, Event::KeyPress(_)));
            }
            keys
        };
        let (sender, pressed) = channel();
        let start = |keep| {
            let sender = sender.clone();
            let grabber = Grabber::on(Some(&display), keep, Box::new(move |id| sender.send(id).unwrap())).unwrap();
            let keys = [LuaKeys { id: 7, keys: vec![0x24] }, LuaKeys { id: 8, keys: vec![0x23] }];
            assert!(grabber.set(&keys).is_empty());
            grabber
        };
        let told = || {
            thread::sleep(Duration::from_millis(100));
            pressed.try_iter().collect::<Vec<u32>>()
        };

        let player = start(true);
        xdotool(&["key", "Home", "End", "a"]);
        assert_eq!((told(), gets()), (vec![7, 8], 1), "only the letter reaches the game");
        // Held for a second, which is one press however often it repeats.
        xdotool(&["keydown", "Home", "sleep", "1", "keyup", "Home"]);
        assert_eq!((told(), gets()), (vec![7], 0));
        // Another program cannot take them as well, and learns it.
        let other = Grabber::on(Some(&display), true, Box::new(|_| {})).unwrap();
        assert_eq!(other.set(&[LuaKeys { id: 1, keys: vec![0x24] }]), [1]);
        // After the search they belong to the game again. Those for Lua reach both.
        drop(player);
        xdotool(&["key", "Home"]);
        assert_eq!((told(), gets()), (vec![], 1));
        let _lua = start(false);
        xdotool(&["key", "Home"]);
        assert_eq!((told(), gets()), (vec![7], 1));
    }

    #[test]
    fn a_pressed_key_becomes_one_for_the_settings() {
        for (text, numbers) in
            [("home", vec![0x24]), ("end", vec![0x23]), ("ctrl-f7", vec![0x11, 0x76]), ("1", vec![0x31])]
        {
            let combination = Combination::pressed(&Keystroke::parse(text).unwrap()).unwrap();
            assert_eq!(combination.numbers(), numbers, "{text}");
            assert_eq!(Combination::of(&numbers), Some(combination));
        }
    }

    #[test]
    fn writing_is_not_watched_elsewhere() {
        let writing = |keys: &[u8]| Combination::of(keys).unwrap().is_writing();
        for keys in [&[0x41][..], &[0x10, 0x41], &[0x31], &[0x20], &[0x0d]] {
            assert!(writing(keys), "{keys:?}");
        }
        for keys in [&[0x70][..], &[0x11, 0x41], &[0x61], &[0x2d], &[0x12, 0x31]] {
            assert!(!writing(keys), "{keys:?}");
        }
    }
}
