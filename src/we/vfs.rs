//! Virtual file system for a preset: loose files in the preset folder, then `scene.pkg`,
//! then Wallpaper Engine's shared `assets/` directory.

use super::pkg::Pkg;
use std::path::{Path, PathBuf};

pub struct Vfs {
    pub dir: Option<PathBuf>,
    pub pkg: Option<Pkg>,
    pub assets: Option<PathBuf>,
}

pub fn normalize(p: &str) -> String {
    let p = p.replace('\\', "/");
    let p = p.trim_start_matches('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

impl Vfs {
    pub fn new(dir: Option<&Path>, pkg: Option<Pkg>, assets: Option<&Path>) -> Vfs {
        Vfs {
            dir: dir.map(Path::to_path_buf),
            pkg,
            assets: assets.map(Path::to_path_buf),
        }
    }

    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        let n = normalize(path);
        if n.is_empty() {
            return None;
        }
        if let Some(d) = &self.dir {
            if let Ok(b) = std::fs::read(d.join(&n)) {
                return Some(b);
            }
        }
        if let Some(p) = &self.pkg {
            if let Some(b) = p.read(&n) {
                return Some(b);
            }
        }
        if let Some(a) = &self.assets {
            if let Ok(b) = std::fs::read(a.join(&n)) {
                return Some(b);
            }
        }
        None
    }

    pub fn exists(&self, path: &str) -> bool {
        let n = normalize(path);
        self.dir.as_ref().is_some_and(|d| d.join(&n).is_file())
            || self.pkg.as_ref().is_some_and(|p| p.contains(&n))
            || self.assets.as_ref().is_some_and(|a| a.join(&n).is_file())
    }

    pub fn read_json(&self, path: &str) -> Result<serde_json::Value, String> {
        let b = self
            .read(path)
            .ok_or_else(|| format!("missing file '{path}'"))?;
        super::project::parse_json_lenient(&b).map_err(|e| format!("{path}: {e}"))
    }

    pub fn read_string(&self, path: &str) -> Option<String> {
        self.read(path).map(|b| {
            String::from_utf8_lossy(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b)).into_owned()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_paths() {
        assert_eq!(normalize("materials\\a.tex"), "materials/a.tex");
        assert_eq!(normalize("/models/./x/../y.json"), "models/y.json");
        assert_eq!(normalize("../../etc"), "etc");
    }

    #[test]
    fn layered_lookup() {
        let root = std::env::temp_dir().join(format!("litewall-vfs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (dir, assets) = (root.join("preset"), root.join("assets"));
        std::fs::create_dir_all(dir.join("materials")).unwrap();
        std::fs::create_dir_all(assets.join("materials")).unwrap();
        std::fs::write(dir.join("materials/a.json"), "loose").unwrap();
        std::fs::write(assets.join("materials/a.json"), "asset").unwrap();
        std::fs::write(assets.join("materials/b.json"), "asset-b").unwrap();
        let pkg_bytes = super::super::pkg::build(
            "PKGV0001",
            &[("materials/a.json", b"pkg"), ("materials/c.json", b"pkg-c")],
        );
        std::fs::write(root.join("scene.pkg"), pkg_bytes).unwrap();
        let pkg = Pkg::open(&root.join("scene.pkg")).unwrap();
        let v = Vfs::new(Some(&dir), Some(pkg), Some(&assets));
        assert_eq!(v.read("materials/a.json").unwrap(), b"loose");
        assert_eq!(v.read("materials/c.json").unwrap(), b"pkg-c");
        assert_eq!(v.read("materials/b.json").unwrap(), b"asset-b");
        assert!(v.read("nope").is_none());
        assert!(v.exists("materials/c.json"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
