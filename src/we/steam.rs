//! Locate Steam libraries, the Wallpaper Engine workshop folder (app 431960) and the
//! Wallpaper Engine install (`assets/`).
//!
//! The wallpaper folder is either chosen by the user (`wallpaper_dir` in config.json) or
//! auto-detected. Auto-detection reads Steam's own library list (registry / default install
//! paths + `libraryfolders.vdf`) and also scans every local drive (Windows) or mounted disk
//! (Linux) a few folders deep for Steam libraries, so libraries Steam doesn't list on this OS
//! (another Steam install, a dual-boot drive, a moved library) are found too. The scan result
//! is cached on disk next to config.json and refreshed daily, when a cached library vanishes,
//! or on request (`rescan`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub const WE_APP_ID: &str = "431960";

/// Extract library paths from `libraryfolders.vdf` (KeyValues text format).
pub fn parse_libraryfolders(vdf: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in vdf.lines() {
        let t = line.trim();
        // "path"		"D:\\Steam Library"
        let Some(rest) = t.strip_prefix("\"path\"") else {
            continue;
        };
        let rest = rest.trim();
        if let Some(v) = rest.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
            out.push(PathBuf::from(v.replace("\\\\", "\\")));
        }
    }
    out
}

#[cfg(not(windows))]
fn steam_root_from_registry() -> Option<PathBuf> {
    None
}

/// Where Steam lives on Linux: native package, Flatpak and Snap installs.
#[cfg(not(windows))]
fn default_steam_roots() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    vec![
        data.join("Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        home.join("snap/steam/common/.local/share/Steam"),
    ]
}

#[cfg(windows)]
fn default_steam_roots() -> Vec<PathBuf> {
    vec![PathBuf::from(r"C:\Program Files (x86)\Steam")]
}

#[cfg(windows)]
fn steam_root_from_registry() -> Option<PathBuf> {
    use windows::core::w;
    use windows::Win32::System::Registry::*;
    let mut buf = [0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
    };
    if r.is_err() {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(
        String::from_utf16_lossy(&buf[..n]).replace('/', "\\"),
    ))
}

fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = s.trim_end_matches(['\\', '/']);
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s.to_string()
    }
}

/// Existing directories, symlinks resolved on Linux, without duplicates (first wins).
fn dedup_dirs(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    paths
        .into_iter()
        // Linux: ~/.steam/steam is usually a symlink to ~/.local/share/Steam.
        .map(|p| {
            if cfg!(windows) {
                p
            } else {
                std::fs::canonicalize(&p).unwrap_or(p)
            }
        })
        .filter(|p| p.is_dir())
        .filter(|p| seen.insert(path_key(p)))
        .collect()
}

/// Libraries Steam itself knows about: its install folder(s) and their `libraryfolders.vdf`.
pub fn listed_libraries() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut candidates = default_steam_roots();
    if let Some(r) = steam_root_from_registry() {
        candidates.insert(0, r);
    }
    for root in candidates {
        for vdf in [
            root.join("steamapps").join("libraryfolders.vdf"),
            root.join("config").join("libraryfolders.vdf"),
        ] {
            if let Ok(s) = std::fs::read_to_string(&vdf) {
                roots.extend(parse_libraryfolders(&s));
            }
        }
        roots.push(root);
    }
    dedup_dirs(roots)
}

/// All Steam library roots: the listed ones plus every library found by the drive scan
/// (cached; see [`scanned_libraries`]). Deduplicated, existing only.
pub fn steam_libraries() -> Vec<PathBuf> {
    let mut v = listed_libraries();
    v.extend(scanned_libraries(false));
    dedup_dirs(v)
}

// ---------------------------------------------------------------------------------------------
// Drive scan

/// How deep below a drive / mount root a library may sit (`X:\Games\Steam\SteamLibrary` = 3).
const SCAN_DEPTH: usize = 3;
/// Upper bounds so a huge or slow disk can't stall discovery.
const SCAN_MAX_DIRS: usize = 6000;
const SCAN_BUDGET: Duration = Duration::from_secs(6);
/// A cached scan is trusted this long (the UI's Auto-detect button always rescans).
const SCAN_MAX_AGE: Duration = Duration::from_secs(24 * 3600);

