//! What can be said about Lua without running it: colors for its text, and what a script uses. Nothing here decides
//! what a script may do; that is checked again for each of its calls.

use crate::names::{Ability, Known, Missing, global, member, missing_member};
use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    Name,
    Keyword,
    Text,
    Number,
    Comment,
    Symbol,
}

const KEYWORDS: [&str; 22] = [
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in", "local", "nil",
    "not", "or", "repeat", "return", "then", "true", "until", "while",
];

/// Length of `[[ ... ]]` or `[==[ ... ]==]` at the start of the text. One that is not closed goes to the end.
fn long_bracket(text: &[u8]) -> Option<usize> {
    let level = text.get(1..)?.iter().take_while(|b| **b == b'=').count();
    if text.first() != Some(&b'[') || text.get(level + 1) != Some(&b'[') {
        return None;
    }
    let mut close = vec![b'='; level + 2];
    (close[0], close[level + 1]) = (b']', b']');
    let inside = &text[level + 2..];
    let at = inside.windows(close.len()).position(|w| w == close);
    Some(at.map_or(text.len(), |at| level + 2 + at + close.len()))
}

/// The tokens of a text with their places in bytes. Any text has some, also one that is no Lua.
pub fn tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
        let (len, token) = match rest[0] {
            b if b.is_ascii_whitespace() => {
                at += 1;
                continue;
            }
            b'-' if rest.starts_with(b"--") => {
                let line = || rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
                (long_bracket(&rest[2..]).map_or_else(line, |len| len + 2), Token::Comment)
            }
            b'[' if long_bracket(rest).is_some() => (long_bracket(rest).unwrap_or(1), Token::Text),
            quote @ (b'"' | b'\'') => {
                let mut len = 1;
                while len < rest.len() && rest[len] != quote && rest[len] != b'\n' {
                    len += if rest[len] == b'\\' { 2 } else { 1 };
                }
                ((len + 1).min(rest.len()), Token::Text)
            }
            b if b.is_ascii_digit() => {
                let part = |(i, b): &(usize, &u8)| {
                    word(b) || **b == b'.' || b"+-".contains(b) && b"eEpP".contains(&rest[i - 1]) && !hex_e(rest, *i)
                };
                (rest.iter().enumerate().skip(1).take_while(part).count() + 1, Token::Number)
            }
            b if word(&b) => {
                let len = rest.iter().take_while(|b| word(b)).count();
                let keyword = KEYWORDS.iter().any(|k| k.as_bytes() == &rest[..len]);
                (len, if keyword { Token::Keyword } else { Token::Name })
            }
            _ => (1, Token::Symbol),
        };
        // A character of more bytes stays whole.
        let mut end = (at + len).min(bytes.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        out.push((at..end, token));
        at = end;
    }
    out
}

/// In `0xE+1`, the E is a digit.
fn hex_e(number: &[u8], sign: usize) -> bool {
    number.len() > 1 && number[1].eq_ignore_ascii_case(&b'x') && number[sign - 1].eq_ignore_ascii_case(&b'e')
}

/// What scripts use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Uses {
    /// What they can do, with the names that say so.
    pub abilities: BTreeMap<Ability, Vec<String>>,
    /// Names that only come to be when the script runs may do anything else as well.
    pub hidden: Vec<String>,
    /// Functions that do not work, with the first line.
    pub missing: Vec<(String, Missing, u32)>,
}

fn add(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|n| n == name) {
        names.push(name.to_owned());
    }
}

impl Uses {
    /// Adds what a text uses. `defined` are functions that scripts of the table define themselves.
    pub fn read(&mut self, text: &str, first_line: u32, defined: &HashSet<String>) {
        let tokens: Vec<_> = tokens(text).into_iter().filter(|(_, t)| *t != Token::Comment).collect();
        let part = |i: usize| tokens.get(i).map_or("", |(range, _)| &text[range.clone()]);
        let mut line = first_line;
        let mut counted = 0;
        for (i, (range, token)) in tokens.iter().enumerate() {
            line += text[counted..range.start].matches('\n').count() as u32;
            counted = range.start;
            let name = part(i);
            if *token == Token::Text {
                // A name of an event can be given as a text.
                let inside = name.trim_matches(['"', '\'', '[', ']', '=']);
                for (ability, names) in member(inside).iter().map(|a| (*a, inside)) {
                    add(self.abilities.entry(ability).or_default(), names);
                }
                continue;
            }
            if *token != Token::Name {
                continue;
            }
            let before = if i > 0 { part(i - 1) } else { "" };
            // `..` joins texts, so what follows is a name of its own.
            if before == ":" || before == "." && (i < 2 || part(i - 2) != ".") {
                for ability in member(name) {
                    add(self.abilities.entry(*ability).or_default(), name);
                }
                if let Some(why) = missing_member(name) {
                    self.miss(name, why, line);
                }
                let system = i >= 2 && part(i - 2) == "os" && !["clock", "time", "date"].contains(&name);
                if system {
                    self.miss(&format!("os.{name}"), Missing::System, line);
                }
                continue;
            }
            // A field in a table constructor, `{ name = 1 }`, is not a use; an assignment to a global one is.
            if ["load", "loadstring", "_G", "_ENV"].contains(&name) {
                add(&mut self.hidden, name);
            }
            if defined.contains(name) {
                continue;
            }
            match global(name) {
                Some(Known::Works(abilities)) => {
                    for ability in abilities {
                        add(self.abilities.entry(*ability).or_default(), name);
                    }
                }
                Some(Known::Missing(why)) => self.miss(name, why, line),
                None => {}
            }
        }
    }

