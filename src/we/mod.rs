//! Wallpaper Engine preset support: discovery, project.json index, .pkg/.tex, scenes.

pub mod particles;
pub mod pkg;
pub mod project;
pub mod scene;
pub mod steam;
pub mod tex;
pub mod vfs;

// GPU side: Direct3D 11 on Windows, OpenGL on Linux (src/linux/we/, same APIs).
#[cfg(windows)]
pub mod effects;
#[cfg(windows)]
pub mod particle_gpu;
#[cfg(windows)]
pub mod render;
#[cfg(windows)]
pub mod shader;

#[cfg(target_os = "linux")]
#[path = "../linux/we/effects.rs"]
pub mod effects;
#[cfg(target_os = "linux")]
#[path = "../linux/we/glsl_pp.rs"]
pub mod glsl_pp;
#[cfg(target_os = "linux")]
#[path = "../linux/we/particle_gpu.rs"]
pub mod particle_gpu;
#[cfg(target_os = "linux")]
#[path = "../linux/we/render.rs"]
pub mod render;
#[cfg(target_os = "linux")]
#[path = "../linux/we/shader.rs"]
pub mod shader;

use crate::content::Content;
use crate::loader::LoadCtx;
use project::{Preset, PresetType, Source, Support};
use std::path::{Path, PathBuf};

/// Resolve `workshop:<id>` or a folder path to a preset.
pub fn resolve(
    cfg: &crate::config::Config,
    spec: &str,
) -> Result<(Preset, steam::Discovery), String> {
    let d = steam::discover(cfg);
    let s = spec.trim().trim_matches('"');
    let dir: PathBuf = if let Some(id) = s.strip_prefix("workshop:") {
        let id = id.trim();
        let mut found = None;
        for w in d
            .workshop_dirs
            .iter()
            .chain(d.we_project_dirs.iter())
            .chain(d.local_dirs.iter())
        {
            if w.join(id).join("project.json").is_file() {
                found = Some(w.join(id));
                break;
            }
        }
        found.ok_or_else(|| {
            format!(
                "workshop item {id} not found in {} workshop folder(s)",
                d.workshop_dirs.len()
            )
        })?
    } else {
        PathBuf::from(s)
    };
    let bytes = std::fs::read(dir.join("project.json"))
        .map_err(|e| format!("{}: no project.json ({e})", dir.display()))?;
    let p = project::parse_project(&dir, &bytes, Source::Local)?;
    Ok((p, d))
}

pub fn load_preset(ctx: &LoadCtx, spec: &str) -> Result<Box<dyn Content>, String> {
    load_preset_depth(ctx, spec, 0, serde_json::Map::new())
}

/// A property preset's own values (`"preset": {name: value}` in project.json).
pub fn preset_overrides(p: &Preset) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(p.dir.join("project.json"))
        .ok()
        .and_then(|b| project::parse_json_lenient(&b).ok())
        .and_then(|v| v.get("preset").and_then(|x| x.as_object()).cloned())
        .unwrap_or_default()
}

fn load_preset_depth(
    ctx: &LoadCtx,
    spec: &str,
    depth: u32,
    mut overrides: serde_json::Map<String, serde_json::Value>,
) -> Result<Box<dyn Content>, String> {
    let (p, d) = resolve(ctx.cfg, spec)?;
    crate::info!(
        "preset {} '{}' type={} dir={}",
        p.id,
        p.title,
        p.kind.as_str(),
        p.dir.display()
    );
    match &p.kind {
        PresetType::Video => {
            let f = p.entry_path().ok_or("video preset without a file")?;
            crate::loader::load_file(ctx, &f)
        }
        PresetType::Scene => {
            let content = load_scene(ctx, &p, d.assets_dir().as_deref(), &overrides)?;
            Ok(Box::new(content))
        }
        PresetType::Preset => {
            let dep = p.dependency.clone().ok_or("preset without dependency")?;
            if depth > 2 {
                return Err("preset dependency chain too deep".into());
            }
            // The outermost preset wins over any preset it is layered on.
            for (k, v) in preset_overrides(&p) {
                overrides.entry(k).or_insert(v);
            }
            load_preset_depth(ctx, &format!("workshop:{dep}"), depth + 1, overrides)
        }
        PresetType::Web => {
            if !ctx.cfg.web_wallpapers {
                return Err(format!("{}: {}", p.title, crate::we::project::WEB_OFF));
            }
            Ok(Box::new(crate::web::load(&p, &overrides)?))
        }
        _ => match p.support() {
            Support::No(why) => Err(format!("{} '{}': unsupported: {why}", p.id, p.title)),
            _ => Err(format!("{}: unsupported", p.id)),
        },
    }
}