/// Folder names never worth descending into (compared case-insensitively).
const SKIP_DIRS: &[&str] = &[
    "windows",
    "programdata",
    "appdata",
    "system volume information",
    "recovery",
    "perflogs",
    "msocache",
    "intel",
    "amd",
    "nvidia",
    "drivers",
    "windowsapps",
    "node_modules",
    "steamapps",
    "proc",
    "sys",
    "dev",
    "run",
    "tmp",
    "usr",
    "var",
    "etc",
    "boot",
    "efi",
    "lib",
    "lib32",
    "lib64",
    "libx32",
    "bin",
    "sbin",
    "snap",
    "lost+found",
    "nix",
];

/// A Steam library root: has `steamapps/`, plus one of Steam's markers so a stray
/// folder called steamapps doesn't count.
pub fn is_steam_library(dir: &Path) -> bool {
    let apps = dir.join("steamapps");
    apps.is_dir()
        && (dir.join("libraryfolder.vdf").is_file()
            || apps.join("libraryfolder.vdf").is_file()
            || apps.join("libraryfolders.vdf").is_file()
            || apps.join("common").is_dir()
            || apps.join("workshop").is_dir()
            || std::fs::read_dir(&apps).is_ok_and(|mut it| {
                it.any(|e| {
                    e.is_ok_and(|e| {
                        let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                        n.starts_with("appmanifest_") && n.ends_with(".acf")
                    })
                })
            }))
}

/// Folders to scan from: every fixed/removable drive on Windows; on Linux the home folder
/// and every mounted local disk (including `/`).
#[cfg(windows)]
fn scan_roots() -> Vec<PathBuf> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let kind = unsafe { GetDriveTypeW(&HSTRING::from(root.as_str())) };
        if kind == DRIVE_FIXED || kind == DRIVE_REMOVABLE {
            out.push(PathBuf::from(root));
        }
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        out.push(PathBuf::from(home));
    }
    out
}

#[cfg(not(windows))]
fn scan_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        out.push(PathBuf::from(home));
    }
    if let Ok(m) = std::fs::read_to_string("/proc/self/mounts") {
        out.extend(mount_roots(&m));
    }
    out
}

