//! Library search with Wallpaper Engine's own tags.
//!
//! Every wallpaper gets the facets Wallpaper Engine filters by:
//! * **Type**: Scene, Video, Web, Application, Preset (and Image for loose files),
//! * **Age rating**: Everyone, Questionable, Mature (`Unrated` when the author set none),
//! * **Resolution**: the workshop's resolution tags ("1920 x 1080", "Ultrawide 3440 x 1440",
//!   "Portrait 1080 x 1920", "Dynamic resolution", ...), worked out from the scene's
//!   projection size or the video's own header, since project.json doesn't carry it,
//! * **Genre tags** from project.json ("Anime", "Landscape", "Sci-Fi", ...) plus
//!   "Audio responsive".
//!
//! Reading scene packages and video headers costs a few file reads per wallpaper, so the
//! results are cached next to the config file and only redone when a wallpaper changes.
//!
//! The search box understands plain words (all must match the title, tags, type, rating or
//! resolution), `-word` to exclude, `"quoted phrases"` and `key:value` filters:
//! `type:video`, `tag:anime`, `rating:everyone`, `res:4k`, `res:ultrawide`, `grade:green`,
//! `id:123456`.

use crate::compat::{Grade, Item};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Search facets of one wallpaper.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    /// "Scene", "Video", "Web", "Application", "Preset", "Image" or "Other".
    pub kind: String,
    /// "Everyone", "Questionable", "Mature" or "Unrated".
    pub rating: String,
    /// Genre tags as Wallpaper Engine shows them, plus "Audio responsive".
    pub tags: Vec<String>,
    /// Native size in pixels, when known.
    pub size: Option<(u32, u32)>,
    /// Renders at any size (web, applications, scenes with automatic projection).
    pub dynamic: bool,
    pub workshop_id: Option<String>,
    /// When the wallpaper arrived (folder or file time), seconds since 1970.
    pub added: u64,
}

pub const KINDS: [&str; 7] = [
    "Scene",
    "Video",
    "Web",
    "Application",
    "Preset",
    "Image",
    "Other",
];
pub const RATINGS: [&str; 4] = ["Everyone", "Questionable", "Mature", "Unrated"];
/// Wallpaper Engine's resolution tags, in its own order.
pub const RESOLUTIONS: [&str; 25] = [
    "Standard Definition",
    "1280 x 720",
    "1366 x 768",
    "1920 x 1080",
    "2560 x 1440",
    "3840 x 2160",
    "Ultrawide Standard Definition",
    "Ultrawide 2560 x 1080",
    "Ultrawide 3440 x 1440",
    "Dual Standard Definition",
    "Dual 3840 x 1080",
    "Dual 5120 x 1440",
    "Dual 7680 x 2160",
    "Triple Standard Definition",
    "Triple 4096 x 768",
    "Triple 5760 x 1080",
    "Triple 7680 x 1440",
    "Triple 11520 x 2160",
    "Portrait Standard Definition",
    "Portrait 720 x 1280",
    "Portrait 1080 x 1920",
    "Portrait 1440 x 2560",
    "Portrait 2160 x 3840",
    "Other resolution",
    "Dynamic resolution",
];
pub const AUDIO_TAG: &str = "Audio responsive";

impl Meta {
    /// Wallpaper Engine's resolution tag for this wallpaper ("" when unknown).
    pub fn resolution(&self) -> &'static str {
        if self.dynamic {
            return "Dynamic resolution";
        }
        match self.size {
            Some((w, h)) => resolution_tag(w, h),
            None => "",
        }
    }

    fn haystack(&self, title: &str) -> String {
        let mut s = format!(
            "{title}\n{}\n{}\n{}\n{}",
            self.kind,
            self.rating,
            self.resolution(),
            self.tags.join("\n")
        );
        if let Some((w, h)) = self.size {
            s.push_str(&format!("\n{w}x{h}\n{w} x {h}"));
        }
        if let Some(id) = &self.workshop_id {
            s.push('\n');
            s.push_str(id);
        }
        s.to_lowercase()
    }
}

