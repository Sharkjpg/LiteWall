//! `project.json` parsing and the preset index.

use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetType {
    Video,
    Scene,
    Web,
    Application,
    /// A property preset that re-uses another workshop item (`dependency`).
    Preset,
    Unknown(String),
}

impl PresetType {
    pub fn as_str(&self) -> &str {
        match self {
            PresetType::Video => "video",
            PresetType::Scene => "scene",
            PresetType::Web => "web",
            PresetType::Application => "application",
            PresetType::Preset => "preset",
            PresetType::Unknown(s) => s,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Workshop,
    WeProjects,
    Local,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    /// Workshop id (folder name) or folder name for local presets.
    pub id: String,
    pub dir: PathBuf,
    pub title: String,
    pub kind: PresetType,
    /// Entry file relative to `dir` (`file` field).
    pub file: Option<String>,
    pub preview: Option<PathBuf>,
    pub dependency: Option<String>,
    pub tags: Vec<String>,
    pub source: Source,
    pub audio_reactive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Support {
    Yes,
    Partial(String),
    No(String),
}

/// Lenient JSON: strips a UTF-8 BOM and trailing commas (seen in hand-edited presets).
/// Why a web wallpaper is refused while the opt-in engine is off.
pub const WEB_OFF: &str =
    "web wallpapers are off; turn on \"Web wallpapers\" in the browser or run `litewall web on`";

pub fn parse_json_lenient(bytes: &[u8]) -> Result<Value, String> {
    let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match serde_json::from_slice(b) {
        Ok(v) => Ok(v),
        Err(e) => {
            let s = String::from_utf8_lossy(b);
            let cleaned = strip_trailing_commas(&s);
            serde_json::from_str(&cleaned).map_err(|_| e.to_string())
        }
    }
}

fn strip_trailing_commas(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut in_str = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                // drop it
            } else {
                out.push(c);
            }
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// Join a `project.json` relative path onto `dir`.
///
/// Workshop items are authored on Windows and may use `\\` as the separator, which Linux
/// would otherwise read as part of a single file name.
pub(crate) fn join_rel(dir: &Path, rel: &str) -> PathBuf {
    // Normalize first, so that `join` sees every directory level.
    dir.join(rel.replace('\\', "/"))
}

pub fn parse_project(dir: &Path, json: &[u8], source: Source) -> Result<Preset, String> {
    let v =
        parse_json_lenient(json).map_err(|e| format!("{}: project.json: {e}", dir.display()))?;
    let id = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let str_field = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
    };
    let dependency = str_field("dependency").or_else(|| {
        v.get("dependency")
            .and_then(|x| x.as_u64())
            .map(|n| n.to_string())
    });
    let kind = match str_field("type").map(|s| s.to_ascii_lowercase()) {
        Some(t) => match t.as_str() {
            "video" => PresetType::Video,
            "scene" => PresetType::Scene,
            "web" => PresetType::Web,
            "application" => PresetType::Application,
            "preset" => PresetType::Preset,
            _ => PresetType::Unknown(t),
        },
        None if dependency.is_some() || v.get("preset").is_some() => PresetType::Preset,
        None => {
            // Infer from the entry file.
            match str_field("file")
                .as_deref()
                .map(|f| f.rsplit('.').next().unwrap_or("").to_ascii_lowercase())
            {
                Some(e)
                    if ["mp4", "webm", "mkv", "avi", "mov", "m4v", "wmv"].contains(&e.as_str()) =>
                {
                    PresetType::Video
                }
                Some(e) if e == "json" => PresetType::Scene,
                Some(e) if e == "html" || e == "htm" => PresetType::Web,
                Some(e) if e == "exe" => PresetType::Application,
                _ => PresetType::Unknown("none".into()),
            }
        }
    };
    let title = str_field("title").unwrap_or_else(|| id.clone());
    let preview = str_field("preview")
        // The preview may sit in a subfolder written with either separator.
        .map(|p| join_rel(dir, &p))
        .filter(|p| p.is_file());
    let tags = v
        .get("tags")
        .and_then(|t| t.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let props = v
        .get("general")
        .and_then(|g| g.get("supportsaudioprocessing"));
    let audio_reactive = props.and_then(|p| p.as_bool()).unwrap_or(false);
    Ok(Preset {
        id,
        dir: dir.to_path_buf(),
        title,
        kind,
        file: str_field("file"),
        preview,
        dependency,
        tags,
        source,
        audio_reactive,
    })
}

impl Preset {
    pub fn support(&self) -> Support {
        match &self.kind {
            PresetType::Video => Support::Yes,
            PresetType::Scene => Support::Partial(
                "2D scene: images + supported effects; particles/text/3D models skipped".into(),
            ),
            PresetType::Preset => Support::Partial(format!(
                "uses workshop item {}",
                self.dependency.as_deref().unwrap_or("?")
            )),
            PresetType::Web => Support::Partial("runs in the opt-in web engine (WebView2)".into()),
            PresetType::Application => {
                Support::No("application wallpapers are never launched (security)".into())
            }
            PresetType::Unknown(t) => Support::No(format!("unknown type '{t}'")),
        }
    }

    pub fn entry_path(&self) -> Option<PathBuf> {
        // `file` keeps its authored spelling; only the resolved path is normalized.
        self.file.as_ref().map(|f| join_rel(&self.dir, f))
    }
}

/// Scan one root folder: every immediate subfolder containing a project.json is a preset.
pub fn scan_dir(root: &Path, source: Source, out: &mut Vec<Preset>, errors: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    for e in rd.flatten() {
        let dir = e.path();
        let pj = dir.join("project.json");
        match std::fs::read(&pj) {
            Ok(bytes) => match parse_project(&dir, &bytes, source) {
                Ok(p) => out.push(p),
                Err(err) => errors.push(err),
            },
            Err(_) => {
                if dir.is_dir() {
                    errors.push(format!("{}: no project.json", dir.display()));
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Index {
    pub presets: Vec<Preset>,
    pub errors: Vec<String>,
}

impl Index {
    pub fn build(d: &super::steam::Discovery) -> Index {
        let mut presets = Vec::new();
        let mut errors = Vec::new();
        for w in &d.workshop_dirs {
            scan_dir(w, Source::Workshop, &mut presets, &mut errors);
        }
        for w in &d.we_project_dirs {
            scan_dir(w, Source::WeProjects, &mut presets, &mut errors);
        }
        for w in &d.local_dirs {
            scan_dir(w, Source::Local, &mut presets, &mut errors);
        }
        // The same workshop item can be present in two Steam libraries: keep the first.
        let mut seen = std::collections::HashSet::new();
        presets.retain(|p| p.source != Source::Workshop || seen.insert(p.id.clone()));
        Index { presets, errors }
    }

    pub fn find(&self, id: &str) -> Option<&Preset> {
        self.presets.iter().find(|p| p.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    const DIR: &str = r"C:\x\123456";
    #[cfg(not(windows))]
    const DIR: &str = "/x/123456";

    fn p(json: &str) -> Preset {
        parse_project(Path::new(DIR), json.as_bytes(), Source::Workshop).unwrap()
    }

    #[test]
    fn video_preset() {
        let v = p(
            r#"{"file":"clip.mp4","preview":"preview.jpg","title":"Night City","type":"video","tags":["Anime"]}"#,
        );
        assert_eq!(v.kind, PresetType::Video);
        assert_eq!(v.title, "Night City");
        assert_eq!(v.id, "123456");
        assert_eq!(v.file.as_deref(), Some("clip.mp4"));
        assert_eq!(v.tags, vec!["Anime"]);
        assert_eq!(v.support(), Support::Yes);
        assert_eq!(v.entry_path().unwrap(), Path::new(DIR).join("clip.mp4"));
    }

    /// A backslash-separated `file` and `preview` resolve to files in subfolders.
    #[test]
    // Checks that both the entry path and the preview point inside `sub`.
    fn backslash_paths_resolve_to_nested_files() {
        // A real folder is needed: `preview` is only kept when the file exists.
        let dir = std::env::temp_dir().join(format!("litewall-rel-{}", std::process::id()));
        let nested = dir.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("preview.jpg"), b"x").unwrap();
        // `\\` is one backslash once the JSON string is decoded.
        let json = br#"{"type":"video","file":"sub\\clip.mp4","preview":"sub\\preview.jpg"}"#;
        let v = parse_project(&dir, json, Source::Local).unwrap();
        assert_eq!(v.entry_path(), Some(nested.join("clip.mp4")));
        assert_eq!(v.preview, Some(nested.join("preview.jpg")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scene_web_application_types() {
        assert_eq!(
            p(r#"{"type":"Scene","file":"scene.json"}"#).kind,
            PresetType::Scene
        );
        assert_eq!(
            p(r#"{"type":"web","file":"index.html"}"#).kind,
            PresetType::Web
        );
        let a = p(r#"{"type":"application","file":"x.exe"}"#);
        assert_eq!(a.kind, PresetType::Application);
        assert!(matches!(a.support(), Support::No(m) if m.contains("never launched")));
    }

    #[test]
    fn preset_with_dependency_and_no_type() {
        let v = p(r#"{"dependency":"1234","preset":{"x":1},"title":"Recolor"}"#);
        assert_eq!(v.kind, PresetType::Preset);
        assert_eq!(v.dependency.as_deref(), Some("1234"));
    }

    #[test]
    fn infer_type_from_file() {
        assert_eq!(p(r#"{"file":"a.WEBM"}"#).kind, PresetType::Video);
        assert_eq!(p(r#"{"file":"scene.json"}"#).kind, PresetType::Scene);
        assert_eq!(p(r#"{"file":"evil.exe"}"#).kind, PresetType::Application);
        assert_eq!(p(r#"{}"#).kind, PresetType::Unknown("none".into()));
        assert_eq!(p(r#"{}"#).title, "123456");
    }

    #[test]
    fn bom_and_trailing_commas() {
        let v = p("\u{feff}{\"type\":\"video\",\"file\":\"a.mp4\",\"tags\":[\"x\",],}");
        assert_eq!(v.kind, PresetType::Video);
        assert_eq!(v.tags, vec!["x"]);
        // commas inside strings are untouched
        assert_eq!(p(r#"{"title":"a, }","type":"video",}"#).title, "a, }");
    }

    #[test]
    fn invalid_json_is_error() {
        assert!(parse_project(Path::new("x"), b"{not json", Source::Local).is_err());
    }

    #[test]
    fn scan_folder_tree() {
        let root = std::env::temp_dir().join(format!("litewall-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (id, j) in [
            ("1", r#"{"type":"video","file":"a.mp4","title":"A"}"#),
            ("2", r#"{"type":"scene","file":"scene.json"}"#),
            ("3", "{bad"),
        ] {
            std::fs::create_dir_all(root.join(id)).unwrap();
            std::fs::write(root.join(id).join("project.json"), j).unwrap();
        }
        std::fs::create_dir_all(root.join("empty")).unwrap();
        let (mut out, mut errs) = (Vec::new(), Vec::new());
        scan_dir(&root, Source::Local, &mut out, &mut errs);
        out.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].title, "A");
        assert_eq!(errs.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "scans the real Steam workshop folders on this machine"]
    fn real_index() {
        let d = super::super::steam::discover(&Default::default());
        let idx = Index::build(&d);
        eprintln!(
            "{} presets, {} errors, assets={:?}",
            idx.presets.len(),
            idx.errors.len(),
            d.assets_dir()
        );
        assert!(idx.presets.len() > 10);
    }
}
