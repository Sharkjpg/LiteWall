//! Turn a user-supplied wallpaper spec (file path, preset folder, `workshop:<id>`) into Content.

use crate::content::Content;
use crate::gfx::Gfx;
use crate::media::{image::ImageContent, video::DeviceManager, video::VideoPlayer};
use std::path::{Path, PathBuf};

pub struct LoadCtx<'a> {
    pub gfx: &'a Gfx,
    pub mgr: &'a DeviceManager,
    pub cfg: &'a crate::config::Config,
}

/// Normalise a spec so identical wallpapers share one decoder across monitors.
pub fn canonical_key(spec: &str) -> String {
    let s = spec.trim().trim_matches('"');
    if let Some(id) = s.strip_prefix("workshop:") {
        return format!("workshop:{}", id.trim());
    }
    match std::fs::canonicalize(s) {
        Ok(p) => p.to_string_lossy().trim_start_matches(r"\\?\").to_string(),
        Err(_) => s.to_string(),
    }
}

pub fn load(ctx: &LoadCtx, spec: &str) -> Result<Box<dyn Content>, String> {
    let s = spec.trim().trim_matches('"');
    if s.starts_with("workshop:") || Path::new(s).is_dir() {
        return crate::we::load_preset(ctx, s);
    }
    let p = PathBuf::from(s);
    if !p.exists() {
        return Err(format!("no such file: {}", p.display()));
    }
    load_file(ctx, &p)
}

pub fn load_file(ctx: &LoadCtx, p: &Path) -> Result<Box<dyn Content>, String> {
    if crate::media::video::is_video_path(p) {
        Ok(Box::new(VideoPlayer::open(ctx.mgr, p)?))
    } else if crate::media::image::is_image_path(p) {
        Ok(Box::new(ImageContent::open(ctx.gfx, p)?))
    } else {
        Err(format!("unsupported file type: {}", p.display()))
    }
}
