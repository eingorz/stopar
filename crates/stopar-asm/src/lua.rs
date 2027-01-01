//! Parts of Auto Assembler scripts that are Lua. They run elsewhere; here the script is taken apart into pieces and
//! put together again from what they returned, so that mistakes still have the line of the original text.

use crate::parse::{Problem, command};

/// A part of a script in its order. Lines are counted from one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text {
        line: usize,
        text: String,
    },
    /// Between `{$lua}` and `{$asm}`. A text it returns takes its place.
    Block {
        line: usize,
        code: String,
    },
    /// `luacall(...)`, which runs only when the script does.
    Call {
        line: usize,
        code: String,
    },
}

/// A script without Lua, and the original line for each of its lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Expanded {
    pub text: String,
    lines: Vec<usize>,
}

impl Expanded {
    /// A script that never had any Lua.
    pub fn plain(text: &str) -> Self {
        let mut all = Self::default();
        all.push(1, text);
        all
    }

    /// Adds lines that start at a line of the original.
    pub fn push(&mut self, line: usize, text: &str) {
        for (i, part) in text.split('\n').enumerate() {
            self.push_line(line + i, part);
        }
    }

    /// Adds a text that came from one line of the original.
    pub fn insert(&mut self, line: usize, text: &str) {
        text.split('\n').for_each(|part| self.push_line(line, part));
    }

    fn push_line(&mut self, line: usize, text: &str) {
        if !self.lines.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(text);
        self.lines.push(line);
    }

    /// The lines with where they came from.
    pub fn lines(&self) -> impl Iterator<Item = (usize, &str)> {
        self.lines.iter().copied().zip(self.text.split('\n'))
    }

    /// Mistakes with the lines of the original.
    pub fn place(&self, problems: Vec<Problem>) -> Vec<Problem> {
        let line = |line: usize| line.checked_sub(1).and_then(|i| self.lines.get(i)).copied().unwrap_or(line);
        problems.into_iter().map(|p| Problem { line: line(p.line), ..p }).collect()
    }
}

/// Whether the text at the start is this directive, whatever its case. Returns what follows.
fn directive<'a>(text: &'a str, names: &[&str]) -> Option<&'a str> {
    let (name, rest) = text.strip_prefix("{$")?.split_once('}')?;
    names.iter().any(|n| name.trim().eq_ignore_ascii_case(n)).then_some(rest)
}

/// The script for turning it on or off, without Lua of the other part. Without any Lua it is one piece.
pub fn pieces(source: &str, enable: bool) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut text_line = 1;
    // The end of a comment, and a block with its first line.
    let mut comment: Option<&str> = None;
    let mut block: Option<(usize, String)> = None;
    let mut enabling: Option<bool> = None;
    let mut all: Vec<&str> = source.split('\n').collect();
    // A last line break ends a line, it does not start one.
    if all.len() > 1 && all.last() == Some(&"") {
        all.pop();
    }
    for (number, line) in all.into_iter().enumerate() {
        let number = number + 1;
        let wanted = enabling.is_none_or(|e| e == enable);
        if comment.is_none() && block.is_none() {
            match line.trim().to_ascii_lowercase().as_str() {
                "[enable]" => enabling = Some(true),
                "[disable]" => enabling = Some(false),
                _ => {}
            }
            let call = command(before_comment(line)).filter(|(name, _)| name.trim().eq_ignore_ascii_case("luacall"));
            if let Some((_, code)) = call {
                flush(&mut out, &mut text, text_line);
                if wanted {
                    out.push(Piece::Call { line: number, code: code.trim().to_owned() });
                }
                text_line = number + 1;
                continue;
            }
        }
        let mut rest = line;
        let mut quote = None;
        while !rest.is_empty() {
            if let Some((_, code)) = &mut block {
                let end = rest.match_indices("{$").find_map(|(at, _)| Some((at, directive(&rest[at..], &["asm"])?)));
                let Some((at, after)) = end else {
                    code.push_str(rest);
                    break;
                };
                code.push_str(&rest[..at]);
                if let Some((line, code)) = block.take().filter(|_| wanted) {
                    out.push(Piece::Block { line, code });
                }
                (rest, text_line) = (after, number);
                continue;
            }
            if let Some(end) = comment {
                let at = rest.find(end).map(|at| at + end.len());
                comment = if at.is_some() { None } else { comment };
                let at = at.unwrap_or(rest.len());
                text.push_str(&rest[..at]);
                rest = &rest[at..];
                continue;
            }
            if quote.is_none() {
                if let Some(after) = directive(rest, &["lua", "luacode"]) {
                    flush(&mut out, &mut text, text_line);
                    block = Some((number, String::new()));
                    rest = after;
                    continue;
                }
                if rest.starts_with("//") {
                    text.push_str(rest);
                    break;
                }
                let start = [("/*", "*/"), ("{", "}")].into_iter().find(|(start, _)| rest.starts_with(start));
                if let Some((start, end)) = start.filter(|_| !rest.starts_with("{$")) {
                    text.push_str(start);
                    (comment, rest) = (Some(end), &rest[start.len()..]);
                    continue;
                }
            }
            let c = rest.chars().next().unwrap_or_default();
            if c == '\'' || c == '"' {
                quote = match quote {
                    None => Some(c),
                    Some(open) if open == c => None,
                    open => open,
                };
            }
            text.push(c);
            rest = &rest[c.len_utf8()..];
        }
        match &mut block {
            Some((_, code)) => code.push('\n'),
            None => text.push('\n'),
        }
    }
    if let Some((line, code)) = block.filter(|_| enabling.is_none_or(|e| e == enable)) {
        out.push(Piece::Block { line, code });
    }
    flush(&mut out, &mut text, text_line);
    out
}

