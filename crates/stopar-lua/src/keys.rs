//! Keys as Windows numbers them, which is how scripts name them.

use std::{collections::HashMap, sync::LazyLock};

/// Number, the name in Lua without `VK_`, and the name for people.
const NAMED: [(u8, &str, &str); 63] = [
    (1, "LBUTTON", "Left button"),
    (2, "RBUTTON", "Right button"),
    (3, "CANCEL", "Cancel"),
    (4, "MBUTTON", "Middle button"),
    (5, "XBUTTON1", "Button 4"),
    (6, "XBUTTON2", "Button 5"),
    (8, "BACK", "Backspace"),
    (9, "TAB", "Tab"),
    (12, "CLEAR", "Clear"),
    (13, "RETURN", "Enter"),
    (16, "SHIFT", "Shift"),
    (17, "CONTROL", "Ctrl"),
    (18, "MENU", "Alt"),
    (19, "PAUSE", "Pause"),
    (20, "CAPITAL", "Caps Lock"),
    (27, "ESCAPE", "Esc"),
    (32, "SPACE", "Space"),
    (33, "PRIOR", "Page Up"),
    (34, "NEXT", "Page Down"),
    (35, "END", "End"),
    (36, "HOME", "Home"),
    (37, "LEFT", "Left"),
    (38, "UP", "Up"),
    (39, "RIGHT", "Right"),
    (40, "DOWN", "Down"),
    (41, "SELECT", "Select"),
    (42, "PRINT", "Print"),
    (43, "EXECUTE", "Execute"),
    (44, "SNAPSHOT", "Print Screen"),
    (45, "INSERT", "Insert"),
    (46, "DELETE", "Delete"),
    (47, "HELP", "Help"),
    (91, "LWIN", "Super"),
    (92, "RWIN", "Right Super"),
    (93, "APPS", "Menu"),
    (95, "SLEEP", "Sleep"),
    (106, "MULTIPLY", "Num *"),
    (107, "ADD", "Num +"),
    (108, "SEPARATOR", "Num Separator"),
    (109, "SUBTRACT", "Num -"),
    (110, "DECIMAL", "Num ."),
    (111, "DIVIDE", "Num /"),
    (144, "NUMLOCK", "Num Lock"),
    (145, "SCROLL", "Scroll Lock"),
    (160, "LSHIFT", "Left Shift"),
    (161, "RSHIFT", "Right Shift"),
    (162, "LCONTROL", "Left Ctrl"),
    (163, "RCONTROL", "Right Ctrl"),
    (164, "LMENU", "Left Alt"),
    (165, "RMENU", "Right Alt"),
    // Their places on an American keyboard.
    (186, "OEM_1", ";"),
    (187, "OEM_PLUS", "="),
    (188, "OEM_COMMA", ","),
    (189, "OEM_MINUS", "-"),
    (190, "OEM_PERIOD", "."),
    (191, "OEM_2", "/"),
    (192, "OEM_3", "`"),
    (219, "OEM_4", "["),
    (220, "OEM_5", "\\"),
    (221, "OEM_6", "]"),
    (222, "OEM_7", "'"),
    (223, "OEM_8", "OEM 8"),
    (226, "OEM_102", "<"),
];

/// All names in Lua with their numbers.
pub fn all() -> impl Iterator<Item = (String, u8)> {
    let digits = (0..10).flat_map(|i| [(format!("VK_NUMPAD{i}"), 0x60 + i), (format!("VK_{i}"), 0x30 + i)]);
    let letters = (b'A'..=b'Z').map(|c| (format!("VK_{}", char::from(c)), c));
    let functions = (1..=24).map(|i| (format!("VK_F{i}"), 0x6f + i));
    let named = NAMED.iter().map(|(number, name, _)| (format!("VK_{name}"), *number));
    named.chain(digits).chain(letters).chain(functions)
}

/// The key with this name in Lua.
pub fn number(name: &str) -> Option<u8> {
    static NUMBERS: LazyLock<HashMap<String, u8>> = LazyLock::new(|| all().collect());
    NUMBERS.get(name).copied()
}

/// What people call the key.
pub fn text(key: u8) -> String {
    match key {
        0x30..=0x39 | 0x41..=0x5a => char::from(key).to_string(),
        0x60..=0x69 => format!("Num {}", key - 0x60),
        0x70..=0x87 => format!("F{}", key - 0x6f),
        _ => NAMED.iter().find(|(k, ..)| *k == key).map_or(format!("Key {key}"), |(.., text)| (*text).to_owned()),
    }
}

/// Keys that people write with, and Shift, which tells where the capital letters are. Seen everywhere, they would
/// give away what the user types. The number pad is not among them, tables use it for cheats.
pub fn is_writing(key: u8) -> bool {
    matches!(key, 0x08 | 0x09 | 0x0d | 0x10 | 0x14 | 0x20 | 0x30..=0x39 | 0x41..=0x5a | 0xa0 | 0xa1 | 0xba..=0xc0 | 0xdb..=0xe2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn names_and_numbers() {
        assert_eq!((number("VK_F9"), number("VK_NUMPAD8"), number("VK_W")), (Some(0x78), Some(0x68), Some(0x57)));
        assert_eq!((number("VK_NOTHING"), number("F9")), (None, None));
        assert_eq!(
            (text(0x78), text(0x68), text(219), text(250)),
            ("F9".into(), "Num 8".into(), "[".into(), "Key 250".into())
        );
        let names: Vec<String> = all().map(|(name, _)| name).collect();
        assert_eq!(names.iter().collect::<HashSet<_>>().len(), names.len());
        assert!([0x41, 0x31, 0x20, 0xa0, 219].into_iter().all(is_writing));
        assert!(![0x70, 0x61, 0x11, 0x12, 0x25, 1].into_iter().any(is_writing));
    }
}
