//! What Stopar remembers between runs. A missing or damaged file means the defaults.

use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_RECENT: usize = 12;
/// Nothing Stopar writes gets near this.
const MAX_FILE: u64 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub window: Window,
    pub scan: Scan,
    /// Value types with a column of their own in results.
    pub columns: Vec<String>,
    /// Tables opened or saved last, the newest first.
    pub recent: Vec<Recent>,
    /// Keys of the player for a search by an agent: the value has changed, and nothing has happened. As Windows numbers
    /// them.
    pub agent_keys: [Vec<u8>; 2],
    /// Opens the line in the strip above the game, where the player writes to an agent.
    pub agent_write_key: Vec<u8>,
    /// The strip is there while agents have access.
    pub agent_strip: bool,
    pub agent_strip_corner: Corner,
    /// A sound after each round of such a search.
    pub agent_sound: bool,
    /// Programs with an anti-cheat that the user chose to attach to anyway.
    pub anti_cheat_accepted: Vec<String>,
    pub freeze_interval_ms: u64,
    /// Most space for results and snapshots.
    pub disk_limit_gb: u64,
}

/// Of the game. Most games show health and ammunition at the bottom, and messages on the left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Corner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Window {
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scan {
    /// As shown in the window, for example `4 Bytes` or `All`.
    pub value_type: String,
    pub writable: bool,
    pub executable: bool,
    pub aligned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    pub path: PathBuf,
    /// Seconds since 1970.
    pub opened: u64,
    pub entries: usize,
}

impl Default for Window {
    fn default() -> Self {
        Self { width: 1440.0, height: 900.0, maximized: false }
    }
}

impl Default for Scan {
    fn default() -> Self {
        Self { value_type: "4 Bytes".into(), writable: true, executable: false, aligned: true }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            window: Window::default(),
            scan: Scan::default(),
            columns: ["4 Bytes", "2 Bytes", "Byte"].map(str::to_owned).to_vec(),
            recent: Vec::new(),
            // Home and End. Function keys save and load in many games.
            agent_keys: [vec![0x24], vec![0x23]],
            agent_write_key: vec![0x2e],
            agent_strip: true,
            agent_strip_corner: Corner::default(),
            agent_sound: true,
            anti_cheat_accepted: Vec::new(),
            freeze_interval_ms: 50,
            disk_limit_gb: 16,
        }
    }
}

impl Settings {
    /// `$XDG_CONFIG_HOME/stopar/settings.json`
    pub fn default_path() -> Option<PathBuf> {
        let absolute = |name| env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let config = absolute("XDG_CONFIG_HOME").or_else(|| Some(absolute("HOME")?.join(".config")))?;
        Some(config.join("stopar/settings.json"))
    }

    /// The second value is a message for the user when the file could not be used.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let read = || -> io::Result<Self> {
            if fs::metadata(path)?.len() > MAX_FILE {
                return Err(io::Error::other("the file is too large"));
            }
            Ok(serde_json::from_slice(&fs::read(path)?)?)
        };
        match read() {
            Ok(settings) => (settings.valid(), None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Self::default(), None),
            Err(e) => {
                // The next save would overwrite what the user may have written by hand.
                let _ = fs::rename(path, path.with_extension("json.damaged"));
                (Self::default(), Some(format!("Settings could not be read, using defaults: {e}")))
            }
        }
    }

    fn valid(mut self) -> Self {
        let size = |value: f32, default: f32| if value.is_finite() { value.clamp(400.0, 16384.0) } else { default };
        let default = Window::default();
        self.window.width = size(self.window.width, default.width);
        self.window.height = size(self.window.height, default.height);
        self.freeze_interval_ms = self.freeze_interval_ms.clamp(5, 5000);
        self.disk_limit_gb = self.disk_limit_gb.clamp(1, 4096);
        self.recent.truncate(MAX_RECENT);
        self
    }

    pub fn save(&self, path: &Path) -> Result<(), stopar_table::Error> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_vec_pretty(self).map_err(io::Error::from)?;
        stopar_table::write(path, &text, None).map(drop)
    }

    pub fn add_recent(&mut self, path: &Path, entries: usize) {
        let opened = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs());
        self.recent.retain(|r| r.path != path);
        self.recent.insert(0, Recent { path: path.to_owned(), opened, entries });
        self.recent.truncate(MAX_RECENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stopar_testprogs::run;

    #[test]
    fn settings_survive_and_damage_is_reported() {
        let dir = run::dir().join("settings");
        let file = dir.join("stopar/settings.json");
        assert_eq!(Settings::load(&file), (Settings::default(), None));
        let mut settings = Settings { columns: vec!["Float".into()], ..Settings::default() };
        settings.add_recent(Path::new("/a.CT"), 3);
        settings.add_recent(Path::new("/b.CT"), 1);
        settings.add_recent(Path::new("/a.CT"), 4);
        settings.anti_cheat_accepted.push("game.exe".into());
        settings.save(&file).unwrap();
        assert_eq!(Settings::load(&file), (settings.clone(), None));
        assert_eq!(settings.recent.iter().map(|r| r.entries).collect::<Vec<_>>(), [4, 1]);

        // Values from another version or typed by hand.
        fs::write(&file, r#"{"unknown": 1, "window": {"width": 5}, "disk_limit_gb": 0}"#).unwrap();
        let (loaded, message) = Settings::load(&file);
        assert_eq!((loaded.window.width, loaded.window.height, loaded.disk_limit_gb), (400.0, 900.0, 1));
        assert_eq!(message, None);

        fs::write(&file, "{ damaged").unwrap();
        let (loaded, message) = Settings::load(&file);
        assert_eq!(loaded, Settings::default());
        assert!(message.unwrap().contains("could not be read"));
        assert_eq!(fs::read(file.with_extension("json.damaged")).unwrap(), b"{ damaged");
        run::finish();
    }
}
