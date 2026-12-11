//! Wallpaper Engine preset support (Stage 2+).

use crate::content::Content;
use crate::loader::LoadCtx;

pub fn load_preset(_ctx: &LoadCtx, spec: &str) -> Result<Box<dyn Content>, String> {
    Err(format!("Wallpaper Engine presets are not supported yet: {spec}"))
}

pub fn cli_presets(_ty: Option<&str>, _json: bool) -> Result<i32, String> {
    Err("preset indexing arrives in stage 2".into())
}
