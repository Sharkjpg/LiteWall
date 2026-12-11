//! Scene effect pipeline (Stage 3). Stage 2 stub: effects are listed and skipped.

use super::scene::{Affine, SceneDesc};
use super::vfs::Vfs;
use crate::content::DrawTarget;
use crate::gfx::{Blend, Gfx};
use windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView;

pub struct EffectStack;

impl EffectStack {
    pub fn build(_gfx: &Gfx, desc: &SceneDesc, _vfs: &Vfs, warnings: &mut Vec<String>) -> EffectStack {
        for l in &desc.layers {
            for e in &l.effects {
                warnings.push(format!("#{} '{}': effect {} skipped (effects not implemented yet)", l.id, l.name, e.file));
            }
        }
        EffectStack
    }
    pub fn animated(&self) -> bool {
        false
    }
    pub fn active_count(&self) -> usize {
        0
    }
    pub fn has_layer(&self, _id: i64) -> bool {
        false
    }
    #[allow(clippy::too_many_arguments)]
    pub fn draw_layer(&mut self, _gfx: &Gfx, _id: i64, _srv: &ID3D11ShaderResourceView, _uv: [f32; 4], _m: &Affine, _w: f32, _h: f32, _tint: [f32; 4], _blend: Blend, _time: f32, _t: &DrawTarget) {}
}
