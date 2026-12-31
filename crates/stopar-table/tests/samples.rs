//! Tables downloaded from the internet. They are not ours, so they are not in the repository; put some
//! into `.cache/ct` to run this. Without them the test is listed as ignored.

use libtest_mimic::{Arguments, Failed, Trial};
use std::{fs, path::Path, process::ExitCode};
use stopar_core::Kind;
use stopar_table::{Error, Fields, Table, ValueKind};

fn main() -> ExitCode {
    let cache = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache");
    let mut files = Vec::new();
    for dir in [cache.join("ct"), cache] {
        for file in fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
            if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("ct")) && file.is_file() {
                files.push(file);
            }
        }
    }
    let missing = files.is_empty();
    let name = if missing { "tables_survive_editing [no tables in .cache/ct]" } else { "tables_survive_editing" };
    let test = Trial::test(name, move || {
        let (mut tables, mut entries) = (0, 0);
        for file in &files {
            let source = fs::read(file)?;
            let checked = check(&source).map_err(|e| format!("{}: {e:?}", file.display()))?;
            tables += usize::from(checked.is_some());
            entries += checked.unwrap_or(0);
        }
        println!("{tables} tables with {entries} entries, {} files are not tables", files.len() - tables);
        if entries == 0 { Err("no entries at all".into()) } else { Ok(()) }
    });
    libtest_mimic::run(&Arguments::from_args(), vec![test.with_ignored_flag(missing)]).exit_code()
}

/// Number of entries, or `None` for a file that is not a table.
fn check(source: &[u8]) -> Result<Option<usize>, Failed> {
    let original = match Table::parse(source.to_vec()) {
        Ok(table) => table,
        Err(Error::NotATable) if !source.windows(11).any(|w| w == b"<CheatTable") => return Ok(None),
        Err(e) => return Err(e.to_string().into()),
    };
    let count = original.entries().len();
    let listed = source.windows(12).filter(|w| *w == b"<CheatEntry>").count();
    if original.source() != source || count != listed {
        return Err(format!("{count} entries read, {listed} in the file").into());
    }
    let keys: Vec<_> = original.entries().iter().map(|e| e.key).collect();
    // Every entry of a large table would take minutes.
    for entry in original.entries().iter().step_by(count.div_ceil(40).max(1)) {
        let mut table = original.clone();
        table.rename(entry.key, "Renamed")?;
        let same = |table: &Table| table.entries().iter().map(|e| e.key).eq(keys.iter().copied());
        if table.entry(entry.key).is_none_or(|e| e.description != "Renamed") || !same(&table) {
            return Err(format!("renaming {:?} changed something else", entry.description).into());
        }
        table.rename(entry.key, &entry.description)?;
        if table.source() != source && !entry.description.contains(['"', '\u{fffd}']) {
            return Err(format!("renaming {:?} back left a trace", entry.description).into());
        }
        if let Some(script) = original.script(entry.key) {
            table.set_script(entry.key, &format!("// changed\n{script}"))?;
            table.set_script(entry.key, &script)?;
            if table.source() != source {
                return Err(format!("editing the script {:?} left a trace", entry.description).into());
            }
        }
        let fields = Fields {
            description: "New".into(),
            address: "game.exe+10".into(),
            offsets: vec!["8".into()],
            kind: ValueKind::Number(Kind::Float),
        };
        let mut table = original.clone();
        let new = table.add(Some(entry.key), &fields)?;
        if table.entries().len() != count + 1 {
            return Err("adding an entry changed others".into());
        }
        table.remove(new)?;
        if !same(&table) {
            return Err("removing an entry changed others".into());
        }
    }
    Ok(Some(count))
}
