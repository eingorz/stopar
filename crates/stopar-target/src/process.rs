//! List of processes, and finding the real game among processes of a launcher and Wine.

use crate::{Mapping, maps};
use std::{
    collections::{HashMap, HashSet},
    fs,
    os::unix::fs::MetadataExt,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A Windows program that is neither part of Wine nor a known launcher.
    WindowsProgram,
    /// A program that only starts another one.
    Launcher,
    /// Services and helper programs of Wine and Proton.
    WineSystem,
    Native,
}

#[derive(Debug, Clone)]
pub struct Process {
    pub pid: i32,
    pub ppid: i32,
    pub uid: u32,
    pub name: String,
    pub cmdline: Vec<String>,
    pub role: Role,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    Game(i32),
    /// Several candidates, the user decides.
    Ambiguous(Vec<i32>),
    None,
}

const WINE_SYSTEM: &[&str] = &[
    "conhost.exe",
    "crashhandler.exe",
    "explorer.exe",
    "iexplore.exe",
    "msiexec.exe",
    "plugplay.exe",
    "rpcss.exe",
    "rundll32.exe",
    "services.exe",
    "start.exe",
    "steam.exe",
    "steamservice.exe",
    "steamwebhelper.exe",
    "svchost.exe",
    "tabtip.exe",
    "unitycrashhandler32.exe",
    "unitycrashhandler64.exe",
    "crashreportclient.exe",
    "wineboot.exe",
    "winecfg.exe",
    "winedbg.exe",
    "winedevice.exe",
    "winemenubuilder.exe",
    "xalia.exe",
];

impl Process {
    pub fn read(pid: i32) -> Option<Self> {
        let dir = format!("/proc/{pid}");
        let uid = fs::metadata(&dir).ok()?.uid();
        let stat = String::from_utf8_lossy(&fs::read(format!("{dir}/stat")).ok()?).into_owned();
        // comm may contain parentheses and spaces, hence from the end.
        let comm = stat.get(stat.find('(')? + 1..stat.rfind(')')?)?.to_owned();
        let ppid = stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok()?;
        let raw = fs::read(format!("{dir}/cmdline")).unwrap_or_default();
        let cmdline: Vec<String> =
            raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let loader = fs::read_link(format!("{dir}/exe")).ok();
        let loader = loader.as_deref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("");
        let (name, role) = classify(loader, &comm, &cmdline);
        Some(Self { pid, ppid, uid, name, cmdline, role })
    }

    /// Does the process have the `.exe` it is named after in memory?
    pub fn has_exe_mapped(&self, maps: &[Mapping]) -> bool {
        maps.iter().filter_map(Mapping::file_name).any(|n| n.eq_ignore_ascii_case(&self.name))
    }
}

fn classify(loader: &str, comm: &str, cmdline: &[String]) -> (String, Role) {
    let is_wine = matches!(loader, "wine" | "wine64" | "wine-preloader" | "wine64-preloader");
    let first = cmdline.first().map(String::as_str).unwrap_or("");
    let exe = first.rsplit(['\\', '/']).next().unwrap_or("").trim_end();
    if !is_wine {
        return (if exe.is_empty() { comm } else { exe }.to_owned(), Role::Native);
    }
    let lower = exe.to_ascii_lowercase();
    if !lower.ends_with(".exe") {
        // `wine something` before the program is loaded.
        return (comm.to_owned(), Role::WineSystem);
    }
    let role = if WINE_SYSTEM.contains(&lower.as_str()) {
        Role::WineSystem
    } else if lower.contains("launcher") {
        Role::Launcher
    } else {
        Role::WindowsProgram
    };
    (exe.to_owned(), role)
}

/// Tells a process from all others, also from later ones with the same PID and after a restart of the system.
pub fn identity(pid: i32) -> Option<String> {
    let stat = String::from_utf8_lossy(&fs::read(format!("/proc/{pid}/stat")).ok()?).into_owned();
    // When it started, the 20th field after the name in parentheses.
    let started = stat.get(stat.rfind(')')? + 1..)?.split_whitespace().nth(19)?.to_owned();
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{pid}-{started}-{}", boot.trim()))
}

pub(crate) fn own_uid() -> u32 {
    // SAFETY: only returns a number.
    unsafe { libc::geteuid() }
}

pub fn list() -> Vec<Process> {
    let Ok(dir) = fs::read_dir("/proc") else { return Vec::new() };
    let mut all: Vec<_> =
        dir.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter_map(Process::read).collect();
    all.sort_by_key(|p| p.pid);
    all
}

/// `root` and all its descendants.
pub fn tree(all: &[Process], root: i32) -> Vec<Process> {
    let mut children: HashMap<i32, Vec<&Process>> = HashMap::new();
    for p in all {
        children.entry(p.ppid).or_default().push(p);
    }
    let mut seen = HashSet::from([root]);
    let mut queue = vec![root];
    let mut out: Vec<Process> = all.iter().filter(|p| p.pid == root).cloned().collect();
    while let Some(pid) = queue.pop() {
        for child in children.get(&pid).into_iter().flatten() {
            if seen.insert(child.pid) {
                queue.push(child.pid);
                out.push((*child).clone());
            }
        }
    }
    out
}

/// Picks the game among processes of a launcher: a Windows program that really has its `.exe` in memory.
pub fn pick_game(processes: &[Process]) -> Pick {
    pick_with(processes, |p| maps::read(p.pid).is_ok_and(|m| p.has_exe_mapped(&m)))
}

fn pick_with(processes: &[Process], mapped: impl Fn(&Process) -> bool) -> Pick {
    for role in [Role::WindowsProgram, Role::Launcher] {
        let hits: Vec<i32> = processes.iter().filter(|p| p.role == role && mapped(p)).map(|p| p.pid).collect();
        match hits[..] {
            [] => {}
            [pid] => return Pick::Game(pid),
            _ => return Pick::Ambiguous(hits),
        }
    }
    Pick::None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wine(pid: i32, ppid: i32, path: &str) -> Process {
        let cmdline = vec![path.to_owned()];
        let (name, role) = classify("wine-preloader", "x", &cmdline);
        Process { pid, ppid, uid: 0, name, cmdline, role }
    }

    #[test]
    fn picks_game_over_launcher_and_wine_services() {
        let all = [
            wine(1, 0, r"C:\windows\system32\steam.exe"),
            wine(2, 1, r"C:\windows\system32\services.exe"),
            wine(3, 1, r"Z:\games\EpicGamesLauncher.exe"),
            wine(4, 1, r"Z:\games\My Game\Game-Win64-Shipping.exe"),
        ];
        assert_eq!(pick_with(&all, |_| true), Pick::Game(4));
        assert_eq!(pick_with(&all[..3], |_| true), Pick::Game(3));
        assert_eq!(pick_with(&all[..2], |_| true), Pick::None);
        assert_eq!(pick_with(&all, |p| p.pid != 4), Pick::Game(3));
    }

    #[test]
    fn two_programs_are_left_to_the_user() {
        let all = [wine(1, 0, r"C:\a.exe"), wine(2, 0, r"C:\b.exe")];
        assert_eq!(pick_with(&all, |_| true), Pick::Ambiguous(vec![1, 2]));
    }

    #[test]
    fn tree_ignores_unrelated_processes() {
        let all = [wine(1, 0, "a.exe"), wine(2, 1, "b.exe"), wine(3, 2, "c.exe"), wine(9, 0, "d.exe")];
        let mut pids: Vec<i32> = tree(&all, 1).iter().map(|p| p.pid).collect();
        pids.sort();
        assert_eq!(pids, [1, 2, 3]);
    }
}
