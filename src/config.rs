//! Persistent configuration (%APPDATA%\LiteWall\config.json on Windows,
//! $XDG_CONFIG_HOME/litewall/config.json on Linux; override with LITEWALL_CONFIG).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Fit {
    /// Fill the monitor, cropping overflow (default, like Wallpaper Engine).
    #[default]
    Cover,
    /// Letterbox to fit entirely.
    Contain,
    /// Ignore aspect ratio.
    Stretch,
}

impl std::str::FromStr for Fit {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "cover" | "fill" => Ok(Fit::Cover),
            "contain" | "fit" => Ok(Fit::Contain),
            "stretch" => Ok(Fit::Stretch),
            o => Err(format!("unknown fit '{o}' (cover|contain|stretch)")),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Assignment {
    /// File path, folder containing a project.json, or `workshop:<id>`.
    pub path: String,
    #[serde(default)]
    pub fit: Fit,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Playlist {
    pub items: Vec<String>,
    pub seconds: u64,
    pub random: bool,
    pub active: bool,
}
impl Default for Playlist {
    fn default() -> Self {
        Self {
            items: vec![],
            seconds: 300,
            random: false,
            active: false,
        }
    }
}
impl Playlist {
    pub fn valid(&self) -> bool {
        (1..=86400).contains(&self.seconds)
            && self.items.len() >= 2
            && self.items.iter().all(|p| !p.is_empty())
            && self
                .items
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == self.items.len()
    }
    pub fn next_index(&self, current: &str) -> usize {
        use std::hash::{BuildHasher, RandomState};
        let n = self.items.len();
        let Some(i) = self.items.iter().position(|p| p == current) else {
            return 0;
        };
        if n < 2 {
            return 0;
        }
        let skip = if self.random {
            RandomState::new().hash_one(i) as usize % (n - 1)
        } else {
            0
        };
        (i + 1 + skip) % n
    }
}

fn default_threshold() -> f64 {
    0.97
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Config {
    #[serde(default)]
    pub paused: bool,
    /// Keyed by monitor device short name (e.g. "DISPLAY2").
    #[serde(default)]
    pub monitors: BTreeMap<String, Assignment>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub playlists: BTreeMap<String, Playlist>,
    /// Extra local preset folders (each subfolder with a project.json is a preset).
    #[serde(default)]
    pub presets_dirs: Vec<PathBuf>,
    /// Extra workshop content folders (…\workshop\content\431960). Auto-detected ones are added.
    #[serde(default)]
    pub workshop_dirs: Vec<PathBuf>,
    /// The folder holding the wallpapers (normally Wallpaper Engine's
    /// `steamapps\workshop\content\431960`). Unset = auto-detect: every Steam library
    /// (listed by Steam or found by scanning the drives) is searched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wallpaper_dir: Option<PathBuf>,
    /// Wallpaper Engine install dir (the one containing `assets\`). Auto-detected if unset.
    #[serde(default)]
    pub we_install: Option<PathBuf>,
    #[serde(default = "default_threshold")]
    pub occlusion_threshold: f64,
    /// Optional global FPS cap for animated content (0 = native content rate).
    #[serde(default)]
    pub fps_cap: u32,
    /// Per-output presentation caps by device name; absent or zero means native.
    #[serde(default)]
    pub monitor_fps: BTreeMap<String, u32>,
    /// Opt-in: run `web` wallpapers in the WebView2 runtime.
    #[serde(default)]
    pub web_wallpapers: bool,
    /// RAM budget (MB, Task Manager "Memory") for LiteWall plus its web engine processes.
    #[serde(default = "default_web_mb")]
    pub web_memory_mb: u32,
    /// Linux, KDE Plasma (Wayland): show LiteWall through Plasma's own desktop with a small
    /// Plasma wallpaper plugin, so desktop widgets stay on top (`litewall plasma on|off`).
    #[serde(default = "default_true")]
    pub plasma_integration: bool,
    /// Linux only (accepted and ignored on Windows): pause while the machine runs on battery.
    /// Off by default, and absent from older config files.
    #[serde(default)]
    pub pause_on_battery: bool,
}

fn default_web_mb() -> u32 {
    50
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Config {
            paused: false,
            monitors: BTreeMap::new(),
            playlists: BTreeMap::new(),
            presets_dirs: vec![],
            workshop_dirs: vec![],
            wallpaper_dir: None,
            we_install: None,
            occlusion_threshold: default_threshold(),
            fps_cap: 0,
            monitor_fps: BTreeMap::new(),
            web_wallpapers: false,
            web_memory_mb: default_web_mb(),
            plasma_integration: true,
            pause_on_battery: false,
        }
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("LITEWALL_CONFIG") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("LiteWall");
    #[cfg(not(windows))]
    let base = xdg_dir("XDG_CONFIG_HOME", ".config").join("litewall");
    base.join("config.json")
}

/// `$VAR` or `~/<fallback>` (XDG base directories).
#[cfg(not(windows))]
pub fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var).filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(fallback),
    }
}

pub fn log_path() -> PathBuf {
    if let Ok(p) = std::env::var("LITEWALL_LOG") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("LiteWall");
    #[cfg(not(windows))]
    let base = xdg_dir("XDG_STATE_HOME", ".local/state").join("litewall");
    base.join("litewall.log")
}

impl Config {
    pub fn load() -> Config {
        let p = config_path();
        match std::fs::read_to_string(&p) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
                crate::log::warn(&format!(
                    "config {} unreadable ({e}); using defaults",
                    p.display()
                ));
                Config::default()
            }),
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let p = config_path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap())?;
        std::fs::rename(&tmp, &p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playlist_order_and_validation() {
        let mut p = Playlist::default();
        assert!(!p.valid());
        p.items = vec!["a".into(), "b".into(), "c".into()];
        assert!(p.valid());
        assert_eq!(p.next_index("a"), 1);
        assert_eq!(p.next_index("c"), 0);
        p.random = true;
        for _ in 0..32 {
            for (i, path) in p.items.iter().enumerate() {
                let next = p.next_index(path);
                assert!(next < p.items.len() && next != i);
            }
        }
        p.seconds = 0;
        assert!(!p.valid());
        p.seconds = 5;
        p.items.push("a".into());
        assert!(!p.valid());
    }

    #[test]
    fn roundtrip_and_defaults() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c, Config::default());
        let mut c = Config::default();
        c.monitors.insert(
            "DISPLAY1".into(),
            Assignment {
                path: "a.mp4".into(),
                fit: Fit::Contain,
            },
        );
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&s).unwrap(), c);
        assert_eq!("fill".parse::<Fit>().unwrap(), Fit::Cover);
        assert!("x".parse::<Fit>().is_err());
    }
}
