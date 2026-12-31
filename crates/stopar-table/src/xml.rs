//! A small XML reader that remembers where everything lies in the file. It only finds elements and
//! texts; the file itself stays as bytes, so nothing is lost by reading it.
//!
//! The input is foreign: the depth and the number of elements are limited, there is no recursion,
//! and document type declarations, which could define entities, are refused.

use crate::Error;
use std::{borrow::Cow, ops::Range};

/// A group in a table takes two levels.
const MAX_DEPTH: usize = 256;
const MAX_ELEMENTS: usize = 2_000_000;

pub(crate) type Index = usize;

#[derive(Debug)]
pub(crate) struct Node {
    pub name: Range<usize>,
    /// From `<` of the opening tag to behind `>` of the closing one.
    pub outer: Range<usize>,
    /// Between the tags; for `<x/>` an empty range behind the tag.
    pub inner: Range<usize>,
    pub first_child: Option<Index>,
    pub next: Option<Index>,
    /// `<x/>`
    pub short: bool,
}

/// Elements in the order of their opening tags; the first one is the root.
#[derive(Debug, Default)]
pub(crate) struct Tree {
    pub nodes: Vec<Node>,
}

pub(crate) struct Children<'a> {
    tree: &'a Tree,
    next: Option<Index>,
}

impl Iterator for Children<'_> {
    type Item = Index;

    fn next(&mut self) -> Option<Index> {
        let index = self.next?;
        self.next = self.tree.nodes[index].next;
        Some(index)
    }
}

impl Tree {
    pub fn children(&self, index: Index) -> Children<'_> {
        Children { tree: self, next: self.nodes[index].first_child }
    }

    /// The first child of that name; case does not matter, as in Cheat Engine.
    pub fn child(&self, source: &[u8], index: Index, name: &str) -> Option<Index> {
        self.children(index).find(|&c| self.is(source, c, name))
    }

    pub fn is(&self, source: &[u8], index: Index, name: &str) -> bool {
        source[self.nodes[index].name.clone()].eq_ignore_ascii_case(name.as_bytes())
    }

    pub fn text<'a>(&self, source: &'a [u8], index: Index) -> Cow<'a, str> {
        text(&source[self.nodes[index].inner.clone()])
    }

    pub fn attribute(&self, source: &[u8], index: Index, name: &str) -> Option<String> {
        let node = &self.nodes[index];
        let end = if node.short { node.outer.end } else { node.inner.start };
        let mut rest = &source[node.name.end..end];
        loop {
            let equals = rest.iter().position(|b| *b == b'=')?;
            let key = rest[..equals].trim_ascii();
            let after = rest[equals + 1..].trim_ascii_start();
            let quote = *after.first().filter(|q| matches!(q, b'"' | b'\''))?;
            let len = after[1..].iter().position(|b| *b == quote)?;
            if key.eq_ignore_ascii_case(name.as_bytes()) {
                return Some(text(&after[1..=len]).into_owned());
            }
            rest = &after[len + 2..];
        }
    }
}

struct Reader<'a> {
    source: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn fail(&self, at: usize, what: impl Into<String>) -> Error {
        let line = 1 + self.source[..at.min(self.source.len())].iter().filter(|b| **b == b'\n').count();
        Error::Damaged { line, what: what.into() }
    }

    fn starts_with(&self, what: &[u8]) -> bool {
        self.source[self.at..].starts_with(what)
    }

    /// Moves behind `end`.
    fn skip_past(&mut self, end: &[u8], what: &str) -> Result<(), Error> {
        let start = self.at;
        let found = self.source[self.at..].windows(end.len()).position(|w| w == end);
        self.at += found.ok_or_else(|| self.fail(start, format!("{what} does not end")))? + end.len();
        Ok(())
    }

    /// Moves behind `>`, which may also be inside a quoted attribute. Returns whether it was `/>`.
    fn skip_tag(&mut self) -> Result<bool, Error> {
        let start = self.at;
        let mut quote = None;
        while let Some(&b) = self.source.get(self.at) {
            self.at += 1;
            match (quote, b) {
                (Some(q), b) if q == b => quote = None,
                (Some(_), _) => {}
                (None, b'"' | b'\'') => quote = Some(b),
                (None, b'<') => return Err(self.fail(start, "a tag does not end")),
                (None, b'>') => return Ok(self.source[self.at - 2] == b'/'),
                (None, _) => {}
            }
        }
        Err(self.fail(start, "a tag does not end"))
    }

    fn name(&mut self) -> Result<Range<usize>, Error> {
        let start = self.at;
        let len = self.source[start..]
            .iter()
            .position(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>' | b'<' | b'=' | b'"' | b'\'' | b'&'));
        self.at += len.unwrap_or(0);
        if self.at == start { Err(self.fail(start, "`<` is not followed by a name")) } else { Ok(start..self.at) }
    }

    fn shown(&self, name: &Range<usize>) -> String {
        String::from_utf8_lossy(&self.source[name.clone()]).chars().take(40).collect()
    }
}

