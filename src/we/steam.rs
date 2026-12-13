//! Locate Steam libraries, the Wallpaper Engine workshop folder (app 431960) and the
//! Wallpaper Engine install (`assets/`).

use std::path::PathBuf;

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

/// All Steam library roots (deduplicated, existing only).
pub fn steam_libraries() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut candidates = default_steam_roots();
    if let Some(r) = steam_root_from_registry() {
        candidates.insert(0, r);
    }
    for root in candidates {
        let vdf = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(s) = std::fs::read_to_string(&vdf) {
            roots.extend(parse_libraryfolders(&s));
        }
        roots.push(root);
    }
    let mut seen = std::collections::HashSet::new();
    // Linux: ~/.steam/steam is usually a symlink to ~/.local/share/Steam.
    #[cfg(not(windows))]
    let roots: Vec<PathBuf> = roots
        .into_iter()
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        .collect();
    roots
        .into_iter()
        .filter(|p| p.is_dir())
        .filter(|p| {
            seen.insert(
                p.to_string_lossy()
                    .to_ascii_lowercase()
                    .trim_end_matches('\\')
                    .to_string(),
            )
        })
        .collect()
}

pub fn workshop_dirs(libs: &[PathBuf]) -> Vec<PathBuf> {
    libs.iter()
        .map(|l| {
            l.join("steamapps")
                .join("workshop")
                .join("content")
                .join(WE_APP_ID)
        })
        .filter(|p| p.is_dir())
        .collect()
}

/// Wallpaper Engine installs (folders with `assets/`), most recently updated first.
pub fn we_installs(libs: &[PathBuf]) -> Vec<PathBuf> {
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = libs
        .iter()
        .map(|l| l.join("steamapps").join("common").join("wallpaper_engine"))
        .filter(|p| p.join("assets").is_dir())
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
}

impl Discovery {
    pub fn assets_dir(&self) -> Option<PathBuf> {
        self.we_install.as_ref().map(|p| p.join("assets"))
    }
}

pub fn discover(cfg: &crate::config::Config) -> Discovery {
    let libs = steam_libraries();
    let mut ws = workshop_dirs(&libs);
    for d in &cfg.workshop_dirs {
        if d.is_dir() && !ws.contains(d) {
            ws.push(d.clone());
        }
    }
    let installs = we_installs(&libs);
    let we_install = cfg
        .we_install
        .clone()
        .filter(|p| p.join("assets").is_dir())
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
    }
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
}
