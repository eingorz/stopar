//! What the process picker shows about a process. Nothing here reads its memory.

use crate::{
    Bits, Mapping, Process, anticheat, maps,
    process::{Role, own_uid},
};
use std::{
    fs::{self, File},
    os::unix::fs::FileExt,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Native,
    Wine,
    Proton,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// The kernel lets us open its memory.
    Direct,
    /// The helper is needed.
    Denied,
    /// It belongs to another user; the helper refuses those too.
    OtherUser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Details {
    pub pid: i32,
    /// Name of the game if its folder tells, otherwise the file without `.exe`.
    pub title: String,
    pub file: String,
    pub role: Role,
    /// A Windows program that is not part of Wine, or a native one installed as a game.
    pub is_game: bool,
    pub runtime: Runtime,
    pub bits: Option<Bits>,
    /// Memory in RAM, in bytes.
    pub memory: u64,
    pub access: Access,
    pub anti_cheat: Option<&'static str>,
    /// Path of the program, which stays the same when the game is started again.
    pub program: String,
}

impl Details {
    /// `None` when the process has ended.
    pub fn of(process: &Process) -> Option<Self> {
        let dir = format!("/proc/{}", process.pid);
        let foreign = process.uid != own_uid();
        // These need the same right as reading maps, so they are empty for other users.
        let exe = fs::read_link(format!("{dir}/exe")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let maps = maps::read(process.pid).unwrap_or_default();
        let native = process.role == Role::Native;
        let runtime = match () {
            _ if native => Runtime::Native,
            _ if is_proton(&exe) => Runtime::Proton,
            _ => Runtime::Wine,
        };
        let program = match process.cmdline.first() {
            Some(first) if !native => first.clone(),
            _ => exe.clone(),
        };
        let pages: u64 = fs::read_to_string(format!("{dir}/statm")).ok()?.split(' ').nth(1)?.parse().ok()?;
        Some(Self {
            pid: process.pid,
            title: title(&program, &process.name),
            file: process.name.clone(),
            role: process.role,
            is_game: process.role == Role::WindowsProgram || native && is_game_path(&program),
            runtime,
            bits: if native { elf_bits(&format!("{dir}/exe")) } else { exe_bits(process, &maps) },
            memory: pages * 4096,
            access: match () {
                _ if foreign => Access::OtherUser,
                _ if may_attach(process.pid) => Access::Direct,
                _ => Access::Denied,
            },
            anti_cheat: anticheat::detect(&maps),
            program,
        })
    }
}

/// The kernel checks the same right for this file as for memory, but there is nothing private in it.
fn may_attach(pid: i32) -> bool {
    fs::read(format!("/proc/{pid}/personality")).is_ok()
}

fn is_proton(loader: &str) -> bool {
    let lower = loader.to_ascii_lowercase();
    lower.contains("proton") || lower.contains("/files/bin")
}

fn parts(path: &str) -> impl DoubleEndedIterator<Item = &str> {
    path.split(['/', '\\']).filter(|p| !p.is_empty())
}

/// Steam names the folder of a game after the game.
fn steam_folder(path: &str) -> Option<&str> {
    let all: Vec<&str> = parts(path).collect();
    let at =
        all.windows(2).position(|w| w[0].eq_ignore_ascii_case("steamapps") && w[1].eq_ignore_ascii_case("common"))?;
    // The last part is the file.
    all.get(at + 2).copied().filter(|_| all.len() > at + 3)
}

fn is_game_path(path: &str) -> bool {
    let tool = |folder: &str| folder.starts_with("Proton") || folder.starts_with("SteamLinuxRuntime");
    match steam_folder(path) {
        Some(folder) => !tool(folder),
        None => parts(path).rev().skip(1).any(|p| p.eq_ignore_ascii_case("games")),
    }
}

fn title(program: &str, name: &str) -> String {
    let stem = match name.len().checked_sub(4) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".exe") => &name[..at],
        _ => name,
    };
    steam_folder(program).unwrap_or(stem).to_owned()
}

fn elf_bits(path: &str) -> Option<Bits> {
    let mut head = [0; 5];
    File::open(path).ok()?.read_exact_at(&mut head, 0).ok()?;
    match &head {
        b"\x7fELF\x01" => Some(Bits::B32),
        b"\x7fELF\x02" => Some(Bits::B64),
        _ => None,
    }
}

/// From the header of the `.exe` on the disk, seen as the process sees it: Proton runs in a container.
fn exe_bits(process: &Process, maps: &[Mapping]) -> Option<Bits> {
    let exe = maps.iter().find(|m| m.file_name().is_some_and(|n| n.eq_ignore_ascii_case(&process.name)))?;
    let file = File::open(format!("/proc/{}/root{}", process.pid, exe.path)).ok()?;
    let mut offset = [0; 4];
    file.read_exact_at(&mut offset, 0x3c).ok()?;
    let mut head = [0; 26];
    file.read_exact_at(&mut head, u32::from_le_bytes(offset).into()).ok()?;
    match (&head[..4], u16::from_le_bytes([head[24], head[25]])) {
        (b"PE\0\0", 0x10b) => Some(Bits::B32),
        (b"PE\0\0", 0x20b) => Some(Bits::B64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_are_named_after_their_folder() {
        let steam = r"Z:\data\SteamLibrary\steamapps\common\Some Game 2\Bin\Game-Win64-Shipping.exe";
        assert_eq!(title(steam, "Game-Win64-Shipping.exe"), "Some Game 2");
        assert_eq!(title(r"C:\a\setup.EXE", "setup.EXE"), "setup");
        assert_eq!(title("/usr/bin/é", "é"), "é");
        assert!(is_game_path("/x/steamapps/common/Half/hl_linux"));
        assert!(is_game_path("/home/somebody/Games/thing/start"));
        assert!(!is_game_path("/x/steamapps/common/SteamLinuxRuntime_4/pressure-vessel/bin/pv"));
        assert!(!is_game_path("/usr/bin/games"));
    }

    #[test]
    fn describes_its_own_process() {
        let own = Process::read(std::process::id() as i32).unwrap();
        let details = Details::of(&own).unwrap();
        assert_eq!((details.runtime, details.access), (Runtime::Native, Access::Direct));
        assert_eq!(details.bits, Some(if cfg!(target_pointer_width = "64") { Bits::B64 } else { Bits::B32 }));
        assert!(details.memory > 1 << 16 && !details.program.is_empty());
    }
}
