//! Counts how many tables in a folder have Lua that only uses what Stopar knows. Nothing is run.
//!
//! `cargo run -p stopar-app --example lua_stats -- FOLDER`

use std::{
    collections::{BTreeMap, HashSet},
    error::Error,
};
use stopar_app::{
    LuaToken,
    cheat_table::{EntryKind, Table},
    lua_tokens,
};
use stopar_asm::Piece;
use stopar_lua::{
    names::{self, Known, Missing},
    source::is_alias,
};

/// What Lua itself has.
const LUA: &str = "assert collectgarbage error getmetatable ipairs load loadstring next pairs pcall print rawequal rawget \
                   rawlen rawset select setmetatable tonumber tostring type unpack xpcall string table math utf8 \
                   coroutine os _G _ENV process self syntaxcheck memrec";

/// Names the scripts use but nobody in the table defines, and members that do not work.
fn needs(scripts: &[String], table: &[String], writing: &mut bool) -> (BTreeMap<String, Option<Missing>>, bool) {
    let mut defined: HashSet<String> = LUA.split_whitespace().map(str::to_owned).collect();
    let mut called = Vec::new();
    let mut hidden = false;
    let mut out = BTreeMap::new();
    for (counts, script) in scripts.iter().map(|s| (true, s)).chain(table.iter().map(|s| (false, s))) {
        let tokens: Vec<_> = lua_tokens(script).into_iter().filter(|(_, t)| *t != LuaToken::Comment).collect();
        let part = |i: usize| tokens.get(i).map_or("", |(range, _)| &script[range.clone()]);
        let is_name = |i: usize| tokens.get(i).is_some_and(|(_, t)| *t == LuaToken::Name);
        for i in 0..tokens.len() {
            if !is_name(i) {
                continue;
            }
            let (before, name, after) = (if i > 0 { part(i - 1) } else { "" }, part(i), part(i + 1));
            let member = before == ":" || before == "." && (i < 2 || part(i - 2) != ".");
            if member {
                if !counts {
                    continue;
                }
                let owner = if i >= 2 { part(i - 2) } else { "" };
                if owner == "os" && !["clock", "time", "date"].contains(&name) {
                    out.insert(format!("os.{name}"), Some(Missing::System));
                }
                // What is left of the main window.
                let form = owner == "MainForm" || owner == ")" && i >= 4 && part(i - 4) == "getMainForm";
                if form && let Some(why) = names::missing_in_main_window(name) {
                    out.insert(format!("getMainForm().{name}"), Some(why));
                }
                let is_set = after == "=" && part(i + 2) != "=";
                if let Some(why) =
                    names::missing_member(name).or((is_set && names::is_unsupported(name)).then_some(Missing::Rest))
                {
                    out.insert(format!(".{name}"), Some(why));
                }
                continue;
            }
            hidden |= counts && ["load", "loadstring", "_G", "_ENV"].contains(&name);
            let is_call = after == "(" || tokens.get(i + 1).is_some_and(|(_, t)| *t == LuaToken::Text) || after == "{";
            // Only a web page written out in the text is sure to work. Anything else may be a program or a file.
            if counts && ["shellExecute", "ShellExecute"].contains(&name) && is_call {
                let target = part(if after == "(" { i + 2 } else { i + 1 }).trim_start_matches(['"', '\'', '[']);
                let lower = target.to_ascii_lowercase();
                if !(lower.starts_with("https://") || lower.starts_with("http://")) {
                    out.insert("shellExecute(no-plain-link)".into(), Some(Missing::System));
                }
            }
            if counts
                && name == "isKeyPressed"
                && stopar_app::lua_keys::number(part(i + 2)).is_some_and(stopar_app::lua_keys::is_writing)
            {
                *writing = true;
            }
            // Parameters, locals, loop variables, functions and assignments.
            let list = before == "," || before == "local" || before == "for" || before == "function";
            if (after == "=" && part(i + 2) != "=" || list) && !(before == "local" && is_alias(script, &tokens, i))
                || before == "(" && !is_call
            {
                defined.insert(name.to_owned());
            }
            if !counts {
                continue;
            }
            if is_call && before != "function" || matches!(names::global(name), Some(Known::Missing(_))) {
                called.push(name.to_owned());
            }
        }
    }
    for name in called {
        match names::global(&name) {
            _ if defined.contains(&name) => {}
            Some(Known::Works(_)) => {}
            Some(Known::Missing(why)) => drop(out.insert(name, Some(why))),
            None => drop(out.insert(name, None)),
        }
    }
    (out, hidden)
}

fn main() -> Result<(), Box<dyn Error>> {
    let folder = std::env::args().nth(1).ok_or("give a folder with tables")?;
    let (mut all, mut good, mut windows, mut hidden) = (0, 0, 0, 0);
    let (mut parts, mut good_parts, mut letters) = (0, 0, 0);
    let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut files: Vec<_> = std::fs::read_dir(folder)?.flatten().map(|e| e.path()).collect();
    files.sort();
    for path in files {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let Ok(table) = Table::parse(bytes) else { continue };
        if !seen.insert(table.source().to_vec()) {
            continue;
        }
        let entries = table.entries().iter().filter(|e| e.kind == EntryKind::Script { lua: true });
        let blocks = entries.filter_map(|e| table.script(e.key)).flat_map(|text| {
            let pieces = [true, false].into_iter().flat_map(|on| stopar_asm::pieces(&text, on)).collect::<Vec<_>>();
            pieces.into_iter().filter_map(|p| match p {
                Piece::Block { code, .. } | Piece::Call { code, .. } => Some(code),
                Piece::Text { .. } => None,
            })
        });
        let scripts: Vec<String> = table.lua().into_iter().chain(blocks).collect();
        let only_comments = |s: &String| lua_tokens(s).iter().all(|(_, t)| *t == LuaToken::Comment);
        if scripts.iter().all(only_comments) {
            continue;
        }
        all += 1;
        let mut writes = false;
        let (missing, is_hidden) = needs(&scripts, &[], &mut writes);
        hidden += usize::from(is_hidden);
        parts += scripts.len();
        let works = |s: &&String| needs(std::slice::from_ref(*s), &scripts, &mut false).0.is_empty();
        good_parts += scripts.iter().filter(works).count();
        let forms = table.has_forms();
        let window = |why: &Option<Missing>| *why == Some(Missing::Windows);
        good += usize::from(missing.is_empty() && !forms);
        letters += usize::from(missing.is_empty() && !forms && writes);
        windows += usize::from(missing.values().all(window));
        missing.keys().for_each(|name| *reasons.entry(name.clone()).or_default() += 1);
        let names: Vec<&str> = missing.keys().map(String::as_str).collect();
        println!("{}\t{}\t{}", path.display(), if forms { "forms" } else { "-" }, names.join(" "));
    }
    let mut reasons: Vec<_> = reasons.into_iter().collect();
    reasons.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    eprintln!(
        "{all} tables with Lua, {good} use only what works, {windows} would with all windows, {hidden} hide names"
    );
    eprintln!("{letters} of those that use only what works ask for letters, which needs Ctrl or Alt");
    eprintln!("{parts} scripts and blocks, {good_parts} use only what works");
    for (name, count) in reasons.into_iter().take(60) {
        eprint!("{name} {count}, ");
    }
    eprintln!();
    Ok(())
}
