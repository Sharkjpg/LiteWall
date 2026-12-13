//! Headless, non-destructive smoke test over real Wallpaper Engine presets.
//! Loads each preset with an offscreen D3D11 device (no desktop windows), advances it,
//! renders a 1920x1080 frame, and writes a PNG + a JSON report.

use crate::config::{Config, Fit};
use crate::content::DrawTarget;
use crate::gfx::Gfx;
#[cfg(not(windows))]
use crate::gfx::DXGI_FORMAT_B8G8R8A8_UNORM;
use crate::loader::LoadCtx;
use crate::media::video::DeviceManager;
use crate::we::project::{Index, PresetType};
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

pub struct SmokeOpts {
    pub count: usize,
    pub all: bool,
    /// Explicit preset ids (overrides count/all).
    pub ids: Vec<String>,
    /// Seconds of content to simulate before the snapshot.
    pub settle: f32,
    pub out: std::path::PathBuf,
    pub types: Vec<PresetType>,
}

/// Spread picks evenly over the sorted list so the sample isn't just the oldest items.
fn spread<T: Clone>(v: &[T], n: usize) -> Vec<T> {
    if v.len() <= n {
        return v.to_vec();
    }
    (0..n).map(|i| v[i * v.len() / n].clone()).collect()
}

pub fn run(opts: &SmokeOpts) -> Result<serde_json::Value, String> {
    std::fs::create_dir_all(&opts.out).map_err(|e| e.to_string())?;
    let cfg = Config::load();
    let d = crate::we::steam::discover(&cfg);
    let idx = Index::build(&d);
    let mut chosen = Vec::new();
    if !opts.ids.is_empty() {
        chosen = opts
            .ids
            .iter()
            .filter_map(|id| idx.presets.iter().find(|p| &p.id == id).cloned())
            .collect();
    } else if opts.all {
        chosen = idx
            .presets
            .iter()
            .filter(|p| opts.types.contains(&p.kind))
            .cloned()
            .collect();
    } else {
        // Half videos, half scenes (or whatever is available).
        let per = opts.count.div_ceil(opts.types.len().max(1));
        for t in &opts.types {
            let mut of: Vec<_> = idx
                .presets
                .iter()
                .filter(|p| &p.kind == t)
                .cloned()
                .collect();
            of.sort_by(|a, b| a.id.cmp(&b.id));
            chosen.extend(spread(&of, per));
        }
        chosen.truncate(opts.count);
    }
    let gfx = Gfx::new()?;
    let mgr = DeviceManager::new(&gfx)?;
    let ctx = LoadCtx {
        gfx: &gfx,
        mgr: &mgr,
        cfg: &cfg,
    };
    let (tex, rtv, _) = gfx.render_texture(1920, 1080, DXGI_FORMAT_B8G8R8A8_UNORM)?;
    let mut results = Vec::new();
    let (mut ok, mut failed, mut crashed) = (0, 0, 0);
    for p in &chosen {
        let t0 = Instant::now();
        let spec = format!("workshop:{}", p.id);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<(String, Option<String>), String> {
                let mut c = crate::loader::load(&ctx, &spec)?;
                let load_ms = t0.elapsed().as_millis();
                // Advance `settle` seconds of content (default 0.5 s) so particles/animations are live.
                let start = Instant::now();
                let settle = Duration::from_secs_f32(opts.settle.max(0.0));
                let mut n = 0;
                while start.elapsed() < settle && n < (opts.settle * 240.0) as usize + 120 {
                    if let Some(dl) = c.next_deadline() {
                        let now = Instant::now();
                        if dl > now {
                            std::thread::sleep((dl - now).min(Duration::from_millis(20)));
                        }
                        c.update(&gfx, Instant::now() + Duration::from_millis(1))?;
                    } else {
                        break;
                    }
                    n += 1;
                }
                gfx.begin(&rtv, 1920, 1080, [0.0, 0.0, 0.0, 1.0]);
                let now = Instant::now();
                c.draw(
                    &gfx,
                    &DrawTarget {
                        rtv: &rtv,
                        w: 1920,
                        h: 1080,
                        fit: Fit::Cover,
                        time: c.time(now),
                        screen: [0; 4],
                    },
                );
                let (w, h, px) = gfx.readback_rgba(&tex)?;
                let png = opts.out.join(format!("{}.png", p.id));
                // Small thumbnails keep the report light.
                let img = image::RgbaImage::from_raw(w, h, px).ok_or("readback size")?;
                let thumb =
                    image::imageops::resize(&img, 480, 270, image::imageops::FilterType::Triangle);
                thumb.save(&png).map_err(|e| e.to_string())?;
                let mean: f64 = thumb
                    .pixels()
                    .map(|p| (p[0] as u32 + p[1] as u32 + p[2] as u32) as f64)
                    .sum::<f64>()
                    / (480.0 * 270.0 * 3.0);
                Ok((
                    format!("{} (load {load_ms} ms, mean luma {mean:.0})", c.describe()),
                    Some(png.display().to_string()),
                ))
            },
        ));
        let entry = match r {
            Ok(Ok((desc, png))) => {
                ok += 1;
                json!({"id": p.id, "title": p.title, "type": p.kind.as_str(), "status": "ok", "detail": desc, "png": png, "ms": t0.elapsed().as_millis()})
            }
            Ok(Err(e)) => {
                failed += 1;
                json!({"id": p.id, "title": p.title, "type": p.kind.as_str(), "status": "error", "detail": e, "ms": t0.elapsed().as_millis()})
            }
            Err(_) => {
                crashed += 1;
                json!({"id": p.id, "title": p.title, "type": p.kind.as_str(), "status": "PANIC", "ms": t0.elapsed().as_millis()})
            }
        };
        println!(
            "{:<6} {:<11} {:<6} {}",
            entry["status"].as_str().unwrap(),
            p.id,
            p.kind.as_str(),
            entry.get("detail").and_then(|d| d.as_str()).unwrap_or("")
        );
        results.push(entry);
    }
    let report = json!({
        "presets_indexed": idx.presets.len(),
        "tested": results.len(),
        "ok": ok, "errors": failed, "panics": crashed,
        "gpu": gfx.adapter_name,
        "results": results,
    });
    std::fs::write(
        opts.out.join("report.json"),
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    Ok(report)
}

pub fn out_dir_default() -> std::path::PathBuf {
    #[cfg(windows)]
    let tmp = std::env::var("TEMP").unwrap_or_else(|_| ".".into());
    #[cfg(not(windows))]
    let tmp = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    Path::new(&tmp).join("litewall-smoke")
}