/// Whether any part of a script is Lua, as it is when the script runs. Only this decides what the user is asked.
pub fn contains_lua(script: &str) -> bool {
    [true, false].into_iter().any(|enable| pieces(script, enable).iter().any(|p| !matches!(p, Piece::Text { .. })))
}

fn before_comment(line: &str) -> &str {
    let mut quote = None;
    for (at, c) in line.char_indices() {
        match quote {
            None if line[at..].starts_with("//") => return &line[..at],
            None if c == '\'' || c == '"' => quote = Some(c),
            Some(open) if open == c => quote = None,
            _ => {}
        }
    }
    line
}

fn flush(out: &mut Vec<Piece>, text: &mut String, line: usize) {
    let mut text = std::mem::take(text);
    // Between two pieces on one line there is nothing to translate.
    if !text.trim().is_empty() {
        if text.ends_with('\n') {
            text.pop();
        }
        out.push(Piece::Text { line, text });
    }
}

/// Commands among the given names, for example those a script has added: line, name and what is in the brackets.
pub fn commands(script: &Expanded, known: impl Fn(&str) -> bool) -> Vec<(usize, String, &str)> {
    let mut out = Vec::new();
    for (i, (_, line)) in script.lines().enumerate() {
        if let Some((name, inside)) = command(before_comment(line).trim()) {
            let name = name.to_ascii_lowercase();
            if known(&name) {
                out.push((i, name, inside));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: usize, text: &str) -> Piece {
        Piece::Text { line, text: text.into() }
    }

    fn block(line: usize, code: &str) -> Piece {
        Piece::Block { line, code: code.into() }
    }

    /// The same answer as when the script runs, however it is written.
    #[test]
    fn lua_is_known_however_it_is_written() {
        for lua in ["{$lua}", "{$lua }", "{$ LuaCode }", "x: {$LUA}", "LuaCall (f())", "{$lua}"] {
            assert!(contains_lua(&format!("[ENABLE]\nnop\n[DISABLE]\n{lua}\n")), "{lua}");
        }
        for none in ["// {$lua}", "/* {$lua} */", "{ luacall(x) }", "db '{$lua}'", "{$asm}", "{$luax}"] {
            assert!(!contains_lua(&format!("[ENABLE]\n{none}\n[DISABLE]\n")), "{none}");
        }
    }

    #[test]
    fn lua_is_taken_out() {
        let source = "{$lua}\ncommon()\n{$asm}\ndefine(a,b)\n[ENABLE]\nnop // {$lua}\n{ {$lua} }\n{$LUA} x = '{' {$ASM} ret\n\
                      LuaCall(f(\"//)\")) // why\n[DISABLE]\n{$lua}off()";
        let on = [
            block(1, "\ncommon()\n"),
            text(3, "\ndefine(a,b)\n[ENABLE]\nnop // {$lua}\n{ {$lua} }"),
            block(8, " x = '{' "),
            text(8, " ret"),
            Piece::Call { line: 9, code: "f(\"//)\")".into() },
            text(10, "[DISABLE]"),
        ];
        assert_eq!(pieces(source, true), on);
        let off = pieces(source, false);
        assert_eq!(off.last(), Some(&block(11, "off()\n")));
        assert!(!off.iter().any(|p| matches!(p, Piece::Call { .. } | Piece::Block { line: 8, .. })));
        assert_eq!(pieces("nop\r\nret\n", true), [text(1, "nop\r\nret")]);
    }

    #[test]
    fn mistakes_keep_their_lines() {
        let mut all = Expanded::default();
        all.push(1, "[ENABLE]\nnop");
        all.insert(3, "one\ntwo");
        all.push(9, "bad");
        assert_eq!(all.text, "[ENABLE]\nnop\none\ntwo\nbad");
        let at = |line| Problem { line, text: String::new() };
        assert_eq!(all.place((1..7).map(at).collect()), [1, 2, 3, 3, 9, 6].map(at));
        assert_eq!(Expanded::plain("a\nb").place(vec![at(2)]), [at(2)]);
    }

    #[test]
    fn any_text_can_be_taken_apart() {
        let parts =
            ["{$lua}", "{$asm}", "\n", "{", "}", "//", "/*", "*/", "'", "\"", "luacall(", ")", "[ENABLE]", "é", "x"];
        let mut state = 0x1234_5678_9abc_def1u64;
        for _ in 0..20_000 {
            let mut source = String::new();
            for _ in 0..state % 20 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                source.push_str(parts[(state >> 20) as usize % parts.len()]);
            }
            state = state.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1;
            for enable in [true, false] {
                let lines = source.split('\n').count();
                for piece in pieces(&source, enable) {
                    let (Piece::Text { line, .. } | Piece::Block { line, .. } | Piece::Call { line, .. }) = piece;
                    assert!((1..=lines).contains(&line), "{source:?}");
                }
            }
        }
    }
}