    fn miss(&mut self, name: &str, why: Missing, line: u32) {
        if !self.missing.iter().any(|(n, ..)| n == name) {
            self.missing.push((name.to_owned(), why, line));
        }
    }

    /// Everything the question shows to the user, and so all that the script gets.
    pub fn may(&self, ability: Ability) -> bool {
        !self.hidden.is_empty() || self.abilities.contains_key(&ability)
    }
}

/// Names of functions a text defines itself: `function name(`, `name = function`, `local name`.
pub fn defined(text: &str) -> HashSet<String> {
    let tokens: Vec<_> = tokens(text).into_iter().filter(|(_, t)| *t != Token::Comment).collect();
    let part = |i: usize| tokens.get(i).map_or("", |(range, _)| &text[range.clone()]);
    let mut out = HashSet::new();
    for i in 0..tokens.len() {
        let is_name = |i: usize| tokens.get(i).is_some_and(|(_, t)| *t == Token::Name);
        if part(i) == "function" && is_name(i + 1) && part(i + 2) == "(" {
            out.insert(part(i + 1).to_owned());
        }
        if part(i) == "function" && i >= 2 && part(i - 1) == "=" && is_name(i - 2) && (i < 3 || part(i - 3) != ".") {
            out.insert(part(i - 2).to_owned());
        }
        if part(i) == "local" && is_name(i + 1) {
            out.insert(part(i + 1).to_owned());
        }
    }
    // The events are defined by scripts and called by the program.
    out.retain(|name| !matches!(global(name), Some(Known::Missing(Missing::Events))));
    out
}

/// Names worth a color: functions Stopar knows.
pub fn is_known(name: &str) -> bool {
    global(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uses(text: &str) -> Uses {
        let mut uses = Uses::default();
        uses.read(text, 1, &defined(text));
        uses
    }

    #[test]
    fn tokens_of_lua() {
        let text = "x = 0xE+1 -- a\n--[==[ b ]] ]==] y='a\\'b' .. [[c]] 1.5e-3 é";
        let kinds: Vec<(&str, Token)> = tokens(text).into_iter().map(|(r, t)| (&text[r], t)).collect();
        use Token::*;
        let expected = [
            ("x", Name),
            ("=", Symbol),
            ("0xE", Number),
            ("+", Symbol),
            ("1", Number),
            ("-- a", Comment),
            ("--[==[ b ]] ]==]", Comment),
            ("y", Name),
            ("=", Symbol),
            ("'a\\'b'", Text),
            (".", Symbol),
            (".", Symbol),
            ("[[c]]", Text),
            ("1.5e-3", Number),
            ("é", Symbol),
        ];
        assert_eq!(kinds, expected);
        for text in ["", "[", "[=", "[[", "\"", "'\\", "--[", "1e", "é'é\\é"] {
            assert!(tokens(text).iter().all(|(r, _)| text.get(r.clone()).is_some()), "{text}");
        }
    }

    #[test]
    fn what_a_script_uses() {
        let found = uses(
            "-- autoAssemble\nlocal r = readInteger\nfunction createForm() end createForm()\nlist.Active = true\n\
             print('writeFloat' .. speedhack_setSpeed)\nshellExecute('x') os.execute('x') os.time()",
        );
        assert_eq!(
            found.abilities.keys().copied().collect::<Vec<_>>(),
            [Ability::Read, Ability::Speed, Ability::Toggle]
        );
        let missing: Vec<_> = found.missing.iter().map(|(n, _, line)| (n.as_str(), *line)).collect();
        assert_eq!(missing, [("shellExecute", 6), ("os.execute", 6)]);
        assert!(found.may(Ability::Read) && !found.may(Ability::Code) && found.hidden.is_empty());
    }

    #[test]
    fn names_made_while_running_can_be_anything() {
        for text in ["_G['auto'..'Assemble']('')", "load('x')()", "local e = _ENV", "loadstring('')"] {
            assert!(uses(text).may(Ability::Code), "{text}");
        }
    }
}