/// Classify a size the way Wallpaper Engine's workshop resolution tags do.
pub fn resolution_tag(w: u32, h: u32) -> &'static str {
    if w == 0 || h == 0 {
        return "";
    }
    let r = w as f64 / h as f64;
    let pick = |tiers: &[(u32, &'static str)], v: u32, sd: &'static str| {
        tiers
            .iter()
            // A few percent short still counts (3840 x 2130 is a 4K wallpaper).
            .find(|(min, _)| v as f64 >= *min as f64 * 0.97)
            .map_or(sd, |(_, t)| *t)
    };
    if r < 0.95 {
        return pick(
            &[
                (2160, "Portrait 2160 x 3840"),
                (1440, "Portrait 1440 x 2560"),
                (1080, "Portrait 1080 x 1920"),
                (720, "Portrait 720 x 1280"),
            ],
            w,
            "Portrait Standard Definition",
        );
    }
    if (1.5..=1.85).contains(&r) {
        return pick(
            &[
                (2160, "3840 x 2160"),
                (1440, "2560 x 1440"),
                (1080, "1920 x 1080"),
                (768, "1366 x 768"),
                (720, "1280 x 720"),
            ],
            h,
            "Standard Definition",
        );
    }
    if (2.2..=2.6).contains(&r) {
        return pick(
            &[
                (1440, "Ultrawide 3440 x 1440"),
                (1080, "Ultrawide 2560 x 1080"),
            ],
            h,
            "Ultrawide Standard Definition",
        );
    }
    if (3.3..=3.8).contains(&r) {
        return pick(
            &[
                (2160, "Dual 7680 x 2160"),
                (1440, "Dual 5120 x 1440"),
                (1080, "Dual 3840 x 1080"),
            ],
            h,
            "Dual Standard Definition",
        );
    }
    if (4.9..=5.7).contains(&r) {
        return pick(
            &[
                (2160, "Triple 11520 x 2160"),
                (1440, "Triple 7680 x 1440"),
                (1080, "Triple 5760 x 1080"),
                (768, "Triple 4096 x 768"),
            ],
            h,
            "Triple Standard Definition",
        );
    }
    "Other resolution"
}

// ---------------------------------------------------------------------------------------------
// Reading the facets.

fn secs(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn added(p: &Path) -> u64 {
    std::fs::metadata(p).map_or(0, |m| secs(m.modified()))
}

fn ext(p: &Path) -> String {
    p.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

const IMAGE_EXTS: [&str; 7] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "tga"];

/// Facets of one library item (a preset folder or a loose media file).
pub fn read_meta(item: &Item) -> Meta {
    let path = Path::new(&item.spec);
    if item.kind == "file" || path.is_file() {
        let e = ext(path);
        let image = IMAGE_EXTS.contains(&e.as_str());
        return Meta {
            kind: if image { "Image" } else { "Video" }.into(),
            rating: "Unrated".into(),
            size: if image {
                image::image_dimensions(path).ok()
            } else {
                video_size(path)
            },
            added: added(path),
            ..Meta::default()
        };
    }
    preset_meta(path, 0)
}

fn preset_meta(dir: &Path, depth: u32) -> Meta {
    let mut m = Meta {
        kind: "Other".into(),
        rating: "Unrated".into(),
        added: added(dir),
        ..Meta::default()
    };
    let Ok(bytes) = std::fs::read(dir.join("project.json")) else {
        return m;
    };
    let Ok(v) = crate::we::project::parse_json_lenient(&bytes) else {
        return m;
    };
    let s = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let file = s("file");
    let dependency = s("dependency").or_else(|| {
        v.get("dependency")
            .and_then(|x| x.as_u64())
            .map(|n| n.to_string())
    });
    let kind = s("type")
        .map(|t| t.to_ascii_lowercase())
        .unwrap_or_else(|| {
            if dependency.is_some() || v.get("preset").is_some() {
                "preset".into()
            } else {
                match file.as_deref().map(|f| ext(Path::new(f))).as_deref() {
                    Some("json") => "scene".into(),
                    Some("html" | "htm") => "web".into(),
                    Some("exe") => "application".into(),
                    Some(e) if !e.is_empty() => "video".into(),
                    _ => String::new(),
                }
            }
        });
    m.kind = match kind.as_str() {
        "scene" => "Scene",
        "video" => "Video",
        "web" => "Web",
        "application" => "Application",
        "preset" => "Preset",
        _ => "Other",
    }
    .into();
    if let Some(r) = s("contentrating") {
        m.rating = RATINGS
            .iter()
            .find(|x| x.eq_ignore_ascii_case(&r))
            .map_or("Unrated", |x| *x)
            .into();
    }
    if let Some(tags) = v.get("tags").and_then(|t| t.as_array()) {
        for t in tags.iter().filter_map(|t| t.as_str()) {
            let t = t.trim();
            // Some authors also list the type, rating or resolution as tags.
            let facet = KINDS.iter().any(|k| k.eq_ignore_ascii_case(t))
                || RATINGS.iter().any(|k| k.eq_ignore_ascii_case(t))
                || RESOLUTIONS.iter().any(|k| k.eq_ignore_ascii_case(t))
                || ["Workshop", "Unspecified"].contains(&t);
            if !t.is_empty() && !facet && !m.tags.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                m.tags.push(t.to_string());
            }
        }
    }
    let audio = v
        .get("general")
        .and_then(|g| g.get("supportsaudioprocessing"))
        .and_then(|a| a.as_bool())
        .unwrap_or(false);
    if audio {
        m.tags.push(AUDIO_TAG.into());
    }
    m.workshop_id = s("workshopid")
        .or_else(|| {
            v.get("workshopid")
                .and_then(|x| x.as_u64())
                .map(|n| n.to_string())
        })
        .or_else(|| {
            let id = dir.file_name()?.to_string_lossy().into_owned();
            (id.len() >= 6 && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
        });
    match m.kind.as_str() {
        "Web" | "Application" => m.dynamic = true,
        "Scene" => match scene_size(dir, file.as_deref().unwrap_or("scene.json")) {
            Some(Some(size)) => m.size = Some(size),
            Some(None) => m.dynamic = true,
            None => {}
        },
        // `file` may use Windows separators, so resolve it the same way the loader does.
        "Video" => m.size = file.and_then(|f| video_size(&crate::we::project::join_rel(dir, &f))),
        "Preset" if depth == 0 => {
            // A preset reuses another workshop item: it shares that item's resolution.
            if let Some(base) = dependency.and_then(|d| Some(dir.parent()?.join(d))) {
                let b = preset_meta(&base, 1);
                m.size = b.size;
                m.dynamic = b.dynamic;
            }
        }
        _ => {}
    }
    m
}

/// `Some(None)`: the scene adapts to any size; `None`: unknown.
fn scene_size(dir: &Path, file: &str) -> Option<Option<(u32, u32)>> {
    let name = file.replace('\\', "/");
    // The package is named after the scene file ("gifscene.json" -> "gifscene.pkg").
    let stem = Path::new(&name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bytes = std::fs::read(dir.join(&name)).ok().or_else(|| {
        [format!("{stem}.pkg"), "scene.pkg".into()]
            .iter()
            .find_map(|p| crate::we::pkg::Pkg::open(&dir.join(p)).ok()?.read(&name))
    })?;
    let v = crate::we::project::parse_json_lenient(&bytes).ok()?;
    // No orthographic projection = a 3D scene with a perspective camera: any size works.
    let ortho = match v.get("general")?.get("orthogonalprojection") {
        Some(o) if o.is_object() => o,
        _ => return Some(None),
    };
    if ortho.get("auto").and_then(|a| a.as_bool()) == Some(true) {
        return Some(None);
    }
    let dim = |k: &str| {
        ortho
            .get(k)
            .and_then(|x| x.as_f64().or_else(|| x.as_str()?.parse().ok()))
    };
    let (w, h) = (dim("width")?, dim("height")?);
    (w >= 1.0 && h >= 1.0).then_some(Some((w as u32, h as u32)))
}

/// Video size from the container header (MP4/MOV or Matroska/WebM), without decoding.
pub fn video_size(path: &Path) -> Option<(u32, u32)> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    f.seek(SeekFrom::Start(0)).ok()?;
    if magic == [0x1A, 0x45, 0xDF, 0xA3] {
        let mut head = Vec::new();
        f.take(8 << 20).read_to_end(&mut head).ok()?;
        ebml_size(&head)
    } else {
        mp4_size(&mut f)
    }
}

fn be32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// Walk the top-level boxes (the movie header may be at the end), then moov/trak/tkhd.
fn mp4_size(f: &mut std::fs::File) -> Option<(u32, u32)> {
    let len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        let n = f.read(&mut h).ok()?;
        if n < 8 {
            return None;
        }
        let mut size = be32(&h, 0)? as u64;
        let mut header = 8;
        if size == 1 {
            size = be64(&h, 8)?;
            header = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < header {
            return None;
        }
        if &h[4..8] == b"moov" {
            let body = (size - header).min(64 << 20) as usize;
            let mut moov = vec![0u8; body];
            f.seek(SeekFrom::Start(pos + header)).ok()?;
            f.read_exact(&mut moov).ok()?;
            return moov_size(&moov);
        }
        pos += size;
    }
    None
}

fn boxes(b: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut o = 0usize;
    std::iter::from_fn(move || {
        let mut size = be32(b, o)? as usize;
        let kind = b.get(o + 4..o + 8)?;
        let mut header = 8;
        if size == 1 {
            size = be64(b, o + 8)? as usize;
            header = 16;
        } else if size == 0 {
            size = b.len() - o;
        }
        if size < header || o + size > b.len() {
            return None;
        }
        let body = &b[o + header..o + size];
        o += size;
        Some((kind, body))
    })
}

fn moov_size(moov: &[u8]) -> Option<(u32, u32)> {
    for (kind, trak) in boxes(moov) {
        if kind != b"trak" {
            continue;
        }
        for (kind, tkhd) in boxes(trak) {
            if kind != b"tkhd" {
                continue;
            }
            // version, flags, times, track id, duration, reserved, layer..volume, matrix, w, h
            let matrix = if tkhd.first() == Some(&1) { 52 } else { 40 };
            let a = be32(tkhd, matrix)? as i32;
            let b = be32(tkhd, matrix + 4)? as i32;
            let w = be32(tkhd, matrix + 36)? >> 16;
            let h = be32(tkhd, matrix + 40)? >> 16;
            if w > 0 && h > 0 {
                // A 90° rotation matrix: the picture shows up the other way round.
                return Some(if a == 0 && b != 0 { (h, w) } else { (w, h) });
            }
        }
    }
    None
}

/// Read an EBML variable-length integer; `keep_marker` for element IDs.
fn vint(b: &[u8], o: usize, keep_marker: bool) -> Option<(u64, usize)> {
    let first = *b.get(o)?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    let mut v = if keep_marker {
        first as u64
    } else {
        (first as u64) & ((1u64 << (8 - len)) - 1)
    };
    for i in 1..len {
        v = (v << 8) | *b.get(o + i)? as u64;
    }
    Some((v, len))
}

fn ebml_size(b: &[u8]) -> Option<(u32, u32)> {
    const SEGMENT: u64 = 0x1853_8067;
    const TRACKS: u64 = 0x1654_AE6B;
    const TRACK_ENTRY: u64 = 0xAE;
    const VIDEO: u64 = 0xE0;
    const CLUSTER: u64 = 0x1F43_B675;
    const PIXEL_W: u64 = 0xB0;
    const PIXEL_H: u64 = 0xBA;
    fn walk(b: &[u8], depth: u32) -> Option<(u32, u32)> {
        let (mut o, mut w, mut h) = (0usize, 0u64, 0u64);
        while o < b.len() {
            let (id, il) = vint(b, o, true)?;
            let (size, sl) = vint(b, o + il, false)?;
            let start = o + il + sl;
            // All-ones size = unknown (streamed); it runs to the end of what we have.
            let unknown = size == (1u64 << (7 * sl)) - 1;
            let end = if unknown {
                b.len()
            } else {
                start.saturating_add(size as usize).min(b.len())
            };
            match id {
                CLUSTER => return None,
                SEGMENT | TRACKS | TRACK_ENTRY | VIDEO if depth < 6 => {
                    if let Some(r) = walk(b.get(start..end)?, depth + 1) {
                        return Some(r);
                    }
                }
                PIXEL_W | PIXEL_H => {
                    let v = b
                        .get(start..end)?
                        .iter()
                        .fold(0u64, |a, x| (a << 8) | *x as u64);
                    if id == PIXEL_W {
                        w = v
                    } else {
                        h = v
                    }
                }
                _ => {}
            }
            if w > 0 && h > 0 {
                return Some((w as u32, h as u32));
            }
            if unknown {
                break;
            }
            o = end;
        }
        None
    }
    walk(b, 0)
}

// ---------------------------------------------------------------------------------------------
// Cache.

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    entries: HashMap<String, (String, Meta)>,
}

const CACHE_VERSION: u32 = 2;

pub fn cache_path() -> PathBuf {
    crate::config::config_path().with_file_name("library-meta.json")
}

/// Facets for every item, from the cache where the item hasn't changed. Reads the rest in
/// parallel and updates the cache.
pub fn metas(items: &[Item]) -> Vec<Meta> {
    let path = cache_path();
    let mut cache: CacheFile = if cfg!(test) {
        CacheFile::default()
    } else {
        std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .filter(|c: &CacheFile| c.version == CACHE_VERSION)
            .unwrap_or_default()
    };
    let key = |i: &Item| i.spec.to_lowercase();
    let mut out: Vec<Option<Meta>> = items
        .iter()
        .map(|i| {
            cache
                .entries
                .get(&key(i))
                .filter(|(stamp, _)| *stamp == i.stamp)
                .map(|(_, m)| m.clone())
        })
        .collect();
    let todo: Vec<usize> = (0..items.len()).filter(|i| out[*i].is_none()).collect();
    if todo.is_empty() {
        return out.into_iter().map(Option::unwrap_or_default).collect();
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 8);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(Vec::with_capacity(todo.len()));
    std::thread::scope(|s| {
        for _ in 0..workers.min(todo.len()) {
            s.spawn(|| loop {
                let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(&i) = todo.get(k) else {
                    break;
                };
                let m = read_meta(&items[i]);
                done.lock().unwrap().push((i, m));
            });
        }
    });
    for (i, m) in done.into_inner().unwrap() {
        cache
            .entries
            .insert(key(&items[i]), (items[i].stamp.clone(), m.clone()));
        out[i] = Some(m);
    }
    // Forget wallpapers that are gone.
    let live: std::collections::HashSet<String> = items.iter().map(key).collect();
    cache.entries.retain(|k, _| live.contains(k));
    cache.version = CACHE_VERSION;
    if !cfg!(test) {
        if let Ok(json) = serde_json::to_vec(&cache) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
    out.into_iter().map(Option::unwrap_or_default).collect()
}

// ---------------------------------------------------------------------------------------------
// Filtering.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Name,
    Newest,
    Resolution,
    Compatibility,
}

impl Sort {
    pub const ALL: [Sort; 4] = [
        Sort::Name,
        Sort::Newest,
        Sort::Resolution,
        Sort::Compatibility,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Sort::Name => "Name",
            Sort::Newest => "Newest",
            Sort::Resolution => "Resolution",
            Sort::Compatibility => "Compatibility",
        }
    }
}

