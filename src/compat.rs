//! Compatibility grades for every wallpaper LiteWall can see.
//!
//! * Green  - loads and renders with nothing skipped or approximated.
//! * Yellow - runs, but something is drawn differently from Wallpaper Engine (listed).
//! * Red    - cannot run in LiteWall at all.
//!
//! Web/application/missing-dependency items are graded statically. Everything else is
//! graded by actually loading it on an offscreen device (`litewall compat`); results are
//! cached next to config.json and keyed by a stamp of the files involved, so an updated
//! wallpaper is re-checked. The cache also records the LiteWall version that wrote it; any
//! other version discards every grade, so an update re-checks the whole library once.

use crate::config::{Config, Fit};
use crate::content::DrawTarget;
use crate::we::project::{Index, Preset, PresetType, Support};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Grade {
    Green,
    Yellow,
    Red,
    /// Not checked yet.
    Unknown,
}

impl Grade {
    pub fn as_str(self) -> &'static str {
        match self {
            Grade::Green => "green",
            Grade::Yellow => "yellow",
            Grade::Red => "red",
            Grade::Unknown => "unchecked",
        }
    }
    pub fn parse(s: &str) -> Grade {
        match s {
            "green" => Grade::Green,
            "yellow" => Grade::Yellow,
            "red" => Grade::Red,
            _ => Grade::Unknown,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub grade: Grade,
    pub reasons: Vec<String>,
}

impl Verdict {
    fn new(grade: Grade, reasons: Vec<String>) -> Verdict {
        Verdict { grade, reasons }
    }
    pub fn summary(&self) -> String {
        match (self.grade, self.reasons.is_empty()) {
            (Grade::Green, _) => "Works fully.".into(),
            (Grade::Unknown, _) => "Not checked yet.".into(),
            (_, true) => String::new(),
            _ => self.reasons.join("; "),
        }
    }
}

/// One wallpaper as the UI and CLI address it.
#[derive(Clone, Debug)]
pub struct Item {
    /// What `set` takes: a preset folder or a media file path.
    pub spec: String,
    pub title: String,
    pub stamp: String,
    /// "video", "scene", "web", ... or "file" for loose media.
    pub kind: String,
    pub preview: Option<PathBuf>,
    /// Grade decided without loading (red items never need a GPU check).
    pub fixed: Option<Verdict>,
}

pub fn cache_path() -> PathBuf {
    crate::config::config_path().with_file_name("compat.json")
}

fn mtime(p: &Path) -> String {
    std::fs::metadata(p)
        .ok()
        .map(|m| {
            let t = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            format!("{t}.{}", m.len())
        })
        .unwrap_or_else(|| "-".into())
}

fn preset_stamp(p: &Preset, idx: &Index, depth: u32) -> String {
    let mut s = mtime(&p.dir.join("project.json"));
    if let Some(f) = p.entry_path() {
        s += &format!("|{}", mtime(&f));
    }
    s += &format!("|{}", mtime(&p.dir.join("scene.pkg")));
    if p.kind == PresetType::Preset && depth < 3 {
        if let Some(dep) = p.dependency.as_ref().and_then(|d| find(idx, d)) {
            s += &format!("|dep:{}", preset_stamp(dep, idx, depth + 1));
        }
    }
    s
}

fn find<'a>(idx: &'a Index, id: &str) -> Option<&'a Preset> {
    idx.presets.iter().find(|p| p.id == id)
}

/// Grade what can be known without loading.
pub fn static_verdict(p: &Preset, idx: &Index, web_on: bool) -> Option<Verdict> {
    static_depth(p, idx, 0, web_on)
}

#[cfg(not(windows))]
fn web_verdict(_p: &Preset, _web_on: bool) -> Verdict {
    Verdict::new(Grade::Red, vec![crate::web::UNSUPPORTED.into()])
}