/// Layer preset values over the base wallpaper's user properties (`{name: {value}}`).
pub fn apply_overrides(
    props: &mut serde_json::Map<String, serde_json::Value>,
    overrides: &serde_json::Map<String, serde_json::Value>,
) {
    for (k, v) in overrides {
        if v.is_null() {
            continue;
        }
        let slot = props
            .entry(k.clone())
            .or_insert_with(|| serde_json::json!({}));
        if let Some(o) = slot.as_object_mut() {
            o.insert("value".into(), v.clone());
        } else {
            *slot = serde_json::json!({ "value": v });
        }
    }
}

#[test]
fn preset_overrides_replace_property_values() {
    let mut props =
        serde_json::json!({"colour1": {"type": "color", "value": "1 1 1"}, "speed": {"value": 1}})
            .as_object()
            .unwrap()
            .clone();
    let o = serde_json::json!({"colour1": "0.5 0 0", "rate": 7, "skip": null});
    apply_overrides(&mut props, o.as_object().unwrap());
    assert_eq!(props["colour1"]["value"], "0.5 0 0");
    assert_eq!(props["colour1"]["type"], "color");
    assert_eq!(props["speed"]["value"], 1);
    assert_eq!(props["rate"]["value"], 7);
    assert!(!props.contains_key("skip"));
}

pub fn load_scene(
    ctx: &LoadCtx,
    p: &Preset,
    assets: Option<&Path>,
    overrides: &serde_json::Map<String, serde_json::Value>,
) -> Result<render::SceneContent, String> {
    let file = p.file.clone().unwrap_or_else(|| "scene.json".into());
    // The package is named after the entry file: scene.json -> scene.pkg, gifscene.json -> gifscene.pkg.
    let stem = Path::new(&file)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "scene".into());
    let pkg_path = [p.dir.join(format!("{stem}.pkg")), p.dir.join("scene.pkg")]
        .into_iter()
        .find(|p| p.is_file());
    let pkg = match pkg_path {
        Some(pp) => Some(pkg::Pkg::open(&pp)?),
        None => None,
    };
    if assets.is_none() {
        crate::warn!("Wallpaper Engine assets/ folder not found; scenes using shared assets will be incomplete");
    }
    let vfs = vfs::Vfs::new(Some(&p.dir), pkg, assets);
    let mut scene_json = vfs.read_json(&file)?;
    // Apply the preset's user properties (defaults from project.json) to every binding.
    let props = std::fs::read(p.dir.join("project.json"))
        .ok()
        .and_then(|b| project::parse_json_lenient(&b).ok())
        .and_then(|v| {
            v.get("general")
                .and_then(|g| g.get("properties"))
                .and_then(|x| x.as_object())
                .cloned()
        })
        .unwrap_or_default();
    let mut props = props;
    apply_overrides(&mut props, overrides);
    scene::resolve_user_properties(&mut scene_json, &props);
    // 3D scenes (WE's stock .mdl model projects) need a real 3D renderer; drawing only their
    // particles/backdrops gives a frame that looks nothing like the original, so refuse cleanly.
    let is_3d = scene_json
        .get("objects")
        .and_then(|o| o.as_array())
        .is_some_and(|objs| {
            objs.iter().any(|o| {
                ["model", "image"].iter().any(|k| {
                    o.get(*k)
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| s.ends_with(".mdl"))
                })
            })
        });
    if is_3d {
        return Err("3D scene (.mdl models) is not supported".into());
    }
    let mut desc = scene::parse_scene(&scene_json, &vfs);
    desc.user_props = props;
    // Debug aid: LITEWALL_HIDE_LAYERS=12,34 hides scene objects by id.
    if let Ok(hide) = std::env::var("LITEWALL_HIDE_LAYERS") {
        let ids: Vec<i64> = hide
            .split(',')
            .filter_map(|x| x.trim().parse().ok())
            .collect();
        for l in &mut desc.layers {
            if ids.contains(&l.id) {
                l.visible = false;
            }
        }
    }
    let fps = if ctx.cfg.fps_cap > 0 {
        ctx.cfg.fps_cap
    } else {
        30
    };
    let scripted = uses_scenescript(&scene_json);
    let mut content = render::SceneContent::load(ctx.gfx, Some(ctx.mgr), &p.title, desc, vfs, fps)?;
    if scripted > 0 {
        content.warnings.push(format!(
            "{scripted} SceneScript value(s) not run (static values used)"
        ));
    }
    Ok(content)
}

