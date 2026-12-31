//! Parts of a script that an editor shows in another color.

use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paint {
    /// `[ENABLE]`, `alloc` and the like, and directives in curly brackets.
    Keyword,
    Comment,
}

const COMMANDS: [&str; 18] = [
    "alloc",
    "globalalloc",
    "dealloc",
    "label",
    "define",
    "registersymbol",
    "unregistersymbol",
    "aobscan",
    "aobscanmodule",
    "aobscanregion",
    "assert",
    "readmem",
    "reassemble",
    "createthread",
    "luacall",
    "include",
    "loadlibrary",
    "fullaccess",
];

/// Colored ranges in the order of the text. It works for unfinished scripts too.
pub fn paint(source: &str) -> Vec<(Range<usize>, Paint)> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut line_start = true;
    // Found once for each line, so that long lines take no longer than others.
    let mut line_end = 0;
    while let Some(c) = source[at..].chars().next() {
        let rest = &source[at..];
        let until = |end: &str| rest.find(end).map_or(source.len(), |i| at + i + end.len());
        if at >= line_end && c != '\n' {
            line_end = at + rest.find('\n').unwrap_or(rest.len());
        }
        let found = match () {
            () if rest.starts_with("//") => Some((line_end, Paint::Comment)),
            () if rest.starts_with("/*") => Some((until("*/"), Paint::Comment)),
            () if rest.starts_with("{$") => {
                let end = source[at..line_end].find('}').map_or(line_end, |i| at + i + 1);
                Some((end, Paint::Keyword))
            }
            () if c == '{' => Some((until("}"), Paint::Comment)),
            () => None,
        };
        if let Some((end, paint)) = found {
            out.push((at..end, paint));
            at = end;
            continue;
        }
        if line_start && !c.is_whitespace() {
            line_start = false;
            let word = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len());
            let line = source[at..line_end].trim_end();
            let section = ["[enable]", "[disable]"].iter().any(|s| line.eq_ignore_ascii_case(s));
            let len = if section { line.len() } else { word };
            let command = COMMANDS.iter().any(|c| rest[..word].eq_ignore_ascii_case(c));
            if section || command && rest[word..].trim_start().starts_with('(') {
                out.push((at..at + len, Paint::Keyword));
                at += len;
                continue;
            }
        }
        if c == '\'' || c == '"' {
            // Comments do not start inside a text.
            let close = source[at + 1..line_end].find(c).map_or(line_end, |i| at + 1 + i + 1);
            at = close;
            continue;
        }
        line_start |= c == '\n';
        at += c.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_commands_and_comments() {
        let source =
            "{ a\nb }\n[Enable]\n  alloc(x,1) // near\nmov eax,'//' /* c */\nlabel:\n{$lua}\nžluť // ž\n/* open";
        let parts: Vec<(&str, Paint)> = paint(source).into_iter().map(|(r, p)| (&source[r], p)).collect();
        use Paint::{Comment, Keyword};
        assert_eq!(
            parts,
            [
                ("{ a\nb }", Comment),
                ("[Enable]", Keyword),
                ("alloc", Keyword),
                ("// near", Comment),
                ("/* c */", Comment),
                ("{$lua}", Keyword),
                ("// ž", Comment),
                ("/* open", Comment)
            ]
        );
        for end in (0..source.len()).filter(|i| source.is_char_boundary(*i)) {
            let mut last = 0;
            for (range, _) in paint(&source[..end]) {
                assert!(range.start >= last && range.end <= end && !range.is_empty());
                last = range.end;
            }
        }
    }
}
