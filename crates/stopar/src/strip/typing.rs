//! The line that the player writes in: what each key gives on their keyboard, also with dead keys, and where the cursor
//! is.

use x11rb::xcb_ffi::XCBConnection;
use xkbcommon::xkb::{self, Keysym, compose, x11};

/// What a key does in the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Typed {
    Text(String),
    Enter,
    Escape,
    Backspace,
    /// The whole word before the cursor.
    BackspaceWord,
    Delete,
    Left,
    Right,
    Home,
    End,
    Nothing,
}

/// The keyboard as the user has set it when the line was opened.
pub struct Keyboard {
    state: xkb::State,
    compose: Option<compose::State>,
}

const SHIFT_LOCK_LEVELS: u32 = 0xff;
const CONTROL: u32 = 1 << 2;
const ALT: u32 = 1 << 3;

impl Keyboard {
    pub fn new(display: Option<&str>) -> Option<Self> {
        let display = display.map(|name| std::ffi::CString::new(name).ok()).unwrap_or_default();
        let (connection, _) = XCBConnection::connect(display.as_deref()).ok()?;
        let (major, minor) = (x11::MIN_MAJOR_XKB_VERSION, x11::MIN_MINOR_XKB_VERSION);
        let (mut a, mut b, mut c, mut d) = (0, 0, 0, 0);
        let flags = x11::SetupXkbExtensionFlags::NoFlags;
        if !x11::setup_xkb_extension(&connection, major, minor, flags, &mut a, &mut b, &mut c, &mut d) {
            return None;
        }
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let device = x11::get_core_keyboard_device_id(&connection);
        if device < 0 {
            return None;
        }
        let keymap = x11::keymap_new_from_device(&context, &connection, device, xkb::KEYMAP_COMPILE_NO_FLAGS);
        if keymap.get_raw_ptr().is_null() {
            return None;
        }
        Some(Self::of(&context, &keymap))
    }

    fn of(context: &xkb::Context, keymap: &xkb::Keymap) -> Self {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"].into_iter().filter_map(std::env::var_os).find(|v| !v.is_empty());
        // Without a table for the locale, dead keys still work as in most of them.
        let table =
            |locale: &std::ffi::OsStr| compose::Table::new_from_locale(context, locale, compose::COMPILE_NO_FLAGS).ok();
        let table = locale.and_then(|locale| table(&locale)).or_else(|| table("en_US.UTF-8".as_ref()));
        let compose = table.map(|table| compose::State::new(&table, compose::STATE_NO_FLAGS));
        Self { state: xkb::State::new(keymap), compose }
    }

    /// `state` has the modifiers in its lower half and the layout in two bits above, as in events of the X server.
    pub fn read(&mut self, code: u8, state: u16) -> Typed {
        let (modifiers, layout) = (u32::from(state) & SHIFT_LOCK_LEVELS, u32::from(state) >> 13 & 3);
        self.state.update_mask(modifiers, 0, 0, 0, 0, layout);
        let code = xkb::Keycode::new(code.into());
        let symbol = self.state.key_get_one_sym(code);
        let control = modifiers & CONTROL != 0;
        match symbol {
            Keysym::Return | Keysym::KP_Enter => return Typed::Enter,
            Keysym::Escape => return Typed::Escape,
            Keysym::BackSpace if control => return Typed::BackspaceWord,
            Keysym::BackSpace => return Typed::Backspace,
            Keysym::Delete | Keysym::KP_Delete => return Typed::Delete,
            Keysym::Left | Keysym::KP_Left => return Typed::Left,
            Keysym::Right | Keysym::KP_Right => return Typed::Right,
            Keysym::Home | Keysym::KP_Home => return Typed::Home,
            Keysym::End | Keysym::KP_End => return Typed::End,
            _ if control || modifiers & ALT != 0 => return Typed::Nothing,
            _ => {}
        }
        if let Some(compose) = &mut self.compose
            && compose.feed(symbol) == compose::FeedResult::Accepted
        {
            match compose.status() {
                compose::Status::Composing => return Typed::Nothing,
                compose::Status::Composed => {
                    let text = compose.utf8();
                    compose.reset();
                    return text.map_or(Typed::Nothing, Typed::Text);
                }
                compose::Status::Cancelled => {
                    compose.reset();
                    return Typed::Nothing;
                }
                compose::Status::Nothing => {}
            }
        }
        let text: String = self.state.key_get_utf8(code).chars().filter(|c| !c.is_control()).collect();
        if text.is_empty() { Typed::Nothing } else { Typed::Text(text) }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    /// In bytes, always between two characters.
    pub cursor: usize,
}

impl Line {
    fn before(&self) -> usize {
        self.text[..self.cursor].char_indices().next_back().map_or(0, |(at, _)| at)
    }