/// Mount points of local disk file systems from `/proc/self/mounts` text.
#[cfg(not(windows))]
pub fn mount_roots(mounts: &str) -> Vec<PathBuf> {
    const FS: &[&str] = &[
        "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "bcachefs", "zfs", "jfs", "reiserfs",
        "nilfs2", "ntfs", "ntfs3", "fuseblk", "exfat", "vfat", "msdos", "hfsplus",
    ];
    const SYSTEM: &[&str] = &[
        "/boot",
        "/efi",
        "/proc",
        "/sys",
        "/dev",
        "/tmp",
        "/var",
        "/usr",
        "/snap",
        "/nix",
        "/etc",
        "/opt/containerd",
        "/root",
    ];
    let mut out = Vec::new();
    for line in mounts.lines() {
        let mut f = line.split_whitespace();
        let (Some(_dev), Some(mnt), Some(fs)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        if !FS.contains(&fs) {
            continue;
        }
        let mnt = unescape_mount(mnt);
        let system = SYSTEM
            .iter()
            .any(|s| mnt == *s || mnt.starts_with(&format!("{s}/")))
            || (mnt.starts_with("/run/") && !mnt.starts_with("/run/media/"));
        if !system {
            out.push(PathBuf::from(mnt));
        }
    }
    out
}

/// `/proc/mounts` escapes space, tab, newline and backslash as `\ooo` octal.
#[cfg(not(windows))]
fn unescape_mount(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = (b[i + 1] - b'0') as u32 * 64
                + (b[i + 2] - b'0') as u32 * 8
                + (b[i + 3] - b'0') as u32;
            out.push(v as u8);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Breadth-first search of `roots` (shallow folders first) for Steam libraries, at most
/// [`SCAN_DEPTH`] levels down. Hidden and system folders are skipped, as are other scan
/// roots met along the way (each is scanned on its own) and the inside of a library.
pub fn scan_for_libraries(roots: &[PathBuf], depth: usize, budget: Duration) -> Vec<PathBuf> {
    let start = Instant::now();
    let roots = dedup_dirs(roots.iter().cloned());
    let root_keys: std::collections::HashSet<String> = roots.iter().map(|r| path_key(r)).collect();
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> =
        roots.iter().map(|r| (r.clone(), 0)).collect();
    let mut listed = 0usize;
    while let Some((dir, level)) = queue.pop_front() {
        if listed >= SCAN_MAX_DIRS || start.elapsed() > budget {
            crate::warn!(
                "steam library scan stopped early ({listed} folders, {:?})",
                start.elapsed()
            );
            break;
        }
        if !seen.insert(path_key(&dir)) {
            continue;
        }
        if is_steam_library(&dir) {
            found.push(dir);
            continue;
        }
        if level >= depth {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        listed += 1;
        for e in rd.flatten() {
            // DirEntry::file_type doesn't follow symlinks: no loops, no escaping the disk.
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with('.') || name.starts_with('$') || SKIP_DIRS.contains(&name.as_str())
            {
                continue;
            }
            let p = e.path();
            if root_keys.contains(&path_key(&p)) {
                continue;
            }
            queue.push_back((p, level + 1));
        }
    }
    found
}

fn scan_cache_path() -> PathBuf {
    crate::config::config_path().with_file_name("steam-libraries.json")
}

/// Libraries found by the drive scan. Uses the on-disk cache unless `force`, the cache is
/// older than a day, or a cached library no longer exists.
pub fn scanned_libraries(force: bool) -> Vec<PathBuf> {
    // Unit tests must not scan this machine's disks or write next to its config.
    if cfg!(test) || std::env::var_os("LITEWALL_NO_SCAN").is_some() {
        return Vec::new();
    }
    let path = scan_cache_path();
    if !force {
        if let Some(libs) = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| {
                let at = v["scanned_at"].as_u64()?;
                let age = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .ok()?
                    .as_secs()
                    .saturating_sub(at);
                if age > SCAN_MAX_AGE.as_secs() {
                    return None;
                }
                let libs: Vec<PathBuf> = serde_json::from_value(v["libraries"].clone()).ok()?;
                libs.iter().all(|l| l.is_dir()).then_some(libs)
            })
        {
            return libs;
        }
    }
    let t = Instant::now();
    let libs = scan_for_libraries(&scan_roots(), SCAN_DEPTH, SCAN_BUDGET);
    crate::info!(
        "steam library scan: {} librar{} in {:?}",
        libs.len(),
        if libs.len() == 1 { "y" } else { "ies" },
        t.elapsed()
    );
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let body = serde_json::json!({"scanned_at": now, "libraries": libs});
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, serde_json::to_vec_pretty(&body).unwrap()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
    libs
}

/// Re-scan the drives now (the cache is replaced).
pub fn rescan() -> Vec<PathBuf> {
    scanned_libraries(true)
}

// ---------------------------------------------------------------------------------------------
// Workshop / install folders

pub fn workshop_dir_of(library: &Path) -> PathBuf {
    library
        .join("steamapps")
        .join("workshop")
        .join("content")
        .join(WE_APP_ID)
}

pub fn workshop_dirs(libs: &[PathBuf]) -> Vec<PathBuf> {
    libs.iter()
        .map(|l| workshop_dir_of(l))
        .filter(|p| p.is_dir())
        .collect()
}

/// Number of wallpaper projects (subfolders with a project.json) directly in `dir`.
pub fn count_projects(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().join("project.json").is_file())
                .count()
        })
        .unwrap_or(0)
}

