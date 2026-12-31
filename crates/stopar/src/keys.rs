//! Keys that Lua scripts wait for.
//!
//! In its own window, Stopar sees them as any program does. Elsewhere it asks the X server for exactly these keys, and
//! each press goes on to the program it was meant for. Nothing else that is typed can be seen this way. On Wayland the
//! X server only knows about windows that run through it, which games from Proton usually do; a native Wayland window
//! keeps its keys to itself.
//!
//! Keys that people write with are taken only in the window of Stopar. A script that asked for all letters could
//! otherwise read what is typed anywhere.

use gpui_kit::Keystroke;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use stopar_app::LuaKeys;
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{Allow, ConnectionExt, GrabMode, ModMask, Window},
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
        let writes = matches!(self.key, 0x08 | 0x09 | 0x0d | 0x20 | 0x30..=0x39 | 0x41..=0x5a);
        writes && !(self.control || self.alt || self.system)
    }

    pub fn text(self) -> String {
        let mut out = String::new();
        for (on, name) in [(self.control, "Ctrl "), (self.alt, "Alt "), (self.shift, "Shift "), (self.system, "Super ")]
        {
            if on {
                out.push_str(name);
            }
        }
        out + &key_name(self.key)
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

fn key_name(key: u8) -> String {
    match key {
        0x30..=0x39 | 0x41..=0x5a => char::from(key).to_string(),
        0x60..=0x69 => format!("Num {}", key - 0x60),
        0x70..=0x87 => format!("F{}", key - 0x6f),
        _ => NAMED.iter().find(|(k, ..)| *k == key).map_or("?", |(_, name, ..)| name).to_owned(),
    }
}

fn gpui_name(key: u8) -> String {
    match key {
        0x60..=0x69 => char::from(b'0' + key - 0x60).to_string(),
        0x30..=0x39 | 0x41..=0x5a | 0x70..=0x87 => key_name(key).to_lowercase(),
        _ => NAMED.iter().find(|(k, ..)| *k == key).map_or("?", |(.., gpui)| gpui).to_owned(),
    }
}

/// Number in Windows, name, symbol in X, and name in GPUI.
const NAMED: [(u8, &str, u32, &str); 25] = [
    (0x08, "Backspace", 0xff08, "backspace"),
    (0x09, "Tab", 0xff09, "tab"),
    (0x0d, "Enter", 0xff0d, "enter"),
    (0x13, "Pause", 0xff13, "pause"),
    (0x1b, "Esc", 0xff1b, "escape"),
    (0x20, "Space", 0x20, "space"),
    (0x21, "Page Up", 0xff55, "pageup"),
    (0x22, "Page Down", 0xff56, "pagedown"),
    (0x23, "End", 0xff57, "end"),
    (0x24, "Home", 0xff50, "home"),
    (0x25, "Left", 0xff51, "left"),
    (0x26, "Up", 0xff52, "up"),
    (0x27, "Right", 0xff53, "right"),
    (0x28, "Down", 0xff54, "down"),
    (0x2c, "Print", 0xff61, "printscreen"),
    (0x2d, "Insert", 0xff63, "insert"),
    (0x2e, "Delete", 0xffff, "delete"),
    (0x6a, "Num *", 0xffaa, "*"),
    (0x6b, "Num +", 0xffab, "+"),
    (0x6d, "Num -", 0xffad, "-"),
    (0x6e, "Num .", 0xffae, "."),
    (0x6f, "Num /", 0xffaf, "/"),
    (0x90, "Num Lock", 0xff7f, "numlock"),
    (0x91, "Scroll Lock", 0xff14, "scrolllock"),
    (0x14, "Caps Lock", 0xffe5, "capslock"),
];

fn keysym(key: u8) -> Option<u32> {
    Some(match key {
        0x30..=0x39 => key.into(),
        // Small letters.
        0x41..=0x5a => u32::from(key) + 0x20,
        0x60..=0x69 => 0xffb0 + u32::from(key - 0x60),
        0x70..=0x87 => 0xffbe + u32::from(key - 0x70),
        _ => NAMED.iter().find(|(k, ..)| *k == key)?.2,
    })
}

type Pressed = Box<dyn Fn(u32) + Send>;
type Codes = Arc<Mutex<HashMap<(u8, u16), u32>>>;

/// Keys taken over from the X server. They return when it is dropped, and also when Stopar crashes.
pub struct Grabber {
    connection: Arc<RustConnection>,
    root: Window,
    codes: Codes,
}

/// Locks do not matter for a combination.
const LOCKS: [u16; 4] = [0, 1 << 1, 1 << 4, 1 << 1 | 1 << 4];

impl Grabber {
    /// `None` without an X server.
    pub fn start(pressed: Pressed) -> Option<Self> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let connection = Arc::new(connection);
        let root = connection.setup().roots.get(screen)?.root;
        let codes = Codes::default();
        let (server, known) = (connection.clone(), codes.clone());
        let listen = move || {
            let mut last: HashMap<u32, Instant> = HashMap::new();
            while let Ok(event) = server.wait_for_event() {
                let Event::KeyPress(key) = event else {
                    // The one that ends this thread, see `drop`.
                    if matches!(event, Event::ClientMessage(_)) {
                        return;
                    }
                    continue;
                };
                // First of all the program with the focus gets the key; until then the keyboard waits.
                let _ = server.allow_events(Allow::REPLAY_KEYBOARD, key.time);
                let _ = server.flush();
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
        Some(Self { connection, root, codes })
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
                let grab = self.connection.grab_key(false, root, mask, code, GrabMode::ASYNC, GrabMode::SYNC);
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
        let setup = self.connection.setup();
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let map = self.connection.get_keyboard_mapping(first, last - first + 1).ok()?.reply().ok()?;
        let per = usize::from(map.keysyms_per_keycode).max(1);
        // The digits of the number pad are on the second level.
        let at = map.keysyms.chunks(per).position(|all| all.iter().take(2).any(|s| *s == sym))?;
        u8::try_from(usize::from(first) + at).ok()
    }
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
