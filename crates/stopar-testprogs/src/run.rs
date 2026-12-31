//! Temporary data of one run of tests: a single directory in `target/tmp`, marked with the process that
//! owns it. A run killed by a timeout cannot clean up after itself, so the next one does.

use std::{
    env, fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const MARKER: &str = ".stopar-test-run";
/// Tells a process started by a test to use the directory of that test.
pub const SHARED: &str = "STOPAR_TEST_TMP";

/// The directory of this run. The first call also deletes those of runs that have ended.
pub fn dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| match env::var_os(SHARED) {
        Some(dir) => dir.into(),
        None => start(&target_dir().join("tmp")).expect("a temporary directory for the tests"),
    })
}

/// Deletes the directory of this run at its end.
pub fn finish() {
    if env::var_os(SHARED).is_none() {
        remove(dir());
    }
}

fn target_dir() -> PathBuf {
    let program = env::current_exe().expect("path of the test");
    // Cargo marks the target directory with this file.
    let target = program.ancestors().find(|d| d.join("CACHEDIR.TAG").is_file());
    target.expect("the test lies in a target directory").to_owned()
}

/// PID, start time and boot: together they never repeat.
fn owner(pid: u32) -> Option<String> {
    let stat = String::from_utf8_lossy(&fs::read(format!("/proc/{pid}/stat")).ok()?).into_owned();
    // The start time is the 20th field after the name in parentheses, the state the first one.
    let fields: Vec<&str> = stat[stat.rfind(')')? + 1..].split_whitespace().collect();
    if matches!(fields.first(), Some(&("Z" | "X"))) {
        return None;
    }
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{pid}-{}-{}", fields.get(19)?, boot.trim()))
}

fn start(base: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(base)?;
    for entry in fs::read_dir(base)?.flatten() {
        if is_abandoned(&entry.path()) {
            remove(&entry.path());
        }
    }
    let owner = owner(std::process::id()).ok_or(io::ErrorKind::Unsupported)?;
    let dir = base.join(format!("run-{owner}"));
    fs::create_dir(&dir)?;
    fs::write(dir.join(MARKER), &owner)?;
    Ok(dir)
}

/// Only a real directory of ours whose name and marker agree on an owner that no longer runs.
fn is_abandoned(dir: &Path) -> bool {
    let ours = |path: &Path| {
        let user = fs::metadata("/proc/self").ok()?.uid();
        fs::symlink_metadata(path).ok().filter(|m| m.uid() == user)
    };
    let marker = dir.join(MARKER);
    if !ours(dir).is_some_and(|m| m.is_dir()) || !ours(&marker).is_some_and(|m| m.is_file()) {
        return false;
    }
    let Some(name) = dir.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("run-")) else {
        return false;
    };
    let pid = name.split('-').next().and_then(|pid| pid.parse().ok());
    fs::read_to_string(marker).is_ok_and(|m| m == name) && pid.is_some_and(|pid| owner(pid).as_deref() != Some(name))
}

/// Deletes everything inside without following symlinks. The marker goes last, so that an interrupted
/// deletion can be finished by the next run.
fn remove(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_name() == MARKER {
            continue;
        }
        remove_wine_servers(&path);
        remove_any(&path);
    }
    if fs::read_dir(dir).is_ok_and(|entries| entries.count() == 1) {
        let _ = fs::remove_file(dir.join(MARKER));
        let _ = fs::remove_dir(dir);
    }
}

fn remove_any(path: &Path) {
    let is_dir = fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    // `remove_dir_all` does not follow symlinks.
    let _ = if is_dir { fs::remove_dir_all(path) } else { fs::remove_file(path) };
}

/// Wine keeps a small directory for each prefix in `/tmp`, named after the device and inode of the prefix.
/// It cannot be told to put it elsewhere.
fn remove_wine_servers(place: &Path) {
    for prefix in ["prefix", "compat/pfx"] {
        if let Ok(m) = fs::symlink_metadata(place.join(prefix))
            && m.is_dir()
        {
            remove_any(Path::new(&format!("/tmp/.wine-{}/server-{:x}-{:x}", m.uid(), m.dev(), m.ino())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Read,
        os::unix::fs::symlink,
        process::{Command, Stdio},
    };

    const BASE: &str = "STOPAR_TEST_KILLED_RUN";

    #[test]
    fn a_killed_run_is_cleaned_up_by_the_next_one() {
        if let Some(base) = env::var_os(BASE) {
            // The run that gets killed: this test again, in another process.
            let dir = start(Path::new(&base)).unwrap();
            fs::create_dir_all(dir.join("prefix/drive_c")).unwrap();
            fs::write(dir.join("prefix/drive_c/data"), "data").unwrap();
            symlink(Path::new(&base).join("outside"), dir.join("prefix/drive_z")).unwrap();
            symlink(Path::new(&base).join("outside"), dir.join("link")).unwrap();
            fs::write(Path::new(&base).join("ready"), "").unwrap();
            // The parent kills us; the end of its pipe is a safeguard.
            let _ = io::stdin().read(&mut [0]);
            return;
        }
        let base = dir().join("killed-run");
        fs::create_dir_all(base.join("outside")).unwrap();
        fs::write(base.join("outside/precious"), "keep").unwrap();
        let mut child = Command::new(env::current_exe().unwrap())
            .arg("a_killed_run_is_cleaned_up_by_the_next_one")
            .env(BASE, &base)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        while !base.join("ready").exists() {
            assert!(child.try_wait().unwrap().is_none(), "the run ended too early");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let runs = || {
            let entries = fs::read_dir(&base).unwrap().flatten().map(|e| e.path());
            entries.filter(|p| p.join("prefix").is_dir()).collect::<Vec<_>>()
        };
        let [killed] = &runs()[..] else { panic!("one run expected") };
        assert!(!is_abandoned(killed), "a running run must be left alone");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(killed.join("prefix/drive_c/data").is_file(), "kill -9 leaves the data behind");

        // None of these can be proved to come from a run of tests.
        let copy = |name: &str, marker: Option<&str>| {
            fs::create_dir_all(base.join(name).join("prefix")).unwrap();
            if let Some(marker) = marker {
                fs::write(base.join(name).join(MARKER), marker).unwrap();
            }
        };
        copy("real-1", None);
        copy("run-1-2-unmarked", None);
        copy("run-1-2-other", Some("1-2-another"));
        copy("notes", Some("notes"));
        symlink(base.join("outside"), base.join("run-1-2-link")).unwrap();

        let killed = killed.clone();
        let next = start(&base).unwrap();
        assert!(!killed.exists(), "the next run cleans up");
        assert!(next.join(MARKER).is_file());
        assert_eq!(fs::read_to_string(base.join("outside/precious")).unwrap(), "keep");
        assert_eq!(runs().len(), 4);
        assert!(base.join("run-1-2-link").is_symlink());
        remove(&next);
        assert!(!next.exists());
        fs::remove_dir_all(&base).unwrap();
    }
}
