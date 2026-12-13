//! Web wallpapers on Linux: not supported yet (Windows uses WebView2).
//!
//! Wallpaper Engine "web" presets are graded red with [`UNSUPPORTED`] and refuse to load, so
//! the rest of the engine never sees a `WebContent`.

use crate::content::{Content, DrawTarget};
use crate::gfx::Gfx;
use crate::we::project::Preset;
use serde_json::{Map, Value};
use std::path::Path;
use std::time::Instant;

pub const UNSUPPORTED: &str = "web wallpapers are not supported on Linux yet";

/// Never constructed on Linux.
pub enum WebContent {}

impl Content for WebContent {
    fn describe(&self) -> String {
        match *self {}
    }
    fn update(&mut self, _gfx: &Gfx, _now: Instant) -> Result<bool, String> {
        match *self {}
    }
    fn next_deadline(&self) -> Option<Instant> {
        match *self {}
    }
    fn draw(&mut self, _gfx: &Gfx, _t: &DrawTarget) {
        match *self {}
    }
    fn set_playing(&mut self, _playing: bool, _now: Instant) {
        match *self {}
    }
}

pub fn runtime_version() -> Option<String> {
    None
}

pub fn issues_for(_dir: &Path, _entry: &str, _project: &Value) -> Vec<String> {
    vec![UNSUPPORTED.into()]
}

pub fn load(_p: &Preset, _overrides: &Map<String, Value>) -> Result<WebContent, String> {
    Err(UNSUPPORTED.into())
}