    fn after(&self) -> usize {
        self.text[self.cursor..].chars().next().map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }

    /// Enter and Escape are for whoever has the line.
    pub fn edit(&mut self, typed: &Typed, most: usize) {
        match typed {
            Typed::Text(text) => {
                let room = most.saturating_sub(self.text.chars().count());
                let text: String = text.chars().take(room).collect();
                self.text.insert_str(self.cursor, &text);
                self.cursor += text.len();
            }
            Typed::Backspace => {
                let from = self.before();
                self.text.replace_range(from..self.cursor, "");
                self.cursor = from;
            }
            Typed::BackspaceWord => {
                let head = self.text[..self.cursor].trim_end();
                let from = head.rfind(char::is_whitespace).map_or(0, |at| at + 1);
                // Other kinds of space take more bytes.
                let from = (from..=head.len()).find(|at| head.is_char_boundary(*at)).unwrap_or(0);
                self.text.replace_range(from..self.cursor, "");
                self.cursor = from;
            }
            Typed::Delete => {
                let to = self.after();
                self.text.replace_range(self.cursor..to, "");
            }
            Typed::Left => self.cursor = self.before(),
            Typed::Right => self.cursor = self.after(),
            Typed::Home => self.cursor = 0,
            Typed::End => self.cursor = self.text.len(),
            Typed::Enter | Typed::Escape | Typed::Nothing => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard(layout: &str) -> Keyboard {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap =
            xkb::Keymap::new_from_names(&context, "", "", layout, "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        Keyboard::of(&context, &keymap)
    }

    fn write(keyboard: &mut Keyboard, keys: &[(u8, u16)]) -> String {
        let mut line = Line::default();
        keys.iter().for_each(|(code, state)| line.edit(&keyboard.read(*code, *state), 100));
        line.text
    }

    /// Codes are those of the keys on any keyboard, eight higher than in the kernel.
    #[test]
    fn a_czech_keyboard_writes_czech() {
        let mut cz = keyboard("cz,us");
        // The row of digits has letters, and Shift makes them digits.
        assert_eq!(write(&mut cz, &[(11, 0), (12, 0), (13, 0), (14, 0), (15, 0), (11, 1)]), "ěščřž2");
        // Y and Z are the other way round, and Caps Lock gives capitals.
        assert_eq!(write(&mut cz, &[(29, 0), (52, 0), (29, 1), (29, 2)]), "zyZZ");
        // The dead key for a caron, left of Backspace with Shift, and then a letter; the acute without Shift.
        assert_eq!(write(&mut cz, &[(21, 1), (40, 0), (21, 0), (32, 0)]), "ďó");
        // AltGr, and the second layout of the user.
        assert_eq!(write(&mut cz, &[(55, 1 << 7), (29, 1 << 13), (11, 1 << 13)]), "@y2");
        // Ctrl with a letter writes nothing.
        assert_eq!(write(&mut cz, &[(38, 1 << 2), (38, 0)]), "a");
    }

    #[test]
    fn keys_move_and_delete_in_the_line() {
        let mut line = Line::default();
        let mut edit = |typed: &[Typed]| {
            typed.iter().for_each(|t| line.edit(t, 12));
            (line.text.clone(), line.cursor)
        };
        assert_eq!(edit(&[Typed::Text("žluť kůň".into())]), ("žluť kůň".into(), 12));
        assert_eq!(edit(&[Typed::Left, Typed::Backspace]), ("žluť kň".into(), 8));
        assert_eq!(edit(&[Typed::Delete, Typed::Delete]), ("žluť k".into(), 8));
        assert_eq!(edit(&[Typed::BackspaceWord]), ("žluť ".into(), 7));
        assert_eq!(edit(&[Typed::Home, Typed::Backspace, Typed::Right, Typed::Text("x".into())]).0, "žxluť ");
        assert_eq!(edit(&[Typed::End, Typed::Text("0123456789".into())]).0, "žxluť 012345");
        assert_eq!(edit(&[Typed::BackspaceWord, Typed::BackspaceWord, Typed::BackspaceWord]), (String::new(), 0));
    }
}