/// Turn whatever folder the user picked into the folder that holds the wallpapers.
/// Accepts the workshop folder itself (`…/workshop/content/431960`) or any folder of
/// wallpaper projects, a Steam library root, its `steamapps`/`workshop`/`content` folders,
/// or the Wallpaper Engine install folder. Anything else is returned unchanged.
pub fn normalize_wallpaper_dir(picked: &Path) -> PathBuf {
    let p = picked.to_path_buf();
    if count_projects(&p) > 0 {
        return p;
    }
    let mut candidates = vec![
        workshop_dir_of(&p),
        p.join("workshop").join("content").join(WE_APP_ID),
        p.join("content").join(WE_APP_ID),
        p.join(WE_APP_ID),
    ];
    // …/steamapps/common/wallpaper_engine → …/steamapps/workshop/content/431960
    if p.join("assets").is_dir() {
        if let Some(apps) = p.parent().and_then(Path::parent) {
            candidates.push(apps.join("workshop").join("content").join(WE_APP_ID));
        }
    }
    candidates.into_iter().find(|c| c.is_dir()).unwrap_or(p)
}

/// `…/<library>/steamapps/workshop/content/431960` → `<library>`.
fn library_of_workshop(dir: &Path) -> Option<PathBuf> {
    let names: Vec<String> = dir
        .components()
        .rev()
        .take(4)
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    (names == [WE_APP_ID, "content", "workshop", "steamapps"])
        .then(|| dir.ancestors().nth(4).map(Path::to_path_buf))
        .flatten()
}

fn we_install_of(library: &Path) -> Option<PathBuf> {
    let p = library
        .join("steamapps")
        .join("common")
        .join("wallpaper_engine");
    p.join("assets").is_dir().then_some(p)
}

/// Wallpaper Engine installs (folders with `assets/`), most recently updated first.
pub fn we_installs(libs: &[PathBuf]) -> Vec<PathBuf> {
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = libs
        .iter()
        .filter_map(|l| we_install_of(l))
        .map(|p| {
            let t = ["wallpaper32.exe", "wallpaper64.exe", "assets"]
                .iter()
                .filter_map(|f| std::fs::metadata(p.join(f)).and_then(|m| m.modified()).ok())
                .max()
                .unwrap_or(std::time::UNIX_EPOCH);
            (t, p)
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|(_, p)| p).collect()
}

#[derive(Clone, Debug, Default)]
pub struct Discovery {
    pub libraries: Vec<PathBuf>,
    pub workshop_dirs: Vec<PathBuf>,
    pub we_install: Option<PathBuf>,
    /// Wallpaper Engine's own project folders (projects/myprojects, projects/defaultprojects).
    pub we_project_dirs: Vec<PathBuf>,
    pub local_dirs: Vec<PathBuf>,
    /// The user's chosen wallpaper folder (normalized); `None` = auto-detect.
    pub chosen: Option<PathBuf>,
}

impl Discovery {
    pub fn assets_dir(&self) -> Option<PathBuf> {
        self.we_install.as_ref().map(|p| p.join("assets"))
    }
}

pub fn discover(cfg: &crate::config::Config) -> Discovery {
    let libs = steam_libraries();
    let chosen = cfg.wallpaper_dir.as_deref().map(normalize_wallpaper_dir);
    let mut ws = match &chosen {
        Some(c) => dedup_dirs([c.clone()]),
        None => workshop_dirs(&libs),
    };
    for d in &cfg.workshop_dirs {
        if d.is_dir() && !ws.iter().any(|w| path_key(w) == path_key(d)) {
            ws.push(d.clone());
        }
    }
    // Scenes need WE's assets: the configured install, else the one in the same library
    // as the chosen wallpaper folder, else the newest one found.
    let installs = we_installs(&libs);
    let we_install = cfg
        .we_install
        .clone()
        .filter(|p| p.join("assets").is_dir())
        .or_else(|| {
            chosen
                .as_deref()
                .and_then(library_of_workshop)
                .and_then(|l| we_install_of(&l))
        })
        .or_else(|| installs.first().cloned());
    let mut we_project_dirs = Vec::new();
    if let Some(i) = &we_install {
        for sub in ["myprojects", "defaultprojects"] {
            let p = i.join("projects").join(sub);
            if p.is_dir() {
                we_project_dirs.push(p);
            }
        }
    }
    let mut local_dirs: Vec<PathBuf> = cfg
        .presets_dirs
        .iter()
        .filter(|p| p.is_dir())
        .cloned()
        .collect();
    #[cfg(windows)]
    let user_presets =
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("LiteWall").join("presets"));
    #[cfg(not(windows))]
    let user_presets = Some(
        crate::config::xdg_dir("XDG_DATA_HOME", ".local/share")
            .join("litewall")
            .join("presets"),
    );
    if let Some(p) = user_presets {
        if p.is_dir() && !local_dirs.contains(&p) {
            local_dirs.push(p);
        }
    }
    Discovery {
        libraries: libs,
        workshop_dirs: ws,
        we_install,
        we_project_dirs,
        local_dirs,
        chosen,
    }
}

