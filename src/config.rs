//! Persistent configuration (%APPDATA%\LiteWall\config.json on Windows,
//! $XDG_CONFIG_HOME/litewall/config.json on Linux; override with LITEWALL_CONFIG).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
// `io` supplies the save/load error types; `Write` provides `write_all` for the temp file.
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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
        load_from(&config_path())
    }

    pub fn save(&self) -> std::io::Result<()> {
        // Save through the guarded helper, so an unreadable old file is never lost.
        save_to(self, &config_path())
    }
}

/// Reads the config at `p`; falls back to defaults, preserving a file that does not parse.
fn load_from(p: &Path) -> Config {
    // A missing or preserved-but-unparsable file is `Ok(None)`; `Err` means it could not be preserved.
    match read_config(p) {
        // Parsed, or no file yet (first run): nothing needs to be preserved.
        Ok(found) => found.unwrap_or_default(),
        // The message names what failed; `save_to` repeats the check before overwriting.
        Err(e) => {
            crate::log::warn(&format!("{e}; using defaults"));
            Config::default()
        }
    }
}

/// Parses `p` (`None` if missing). Unparsable bytes are copied to `<p>.bad` first, so
/// both loading and saving preserve them. Every failure is returned as an error.
fn read_config(p: &Path) -> io::Result<Option<Config>> {
    // Read bytes, not text: a file that is not UTF-8 must be preserved too.
    let bytes = match std::fs::read(p) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        // It exists but cannot be read, so it cannot be copied either.
        Err(e) => {
            let msg = format!("config {} unreadable ({e})", p.display());
            return Err(io::Error::new(e.kind(), msg));
        }
    };
    let error = match serde_json::from_slice(&bytes) {
        Ok(c) => return Ok(Some(c)),
        Err(e) => e,
    };
    // Append to the whole name: config.json becomes config.json.bad.
    let mut bad = p.as_os_str().to_owned();
    bad.push(".bad");
    let bad = PathBuf::from(bad);
    // An identical copy from an earlier attempt needs no rewrite.
    if !std::fs::read(&bad).is_ok_and(|old| old == bytes) {
        write_atomic(&bad, &bytes).map_err(|e| {
            let msg = format!(
                "config {} does not parse ({error}) and copying it to {} failed ({e})",
                p.display(),
                bad.display()
            );
            io::Error::new(e.kind(), msg)
        })?;
    }
    crate::log::warn(&format!(
        "config {} does not parse ({error}); copied to {}",
        p.display(),
        bad.display()
    ));
    Ok(None)
}

/// Writes `config` to `p` without ever leaving a partial or unpreserved file behind.
fn save_to(config: &Config, p: &Path) -> io::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    // Stops here, leaving the old file alone, if it is unreadable and has no copy.
    read_config(p)?;
    write_atomic(p, serde_json::to_string_pretty(config)?.as_bytes())
}

