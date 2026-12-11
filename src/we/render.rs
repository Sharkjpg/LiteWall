//! GPU renderer for Wallpaper Engine 2D scenes (image / solid layers, sprite-sheet
//! animations). Effects are applied by `effects.rs` (Stage 3).

use super::scene::{Affine, BlendMode, LayerKind, SceneDesc};
use super::tex::{self, TexFormat};
use super::vfs::Vfs;
use crate::content::{Clock, Content, DrawTarget};
use crate::gfx::{fit, Blend, Gfx, Pixel, QuadCB};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub struct SpriteUv {
    pub image: usize,
    pub uv: [f32; 4],
    pub frametime: f32,
}

pub struct GpuTex {
    pub srvs: Vec<ID3D11ShaderResourceView>,
    pub width: u32,
    pub height: u32,
    /// Visible UV extent (padding excluded).
    pub uv: [f32; 4],
    pub frames: Vec<SpriteUv>,
    pub total: f32,
    pub clamp: bool,
}

impl GpuTex {
    pub fn frame_at(&self, t: f32) -> (usize, [f32; 4]) {
        if self.frames.is_empty() || self.total <= 0.0 {
            return (0, self.uv);
        }
        let mut tt = t % self.total;
        for f in &self.frames {
            if tt < f.frametime {
                return (f.image, f.uv);
            }
            tt -= f.frametime;
        }
        let l = self.frames.last().unwrap();
        (l.image, l.uv)
    }
}

fn bc_format(f: TexFormat) -> Option<DXGI_FORMAT> {
    match f {
        TexFormat::Dxt1 => Some(DXGI_FORMAT_BC1_UNORM),
        TexFormat::Dxt3 => Some(DXGI_FORMAT_BC2_UNORM),
        TexFormat::Dxt5 => Some(DXGI_FORMAT_BC3_UNORM),
        _ => None,
    }
}

fn upload_bc(gfx: &Gfx, fmt: DXGI_FORMAT, mips: &[tex::Mip], bytes_per_block: u32) -> Result<ID3D11ShaderResourceView, String> {
    let (w, h) = (mips[0].width, mips[0].height);
    let init: Vec<D3D11_SUBRESOURCE_DATA> = mips
        .iter()
        .map(|m| D3D11_SUBRESOURCE_DATA {
            pSysMem: m.data.as_ptr() as *const _,
            SysMemPitch: m.width.div_ceil(4).max(1) * bytes_per_block,
            SysMemSlicePitch: 0,
        })
        .collect();
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: mips.len() as u32,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { gfx.device.CreateTexture2D(&desc, Some(init.as_ptr()), Some(&mut t)) }.map_err(|e| format!("CreateTexture2D(BC): {e}"))?;
    let t = t.unwrap();
    let sd = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: mips.len() as u32 } },
    };
    let mut v = None;
    unsafe { gfx.device.CreateShaderResourceView(&t, Some(&sd), Some(&mut v)) }.map_err(|e| format!("SRV(BC): {e}"))?;
    Ok(v.unwrap())
}