/// "Resolution" choice that keeps wallpapers matching the shape of one of the displays.
pub const FITS_DISPLAYS: &str = "Fits my displays";

/// What the library view shows. `None` = any.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    pub text: String,
    pub kind: Option<String>,
    pub rating: Option<String>,
    /// A resolution tag, or [`FITS_DISPLAYS`].
    pub resolution: Option<String>,
    pub tag: Option<String>,
    pub grade: Option<Grade>,
    pub sort: Sort,
}

/// One wallpaper as the filter sees it.
pub struct Candidate<'a> {
    pub title: &'a str,
    pub meta: &'a Meta,
    pub grade: Grade,
}

#[derive(Debug, PartialEq)]
struct Term {
    negate: bool,
    key: Option<String>,
    value: String,
}

fn parse_query(q: &str) -> Vec<Term> {
    let mut terms = Vec::new();
    let mut chars = q.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let Some(&c) = chars.peek() else { break };
        let negate = c == '-';
        if negate {
            chars.next();
        }
        let mut word = String::new();
        let mut quoted = false;
        while let Some(&c) = chars.peek() {
            if c == '"' {
                quoted = !quoted;
                chars.next();
                continue;
            }
            if c.is_whitespace() && !quoted {
                break;
            }
            word.push(c);
            chars.next();
        }
        let word = word.trim().to_lowercase();
        if word.is_empty() {
            continue;
        }
        let (key, value) = match word.split_once(':') {
            Some((k, v)) if !k.is_empty() && !v.is_empty() && !k.contains(' ') => {
                (Some(k.to_string()), v.to_string())
            }
            _ => (None, word),
        };
        terms.push(Term { negate, key, value });
    }
    terms
}