/// Replaces `p` through a synced temp file and a rename, writing through symlinks.
pub(crate) fn write_atomic(p: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut target = p.to_path_buf();
    // Follow links by hand so a link to a not yet existing file also survives.
    // The hop limit ends link loops.
    let mut hops = 0;
    while std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
        hops += 1;
        if hops > 40 {
            return Err(io::Error::other("too many levels of symbolic links"));
        }
        let link = std::fs::read_link(&target)?;
        // A relative link starts at its own folder; an absolute one replaces the path.
        target = target.parent().unwrap_or(Path::new("")).join(link);
    }
    // Same folder keeps the rename atomic; process id and counter keep writers apart.
    let mut tmp = target.clone().into_os_string();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    tmp.push(format!(".{}-{seq}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    // `create_new` never reuses another writer's file, which must not be removed below.
    let mut file = std::fs::File::create_new(&tmp)?;
    // The data must be on disk before the rename makes it the live file.
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    // Windows cannot rename or delete reliably while the handle is open.
    drop(file);
    let result = written.and_then(|()| std::fs::rename(&tmp, &target));
    if result.is_err() {
        // Best effort: the original error matters more than a failed cleanup.
        let _ = std::fs::remove_file(&tmp);
    }
    result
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

    /// Empty per-test folder, so the real user config is never touched.
    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("litewall-{name}-{}", std::process::id()));
        // A leftover from an earlier run with the same process id would skew listings.
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Sorted file names, to show which files a call left behind.
    fn names(d: &Path) -> Vec<String> {
        let mut n: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        n.sort();
        n
    }

    /// A saved config loads back unchanged and no temp file remains.
    #[test]
    // Saves twice to one path, then compares the loaded value and the folder listing.
    fn config_safe_round_trip() {
        let d = temp_dir("roundtrip");
        let p = d.join("config.json");
        let c = Config {
            fps_cap: 45,
            ..Config::default()
        };
        // The second save exercises replacing an existing file.
        save_to(&Config::default(), &p).unwrap();
        save_to(&c, &p).unwrap();
        assert_eq!(load_from(&p), c);
        assert_eq!(names(&d), ["config.json"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A rename that fails keeps what was there and removes the temp file.
    #[test]
    // Calls `write_atomic` directly to force the failure at the rename step.
    fn config_safe_failed_write_cleans_up() {
        let d = temp_dir("failed");
        // A non-empty folder as destination lets the write succeed and the rename fail.
        let p = d.join("config.json");
        std::fs::create_dir(&p).unwrap();
        std::fs::write(p.join("keep"), "old").unwrap();
        assert!(write_atomic(&p, b"new").is_err());
        assert_eq!(std::fs::read(p.join("keep")).unwrap(), b"old");
        assert_eq!(names(&d), ["config.json"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Unparsable bytes, including non-UTF-8, reach .bad before a save replaces them.
    #[test]
    // Covers both entry points: first a load, then a save of a broken file.
    fn config_safe_invalid_is_preserved() {
        let d = temp_dir("invalid");
        let p = d.join("config.json");
        let broken = b"{ \"fps_cap\": 45, \xff";
        std::fs::write(&p, broken).unwrap();
        assert_eq!(load_from(&p), Config::default());
        assert_eq!(std::fs::read(d.join("config.json.bad")).unwrap(), broken);
        // Saving without a preceding load must preserve the file as well.
        std::fs::write(&p, "typo").unwrap();
        save_to(&Config::default(), &p).unwrap();
        assert_eq!(std::fs::read(d.join("config.json.bad")).unwrap(), b"typo");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// If the copy cannot be made, the save fails and the old bytes stay.
    #[test]
    // Blocks the `.bad` copy, then checks that the save returns an error.
    fn config_safe_failed_backup_blocks_save() {
        let d = temp_dir("nobackup");
        let p = d.join("config.json");
        std::fs::write(&p, "typo").unwrap();
        // A folder occupying the backup name makes the copy fail.
        std::fs::create_dir(d.join("config.json.bad")).unwrap();
        assert!(save_to(&Config::default(), &p).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"typo");
        assert_eq!(names(&d), ["config.json", "config.json.bad"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// First run: defaults, and nothing is created.
    #[test]
    // Loads from an empty folder and checks that it stays empty.
    fn config_safe_missing_has_no_backup() {
        let d = temp_dir("missing");
        assert_eq!(load_from(&d.join("config.json")), Config::default());
        assert!(names(&d).is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    /// The link stays a link and its target receives the data, even before it exists.
    #[cfg(unix)]
    #[test]
    // Saves through a relative link whose target does not exist yet.
    fn config_safe_symlink_survives() {
        let d = temp_dir("symlink");
        let link = d.join("config.json");
        std::os::unix::fs::symlink("real.json", &link).unwrap();
        // Two values: the first save creates the target, the second replaces it.
        for fps_cap in [30, 60] {
            let c = Config {
                fps_cap,
                ..Config::default()
            };
            save_to(&c, &link).unwrap();
            assert_eq!(load_from(&d.join("real.json")), c);
        }
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(names(&d), ["config.json", "real.json"]);
        std::fs::remove_dir_all(d).unwrap();
    }
}