pub(crate) fn parse(source: &[u8]) -> Result<Tree, Error> {
    let mut r = Reader { source, at: 0 };
    if r.starts_with(b"\xef\xbb\xbf") {
        r.at = 3;
    }
    let mut tree = Tree::default();
    // Open elements with their last child so far.
    let mut open: Vec<(Index, Option<Index>)> = Vec::new();
    loop {
        let next = source[r.at..].iter().position(|b| *b == b'<').map_or(source.len(), |n| r.at + n);
        if open.is_empty() && !source[r.at..next].trim_ascii().is_empty() {
            return Err(r.fail(r.at, "text outside of the table"));
        }
        r.at = next;
        if next == source.len() {
            break;
        }
        if r.starts_with(b"<!--") {
            r.at += 4;
            r.skip_past(b"-->", "a comment")?;
        } else if r.starts_with(b"<![CDATA[") && !open.is_empty() {
            r.skip_past(b"]]>", "CDATA")?;
        } else if r.starts_with(b"<!") {
            return Err(r.fail(r.at, "document type declarations are not allowed"));
        } else if r.starts_with(b"<?") {
            r.skip_past(b"?>", "a declaration")?;
        } else if r.starts_with(b"</") {
            let tag = r.at;
            r.at += 2;
            let name = r.name()?;
            let Some((index, _)) = open.pop() else {
                return Err(r.fail(tag, format!("</{}> closes nothing", r.shown(&name))));
            };
            let node = &tree.nodes[index];
            if source[node.name.clone()] != source[name.clone()] {
                let what = format!("<{}> is closed by </{}>", r.shown(&node.name), r.shown(&name));
                return Err(r.fail(tag, what));
            }
            r.skip_tag()?;
            let node = &mut tree.nodes[index];
            node.inner.end = tag;
            node.outer.end = r.at;
        } else {
            let start = r.at;
            r.at += 1;
            let name = r.name()?;
            let short = r.skip_tag()?;
            if open.is_empty() && !tree.nodes.is_empty() {
                return Err(r.fail(start, "a second table in one file"));
            }
            if tree.nodes.len() == MAX_ELEMENTS {
                return Err(r.fail(start, "too many elements"));
            }
            let index = tree.nodes.len();
            tree.nodes.push(Node { name, outer: start..r.at, inner: r.at..r.at, first_child: None, next: None, short });
            if let Some((parent, last)) = open.last_mut() {
                match last.replace(index) {
                    Some(last) => tree.nodes[last].next = Some(index),
                    None => tree.nodes[*parent].first_child = Some(index),
                }
            }
            if !short {
                if open.len() == MAX_DEPTH {
                    return Err(r.fail(start, "elements are nested too deeply"));
                }
                open.push((index, None));
            }
        }
    }
    if let Some((index, _)) = open.last() {
        let node = &tree.nodes[*index];
        return Err(r.fail(node.outer.start, format!("<{}> is not closed", r.shown(&node.name))));
    }
    if tree.nodes.is_empty() { Err(Error::NotATable) } else { Ok(tree) }
}