/// Count `{"script": "...", ...}` bindings: SceneScript drives them at runtime in WE.
pub fn uses_scenescript(v: &serde_json::Value) -> usize {
    match v {
        serde_json::Value::Object(o) => {
            usize::from(o.get("script").is_some_and(|s| s.is_string()))
                + o.values().map(uses_scenescript).sum::<usize>()
        }
        serde_json::Value::Array(a) => a.iter().map(uses_scenescript).sum(),
        _ => 0,
    }
}

pub fn cli_presets(ty: Option<&str>, json_out: bool) -> Result<i32, String> {
    let cfg = crate::config::Config::load();
    let d = steam::discover(&cfg);
    let idx = project::Index::build(&d);
    let filtered: Vec<&Preset> = idx
        .presets
        .iter()
        .filter(|p| ty.is_none_or(|t| p.kind.as_str().eq_ignore_ascii_case(t)))
        .collect();
    if json_out {
        let v: Vec<serde_json::Value> = filtered
            .iter()
            .map(|p| {
                serde_json::json!({
                    "id": p.id, "title": p.title, "type": p.kind.as_str(), "dir": p.dir, "file": p.file,
                    "preview": p.preview, "dependency": p.dependency, "tags": p.tags,
                    "support": match p.support() { Support::Yes => "yes".to_string(), Support::Partial(s) => format!("partial: {s}"), Support::No(s) => format!("no: {s}") },
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({
            "workshop_dirs": d.workshop_dirs, "we_install": d.we_install, "presets": v, "errors": idx.errors
        })).unwrap());
        return Ok(0);
    }
    println!(
        "Workshop folders: {}",
        d.workshop_dirs
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "Wallpaper Engine assets: {}",
        d.assets_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into())
    );
    let mut counts = std::collections::BTreeMap::new();
    for p in &filtered {
        *counts.entry(p.kind.as_str().to_string()).or_insert(0) += 1;
        let mark = match p.support() {
            Support::Yes => "  ",
            Support::Partial(_) => "~ ",
            Support::No(_) => "x ",
        };
        let title: String = p.title.chars().take(60).collect();
        println!("{mark}{:<11} {:<12} {}", p.id, p.kind.as_str(), title);
    }
    println!(
        "{} presets {:?}; {} unreadable. Use: litewall set <monitor> workshop:<id>",
        filtered.len(),
        counts,
        idx.errors.len()
    );
    println!("legend: '~' partial support, 'x' unsupported (web needs a browser; application never launched)");
    Ok(0)
}
