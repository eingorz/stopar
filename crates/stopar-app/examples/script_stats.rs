//! How many scripts in the given tables Stopar can read, and what stops the others. Nothing is run and no
//! game is needed: names, patterns and memory are taken as if they existed, so this is an upper estimate.
//!
//! `cargo run --release -p stopar-app --example script_stats -- FOLDER...`

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env, fs,
    path::PathBuf,
};
use stopar_app::cheat_table::Table;
use stopar_asm::{Bits, Problem, Script};

fn check(source: &str) -> Result<(), Vec<Problem>> {
    let script = Script::parse(source)?;
    // Nothing says for how many bits a script is, so either is fine.
    script.check(Bits::B64).or_else(|wide| script.check(Bits::B32).map_err(|narrow| wide.min(narrow)))
}

/// The same reason for different names.
fn kind(text: &str) -> String {
    let quoted = text.split('"').step_by(2).collect::<Vec<_>>().join("…");
    let name = [" is not known", " is not an instruction", " is there twice"].iter().find(|e| quoted.ends_with(**e));
    name.map_or(quoted.clone(), |e| format!("…{e}"))
}

fn main() {
    let verbose = env::args().any(|a| a == "--verbose");
    let folders = env::args().skip(1).filter(|a| a != "--verbose");
    let files: BTreeSet<PathBuf> = folders
        .flat_map(|dir| fs::read_dir(dir).expect("a folder").flatten().map(|e| e.path()))
        .filter(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("ct")))
        .collect();
    let (mut tables, mut with_scripts, mut whole) = (0, 0, 0);
    let (mut all, mut good, mut lua) = (0, 0, 0);
    let mut seen = HashSet::new();
    let mut reasons: BTreeMap<String, (usize, BTreeSet<&PathBuf>)> = BTreeMap::new();
    for file in &files {
        let Ok(table) = Table::parse(fs::read(file).expect("a file")) else { continue };
        tables += 1;
        let scripts: Vec<String> =
            table.entries().iter().filter_map(|e| table.script(e.key)).filter(|s| !s.trim().is_empty()).collect();
        with_scripts += usize::from(!scripts.is_empty());
        let mut all_good = !scripts.is_empty();
        for script in scripts {
            let result = check(&script);
            all_good &= result.is_ok();
            // Many tables share scripts; each counts only once.
            if !seen.insert(script.clone()) {
                continue;
            }
            all += 1;
            match result {
                Ok(()) => good += 1,
                Err(problems) => {
                    lua += usize::from(problems.iter().any(|p| p.text.starts_with("Lua")));
                    if verbose {
                        println!("{}: {:?}", file.file_name().unwrap_or_default().to_string_lossy(), problems[0]);
                        println!("    {}", script.lines().nth(problems[0].line - 1).unwrap_or_default().trim());
                    }
                    let entry = reasons.entry(kind(&problems[0].text)).or_default();
                    entry.0 += 1;
                    entry.1.insert(file);
                }
            }
        }
        whole += usize::from(all_good);
    }
    println!("{tables} tables, {with_scripts} with scripts, in {whole} of them all scripts can be read");
    println!("{all} different scripts, {good} can be read, {lua} of the others contain Lua");
    let mut reasons: Vec<_> = reasons.into_iter().collect();
    reasons.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
    for (reason, (count, tables)) in reasons {
        println!("{count:5} scripts in {:3} tables: {reason}", tables.len());
    }
}
