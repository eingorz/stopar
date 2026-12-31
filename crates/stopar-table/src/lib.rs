//! Cheat Engine tables (`.CT`).
//!
//! A [`Table`] keeps the file as bytes and remembers where the values of each entry lie. An edit
//! replaces only those bytes, so elements Stopar does not know, the order, indentation and line ends
//! stay as they were, and a table without edits is saved byte for byte.

mod address;
mod file;
mod value;
mod xml;

pub use address::{AddressError, Lookup, is_relative, resolve};
pub use file::{MAX_FILE, Stamp, read, write};
pub use value::{MAX_LEN, Style, ValueKind};

use std::{collections::HashMap, fmt, io, ops::Range, sync::Arc};
use stopar_core::Kind;
use xml::{Index, Tree, escape};

const SCRIPT: &str = "AssemblerScript";
const NEW: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<CheatTable CheatEngineTableVersion=\"45\">\n  <CheatEntries/>\n</CheatTable>\n";

#[derive(Debug)]
pub enum Error {
    /// The file is not a cheat table.
    NotATable,
    /// Broken XML.
    Damaged {
        line: usize,
        what: String,
    },
    TooLarge,
    /// Somebody else changed the file since it was read.
    ChangedOnDisk,
    /// The entry does not exist, or the edit does not apply to it.
    NoEntry,
    /// An entry cannot be moved into itself.
    IntoItself,
    Io(io::Error),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotATable => write!(f, "this is not a cheat table"),
            Error::Damaged { line, what } => write!(f, "line {line} is damaged: {what}"),
            Error::TooLarge => write!(f, "the file is larger than {} MB", MAX_FILE >> 20),
            Error::ChangedOnDisk => write!(f, "another program has changed the file since it was opened"),
            Error::NoEntry => write!(f, "the entry no longer exists"),
            Error::IntoItself => write!(f, "a group cannot be moved into itself"),
            Error::Io(e) if e.kind() == io::ErrorKind::NotFound => write!(f, "the file or its folder does not exist"),
            Error::Io(e) if e.kind() == io::ErrorKind::PermissionDenied => write!(f, "permission denied"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Identifies an entry while the table is open, whatever happens to the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(u32);

impl Key {
    /// For somebody outside who only knows the entry by a number.
    pub fn number(self) -> u32 {
        self.0
    }

    /// The key with this number, if there is such an entry in the table.
    pub fn from_number(number: u32) -> Self {
        Self(number)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    /// Only holds other entries.
    Group,
    Value(ValueKind),
    /// An Auto Assembler script; `lua` if it contains Lua as well.
    Script {
        lua: bool,
    },
    /// A type of value Stopar does not know, with its name.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: Key,
    /// As in the file, where scripts refer to it.
    pub id: Option<i64>,
    /// Index of the parent, which always comes earlier.
    pub parent: Option<usize>,
    pub depth: usize,
    pub description: String,
    pub kind: EntryKind,
    pub address: String,
    /// As in the file: the last one is applied first.
    pub offsets: Vec<String>,
    pub style: Style,
    /// Hides its children in Cheat Engine until it is turned on.
    pub hides_children: bool,
    node: Index,
}

/// Data of a new entry, or of an edited one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fields {
    pub description: String,
    pub address: String,
    pub offsets: Vec<String>,
    pub kind: ValueKind,
}

/// Cloning is cheap, so earlier versions can be kept for undo.
#[derive(Debug, Clone)]
pub struct Table {
    source: Arc<Vec<u8>>,
    tree: Arc<Tree>,
    entries: Arc<Vec<Entry>>,
    next_key: u32,
    /// Another encoding than UTF-8 is declared, so new text is written in ASCII.
    ascii_only: bool,
}

/// Replacements of parts of the file, sorted and without overlaps.
type Edits = Vec<(Range<usize>, Vec<u8>)>;

impl Default for Table {
    fn default() -> Self {
        Self::parse(NEW.as_bytes().to_vec()).expect("the empty table is valid")
    }
}

impl Table {
    pub fn parse(source: Vec<u8>) -> Result<Self, Error> {
        if source.len() as u64 > MAX_FILE {
            return Err(Error::TooLarge);
        }
        let tree = xml::parse(&source).map_err(|e| {
            // For something else than XML, a line number would not help.
            if source.trim_ascii_start().starts_with(b"<") || source.starts_with(b"\xef\xbb\xbf") {
                e
            } else {
                Error::NotATable
            }
        })?;
        if !tree.is(&source, 0, "CheatTable") {
            return Err(Error::NotATable);
        }
        let head = String::from_utf8_lossy(&source[..tree.nodes[0].outer.start]).to_ascii_lowercase();
        let ascii_only = head.contains("encoding=") && !head.contains("utf-8");
        let mut table =
            Self { source: Arc::new(source), tree: Arc::new(tree), entries: Arc::default(), next_key: 0, ascii_only };
        table.read_entries(&HashMap::new());
        Ok(table)
    }

    pub fn source(&self) -> &[u8] {
        &self.source
    }

    /// All entries, each before its children.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn shared_entries(&self) -> Arc<Vec<Entry>> {
        self.entries.clone()
    }

    pub fn entry(&self, key: Key) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    /// Lua that belongs to the table as a whole.
    pub fn has_lua(&self) -> bool {
        self.has_content("LuaScript")
    }

    /// Text of that Lua, with `\n` at the ends of lines.
    pub fn lua(&self) -> Option<String> {
        let node = self.tree.child(&self.source, 0, "LuaScript").filter(|_| self.has_lua())?;
        Some(unix_lines(&self.tree.text(&self.source, node)))
    }

    /// Names of the windows of scripts, which are also names for Lua.
    pub fn form_names(&self) -> Vec<String> {
        let Some(forms) = self.tree.child(&self.source, 0, "Forms") else { return Vec::new() };
        let name = |n: Index| String::from_utf8_lossy(&self.source[self.tree.nodes[n].name.clone()]).into_owned();
        self.tree.children(forms).map(name).collect()
    }

    /// Forms with windows of scripts.
    pub fn has_forms(&self) -> bool {
        self.has_content("Forms")
    }

    fn has_content(&self, name: &str) -> bool {
        let found = self.tree.child(&self.source, 0, name);
        found.is_some_and(|n| !self.source[self.tree.nodes[n].inner.clone()].trim_ascii().is_empty())
    }

    /// Reads entries from the tree. `known` has keys of the previous version by the start of the entry.
    fn read_entries(&mut self, known: &HashMap<usize, Key>) {
        let (source, tree) = (&self.source, &self.tree);
        let mut entries: Vec<Entry> = Vec::new();
        let list = |node| tree.child(source, node, "CheatEntries").map(|n| tree.children(n));
        let mut open: Vec<(Option<usize>, xml::Children)> = list(0).map(|c| (None, c)).into_iter().collect();
        while let Some((parent, children)) = open.last_mut() {
            let parent = *parent;
            let Some(node) = children.next() else {
                open.pop();
                continue;
            };
            if !tree.is(source, node, "CheatEntry") {
                continue;
            }
            let key = known.get(&tree.nodes[node].outer.start).copied().unwrap_or_else(|| {
                self.next_key += 1;
                Key(self.next_key)
            });
            let index = entries.len();
            entries.push(entry(source, tree, node, key, parent, open.len() - 1));
            if let Some(children) = list(node) {
                open.push((Some(index), children));
            }
        }
        self.entries = Arc::new(entries);
    }

    /// Applies the edits and reads the result again. If that failed, nothing would change.
    fn apply(&mut self, mut edits: Edits, moved: Option<(Range<usize>, usize)>) -> Result<(), Error> {
        edits.sort_by_key(|(range, _)| range.start);
        let mut source = Vec::with_capacity(self.source.len() + edits.iter().map(|(_, new)| new.len()).sum::<usize>());
        let mut at = 0;
        for (range, new) in &edits {
            source.extend_from_slice(&self.source[at..range.start]);
            source.extend_from_slice(new);
            at = range.end;
        }
        source.extend_from_slice(&self.source[at..]);
        // Where the start of an old entry is now.
        let shifted = |start: usize| {
            let before = edits.iter().take_while(|(range, _)| range.start <= start);
            before.map(|(range, new)| new.len() as isize - range.len() as isize).sum::<isize>()
        };
        let mut known = HashMap::new();
        for entry in self.entries.iter() {
            let start = self.tree.nodes[entry.node].outer.start;
            let now = match &moved {
                Some((from, to)) if from.contains(&start) => to + (start - from.start),
                _ if edits.iter().any(|(range, _)| range.contains(&start)) => continue,
                _ => start.wrapping_add_signed(shifted(start)),
            };
            known.insert(now, entry.key);
        }
        let mut next = Self::parse(source)?;
        next.next_key = self.next_key;
        next.read_entries(&known);
        *self = next;
        Ok(())
    }

    fn find(&self, key: Key) -> Result<&Entry, Error> {
        self.entry(key).ok_or(Error::NoEntry)
    }

    fn escaped(&self, text: &str) -> Vec<u8> {
        escape(text, self.ascii_only).into_bytes()
    }

    /// Line end and indentation of a child of `node`.
    fn indent(&self, node: Index) -> Vec<u8> {
        let before = |start: usize| {
            let head = &self.source[..start];
            let blank = head.iter().rev().take_while(|b| b.is_ascii_whitespace()).count();
            let blank = &head[start - blank..];
            blank.iter().position(|b| *b == b'\n').map(|_| {
                let last = blank.iter().rposition(|b| *b == b'\n').unwrap();
                let line_end: &[u8] = if last > 0 && blank[last - 1] == b'\r' { b"\r\n" } else { b"\n" };
                [line_end, &blank[last + 1..]].concat()
            })
        };
        if let Some(first) = self.tree.children(node).next()
            && self.tree.nodes[first].outer.start > 0
        {
            return before(self.tree.nodes[first].outer.start).unwrap_or_default();
        }
        before(self.tree.nodes[node].outer.start)
            .map(|mut own| {
                own.extend_from_slice(b"  ");
                own
            })
            .unwrap_or_default()
    }

    /// Puts `content` at the end of `node`, which may be `<x/>`. Returns the edit and where in the new
    /// text the content starts.
    fn append(&self, node: Index, content: &[u8]) -> (Range<usize>, Vec<u8>, usize) {
        let n = &self.tree.nodes[node];
        let indent = self.indent(node);
        if n.short {
            let name = &self.source[n.name.clone()];
            let tag = &self.source[n.outer.clone()];
            let mut new = tag[..tag.len() - 2].trim_ascii_end().to_vec();
            new.push(b'>');
            new.extend_from_slice(&indent);
            let start = new.len();
            new.extend_from_slice(content);
            new.extend_from_slice(indent.strip_suffix(b"  ").unwrap_or(&indent));
            new.extend_from_slice(&[b"</", name, b">"].concat());
            return (n.outer.clone(), new, start);
        }
        let last = self.tree.children(node).last().map(|c| self.tree.nodes[c].outer.end);
        match last {
            Some(end) => (end..end, [&indent, content].concat(), indent.len()),
            None => {
                let close = indent.strip_suffix(b"  ").unwrap_or(&indent);
                (n.inner.clone(), [&indent, content, close].concat(), indent.len())
            }
        }
    }

    /// Edit that sets the text of a child element, adding the element if needed.
    fn set_child(&self, edits: &mut Edits, added: &mut Vec<u8>, node: Index, name: &str, text: &str) {
        match self.tree.child(&self.source, node, name) {
            Some(child) if self.tree.text(&self.source, child).trim() == text.trim() => {}
            Some(child) => edits.push(self.replace_inner(child, self.escaped(text))),
            None => {
                added.extend_from_slice(&self.indent(node));
                added.extend_from_slice(
                    &[format!("<{name}>").as_bytes(), &self.escaped(text), format!("</{name}>").as_bytes()].concat(),
                );
            }
        }
    }

    fn replace_inner(&self, node: Index, new: Vec<u8>) -> (Range<usize>, Vec<u8>) {
        let n = &self.tree.nodes[node];
        if !n.short {
            return (n.inner.clone(), new);
        }
        let name = &self.source[n.name.clone()];
        let tag = &self.source[n.outer.clone()];
        let open = tag[..tag.len() - 2].trim_ascii_end();
        (n.outer.clone(), [open, b">", &new, b"</", name, b">"].concat())
    }

    /// Changes values of an entry. Only what differs is written.
    pub fn edit(&mut self, key: Key, fields: &Fields) -> Result<(), Error> {
        let entry = self.find(key)?;
        let node = entry.node;
        let EntryKind::Value(kind) = entry.kind else { return Err(Error::NoEntry) };
        let (mut edits, mut added) = (Edits::new(), Vec::new());
        self.edit_description(&mut edits, &mut added, entry, &fields.description);
        if fields.kind != kind {
            for (name, text) in type_elements(fields.kind) {
                self.set_child(&mut edits, &mut added, node, name, &text);
            }
        }
        if fields.address != entry.address {
            self.set_child(&mut edits, &mut added, node, "Address", &fields.address);
        }
        if fields.offsets != entry.offsets {
            let old = self.tree.child(&self.source, node, "Offsets");
            let indent = old.map_or_else(|| self.indent(node), |o| self.indent_of(o));
            let new = self.offsets(&fields.offsets, &indent);
            match old {
                // The indentation before it goes as well.
                Some(old) if fields.offsets.is_empty() => edits.push((self.with_blank_before(old), Vec::new())),
                Some(old) => edits.push((self.tree.nodes[old].outer.clone(), new)),
                None => added.extend([indent, new].concat()),
            }
        }
        self.finish_edit(edits, added, node)
    }

    /// Text of an Auto Assembler script, with `\n` at the ends of lines.
    pub fn script(&self, key: Key) -> Option<String> {
        self.script_of(self.entry(key)?)
    }

    /// The same for an entry of this table that is known already, which does not have to be looked for.
    pub fn script_of(&self, entry: &Entry) -> Option<String> {
        if !matches!(entry.kind, EntryKind::Script { .. }) {
            return None;
        }
        let node = self.tree.child(&self.source, entry.node, SCRIPT);
        Some(node.map_or_else(String::new, |n| unix_lines(&self.tree.text(&self.source, n))))
    }

    /// Replaces the text of a script. Lines at its start and end that stay the same keep their bytes.
    pub fn set_script(&mut self, key: Key, text: &str) -> Result<(), Error> {
        let entry = self.find(key)?;
        let old = self.script(key).ok_or(Error::NoEntry)?;
        let new = unix_lines(text);
        if new == old {
            return Ok(());
        }
        let node = entry.node;
        let Some(script) = self.tree.child(&self.source, node, SCRIPT) else {
            let element = self.script_element(&new);
            return self.finish_edit(Edits::new(), [self.indent(node), element].concat(), node);
        };
        let inner = self.tree.nodes[script].inner.clone();
        let raw = &self.source[inner.clone()];
        // An entity never crosses the end of a line, a block of CDATA may.
        let whole = raw.windows(3).any(|w| w == b"<![") || self.tree.nodes[script].short;
        let raw_lines: Vec<&[u8]> = raw.split(|b| *b == b'\n').collect();
        let (old_lines, new_lines): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
        if whole || raw_lines.len() != old_lines.len() {
            let edit = self.replace_inner(script, self.escaped_lines(&new));
            return self.apply(vec![edit], None);
        }
        let most = old_lines.len().min(new_lines.len());
        let before = old_lines.iter().zip(&new_lines).take_while(|(a, b)| a == b).count().min(most - 1);
        let same = old_lines.iter().rev().zip(new_lines.iter().rev()).take_while(|(a, b)| a == b).count();
        let after = same.min(most - 1 - before);
        let len = |lines: &[&[u8]]| lines.iter().map(|l| l.len() + 1).sum::<usize>();
        let start = inner.start + len(&raw_lines[..before]);
        let mut end = inner.end - len(&raw_lines[raw_lines.len() - after..]);
        // The end of the last changed line stays as well.
        if after > 0 && end > start && self.source[end - 1] == b'\r' {
            end -= 1;
        }
        let middle = new_lines[before..new_lines.len() - after].join("\n");
        self.apply(vec![(start..end, self.escaped_lines(&middle))], None)
    }

    /// Adds an Auto Assembler script at the end of a group or of the table.
    pub fn add_script(&mut self, parent: Option<Key>, description: &str, text: &str) -> Result<Key, Error> {
        let id = format!("<ID>{}</ID>", self.next_id()).into_bytes();
        let description = [b"<Description>\"", &self.escaped(description)[..], b"\"</Description>"].concat();
        let kind = b"<VariableType>Auto Assembler Script</VariableType>".to_vec();
        let script = self.script_element(&unix_lines(text));
        self.add_element(parent, [id, description, kind, script].map(|line| (line, false)).to_vec())
    }

    fn script_element(&self, text: &str) -> Vec<u8> {
        [b"<AssemblerScript>", &self.escaped_lines(text)[..], b"</AssemblerScript>"].concat()
    }

    /// Text of more lines, with ends of lines as in the rest of the file.
    fn escaped_lines(&self, text: &str) -> Vec<u8> {
        let first = self.source.iter().position(|b| *b == b'\n').unwrap_or(0);
        let end: &[u8] = if first > 0 && self.source[first - 1] == b'\r' { b"\r\n" } else { b"\n" };
        let line = |line: &str| line.split('\t').map(|part| self.escaped(part)).collect::<Vec<_>>().join(&b'\t');
        text.split('\n').map(line).collect::<Vec<_>>().join(end)
    }

    /// Renames any entry, also a group or a script.
    pub fn rename(&mut self, key: Key, description: &str) -> Result<(), Error> {
        let entry = self.find(key)?;
        let node = entry.node;
        let (mut edits, mut added) = (Edits::new(), Vec::new());
        self.edit_description(&mut edits, &mut added, entry, description);
        self.finish_edit(edits, added, node)
    }

    fn finish_edit(&mut self, mut edits: Edits, added: Vec<u8>, node: Index) -> Result<(), Error> {
        if !added.is_empty() {
            let n = &self.tree.nodes[node];
            // Before the first child would put them ahead of the ID, so behind the last one before children.
            let before_list = self.tree.children(node).take_while(|c| !self.tree.is(&self.source, *c, "CheatEntries"));
            match before_list.last() {
                Some(last) => {
                    let end = self.tree.nodes[last].outer.end;
                    // An edit of that last child may end at the same place.
                    match edits.iter_mut().find(|(range, _)| range.end == end) {
                        Some((_, new)) => new.extend(added),
                        None => edits.push((end..end, added)),
                    }
                }
                None if n.short => {
                    let (range, new) = self.replace_inner(node, added);
                    // Here the entry itself is replaced, so it must keep its key.
                    let start = range.start;
                    return self.apply(vec![(range, new)], Some((start..start + 1, start)));
                }
                None => edits.push((n.inner.start..n.inner.start, added)),
            }
        }
        if edits.is_empty() { Ok(()) } else { self.apply(edits, None) }
    }

    fn edit_description(&self, edits: &mut Edits, added: &mut Vec<u8>, entry: &Entry, new: &str) {
        if new == entry.description {
            return;
        }
        // Cheat Engine puts descriptions in quotes.
        let old = self.tree.child(&self.source, entry.node, "Description").map(|n| self.tree.text(&self.source, n));
        let quoted = old.is_none_or(|old| old.trim().is_empty() || old.trim().starts_with('"'));
        let text = if quoted { format!("\"{new}\"") } else { new.to_owned() };
        self.set_child(edits, added, entry.node, "Description", &text);
    }

    fn indent_of(&self, node: Index) -> Vec<u8> {
        let range = self.with_blank_before(node);
        let blank = &self.source[range.start..self.tree.nodes[node].outer.start];
        blank.iter().rposition(|b| *b == b'\n').map_or(Vec::new(), |at| {
            let at = if at > 0 && blank[at - 1] == b'\r' { at - 1 } else { at };
            blank[at..].to_vec()
        })
    }

    fn with_blank_before(&self, node: Index) -> Range<usize> {
        let outer = self.tree.nodes[node].outer.clone();
        let blank = self.source[..outer.start].iter().rev().take_while(|b| b.is_ascii_whitespace()).count();
        outer.start - blank..outer.end
    }

    fn offsets(&self, offsets: &[String], indent: &[u8]) -> Vec<u8> {
        let inside = if indent.is_empty() { Vec::new() } else { [indent, b"  "].concat() };
        let mut out = b"<Offsets>".to_vec();
        for offset in offsets {
            out.extend_from_slice(&[&inside[..], b"<Offset>", &self.escaped(offset), b"</Offset>"].concat());
        }
        out.extend_from_slice(indent);
        out.extend_from_slice(b"</Offsets>");
        out
    }

    /// The element that holds entries of a group or of the whole table, `None` if it has to be added.
    fn list(&self, parent: Option<Key>) -> Result<(Index, Option<Index>), Error> {
        let node = parent.map_or(Ok(0), |key| self.find(key).map(|e| e.node))?;
        Ok((node, self.tree.child(&self.source, node, "CheatEntries")))
    }

    /// Edit that puts a finished `<CheatEntry>` at the end of a group, and where it starts in the new file
    /// if no other edit lies before it.
    fn insertion(
        &self,
        parent: Option<Key>,
        make: impl Fn(&[u8]) -> Vec<u8>,
    ) -> Result<(Range<usize>, Vec<u8>, usize), Error> {
        let (node, list) = self.list(parent)?;
        Ok(match list {
            Some(list) => self.append(list, &make(&self.indent(list))),
            None => {
                let outer = self.indent(node);
                let inner = if outer.is_empty() { Vec::new() } else { [&outer[..], b"  "].concat() };
                let head = [b"<CheatEntries>", &inner[..]].concat();
                let content = [&head[..], &make(&inner), &outer, b"</CheatEntries>"].concat();
                let (range, new, start) = self.append(node, &content);
                (range, new, start + head.len())
            }
        })
    }

    fn next_id(&self) -> i64 {
        let ids = self.entries.iter().filter_map(|e| self.tree.child(&self.source, e.node, "ID"));
        ids.filter_map(|n| self.tree.text(&self.source, n).trim().parse::<i64>().ok())
            .max()
            .map_or(0, |id| id.saturating_add(1))
    }

    fn add_element(&mut self, parent: Option<Key>, lines: Vec<(Vec<u8>, bool)>) -> Result<Key, Error> {
        let make = |indent: &[u8]| {
            let mut out = b"<CheatEntry>".to_vec();
            for (line, offsets) in &lines {
                if !indent.is_empty() {
                    out.extend_from_slice(&[indent, b"  "].concat());
                }
                if *offsets {
                    let list: Vec<String> = String::from_utf8_lossy(line).lines().map(str::to_owned).collect();
                    out.extend(
                        self.offsets(&list, &if indent.is_empty() { Vec::new() } else { [indent, b"  "].concat() }),
                    );
                } else {
                    out.extend_from_slice(line);
                }
            }
            out.extend_from_slice(indent);
            out.extend_from_slice(b"</CheatEntry>");
            out
        };
        let (range, new, start) = self.insertion(parent, make)?;
        let at = range.start + start;
        self.apply_keeping(range, new)?;
        let found = self.entries.iter().find(|e| self.tree.nodes[e.node].outer.start == at);
        found.map(|e| e.key).ok_or(Error::NoEntry)
    }

    /// Like [`apply`](Self::apply) for one edit that may replace the tag `<CheatEntries/>`, never an entry.
    fn apply_keeping(&mut self, range: Range<usize>, new: Vec<u8>) -> Result<(), Error> {
        let start = range.start;
        let is_entry = self.entries.iter().any(|e| self.tree.nodes[e.node].outer.start == start) && !range.is_empty();
        self.apply(vec![(range, new)], is_entry.then_some((start..start + 1, start)))
    }

    /// Adds an entry at the end of a group or of the table.
    pub fn add(&mut self, parent: Option<Key>, fields: &Fields) -> Result<Key, Error> {
        let element = |name: &str, text: &str| {
            ([format!("<{name}>").as_bytes(), &self.escaped(text), format!("</{name}>").as_bytes()].concat(), false)
        };
        let mut lines = vec![element("ID", &self.next_id().to_string())];
        lines.push(element("Description", &format!("\"{}\"", fields.description)));
        lines.extend(type_elements(fields.kind).iter().map(|(name, text)| element(name, text)));
        lines.push(element("Address", &fields.address));
        if !fields.offsets.is_empty() {
            lines.push((fields.offsets.join("\n").into_bytes(), true));
        }
        self.add_element(parent, lines)
    }

    pub fn add_group(&mut self, parent: Option<Key>, description: &str) -> Result<Key, Error> {
        let id = format!("<ID>{}</ID>", self.next_id()).into_bytes();
        let description =
            [b"<Description>", &self.escaped(&format!("\"{description}\""))[..], b"</Description>"].concat();
        self.add_element(
            parent,
            vec![(id, false), (description, false), (b"<GroupHeader>1</GroupHeader>".to_vec(), false)],
        )
    }

    /// Removes an entry with everything inside.
    pub fn remove(&mut self, key: Key) -> Result<(), Error> {
        let node = self.find(key)?.node;
        self.apply(vec![(self.with_blank_before(node), Vec::new())], None)
    }

    /// Moves an entry with everything inside to the end of a group, or of the table.
    pub fn move_to(&mut self, key: Key, parent: Option<Key>) -> Result<(), Error> {
        let entry = self.find(key)?;
        if entry.parent.map(|p| self.entries[p].key) == parent {
            return Ok(());
        }
        let mut above = parent.and_then(|p| self.entry(p));
        while let Some(e) = above {
            if e.key == key {
                return Err(Error::IntoItself);
            }
            above = e.parent.map(|p| &self.entries[p]);
        }
        let cut = self.with_blank_before(entry.node);
        let block = self.tree.nodes[entry.node].outer.clone();
        let content = self.source[block.clone()].to_vec();
        let (range, new, start) = self.insertion(parent, |_| content.clone())?;
        // When the group follows right behind the entry, both edits touch; when it is empty, nothing overlaps.
        let shift = if cut.start < range.start { cut.len() } else { 0 };
        let to = range.start + start - shift;
        let parent_start = parent.and_then(|p| self.entry(p)).map(|e| self.tree.nodes[e.node].outer.start);
        if parent_start == Some(range.start) && !range.is_empty() {
            // `<CheatEntry/>` as a group would lose its key.
            return Err(Error::NoEntry);
        }
        self.apply(vec![(cut, Vec::new()), (range, new)], Some((block, to)))
    }
}

/// Whether an Auto Assembler script has a part in Lua.
pub fn contains_lua(script: &str) -> bool {
    let called =
        |line: &str| line.trim_start().strip_prefix("luacall").is_some_and(|l| l.trim_start().starts_with('('));
    let lower = script.to_ascii_lowercase();
    lower.contains("{$lua}") || lower.contains("{$luacode}") || lower.lines().any(called)
}

fn unix_lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn type_elements(kind: ValueKind) -> Vec<(&'static str, String)> {
    let name = |text: &str| ("VariableType", text.to_owned());
    match kind {
        ValueKind::Number(kind) => vec![name(&kind.to_string())],
        ValueKind::Text { len, wide } => vec![
            name("String"),
            ("Length", len.to_string()),
            ("Unicode", u8::from(wide).to_string()),
            ("CodePage", "0".into()),
            ("ZeroTerminate", "1".into()),
        ],
        ValueKind::Bytes(len) => vec![name("Array of byte"), ("ByteLength", len.to_string())],
        ValueKind::Bits { start, len } => {
            vec![name("Binary"), ("BitStart", start.to_string()), ("BitLength", len.to_string())]
        }
    }
}

fn entry(source: &[u8], tree: &Tree, node: Index, key: Key, parent: Option<usize>, depth: usize) -> Entry {
    let child = |name: &str| tree.child(source, node, name);
    let text = |name: &str| child(name).map(|n| tree.text(source, n).trim().to_owned());
    let flag = |name: &str| text(name).map(|t| t == "1");
    let number = |name: &str| text(name).and_then(|t| t.parse::<usize>().ok());
    let option = |name: &str| child("Options").and_then(|n| tree.attribute(source, n, name)).as_deref() == Some("1");
    let len = |name: &str| number(name).unwrap_or(0).clamp(1, MAX_LEN);
    let description = text("Description").unwrap_or_default();
    let description = description.strip_prefix('"').and_then(|d| d.strip_suffix('"')).unwrap_or(&description);
    let kind = text("VariableType").unwrap_or_default();
    let kind = match kind.to_ascii_lowercase().as_str() {
        _ if flag("GroupHeader") == Some(true) => EntryKind::Group,
        "auto assembler script" => EntryKind::Script { lua: contains_lua(&text(SCRIPT).unwrap_or_default()) },
        "string" => EntryKind::Value(ValueKind::Text { len: len("Length"), wide: flag("Unicode") == Some(true) }),
        "unicode string" => EntryKind::Value(ValueKind::Text { len: len("Length"), wide: true }),
        "array of byte" => EntryKind::Value(ValueKind::Bytes(len("ByteLength"))),
        "binary" => {
            let start = number("BitStart").unwrap_or(0).min(63);
            let len = number("BitLength").unwrap_or(1).clamp(1, 64 - start);
            EntryKind::Value(ValueKind::Bits { start: start as u8, len: len as u8 })
        }
        // Without a type, Cheat Engine shows 4 bytes; without an address it can only be a heading.
        "" if child("Address").is_none() => EntryKind::Group,
        "" => EntryKind::Value(ValueKind::Number(Kind::Bytes4)),
        name => match Kind::ALL.iter().find(|k| k.to_string().eq_ignore_ascii_case(name)) {
            Some(kind) => EntryKind::Value(ValueKind::Number(*kind)),
            None => EntryKind::Unknown(text("CustomType").or(text("VariableType")).unwrap_or_default()),
        },
    };
    let offsets = child("Offsets").map(|n| tree.children(n).map(|c| tree.text(source, c).trim().to_owned()).collect());
    Entry {
        key,
        id: text("ID").and_then(|id| id.parse().ok()),
        parent,
        depth,
        description: description.to_owned(),
        kind,
        address: text("Address").unwrap_or_default(),
        offsets: offsets.unwrap_or_default(),
        style: Style { hex: flag("ShowAsHex") == Some(true), signed: flag("ShowAsSigned") },
        hides_children: option("moHideChildren") || option("moAlwaysHideChildren"),
        node,
    }
}
