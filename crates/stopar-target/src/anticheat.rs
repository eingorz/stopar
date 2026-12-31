//! Pozná známý anti-cheat, aby UI mohlo před připojením varovat. Přístup neblokuje a anti-cheat
//! nijak neobchází.

use crate::Mapping;

const KNOWN: &[(&str, &str)] = &[
    ("easyanticheat", "Easy Anti-Cheat"),
    ("beclient", "BattlEye"),
    ("beservice", "BattlEye"),
    ("eaanticheat", "EA AntiCheat"),
    ("npggnt", "nProtect GameGuard"),
    ("gameguard", "nProtect GameGuard"),
    ("xigncode", "XIGNCODE3"),
    ("x3.xem", "XIGNCODE3"),
    ("pbcl.dll", "PunkBuster"),
    ("equ8", "EQU8"),
];

/// Hledá jen v názvech načtených souborů, ne v celé cestě.
pub fn detect(maps: &[Mapping]) -> Option<&'static str> {
    maps.iter().filter_map(|m| m.file_name()).find_map(|name| {
        let name = name.to_ascii_lowercase();
        KNOWN.iter().find(|(needle, _)| name.starts_with(needle)).map(|(_, product)| *product)
    })
}

#[cfg(test)]
mod tests {
    use crate::maps::parse;

    #[test]
    fn finds_anticheat_by_file_name_only() {
        let hit = parse("1000-2000 r-xp 0 00:00 1  /g/EasyAntiCheat_x64.so\n");
        assert_eq!(super::detect(&hit), Some("Easy Anti-Cheat"));
        let miss = parse("1000-2000 r-xp 0 00:00 1  /home/easyanticheat/game.exe\n");
        assert_eq!(super::detect(&miss), None);
    }
}