/// Loose name matching for `key:value` ("4k", "uhd", "ultrawide", "portrait", ...).
fn resolution_matches(meta: &Meta, v: &str) -> bool {
    let res = meta.resolution().to_lowercase();
    let h = meta.size.map_or(0, |s| s.0.min(s.1));
    match v {
        "4k" | "uhd" | "2160p" | "2160" => h >= 2160,
        "1440p" | "1440" | "qhd" | "2k" => h >= 1440,
        "1080p" | "1080" | "fhd" | "hd" => h >= 1080,
        "720p" | "720" => h >= 720,
        "dynamic" | "any" => meta.dynamic,
        "sd" => res.contains("standard definition"),
        "other" => res == "other resolution",
        _ => res.contains(&v.replace('x', " x ").replace("  ", " ")) || res.contains(v),
    }
}

fn term_matches(t: &Term, c: &Candidate, hay: &str) -> bool {
    let v = t.value.as_str();
    match t.key.as_deref() {
        None => hay.contains(v),
        Some("type" | "kind") => c.meta.kind.to_lowercase().starts_with(v),
        Some("tag" | "genre") => c.meta.tags.iter().any(|x| x.to_lowercase().contains(v)),
        Some("rating" | "age") => c.meta.rating.to_lowercase().starts_with(v),
        Some("res" | "resolution") => resolution_matches(c.meta, v),
        Some("grade" | "compat") => c.grade.as_str().to_lowercase().starts_with(v),
        Some("id") => c.meta.workshop_id.as_deref().is_some_and(|id| id == v),
        // Unknown key: search the whole text.
        Some(k) => hay.contains(&format!("{k}:{v}")),
    }
}