/// Where wallpapers come from, for the UI and CLI: a one-line summary, then one line per
/// folder in use.
pub fn describe_location(cfg: &crate::config::Config) -> String {
    let d = discover(cfg);
    // The same item can sit in two libraries; count it once.
    let ids: std::collections::HashSet<std::ffi::OsString> = d
        .workshop_dirs
        .iter()
        .filter_map(|w| std::fs::read_dir(w).ok())
        .flat_map(|rd| rd.flatten())
        .filter(|e| e.path().join("project.json").is_file())
        .map(|e| e.file_name())
        .collect();
    let n = ids.len();
    let k = d.workshop_dirs.len();
    let summary = match &d.chosen {
        Some(c) if !c.is_dir() => "Chosen folder not found".to_string(),
        Some(_) => format!("Chosen folder  ·  {n} wallpapers"),
        None if k == 0 => "Auto-detect: no Wallpaper Engine workshop folder found".into(),
        None => format!(
            "Auto-detected  ·  {n} wallpapers in {k} Steam librar{}",
            if k == 1 { "y" } else { "ies" }
        ),
    };
    let mut lines = vec![summary];
    match &d.chosen {
        Some(c) if !c.is_dir() => lines.push(c.display().to_string()),
        _ => lines.extend(d.workshop_dirs.iter().map(|w| w.display().to_string())),
    }
    lines.join("\n")
}