/// Check that a BC mip chain is well-formed for D3D (sizes and payload lengths).
fn bc_chain_ok(fmt: TexFormat, mips: &[tex::Mip]) -> bool {
    if mips.is_empty() || mips[0].width % 4 != 0 || mips[0].height % 4 != 0 {
        return false;
    }
    let mut w = mips[0].width;
    let mut h = mips[0].height;
    for m in mips {
        if m.width != w || m.height != h || m.data.len() < fmt.mip_bytes(w, h).unwrap_or(usize::MAX) {
            return false;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    true
}

pub fn upload_tex(gfx: &Gfx, t: &tex::Tex) -> Result<GpuTex, String> {
    if t.is_mp4 {
        return Err("MP4 video texture (not supported yet)".into());
    }
    let mut srvs = Vec::new();
    let (mut w0, mut h0) = (0, 0);
    for img in &t.images {
        let Some(m0) = img.first() else { continue };
        let srv = if t.is_encoded() {
            let dec = image::load_from_memory(&m0.data).map_err(|e| format!("embedded image: {e}"))?.into_rgba8();
            let (w, h) = dec.dimensions();
            w0 = w;
            h0 = h;
            gfx.texture_rgba(w, h, dec.as_raw(), true)?.1
        } else if let (Some(f), true) = (bc_format(t.format), bc_chain_ok(t.format, img)) {
            w0 = m0.width;
            h0 = m0.height;
            upload_bc(gfx, f, img, if t.format == TexFormat::Dxt1 { 8 } else { 16 })?
        } else if t.format.is_block_compressed() {
            let rgba = tex::decode_bc(t.format, m0.width, m0.height, &m0.data)?;
            w0 = m0.width;
            h0 = m0.height;
            gfx.texture_rgba(m0.width, m0.height, &rgba, true)?.1
        } else {
            let rgba = t.mip_to_rgba(m0).ok_or_else(|| format!("unsupported texture format {:?}", t.format))?;
            w0 = m0.width;
            h0 = m0.height;
            gfx.texture_rgba(m0.width, m0.height, &rgba, true)?.1
        };
        srvs.push(srv);
    }
    if srvs.is_empty() {
        return Err("texture has no images".into());
    }
    // For encoded images the decoded size is the "texture" size; the header image size is
    // the visible portion of it.
    let (tw, th) = if t.is_encoded() { (w0.max(1), h0.max(1)) } else { (t.tex_width.max(1), t.tex_height.max(1)) };
    let uv = [0.0, 0.0, (t.image_width as f32 / tw as f32).clamp(0.0, 1.0), (t.image_height as f32 / th as f32).clamp(0.0, 1.0)];
    let uv = if t.image_width == 0 { [0.0, 0.0, 1.0, 1.0] } else { uv };
    let frames: Vec<SpriteUv> = t
        .frames
        .iter()
        .map(|f| SpriteUv {
            image: (f.image as usize).min(srvs.len() - 1),
            uv: [f.x / tw as f32, f.y / th as f32, (f.x + f.width) / tw as f32, (f.y + f.height) / th as f32],
            frametime: f.frametime.max(1.0 / 240.0),
        })
        .collect();
    let total = frames.iter().map(|f| f.frametime).sum();
    Ok(GpuTex {
        srvs,
        width: t.image_width.max(1),
        height: t.image_height.max(1),
        uv,
        frames,
        total,
        clamp: t.flags & tex::FLAG_CLAMP != 0,
    })
}

pub fn texture_path(name: &str) -> String {
    let n = name.trim_start_matches('/');
    if n.ends_with(".tex") {
        n.to_string()
    } else if n.starts_with("materials/") {
        format!("{n}.tex")
    } else {
        format!("materials/{n}.tex")
    }
}

pub struct SceneContent {
    pub title: String,
    pub desc: SceneDesc,
    vfs: Vfs,
    textures: HashMap<String, Option<GpuTex>>,
    white: ID3D11ShaderResourceView,
    clock: Clock,
    playing: bool,
    animated: bool,
    frame_interval: Duration,
    next: Instant,
    pub warnings: Vec<String>,
    pub effects: super::effects::EffectStack,
}

impl SceneContent {
    pub fn load(gfx: &Gfx, title: &str, desc: SceneDesc, vfs: Vfs, fps: u32) -> Result<SceneContent, String> {
        let (_, white) = gfx.texture_rgba(1, 1, &[255, 255, 255, 255], false)?;
        let mut textures: HashMap<String, Option<GpuTex>> = HashMap::new();
        let mut warnings: Vec<String> = desc.skipped.clone();
        let mut drawn = 0;
        for (_, l) in desc.drawable() {
            if l.kind != LayerKind::Image {
                drawn += 1;
                continue;
            }
            let Some(name) = &l.texture else {
                warnings.push(format!("#{} '{}': material has no texture", l.id, l.name));
                continue;
            };
            if textures.contains_key(name) {
                drawn += 1;
                continue;
            }
            let path = texture_path(name);
            let r = vfs
                .read(&path)
                .ok_or_else(|| format!("missing {path}"))
                .and_then(|b| tex::parse(&b))
                .and_then(|t| upload_tex(gfx, &t));
            match r {
                Ok(t) => {
                    drawn += 1;
                    textures.insert(name.clone(), Some(t));
                }
                Err(e) => {
                    warnings.push(format!("#{} '{}': texture {name}: {e}", l.id, l.name));
                    textures.insert(name.clone(), None);
                }
            }
            if l.puppet {
                warnings.push(format!("#{} '{}': puppet warp animation not supported (drawn static)", l.id, l.name));
            }
        }
        if drawn == 0 {
            return Err(format!("scene '{title}' has no drawable layers ({} skipped)", warnings.len()));
        }
        let effects = super::effects::EffectStack::build(gfx, &desc, &vfs, &mut warnings);
        let animated = textures.values().flatten().any(|t| !t.frames.is_empty()) || effects.animated() || desc.camera_shake;
        for w in &warnings {
            crate::warn!("scene '{title}': {w}");
        }
        let now = Instant::now();
        Ok(SceneContent {
            title: title.to_string(),
            desc,
            vfs,
            textures,
            white,
            clock: Clock::new(now),
            playing: true,
            animated,
            frame_interval: Duration::from_secs_f64(1.0 / fps.clamp(1, 240) as f64),
            next: now,
            warnings,
            effects,
        })
    }

    /// Affine from scene NDC to target NDC for the requested fit.
    fn fit_affine(&self, t: &DrawTarget) -> Affine {
        let pl = fit::place(t.fit, self.desc.width as u32, self.desc.height as u32, t.w, t.h);
        let [u0, v0, u1, v1] = pl.uv;
        let [x0, y0, x1, y1] = pl.ndc;
        let (du, dv) = ((u1 - u0).max(1e-6), (v1 - v0).max(1e-6));
        let (dx, dy) = (x1 - x0, y1 - y0);
        Affine { m: [dx / (2.0 * du), 0.0, x0 + (0.5 - u0) * dx / du, 0.0, -dy / (2.0 * dv), y0 + (0.5 - v0) * dy / dv] }
    }

    /// Scene space (pixels, y up, origin bottom-left) → target NDC.
    pub fn scene_to_ndc(&self, t: &DrawTarget) -> Affine {
        let p = Affine { m: [2.0 / self.desc.width, 0.0, -1.0, 0.0, 2.0 / self.desc.height, -1.0] };
        self.fit_affine(t).mul(&p)
    }

    pub fn quad_for(m: &Affine, w: f32, h: f32) -> QuadCB {
        // unit square c (0,0 = top-left) → local ((c.x-0.5)w, (0.5-c.y)h)
        let q = Affine { m: [w, 0.0, -w / 2.0, 0.0, -h, h / 2.0] };
        let t = m.mul(&q);
        QuadCB { m0: [t.m[0], t.m[1], t.m[2], 0.0], m1: [t.m[3], t.m[4], t.m[5], 0.0], ..Default::default() }
    }

    fn blend_of(b: BlendMode) -> Blend {
        match b {
            BlendMode::Opaque => Blend::Opaque,
            BlendMode::Translucent => Blend::Alpha,
            BlendMode::Additive => Blend::Additive,
        }
    }

    pub fn camera_offset(&self, time: f32) -> (f32, f32) {
        if !self.desc.camera_shake {
            return (0.0, 0.0);
        }
        // Gentle deterministic shake (amplitude in scene pixels).
        let a = self.desc.width * 0.002;
        ((time * 1.7).sin() * a + (time * 3.1).sin() * a * 0.5, (time * 1.3).cos() * a + (time * 2.3).sin() * a * 0.5)
    }
}

impl Content for SceneContent {
    fn describe(&self) -> String {
        format!(
            "scene '{}' [{}x{}, {} layers drawn, {} effects active, {} warnings{}]",
            self.title,
            self.desc.width,
            self.desc.height,
            self.desc.drawable().count(),
            self.effects.active_count(),
            self.warnings.len(),
            if self.animated { ", animated" } else { ", static" }
        )
    }

    fn update(&mut self, _gfx: &Gfx, now: Instant) -> Result<bool, String> {
        if !self.animated || !self.playing {
            return Ok(false);
        }
        if now >= self.next {
            self.next += self.frame_interval;
            if self.next < now {
                self.next = now + self.frame_interval;
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn next_deadline(&self) -> Option<Instant> {
        (self.animated && self.playing).then_some(self.next)
    }

    fn draw(&mut self, gfx: &Gfx, t: &DrawTarget) {
        let time = self.clock.elapsed(Instant::now()).as_secs_f32();
        let to_ndc = self.scene_to_ndc(t);
        let (sx, sy) = self.camera_offset(time);
        let to_ndc = to_ndc.mul(&Affine::translate(sx, sy));
        // Clear colour over the scene rectangle.
        let c = self.desc.clear;
        let mut cb = Self::quad_for(&to_ndc.mul(&Affine::translate(self.desc.width / 2.0, self.desc.height / 2.0)), self.desc.width, self.desc.height);
        cb.tint = [c[0], c[1], c[2], 1.0];
        gfx.set_blend(Blend::Opaque);
        gfx.draw_quad(&cb, Pixel::Rgba, &[Some(self.white.clone())], &gfx.sampler_linear);

        let drawable: Vec<usize> = self.desc.drawable().map(|(i, _)| i).collect();
        for i in drawable {
            let l = &self.desc.layers[i];
            let world = self.desc.world(i);
            let m = to_ndc.mul(&world);
            let (srv, uv, w, h) = match l.kind {
                LayerKind::Solid => (self.white.clone(), [0.0, 0.0, 1.0, 1.0], l.size[0], l.size[1]),
                LayerKind::Image => {
                    let Some(Some(gt)) = l.texture.as_ref().and_then(|n| self.textures.get(n)) else { continue };
                    let (img, uv) = gt.frame_at(time);
                    let (w, h) = if l.size[0] > 0.0 { (l.size[0], l.size[1]) } else { (gt.width as f32, gt.height as f32) };
                    (gt.srvs[img].clone(), uv, w, h)
                }
                LayerKind::Compose => continue,
            };
            let b = l.brightness;
            let tint = [l.color[0] * b, l.color[1] * b, l.color[2] * b, l.alpha.clamp(0.0, 1.0)];
            if self.effects.has_layer(l.id) {
                self.effects.draw_layer(gfx, l.id, &srv, uv, &m, w, h, tint, Self::blend_of(l.blend), time, t);
                continue;
            }
            let mut cb = Self::quad_for(&m, w, h);
            cb.uvr = uv;
            cb.tint = tint;
            gfx.set_blend(Self::blend_of(l.blend));
            gfx.draw_quad(&cb, Pixel::Rgba, &[Some(srv)], &gfx.sampler_linear);
        }
        gfx.set_blend(Blend::Opaque);
        let _ = &self.vfs;
    }

    fn set_playing(&mut self, playing: bool, now: Instant) {
        self.playing = playing;
        if playing {
            self.clock.resume(now);
            self.next = now;
        } else {
            self.clock.pause(now);
        }
    }

    fn time(&self, now: Instant) -> f32 {
        self.clock.elapsed(now).as_secs_f32()
    }
}