/// Text with entities replaced. What is not a known entity stays as it is.
fn text(raw: &[u8]) -> Cow<'_, str> {
    let mut rest: &str = match std::str::from_utf8(raw) {
        Ok(text) if !text.contains(['&', '<']) => return Cow::Borrowed(text),
        Ok(text) => text,
        Err(_) => return Cow::Owned(text(String::from_utf8_lossy(raw).as_bytes()).into_owned()),
    };
    let mut out = String::with_capacity(rest.len());
    while let Some(at) = rest.find(['&', '<']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(data) = rest.strip_prefix("<![CDATA[") {
            let (data, tail) = data.split_once("]]>").unwrap_or((data, ""));
            out.push_str(data);
            rest = tail;
        } else if rest.starts_with("<!--") {
            rest = rest.split_once("-->").map_or("", |(_, tail)| tail);
        } else {
            // The longest entity that means something here is `&#x10FFFF;`.
            let end = rest.bytes().take(12).position(|b| b == b';');
            match end.and_then(|end| Some((entity(&rest[1..end])?, end))) {
                Some((c, end)) => {
                    out.push(c);
                    rest = &rest[end + 1..];
                }
                None => {
                    out.push_str(&rest[..1]);
                    rest = &rest[1..];
                }
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let code = name.strip_prefix('#')?;
            let code = match code.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => code.parse(),
            };
            char::from_u32(code.ok()?)?
        }
    })
}

/// Text for the inside of an element. XML cannot hold most control characters at all.
pub(crate) fn escape(text: &str, ascii_only: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if c.is_control() => out.push(' '),
            c if ascii_only && !c.is_ascii() => out.push_str(&format!("&#x{:X};", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(source: &str) -> String {
        parse(source.as_bytes()).unwrap_err().to_string()
    }

    #[test]
    fn finds_elements_texts_and_attributes() {
        let source = "\u{feff}<?xml version=\"1.0\"?>\n<!-- <a> --><a x='1>2' Y = \"&lt;b&gt;\">\n<b/><B>1 &amp; 2 &#x41;&#66; &unknown; &</B>\
                      <c><![CDATA[<x>&amp;]]></c></a>\n";
        let source = source.as_bytes();
        let tree = parse(source).unwrap();
        assert_eq!(tree.nodes.len(), 4);
        assert_eq!(tree.attribute(source, 0, "x").as_deref(), Some("1>2"));
        assert_eq!(tree.attribute(source, 0, "y").as_deref(), Some("<b>"));
        assert_eq!(tree.attribute(source, 0, "z"), None);
        assert_eq!(tree.children(0).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(tree.child(source, 0, "b"), Some(1));
        assert_eq!(tree.text(source, 2), "1 & 2 AB &unknown; &");
        assert_eq!(tree.text(source, 3), "<x>&amp;");
        assert_eq!(&source[tree.nodes[1].outer.clone()], b"<b/>");
    }

    #[test]
    fn damaged_files_are_named_with_their_line() {
        assert_eq!(problem("<a>\n<b>\n</a>"), "line 3 is damaged: <b> is closed by </a>");
        assert_eq!(problem("<a>\n<b>"), "line 2 is damaged: <b> is not closed");
        assert_eq!(problem("<a>\n<b x='>"), "line 2 is damaged: a tag does not end");
        assert_eq!(problem("<a/><a/>"), "line 1 is damaged: a second table in one file");
        assert_eq!(problem("<a/>text"), "line 1 is damaged: text outside of the table");
        assert_eq!(problem("</a>"), "line 1 is damaged: </a> closes nothing");
        assert_eq!(problem("<a>< b/></a>"), "line 1 is damaged: `<` is not followed by a name");
        assert_eq!(
            problem("<!DOCTYPE a [<!ENTITY b 'c'>]><a/>"),
            "line 1 is damaged: document type declarations are not allowed"
        );
        assert!(matches!(parse(b""), Err(Error::NotATable)));
    }

    #[test]
    fn depth_is_limited() {
        assert!(parse(("<a>".repeat(256) + &"</a>".repeat(256)).as_bytes()).is_ok());
        assert!(problem(&"<a>".repeat(1_000_000)).contains("nested too deeply"));
    }

    #[test]
    fn escaped_text_reads_back() {
        for ascii_only in [false, true] {
            let source = format!("<a>{}</a>", escape("<Život> & \"x\"", ascii_only));
            assert_eq!(source.is_ascii(), ascii_only);
            assert_eq!(parse(source.as_bytes()).unwrap().text(source.as_bytes(), 0), "<Život> & \"x\"");
        }
        assert_eq!(escape("a\0b\nc", false), "a b c");
    }
}