#[cfg(windows)]
fn web_verdict(p: &Preset, web_on: bool) -> Verdict {
    if !web_on {
        return Verdict::new(Grade::Red, vec![crate::we::project::WEB_OFF.into()]);
    }
    let Some(entry) = p.file.as_deref().filter(|f| p.dir.join(f).is_file()) else {
        return Verdict::new(Grade::Red, vec!["web page file is missing".into()]);
    };
    if crate::web::runtime_version().is_none() {
        return Verdict::new(
            Grade::Red,
            vec!["the Microsoft Edge WebView2 Runtime is not installed".into()],
        );
    }
    let project = std::fs::read(p.dir.join("project.json"))
        .ok()
        .and_then(|b| crate::we::project::parse_json_lenient(&b).ok())
        .unwrap_or(Value::Null);
    let issues = crate::web::issues_for(&p.dir, entry, &project);
    let grade = if issues.is_empty() {
        Grade::Green
    } else {
        Grade::Yellow
    };
    Verdict::new(grade, issues)
}

fn static_depth(p: &Preset, idx: &Index, depth: u32, web_on: bool) -> Option<Verdict> {
    match &p.kind {
        PresetType::Video | PresetType::Scene => {
            let entry = p.entry_path();
            if p.kind == PresetType::Video && !entry.as_ref().is_some_and(|f| f.is_file()) {
                return Some(Verdict::new(
                    Grade::Red,
                    vec!["video file is missing".into()],
                ));
            }
            None
        }
        PresetType::Preset => {
            let Some(dep) = p.dependency.as_deref() else {
                return Some(Verdict::new(
                    Grade::Red,
                    vec!["property preset without a base wallpaper".into()],
                ));
            };
            let Some(base) = find(idx, dep) else {
                return Some(Verdict::new(
                    Grade::Red,
                    vec![format!("base wallpaper {dep} is not installed (subscribe to it in Wallpaper Engine)")],
                ));
            };
            if depth > 2 {
                return Some(Verdict::new(
                    Grade::Red,
                    vec!["preset chain too deep".into()],
                ));
            }
            static_depth(base, idx, depth + 1, web_on).map(|mut v| {
                if let Some(r) = v.reasons.first_mut() {
                    *r = format!("base wallpaper '{}': {r}", base.title);
                }
                v
            })
        }
        PresetType::Web => Some(web_verdict(p, web_on)),
        _ => match p.support() {
            Support::No(why) => Some(Verdict::new(Grade::Red, vec![why])),
            _ => None,
        },
    }
}