fn aspect_fits(meta: &Meta, displays: &[(u32, u32)]) -> bool {
    if meta.dynamic {
        return true;
    }
    let Some((w, h)) = meta.size else {
        return false;
    };
    let r = w as f64 / h as f64;
    displays.iter().any(|&(dw, dh)| {
        let d = dw as f64 / dh.max(1) as f64;
        (r / d - 1.0).abs() < 0.04
    })
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.kind.is_none()
            && self.rating.is_none()
            && self.resolution.is_none()
            && self.tag.is_none()
            && self.grade.is_none()
    }

    /// Indices of the candidates to show, in display order.
    pub fn apply(&self, items: &[Candidate], displays: &[(u32, u32)]) -> Vec<usize> {
        let terms = parse_query(&self.text);
        let eq =
            |a: &str, b: &Option<String>| b.as_deref().is_none_or(|b| a.eq_ignore_ascii_case(b));
        let mut out: Vec<usize> = (0..items.len())
            .filter(|&i| {
                let c = &items[i];
                if !eq(&c.meta.kind, &self.kind) || !eq(&c.meta.rating, &self.rating) {
                    return false;
                }
                if self.grade.is_some_and(|g| g != c.grade) {
                    return false;
                }
                if let Some(t) = &self.tag {
                    if !c.meta.tags.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                        return false;
                    }
                }
                let res_ok = match self.resolution.as_deref() {
                    None => true,
                    Some(FITS_DISPLAYS) => aspect_fits(c.meta, displays),
                    Some(r) => c.meta.resolution() == r,
                };
                if !res_ok {
                    return false;
                }
                if terms.is_empty() {
                    return true;
                }
                let hay = c.meta.haystack(c.title);
                terms.iter().all(|t| term_matches(t, c, &hay) != t.negate)
            })
            .collect();
        let pixels = |m: &Meta| {
            if m.dynamic {
                u64::MAX
            } else {
                m.size.map_or(0, |(w, h)| w as u64 * h as u64)
            }
        };
        match self.sort {
            Sort::Name => {}
            Sort::Newest => out.sort_by_key(|&i| std::cmp::Reverse(items[i].meta.added)),
            Sort::Resolution => out.sort_by_key(|&i| std::cmp::Reverse(pixels(items[i].meta))),
            Sort::Compatibility => out.sort_by_key(|&i| items[i].grade as u8),
        }
        out
    }
}