/// Set (`Some`) or clear (`None` = auto-detect) the wallpaper folder. A running renderer is
/// told over IPC so it reloads with the new folder (and doesn't later overwrite the setting
/// with its in-memory copy); otherwise config.json is updated directly. Auto-detect rescans
/// the drives first. Returns the description of the new location.
pub fn apply_wallpaper_dir(picked: Option<&Path>) -> Result<String, String> {
    let dir = picked.map(normalize_wallpaper_dir);
    if dir.is_none() {
        rescan();
    }
    let req = serde_json::json!({"cmd": "wallpaper_dir", "path": dir});
    let save = || -> Result<(), String> {
        let mut cfg = crate::config::Config::load();
        cfg.wallpaper_dir = dir.clone();
        cfg.save()
            .map_err(|e| format!("Couldn't save the setting: {e}"))
    };
    match crate::ipc::request(&req) {
        Ok(v) if v["ok"] == true => {}
        // A renderer from before this setting existed: save, then have it re-read config.
        Ok(v)
            if v["msg"]
                .as_str()
                .is_some_and(|m| m.contains("unknown command")) =>
        {
            save()?;
            let _ = crate::ipc::request(&serde_json::json!({"cmd": "reload"}));
        }
        Ok(v) => return Err(v["msg"].as_str().unwrap_or("Command failed").to_owned()),
        // Renderer offline: just record the choice.
        Err(_) => save()?,
    }
    Ok(describe_location(&crate::config::Config::load()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vdf_paths() {
        let vdf = r#""libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"apps"
		{
			"228980"		"0"
		}
	}
	"1"
	{
		"path"		"D:\\Steam Library"
	}
}"#;
        let v = parse_libraryfolders(vdf);
        assert_eq!(
            v,
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"D:\Steam Library")
            ]
        );
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("litewall-steam-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn fake_library(lib: &Path, items: &[&str]) {
        let ws = workshop_dir_of(lib);
        for id in items {
            std::fs::create_dir_all(ws.join(id)).unwrap();
            std::fs::write(ws.join(id).join("project.json"), "{}").unwrap();
        }
        std::fs::write(lib.join("libraryfolder.vdf"), "\"libraryfolder\"{}").unwrap();
        std::fs::create_dir_all(lib.join("steamapps/common/wallpaper_engine/assets")).unwrap();
    }

    #[test]
    fn scan_finds_nested_libraries_and_skips_noise() {
        let root = tmp("scan");
        fake_library(&root.join("SteamLibrary"), &["1"]);
        fake_library(&root.join("Games/Steam Library"), &["2"]);
        fake_library(&root.join("a/b/c/too-deep"), &["3"]);
        fake_library(&root.join(".hidden/SteamLibrary"), &["4"]);
        // A stray steamapps without any Steam marker is not a library.
        std::fs::create_dir_all(root.join("junk/steamapps")).unwrap();
        let mut found = scan_for_libraries(&[root.clone()], 3, Duration::from_secs(10));
        found.sort();
        let canon = |p: PathBuf| std::fs::canonicalize(p).unwrap();
        assert_eq!(
            found,
            vec![
                canon(root.join("Games/Steam Library")),
                canon(root.join("SteamLibrary"))
            ]
        );
        assert_eq!(workshop_dirs(&found).len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn picked_folder_is_normalized_to_workshop_folder() {
        let root = tmp("pick");
        let lib = root.join("SteamLibrary");
        fake_library(&lib, &["111", "222"]);
        let ws = workshop_dir_of(&lib);
        assert_eq!(normalize_wallpaper_dir(&lib), ws);
        assert_eq!(normalize_wallpaper_dir(&lib.join("steamapps")), ws);
        assert_eq!(normalize_wallpaper_dir(&lib.join("steamapps/workshop")), ws);
        assert_eq!(normalize_wallpaper_dir(&ws), ws);
        assert_eq!(
            normalize_wallpaper_dir(&lib.join("steamapps/common/wallpaper_engine")),
            ws
        );
        assert_eq!(count_projects(&ws), 2);
        assert_eq!(library_of_workshop(&ws).as_deref(), Some(lib.as_path()));
        // A plain folder of projects is used as is.
        let mine = root.join("mine");
        std::fs::create_dir_all(mine.join("x")).unwrap();
        std::fs::write(mine.join("x/project.json"), "{}").unwrap();
        assert_eq!(normalize_wallpaper_dir(&mine), mine);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn chosen_folder_replaces_auto_detect() {
        let root = tmp("chosen");
        let lib = root.join("Lib");
        fake_library(&lib, &["9"]);
        let cfg = crate::config::Config {
            wallpaper_dir: Some(lib.clone()),
            ..Default::default()
        };
        let d = discover(&cfg);
        let ws = workshop_dir_of(&lib);
        assert_eq!(d.chosen.as_deref(), Some(ws.as_path()));
        assert_eq!(d.workshop_dirs.len(), 1);
        assert_eq!(
            path_key(&d.workshop_dirs[0]),
            path_key(&std::fs::canonicalize(&ws).unwrap_or(ws.clone()))
        );
        // Without a configured install, the one next to the chosen folder is used.
        assert_eq!(
            d.we_install,
            Some(lib.join("steamapps/common/wallpaper_engine"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(not(windows))]
    #[test]
    fn mounts_parsing() {
        let m = "/dev/nvme0n1p2 / btrfs rw 0 0\n\
                 /dev/nvme0n1p1 /boot vfat rw 0 0\n\
                 proc /proc proc rw 0 0\n\
                 /dev/sda1 /mnt/games ntfs3 rw 0 0\n\
                 /dev/sdb1 /mnt/Steam\\040Disk fuseblk rw 0 0\n\
                 /dev/sdc1 /run/media/me/USB exfat rw 0 0\n\
                 tmpfs /run/user/1000 tmpfs rw 0 0\n\
                 /dev/nvme0n1p2 /var/log btrfs rw 0 0\n";
        assert_eq!(
            mount_roots(m),
            vec![
                PathBuf::from("/"),
                PathBuf::from("/mnt/games"),
                PathBuf::from("/mnt/Steam Disk"),
                PathBuf::from("/run/media/me/USB"),
            ]
        );
    }
}