/// Every preset and loose media file, in the form the UI lists them.
pub fn items(cfg: &Config) -> Vec<Item> {
    let d = crate::we::steam::discover(cfg);
    let idx = Index::build(&d);
    let mut out: Vec<Item> = idx
        .presets
        .iter()
        .map(|p| Item {
            spec: p.dir.to_string_lossy().into_owned(),
            title: p.title.clone(),
            stamp: preset_stamp(p, &idx, 0),
            kind: p.kind.as_str().to_string(),
            preview: p.preview.clone().or_else(|| {
                use crate::media::{image::is_image_path, video::is_video_path};
                p.entry_path()
                    .filter(|f| is_image_path(f) || is_video_path(f))
            }),
            fixed: static_verdict(p, &idx, cfg.web_wallpapers),
        })
        .collect();
    let mut files: Vec<PathBuf> = d
        .local_dirs
        .iter()
        .filter_map(|p| std::fs::read_dir(p).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    files.extend(cfg.monitors.values().map(|a| PathBuf::from(&a.path)));
    for path in files {
        if let Some(item) = file_item(&path) {
            if !out.iter().any(|i| i.spec.eq_ignore_ascii_case(&item.spec)) {
                out.push(item);
            }
        }
    }
    out
}

pub fn file_item(path: &Path) -> Option<Item> {
    use crate::media::{image::is_image_path, video::is_video_path};
    if !(is_image_path(path) || is_video_path(path)) || !path.is_file() {
        return None;
    }
    let path = std::path::absolute(path).ok()?;
    Some(Item {
        spec: path.to_string_lossy().into_owned(),
        title: path.file_name()?.to_string_lossy().into_owned(),
        stamp: mtime(&path),
        kind: "file".into(),
        preview: Some(path.clone()),
        fixed: None,
    })
}

/// Collapse loader warnings into a few user-facing reasons.
pub fn summarize(issues: &[String]) -> Vec<String> {
    let rules: [(&[&str], &str); 13] = [
        (
            &["generic particle shader"],
            "particle colours approximated (custom particle shader)",
        ),
        (&["text layer"], "text layers are not shown"),
        (&["sound (audio playback"], "no sound"),
        (
            &["audio-reactive"],
            "audio visualisation stays still (no audio input)",
        ),
        (&["SceneScript"], "SceneScript animation does not run"),
        (&["puppet warp"], "puppet animation is drawn static"),
        (&["': light"], "scene lights are skipped"),
        (&["3D model"], "3D models are skipped"),
        (&["custom shader"], "a custom shader failed to compile"),
        (&["effect ", " skipped"], "effect(s) not supported"),
        (
            &["particles:", "particle system", "particle pipeline"],
            "some particle features are missing",
        ),
        (
            &["texture", "material", "not found", "no texture"],
            "some images/assets are missing",
        ),
        (&["needs simulation"], "effect(s) not supported"),
    ];
    let mut counts: Vec<(&str, usize)> = Vec::new();
    let mut other = 0;
    for w in issues {
        let rule = rules.iter().find(|(keys, _)| {
            if keys.len() == 2 && keys[0] == "effect " {
                w.contains(keys[0]) && w.contains(keys[1])
            } else {
                keys.iter().any(|k| w.contains(k))
            }
        });
        match rule {
            Some((_, label)) => match counts.iter_mut().find(|(l, _)| l == label) {
                Some((_, n)) => *n += 1,
                None => counts.push((label, 1)),
            },
            None => other += 1,
        }
    }
    let mut out: Vec<String> = counts
        .into_iter()
        .map(|(label, n)| {
            if label.starts_with("effect(s)") {
                format!("{n} effect(s) not supported")
            } else {
                label.to_string()
            }
        })
        .collect();
    if other > 0 {
        out.push(format!("{other} other rendering difference(s)"));
    }
    out
}

pub fn verdict_from_load(result: &Result<Vec<String>, String>) -> Verdict {
    match result {
        Ok(issues) if issues.is_empty() => Verdict::new(Grade::Green, vec![]),
        Ok(issues) => Verdict::new(Grade::Yellow, summarize(issues)),
        Err(e) => Verdict::new(Grade::Red, vec![clean_error(e)]),
    }
}

fn clean_error(e: &str) -> String {
    if e.contains(".mdl") || e.contains("3D scene") {
        return "3D scene (needs a 3D model renderer LiteWall doesn't have)".into();
    }
    if let Some(i) = e.find("no drawable layers") {
        let skipped: Vec<String> = e[i..]
            .split_once(": ")
            .map(|(_, rest)| {
                rest.trim_end_matches(')')
                    .split("; ")
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let why = summarize(&skipped);
        return if why.is_empty() {
            "nothing LiteWall can draw".into()
        } else {
            format!("nothing LiteWall can draw ({})", why.join(", "))
        };
    }
    if let Some(i) = e.find("unsupported: ") {
        return e[i + 13..].to_string();
    }
    e.chars().take(160).collect()
}

/// Grades written by another LiteWall version are not trusted.
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
pub struct Cache {
    entries: Map<String, Value>,
}

impl Cache {
    pub fn load() -> Cache {
        // Loads from the per-user cache path; `load_from` takes the path so tests can use a temp folder.
        Cache::load_from(&cache_path())
    }
    /// Reads the cache at `path`. Never fails: a cache that cannot be used is empty,
    /// and the normal re-check rebuilds the grades.
    fn load_from(path: &Path) -> Cache {
        let parsed = std::fs::read(path)
            .map_err(|e| (e.kind(), e.to_string()))
            .and_then(|b| {
                serde_json::from_slice::<Value>(&b)
                    .map_err(|e| (std::io::ErrorKind::InvalidData, e.to_string()))
            });
        // A missing file is the normal first launch; anything else is worth one log line.
        if let Err((kind, e)) = &parsed {
            if *kind != std::io::ErrorKind::NotFound {
                crate::log::warn(&format!(
                    "grade cache {} unusable ({e}); grades will be checked again",
                    path.display()
                ));
            }
        }
        // Grades from another LiteWall version are dropped here.
        let entries = parsed
            .ok()
            .filter(|v| v["app"].as_str() == Some(APP_VERSION))
            .and_then(|v| v.get("entries").and_then(|e| e.as_object()).cloned())
            .unwrap_or_default();
        Cache { entries }
    }
    pub fn get(&self, item: &Item) -> Option<Verdict> {
        let e = self.entries.get(&item.spec.to_lowercase())?;
        if e["stamp"].as_str() != Some(item.stamp.as_str()) {
            return None;
        }
        Some(Verdict {
            grade: Grade::parse(e["grade"].as_str().unwrap_or("")),
            reasons: e["reasons"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|r| r.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
    /// Static grade first, then a cached check, else Unknown.
    pub fn verdict(&self, item: &Item) -> Verdict {
        item.fixed
            .clone()
            .or_else(|| self.get(item))
            .unwrap_or(Verdict::new(Grade::Unknown, vec![]))
    }
    /// `verdict`, except that while a check may still be running the marker left by a probe
    /// in progress counts as Unknown: it only means a crash once the checker has exited.
    pub fn verdict_during(&self, item: &Item, checking: bool) -> Verdict {
        let v = self.verdict(item);
        if checking && v.reasons.iter().any(|r| r == PROBE_MARKER) {
            return Verdict::new(Grade::Unknown, vec![]);
        }
        v
    }
    pub fn put(&mut self, item: &Item, v: &Verdict, issues: &[String]) {
        self.entries.insert(
            item.spec.to_lowercase(),
            json!({"title": item.title, "stamp": item.stamp, "grade": v.grade.as_str(), "reasons": v.reasons, "issues": issues}),
        );
    }
    pub fn save(&self) -> Result<(), String> {
        // Saves to the same per-user path that `load` reads, through the atomic `save_to`.
        self.save_to(&cache_path())
    }
    /// Replaces the cache at `path`. On failure the previous file stays as it was,
    /// and the error is logged as well as returned.
    fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            // Ignored on purpose: if the folder is still missing, the write reports it.
            let _ = std::fs::create_dir_all(dir);
        }
        let body = serde_json::to_vec_pretty(
            &json!({"version": 2, "app": APP_VERSION, "entries": self.entries}),
        )
        .map_err(|e| e.to_string())?;
        // Synced temp file and rename, so a crash cannot leave a truncated cache.
        crate::config::write_atomic(path, &body).map_err(|e| {
            let msg = format!("grade cache {} not saved ({e})", path.display());
            crate::log::warn(&msg);
            msg
        })
    }
}

/// Saved as the (red) reason before a wallpaper is probed and replaced by the real grade.
/// It stays only if the process dies inside the probe.
const PROBE_MARKER: &str = "LiteWall crashed while checking this wallpaper";

/// How many items still need a GPU check.
pub fn pending() -> usize {
    let cache = Cache::load();
    items(&Config::load())
        .iter()
        .filter(|i| i.fixed.is_none() && cache.get(i).is_none())
        .count()
}

/// Load one wallpaper offscreen, advance it briefly and draw one frame.
fn probe(
    ctx: &crate::loader::LoadCtx,
    #[cfg(windows)] rtv: &windows::Win32::Graphics::Direct3D11::ID3D11RenderTargetView,
    #[cfg(not(windows))] rtv: &crate::gfx::RtObj,
    spec: &str,
) -> Result<Vec<String>, String> {
    let gfx = ctx.gfx;
    let mut c = crate::loader::load(ctx, spec)?;
    let start = Instant::now();
    let mut ticks = 0;
    while start.elapsed() < Duration::from_millis(400) && ticks < 200 {
        let Some(dl) = c.next_deadline() else { break };
        let now = Instant::now();
        if dl > now {
            std::thread::sleep((dl - now).min(Duration::from_millis(10)));
        }
        c.update(gfx, Instant::now())?;
        ticks += 1;
        if c.ready() && ticks > 3 && c.video().is_some() {
            break;
        }
    }
    if !c.ready() {
        return Err(
            "video never produced a frame (codec not supported by this GPU/Windows)".into(),
        );
    }
    gfx.begin(rtv, 640, 360, [0.0, 0.0, 0.0, 1.0]);
    let now = Instant::now();
    c.draw(
        gfx,
        &DrawTarget {
            rtv,
            w: 640,
            h: 360,
            fit: Fit::Cover,
            time: c.time(now),
            screen: [0; 4],
        },
    );
    Ok(c.issues())
}

pub struct CheckReport {
    pub checked: usize,
    pub counts: [usize; 4],
}

/// Check every item (or only those without a current cached result). Saves as it goes so
/// the UI can show results while the check is still running.
/// `limit` caps how many wallpapers this process loads (background checks run in short
/// batches so driver-side shader caches never pile up in one long-lived process).
pub fn check(
    missing_only: bool,
    limit: Option<usize>,
    mut progress: impl FnMut(&Item, &Verdict),
) -> Result<CheckReport, String> {
    let cfg = Config::load();
    let items = items(&cfg);
    let mut cache = Cache::load();
    let mut todo: Vec<&Item> = items
        .iter()
        .filter(|i| !missing_only || (i.fixed.is_none() && cache.get(i).is_none()))
        .collect();
    // Static grades cost nothing: record them all, then load at most `limit` others.
    let (fixed, mut todo_load): (Vec<&Item>, Vec<&Item>) =
        todo.drain(..).partition(|i| i.fixed.is_some());
    if let Some(n) = limit {
        todo_load.truncate(n);
    }
    let todo: Vec<&Item> = fixed.into_iter().chain(todo_load).collect();
    let mut report = CheckReport {
        checked: 0,
        counts: [0; 4],
    };
    if todo.is_empty() {
        return Ok(report);
    }
    let gfx = crate::gfx::Gfx::new()?;
    let mgr = crate::media::video::DeviceManager::new(&gfx)?;
    let ctx = crate::loader::LoadCtx {
        gfx: &gfx,
        mgr: &mgr,
        cfg: &cfg,
    };
    let (_tex, rtv, _) = gfx.render_texture(
        640,
        360,
        #[cfg(windows)]
        windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        #[cfg(not(windows))]
        crate::gfx::DXGI_FORMAT_B8G8R8A8_UNORM,
    )?;
    for item in todo {
        let (verdict, issues) = match &item.fixed {
            Some(v) => (v.clone(), vec![]),
            None => {
                // If the process dies inside the probe, this marker stays: graded red,
                // never retried in a loop.
                cache.put(
                    item,
                    &Verdict::new(Grade::Red, vec![PROBE_MARKER.into()]),
                    &[],
                );
                cache.save()?;
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    probe(&ctx, &rtv, &item.spec)
                }))
                .unwrap_or_else(|_| Err("LiteWall crashed loading this wallpaper".into()));
                // Released D3D objects are only freed once the context lets go of them.
                #[cfg(windows)]
                unsafe {
                    gfx.ctx.ClearState();
                    gfx.ctx.Flush();
                }
                #[cfg(not(windows))]
                gfx.finish();
                (verdict_from_load(&r), r.unwrap_or_default())
            }
        };
        cache.put(item, &verdict, &issues);
        report.checked += 1;
        report.counts[verdict.grade as usize] += 1;
        progress(item, &verdict);
    }
    cache.save()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_groups_warnings() {
        let w: Vec<String> = [
            "#3 'Title': text layer",
            "#4 'Clock': text layer",
            "#9 'Rain': effect effects/foo/effect.json skipped: needs simulation/depth features not implemented",
            "#10 'Bg': effect effects/bar/effect.json skipped: compile",
            "#11 'Music': sound (audio playback not supported)",
            "audio-reactive shader effects/x renders as if silent (no audio input)",
            "something odd",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let s = summarize(&w);
        assert_eq!(
            s,
            vec![
                "text layers are not shown",
                "2 effect(s) not supported",
                "no sound",
                "audio visualisation stays still (no audio input)",
                "1 other rendering difference(s)"
            ]
        );
    }

    #[test]
    fn probe_marker_is_a_crash_only_after_the_checker_exits() {
        let item = Item {
            spec: "/w/A.mp4".into(),
            title: "A".into(),
            stamp: "1".into(),
            kind: "file".into(),
            preview: None,
            fixed: None,
        };
        let mut cache = Cache {
            entries: Default::default(),
        };
        let marker = Verdict::new(Grade::Red, vec![PROBE_MARKER.into()]);
        cache.put(&item, &marker, &[]);
        assert_eq!(cache.verdict_during(&item, true).grade, Grade::Unknown);
        assert_eq!(cache.verdict_during(&item, false).grade, Grade::Red);
        // Real results show at once, also while other wallpapers are still being checked.
        for (grade, why) in [
            (Grade::Green, vec![]),
            (Grade::Red, vec!["no codec".into()]),
        ] {
            cache.put(&item, &Verdict::new(grade, why), &[]);
            assert_eq!(cache.verdict_during(&item, true).grade, grade);
        }
    }

    #[test]
    fn load_results_map_to_grades() {
        assert_eq!(verdict_from_load(&Ok(vec![])).grade, Grade::Green);
        assert_eq!(
            verdict_from_load(&Ok(vec!["#1 'a': text layer".into()])).grade,
            Grade::Yellow
        );
        let red = verdict_from_load(&Err("3D scene (.mdl models) is not supported".into()));
        assert_eq!(red.grade, Grade::Red);
        assert!(red.reasons[0].starts_with("3D scene"));
    }

    /// Empty per-test folder, so the real user config is never touched.
    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("litewall-{name}-{}", std::process::id()));
        // A leftover from an earlier run with the same process id would skew listings.
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// One wallpaper and a cache holding its grade.
    fn graded() -> (Item, Verdict, Cache) {
        let item = Item {
            spec: "/w/A.mp4".into(),
            title: "A".into(),
            stamp: "1".into(),
            kind: "file".into(),
            preview: None,
            fixed: None,
        };
        let verdict = Verdict::new(Grade::Yellow, vec!["no sound".into()]);
        let mut cache = Cache::default();
        cache.put(&item, &verdict, &["#1 'a': sound".into()]);
        (item, verdict, cache)
    }

    /// Saved grades come back unchanged and the temp file is gone.
    #[test]
    // Saves and reloads one graded entry, then lists the folder to catch a leftover temp file.
    fn compat_cache_round_trip() {
        let d = temp_dir("compat-round-trip");
        let p = d.join("compat.json");
        let (item, verdict, cache) = graded();
        cache.save_to(&p).unwrap();
        let loaded = Cache::load_from(&p);
        assert_eq!(loaded.entries, cache.entries);
        let got = loaded.get(&item).unwrap();
        assert_eq!(got.grade, verdict.grade);
        assert_eq!(got.reasons, verdict.reasons);
        // The cache itself must be the only file in the folder.
        let names: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["compat.json"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Half a file loads as an empty cache, and saving again repairs it.
    #[test]
    // Simulates a partly written cache, then checks that a fresh save recovers the grade.
    fn compat_cache_truncated() {
        let d = temp_dir("compat-truncated");
        let p = d.join("compat.json");
        let (item, _, cache) = graded();
        cache.save_to(&p).unwrap();
        // Cut the valid file in half, as an interrupted direct write would.
        let bytes = std::fs::read(&p).unwrap();
        std::fs::write(&p, &bytes[..bytes.len() / 2]).unwrap();
        assert!(Cache::load_from(&p).entries.is_empty());
        cache.save_to(&p).unwrap();
        assert!(Cache::load_from(&p).get(&item).is_some());
        std::fs::remove_dir_all(d).unwrap();
    }
}