/// The values present in the library for each facet, with counts, in Wallpaper Engine's
/// order (genre tags by popularity).
#[derive(Debug, Default, PartialEq)]
pub struct Facets {
    pub kinds: Vec<(String, usize)>,
    pub ratings: Vec<(String, usize)>,
    pub resolutions: Vec<(String, usize)>,
    pub tags: Vec<(String, usize)>,
}

pub fn facets<'a>(metas: impl IntoIterator<Item = &'a Meta>) -> Facets {
    let mut kinds: HashMap<&str, usize> = HashMap::new();
    let mut ratings: HashMap<&str, usize> = HashMap::new();
    let mut res: HashMap<&str, usize> = HashMap::new();
    let mut tags: HashMap<String, (String, usize)> = HashMap::new();
    for m in metas {
        *kinds.entry(m.kind.as_str()).or_default() += 1;
        *ratings.entry(m.rating.as_str()).or_default() += 1;
        let r = m.resolution();
        if !r.is_empty() {
            *res.entry(r).or_default() += 1;
        }
        for t in &m.tags {
            tags.entry(t.to_lowercase())
                .or_insert_with(|| (t.clone(), 0))
                .1 += 1;
        }
    }
    let ordered = |map: &HashMap<&str, usize>, order: &[&str]| {
        order
            .iter()
            .filter_map(|k| map.get(k).map(|n| (k.to_string(), *n)))
            .collect::<Vec<_>>()
    };
    let mut tags: Vec<(String, usize)> = tags.into_values().collect();
    tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Facets {
        kinds: ordered(&kinds, &KINDS),
        ratings: ordered(&ratings, &RATINGS),
        resolutions: ordered(&res, &RESOLUTIONS),
        tags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(kind: &str, rating: &str, size: Option<(u32, u32)>, tags: &[&str]) -> Meta {
        Meta {
            kind: kind.into(),
            rating: rating.into(),
            size,
            tags: tags.iter().map(|s| s.to_string()).collect(),
            ..Meta::default()
        }
    }

    #[test]
    fn resolution_tags_follow_wallpaper_engine() {
        assert_eq!(resolution_tag(1920, 1080), "1920 x 1080");
        assert_eq!(resolution_tag(3840, 2160), "3840 x 2160");
        assert_eq!(resolution_tag(2560, 1440), "2560 x 1440");
        assert_eq!(resolution_tag(1366, 768), "1366 x 768");
        assert_eq!(resolution_tag(854, 480), "Standard Definition");
        assert_eq!(resolution_tag(3440, 1440), "Ultrawide 3440 x 1440");
        assert_eq!(resolution_tag(2560, 1080), "Ultrawide 2560 x 1080");
        assert_eq!(resolution_tag(5120, 1440), "Dual 5120 x 1440");
        assert_eq!(resolution_tag(5760, 1080), "Triple 5760 x 1080");
        assert_eq!(resolution_tag(1080, 1920), "Portrait 1080 x 1920");
        assert_eq!(resolution_tag(2000, 2000), "Other resolution");
        assert_eq!(resolution_tag(1920, 1200), "1920 x 1080");
    }

    #[test]
    fn query_terms() {
        let t = parse_query(r#"space -anime type:video "pixel art""#);
        assert_eq!(t.len(), 4);
        assert!(t[1].negate && t[1].value == "anime");
        assert_eq!(t[2].key.as_deref(), Some("type"));
        assert_eq!(t[3].value, "pixel art");
    }

    #[test]
    fn filters_and_query() {
        let metas = [
            meta("Video", "Everyone", Some((3840, 2160)), &["Landscape"]),
            meta("Scene", "Mature", Some((1920, 1080)), &["Anime"]),
            meta("Web", "Everyone", None, &["Music", AUDIO_TAG]),
        ];
        let mut metas = metas.to_vec();
        metas[2].dynamic = true;
        let titles = ["Snowy road", "Night city", "Visualizer"];
        let grades = [Grade::Green, Grade::Yellow, Grade::Red];
        let items: Vec<Candidate> = (0..3)
            .map(|i| Candidate {
                title: titles[i],
                meta: &metas[i],
                grade: grades[i],
            })
            .collect();
        let run = |f: Filter| f.apply(&items, &[(1920, 1080)]);
        assert_eq!(run(Filter::default()), vec![0, 1, 2]);
        assert_eq!(
            run(Filter {
                text: "road".into(),
                ..Filter::default()
            }),
            vec![0]
        );
        assert_eq!(
            run(Filter {
                text: "res:4k".into(),
                ..Filter::default()
            }),
            vec![0]
        );
        assert_eq!(
            run(Filter {
                text: "-rating:mature tag:music".into(),
                ..Filter::default()
            }),
            vec![2]
        );
        assert_eq!(
            run(Filter {
                rating: Some("Everyone".into()),
                ..Filter::default()
            }),
            vec![0, 2]
        );
        assert_eq!(
            run(Filter {
                resolution: Some("1920 x 1080".into()),
                ..Filter::default()
            }),
            vec![1]
        );
        assert_eq!(
            run(Filter {
                resolution: Some(FITS_DISPLAYS.into()),
                ..Filter::default()
            }),
            vec![0, 1, 2]
        );
        assert_eq!(
            run(Filter {
                grade: Some(Grade::Green),
                ..Filter::default()
            }),
            vec![0]
        );
        assert_eq!(
            run(Filter {
                text: "anime".into(),
                ..Filter::default()
            }),
            vec![1]
        );
        assert_eq!(
            run(Filter {
                sort: Sort::Compatibility,
                text: "grade:".into(),
                ..Filter::default()
            })
            .len(),
            0
        );
        let f = facets(metas.iter());
        assert_eq!(f.kinds[0], ("Scene".to_string(), 1));
        assert_eq!(f.resolutions.last().unwrap().0, "Dynamic resolution");
    }

    /// The smallest MP4 whose header reports 1280x720.
    fn mp4_720p() -> Vec<u8> {
        // ftyp + moov(trak(tkhd v0 with 1280x720))
        let mut tkhd = vec![0u8; 84];
        tkhd[40..44].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // matrix a = 1.0
        tkhd[76..80].copy_from_slice(&(1280u32 << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(720u32 << 16).to_be_bytes());
        let wrap = |kind: &[u8], body: &[u8]| {
            let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            v.extend_from_slice(kind);
            v.extend_from_slice(body);
            v
        };
        let moov = wrap(b"moov", &wrap(b"trak", &wrap(b"tkhd", &tkhd)));
        let mut file = wrap(b"ftyp", b"isom\0\0\0\0");
        file.extend(wrap(b"mdat", &[0u8; 100]));
        file.extend(moov);
        // Return the assembled bytes: `ftyp`, then `mdat`, then `moov`.
        file
    }

    #[test]
    // The probe reads 1280x720 from the `tkhd` of an MP4 whose `moov` follows `mdat`.
    fn mp4_header_size() {
        let dir = std::env::temp_dir().join(format!("lw-search-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.mp4");
        std::fs::write(&p, mp4_720p()).unwrap();
        assert_eq!(video_size(&p), Some((1280, 720)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A video preset whose `file` uses a backslash still reports its dimensions.
    #[test]
    // `preset_meta` must turn `sub\clip.mp4` into a nested path to find the video and size it.
    fn video_preset_with_backslash_file_has_size() {
        // Its own folder, so that it cannot race the cleanup in `mp4_header_size`.
        let dir = std::env::temp_dir().join(format!("lw-search-rel-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("clip.mp4"), mp4_720p()).unwrap();
        // `\\` is one backslash once the JSON string is decoded.
        std::fs::write(
            dir.join("project.json"),
            br#"{"type":"video","file":"sub\\clip.mp4"}"#,
        )
        .unwrap();
        assert_eq!(preset_meta(&dir, 0).size, Some((1280, 720)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn webm_header_size() {
        // EBML header, Segment(unknown size){ Tracks{ TrackEntry{ Video{ W, H } } } }
        let el = |id: &[u8], body: &[u8]| {
            let mut v = id.to_vec();
            v.push(0x80 | body.len() as u8);
            v.extend_from_slice(body);
            v
        };
        let video = el(
            &[0xE0],
            &[el(&[0xB0], &[0x07, 0x80]), el(&[0xBA], &[0x04, 0x38])].concat(),
        );
        let tracks = el(&[0x16, 0x54, 0xAE, 0x6B], &el(&[0xAE], &video));
        let mut b = el(&[0x1A, 0x45, 0xDF, 0xA3], &[0x42, 0x86, 0x81, 0x01]);
        b.extend_from_slice(&[
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        b.extend(tracks);
        assert_eq!(ebml_size(&b), Some((1920, 1080)));
    }
}
