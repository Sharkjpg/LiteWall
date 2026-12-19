//! Scene effect pipeline: runs Wallpaper Engine effect passes (shaders from the preset /
//! `assets/`) on a layer in offscreen render targets, then composites the result.
//!
//! Per effect (`effects/<x>/effect.json`): passes → material → shader (+ combos, textures,
//! constants); optional named FBOs (`fbos`, with downscale), `bind` (previous / FBO → slot),
//! `target`, and `command: copy|swap`. Anything that fails to load/compile is logged and the
//! whole effect is skipped, never crashing the scene.

use super::render::{texture_path, upload_tex, GpuTex, SceneContent};
use super::scene::{Affine, SceneDesc};
use super::shader::{self, value_to_floats, Program, Uniforms};
use super::tex;
use super::vfs::Vfs;
use crate::content::DrawTarget;
use crate::gfx::{Blend, Gfx, Pixel, QuadCB};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// Effects that need features we don't emulate (persistent simulation state, depth maps).
const UNSUPPORTED_EFFECTS: &[&str] = &["fluidsimulation", "depthparallax", "depthshimmer"];

#[derive(Clone, Debug)]
enum TexSrc {
    Previous,
    Rt(String),
    Asset(String),
    Screen,
    White,
}

struct Pass {
    program: Option<Rc<Program>>,
    blend: Blend,
    target: Option<String>,
    slots: Vec<(u32, TexSrc)>,
    uniforms: Uniforms,
    needs_resolution_fallback: bool,
    command: Option<(String, String, String)>, // (command, source, target)
}

struct Fbo {
    name: String,
    scale: u32,
    format: DXGI_FORMAT,
}

struct Effect {
    passes: Vec<Pass>,
    fbos: Vec<Fbo>,
}

struct LayerFx {
    effects: Vec<Effect>,
}

type NamedRt = (ID3D11ShaderResourceView, ID3D11RenderTargetView, u32, u32);
type RtPool = crate::vram::GenPool<
    (u32, u32, i32, usize),
    (
        ID3D11Texture2D,
        ID3D11RenderTargetView,
        ID3D11ShaderResourceView,
    ),
>;
type ScreenCopies =
    crate::vram::GenPool<(u32, u32, i32), (ID3D11Texture2D, ID3D11ShaderResourceView)>;

pub struct EffectStack {
    layers: HashMap<i64, LayerFx>,
    textures: HashMap<String, Option<Rc<GpuTex>>>,
    /// The scene's path-keyed texture cache while effects are being built (empty after).
    shared: super::render::TexCache,
    white: ID3D11ShaderResourceView,
    /// Ping-pong and named targets by (w, h, format, slot); stale shapes are evicted.
    pool: RtPool,
    /// Copies of the target drawn so far, by (w, h, format): one per monitor size.
    screen_copies: ScreenCopies,
    active: usize,
    pub skipped: Vec<String>,
    /// Shaders that read the audio spectrum; they render as if silent.
    pub audio: Vec<String>,
    /// Preset user properties, for material `usershadervalues` (property → shader constant).
    user_props: serde_json::Map<String, serde_json::Value>,
}

fn fbo_format(s: &str) -> DXGI_FORMAT {
    match s {
        "r16f" | "rg1616f" | "rgba16161616f" => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => DXGI_FORMAT_R8G8B8A8_UNORM,
    }
}

type ProgCache = HashMap<String, Result<Rc<Program>, String>>;

fn rt_src(name: &str) -> TexSrc {
    match name {
        "_rt_FullFrameBuffer" | "_rt_MipMappedFrameBuffer" => TexSrc::Screen,
        n => TexSrc::Rt(n.to_string()),
    }
}

/// `usershadervalues: {"<user property>": "<material constant>"}` resolved against the preset's
/// current property values → `{"<material constant>": value}`.
pub fn user_shader_values(
    mp: &serde_json::Value,
    props: &serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    if let Some(m) = mp.get("usershadervalues").and_then(|u| u.as_object()) {
        for (prop, key) in m {
            if let (Some(key), Some(v)) =
                (key.as_str(), props.get(prop).and_then(|p| p.get("value")))
            {
                out.insert(key.to_string(), v.clone());
            }
        }
    }
    out
}

/// Stock layer shaders LiteWall draws natively; anything else is a project/workshop shader.
pub fn is_custom_layer_shader(shader: &str) -> bool {
    !(shader.is_empty()
        || shader.starts_with("genericimage")
        || matches!(
            shader,
            "flat" | "composelayer" | "passthrough" | "genericropeparticle"
        ))
}

impl EffectStack {
    pub fn gpu_usage(
        &self,
        l: &mut crate::vram::Ledger,
        seen: &mut std::collections::HashSet<usize>,
    ) {
        for (key, (tex, ..)) in self.pool.iter() {
            l.add(
                if key.2 == DXGI_FORMAT_R16G16B16A16_FLOAT.0 {
                    "effect render targets (RGBA16F)"
                } else {
                    "effect render targets (RGBA8)"
                },
                crate::gfx::tex2d_bytes(tex),
            );
        }
        for (_, (t, _)) in self.screen_copies.iter() {
            l.add("effect screen copy", crate::gfx::tex2d_bytes(t));
        }
        for t in self.textures.values().flatten() {
            for srv in &t.srvs {
                super::render::ledger_srv(l, seen, "effect textures", srv);
            }
        }
    }

    pub fn trim(&mut self) {
        self.pool.clear();
        self.screen_copies.clear();
    }

    /// Call once per scene draw: targets not used in the last few draws are released.
    /// Several draws per tick are normal (one per monitor, some capped lower), hence a
    /// margin of 16 draws; only shapes no longer requested ever reach it.
    pub fn next_frame(&mut self) {
        self.pool.next_generation();
        self.screen_copies.next_generation();
    }

    fn empty(gfx: &Gfx) -> EffectStack {
        let white = gfx
            .texture_rgba(1, 1, &[255, 255, 255, 255], false)
            .map(|t| t.1)
            .expect("white texture");
        EffectStack {
            layers: HashMap::new(),
            textures: HashMap::new(),
            shared: HashMap::new(),
            white,
            pool: crate::vram::GenPool::new(16),
            screen_copies: crate::vram::GenPool::new(16),
            active: 0,
            skipped: vec![],
            audio: vec![],
            user_props: Default::default(),
        }
    }

    pub fn build(
        gfx: &Gfx,
        desc: &SceneDesc,
        vfs: &Vfs,
        cache: &mut super::render::TexCache,
        warnings: &mut Vec<String>,
    ) -> EffectStack {
        let mut st = Self::empty(gfx);
        st.shared = std::mem::take(cache);
        st.user_props = desc.user_props.clone();
        if std::env::var_os("LITEWALL_NO_EFFECTS").is_some() {
            return st;
        }
        let mut progs: ProgCache = HashMap::new();
        for l in &desc.layers {
            let custom =
                l.kind == super::scene::LayerKind::Image && is_custom_layer_shader(&l.shader);
            if !l.visible || (l.effects.is_empty() && !custom) {
                continue;
            }
            let mut fx = LayerFx { effects: vec![] };
            if let (true, Some(mp)) = (custom, l.material.as_deref()) {
                match st.material_effect(gfx, vfs, &mut progs, mp) {
                    Ok(ef) => {
                        st.active += 1;
                        fx.effects.push(ef);
                    }
                    Err(err) => warnings.push(format!(
                        "#{} '{}': custom shader '{}' skipped: {err}",
                        l.id, l.name, l.shader
                    )),
                }
            }
            for e in &l.effects {
                if !e.visible {
                    continue;
                }
                match st.load_effect(gfx, vfs, &mut progs, e) {
                    Ok(ef) => {
                        st.active += 1;
                        fx.effects.push(ef);
                    }
                    Err(err) => {
                        let msg =
                            format!("#{} '{}': effect {} skipped: {err}", l.id, l.name, e.file);
                        warnings.push(msg.clone());
                        st.skipped.push(msg);
                    }
                }
            }
            if !fx.effects.is_empty() {
                st.layers.insert(l.id, fx);
            }
        }
        *cache = std::mem::take(&mut st.shared);
        st
    }

    fn texture(&mut self, gfx: &Gfx, vfs: &Vfs, name: &str) -> Option<Rc<GpuTex>> {
        if let Some(t) = self.textures.get(name) {
            return t.clone();
        }
        let path = texture_path(name);
        if let Some(Some(t)) = self.shared.get(&path) {
            self.textures.insert(name.to_string(), Some(t.clone()));
            return Some(t.clone());
        }
        let r = vfs
            .read(&path)
            .ok_or_else(|| format!("missing {path}"))
            .and_then(|b| tex::parse(&b))
            .and_then(|t| upload_tex(gfx, &t));
        let t = match r {
            Ok(t) => Some(Rc::new(t)),
            Err(e) => {
                crate::warn!("effect texture {name}: {e}");
                None
            }
        };
        self.textures.insert(name.to_string(), t.clone());
        if t.is_some() {
            self.shared.insert(path, t.clone());
        }
        t
    }

    fn load_effect(
        &mut self,
        gfx: &Gfx,
        vfs: &Vfs,
        progs: &mut ProgCache,
        e: &super::scene::EffectRef,
    ) -> Result<Effect, String> {
        let short = e
            .file
            .trim_end_matches("/effect.json")
            .rsplit('/')
            .next()
            .unwrap_or(&e.file)
            .to_string();
        if UNSUPPORTED_EFFECTS.contains(&short.as_str()) {
            return Err("needs simulation/depth features not implemented".into());
        }
        // Debug aid: LITEWALL_SKIP_EFFECTS=shake,pulse disables effects by folder name.
        if std::env::var("LITEWALL_SKIP_EFFECTS")
            .is_ok_and(|v| v.split(',').any(|x| x.trim() == short))
        {
            return Err("disabled by LITEWALL_SKIP_EFFECTS".into());
        }
        let ej = vfs.read_json(&e.file)?;
        let fbos: Vec<Fbo> = ej
            .get("fbos")
            .and_then(|f| f.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|f| {
                        Some(Fbo {
                            name: f.get("name")?.as_str()?.to_string(),
                            scale: f
                                .get("scale")
                                .and_then(|s| s.as_u64())
                                .unwrap_or(1)
                                .clamp(1, 16) as u32,
                            format: fbo_format(
                                f.get("format")
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("rgba8888"),
                            ),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let passes_json = ej
            .get("passes")
            .and_then(|p| p.as_array())
            .cloned()
            .unwrap_or_default();
        if passes_json.is_empty() {
            return Err("effect has no passes".into());
        }
        let mut passes = Vec::new();
        let mut material_pass_index = 0usize;
        for pj in &passes_json {
            if let Some(cmd) = pj.get("command").and_then(|c| c.as_str()) {
                let src = pj
                    .get("source")
                    .and_then(|c| c.as_str())
                    .unwrap_or("previous")
                    .to_string();
                let dst = pj
                    .get("target")
                    .and_then(|c| c.as_str())
                    .unwrap_or("")
                    .to_string();
                passes.push(Pass {
                    program: None,
                    blend: Blend::Opaque,
                    target: None,
                    slots: vec![],
                    uniforms: Uniforms::new(),
                    needs_resolution_fallback: false,
                    command: Some((cmd.to_string(), src, dst)),
                });
                continue;
            }
            let mat_path = pj
                .get("material")
                .and_then(|m| m.as_str())
                .ok_or("pass without material")?;
            let mat = vfs.read_json(mat_path)?;
            let mp = mat
                .get("passes")
                .and_then(|p| p.as_array())
                .and_then(|a| a.first())
                .cloned()
                .ok_or("material without passes")?;
            let ov = e.passes.get(material_pass_index);
            material_pass_index += 1;
            let binds: BTreeMap<u32, String> = pj
                .get("bind")
                .and_then(|b| b.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|b| {
                            Some((
                                b.get("index")?.as_u64()? as u32,
                                b.get("name")?.as_str()?.to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let target = pj.get("target").and_then(|t| t.as_str()).map(String::from);
            passes.push(self.build_pass(gfx, vfs, progs, &mp, ov, &binds, target, &short)?);
        }
        Ok(Effect { passes, fbos })
    }

    /// Build one shader pass from a material pass object (`mp`), with optional scene overrides.
    #[allow(clippy::too_many_arguments)]
    fn build_pass(
        &mut self,
        gfx: &Gfx,
        vfs: &Vfs,
        progs: &mut ProgCache,
        mp: &serde_json::Value,
        ov: Option<&super::scene::PassOverride>,
        binds: &BTreeMap<u32, String>,
        target: Option<String>,
        short: &str,
    ) -> Result<Pass, String> {
        let lookup = |p: &str| vfs.read_string(p);
        let shader_name = mp
            .get("shader")
            .and_then(|s| s.as_str())
            .ok_or("material without shader")?
            .to_string();
        let src = shader::load_source(&lookup, &shader_name)?;

        let mut tex_names: Vec<Option<String>> = mp
            .get("textures")
            .and_then(|t| t.as_array())
            .map(|a| a.iter().map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if let Some(o) = ov {
            for (i, t) in o.textures.iter().enumerate() {
                if let Some(t) = t {
                    if tex_names.len() <= i {
                        tex_names.resize(i + 1, None);
                    }
                    tex_names[i] = Some(t.clone());
                }
            }
        }

        // Combos: shader defaults < material < scene override.
        let mut combos: BTreeMap<String, i32> = src
            .combos
            .iter()
            .map(|c| (c.combo.clone(), c.default))
            .collect();
        for m in [
            mp.get("combos").and_then(|c| c.as_object()),
            ov.map(|o| &o.combos),
        ]
        .into_iter()
        .flatten()
        {
            for (k, v) in m {
                if let Some(n) = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)) {
                    combos.insert(k.to_ascii_uppercase(), n as i32);
                }
            }
        }

        let mut slots: Vec<(u32, TexSrc)> = Vec::new();
        for u in &src.uniforms {
            if u.ty != "sampler2D" {
                continue;
            }
            let Some(slot) = u
                .name
                .strip_prefix("g_Texture")
                .and_then(|d| d.parse::<u32>().ok())
            else {
                continue;
            };
            let mut src_t = if let Some(b) = binds.get(&slot) {
                if b == "previous" {
                    TexSrc::Previous
                } else {
                    rt_src(b)
                }
            } else if let Some(Some(n)) = tex_names.get(slot as usize) {
                if n.starts_with("_rt_") {
                    rt_src(n)
                } else {
                    TexSrc::Asset(n.clone())
                }
            } else if slot == 0 {
                TexSrc::Previous
            } else if let Some(d) = u.default_texture() {
                if d.starts_with("_rt_") {
                    rt_src(d)
                } else {
                    TexSrc::Asset(d.to_string())
                }
            } else {
                TexSrc::White
            };
            if let TexSrc::Asset(n) = &src_t {
                if self.texture(gfx, vfs, n).is_none() {
                    src_t = TexSrc::White;
                }
            }
            // Optional textures toggle their combo (e.g. MASK) only when actually provided.
            if let Some(c) = u.combo() {
                let provided = !matches!(src_t, TexSrc::White);
                let v = if provided {
                    combos.get(c).copied().filter(|v| *v != 0).unwrap_or(1)
                } else {
                    0
                };
                combos.insert(c.to_string(), v);
            }
            slots.push((slot, src_t));
        }
        // Audio reactivity is off until Stage 4. Only report shaders whose audio path is
        // actually enabled: either via the combo, or unconditionally (no combo declared).
        let reads_audio =
            src.vert.contains("g_AudioSpectrum") || src.frag.contains("g_AudioSpectrum");
        let enabled = match combos.get("AUDIOPROCESSING") {
            Some(v) => *v != 0,
            None => !src.combos.iter().any(|c| c.combo == "AUDIOPROCESSING"),
        };
        if reads_audio && enabled && !self.audio.contains(&shader_name) {
            self.audio.push(shader_name.clone());
        }
        combos.insert("AUDIOPROCESSING".into(), 0);

        let key = format!("{shader_name}|{combos:?}");
        let prog = match progs.get(&key) {
            Some(r) => r.clone(),
            None => {
                let r = shader::build_program(gfx, &shader_name, &src, &combos).map(Rc::new);
                progs.insert(key, r.clone());
                r
            }
        }?;

        // Uniforms: annotation defaults < material constants < scene constants.
        let mut uniforms = Uniforms::new();
        let consts_mat = mp.get("constantshadervalues").and_then(|c| c.as_object());
        let user_consts = user_shader_values(mp, &self.user_props);
        for u in &src.uniforms {
            if u.ty.starts_with("sampler") {
                continue;
            }
            let mut v = u.default_value().and_then(value_to_floats);
            if let Some(key) = u.material_key() {
                for m in [consts_mat, Some(&user_consts), ov.map(|o| &o.constants)]
                    .into_iter()
                    .flatten()
                {
                    if let Some(x) = m
                        .get(key)
                        .or_else(|| u.label().and_then(|l| m.get(l)))
                        .and_then(value_to_floats)
                    {
                        v = Some(x);
                    }
                }
            }
            if let Some(v) = v {
                uniforms.insert(u.name.clone(), v);
            }
        }
        if std::env::var_os("LITEWALL_TRACE_UNIFORMS").is_some() {
            crate::log::info(&format!("effect {short} pass uniforms: {uniforms:?}"));
        }
        let blend = match mp
            .get("blending")
            .and_then(|b| b.as_str())
            .unwrap_or("normal")
        {
            "additive" => Blend::Additive,
            "translucent" => Blend::Alpha,
            _ => Blend::Opaque,
        };
        let needs_resolution_fallback = !uniforms.contains_key("g_Texture0Resolution")
            && !slots.iter().any(|(slot, _)| *slot == 0);
        Ok(Pass {
            program: Some(prog),
            blend,
            target,
            slots,
            uniforms,
            needs_resolution_fallback,
            command: None,
        })
    }

    /// A layer whose own material uses a non-stock shader (e.g. `flowimage`): run that material
    /// as the first pass so the layer looks as authored instead of showing its raw texture 0.
    fn material_effect(
        &mut self,
        gfx: &Gfx,
        vfs: &Vfs,
        progs: &mut ProgCache,
        mat_path: &str,
    ) -> Result<Effect, String> {
        let mat = vfs.read_json(mat_path)?;
        let mp = mat
            .get("passes")
            .and_then(|p| p.as_array())
            .and_then(|a| a.first())
            .cloned()
            .ok_or("material without passes")?;
        let pass = self.build_pass(gfx, vfs, progs, &mp, None, &BTreeMap::new(), None, mat_path)?;
        Ok(Effect {
            passes: vec![pass],
            fbos: vec![],
        })
    }

    pub fn animated(&self) -> bool {
        self.active > 0
    }
    pub fn active_count(&self) -> usize {
        self.active
    }
    pub fn has_layer(&self, id: i64) -> bool {
        self.layers.contains_key(&id)
    }

    fn rt(
        &mut self,
        gfx: &Gfx,
        w: u32,
        h: u32,
        fmt: DXGI_FORMAT,
        slot: usize,
    ) -> Option<(ID3D11RenderTargetView, ID3D11ShaderResourceView)> {
        let r = self
            .pool
            .get_or_try_insert((w, h, fmt.0, slot), || gfx.render_texture(w, h, fmt))
            .ok()?;
        Some((r.1.clone(), r.2.clone()))
    }

    /// Copy the current target (what is already drawn) so passes can sample the background.
    pub fn copy_screen(&mut self, gfx: &Gfx, t: &DrawTarget) -> Option<ID3D11ShaderResourceView> {
        unsafe {
            let res = t.rtv.GetResource().ok()?;
            let src: ID3D11Texture2D = res.cast().ok()?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut d);
            let (dst, srv) = self
                .screen_copies
                .get_or_try_insert((d.Width, d.Height, d.Format.0), || {
                    let desc = D3D11_TEXTURE2D_DESC {
                        MipLevels: 1,
                        ArraySize: 1,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                        CPUAccessFlags: 0,
                        MiscFlags: 0,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        ..d
                    };
                    let mut tex = None;
                    gfx.device
                        .CreateTexture2D(&desc, None, Some(&mut tex))
                        .map_err(|e| e.to_string())?;
                    let tex = tex.ok_or("no texture")?;
                    let srv = gfx.srv(&tex, d.Format)?;
                    Ok::<_, String>((tex, srv))
                })
                .ok()?;
            gfx.ctx.CopyResource(dst, &src);
            Some(srv.clone())
        }
    }

    fn needs_screen(&self, id: i64) -> bool {
        self.layers.get(&id).is_some_and(|fx| {
            fx.effects.iter().any(|e| {
                e.passes
                    .iter()
                    .any(|p| p.slots.iter().any(|(_, s)| matches!(s, TexSrc::Screen)))
            })
        })
    }

    /// Run a layer's effect chain offscreen and composite it into the target.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_layer(
        &mut self,
        gfx: &Gfx,
        id: i64,
        srv: &ID3D11ShaderResourceView,
        uv: [f32; 4],
        m: &Affine,
        w: f32,
        h: f32,
        tint: [f32; 4],
        blend: Blend,
        mode: i32,
        time: f32,
        t: &DrawTarget,
    ) {
        // Offscreen resolution = the layer's on-screen pixel footprint (capped).
        let sx = (m.m[0].hypot(m.m[3]) * t.w as f32 / 2.0 * w).abs();
        let sy = (m.m[1].hypot(m.m[4]) * t.h as f32 / 2.0 * h).abs();
        let (rw, rh) = (
            crate::vram::snap_extent((sx.round() as u32).clamp(1, 4096)),
            crate::vram::snap_extent((sy.round() as u32).clamp(1, 4096)),
        );
        let Some((a_rtv, a_srv)) = self.rt(gfx, rw, rh, DXGI_FORMAT_R8G8B8A8_UNORM, 0) else {
            return;
        };
        let Some((b_rtv, b_srv)) = self.rt(gfx, rw, rh, DXGI_FORMAT_R8G8B8A8_UNORM, 1) else {
            return;
        };

        let screen = if self.needs_screen(id) {
            self.copy_screen(gfx, t)
        } else {
            None
        };

        // Source image → A.
        gfx.bind_target(&a_rtv, rw, rh);
        unsafe { gfx.ctx.ClearRenderTargetView(&a_rtv, &[0.0, 0.0, 0.0, 0.0]) };
        gfx.set_blend(Blend::Opaque);
        // WE applies the layer colour/brightness in the layer's own (base) pass, *before* its
        // effects; generator effects (e.g. swirls on a black solid) must not be re-tinted.
        gfx.draw_quad(
            &QuadCB {
                uvr: uv,
                tint: [tint[0], tint[1], tint[2], 1.0],
                ..Default::default()
            },
            Pixel::Rgba,
            &[Some(srv.clone())],
            &gfx.sampler_linear,
        );

        let mut cur = (a_srv, a_rtv);
        let mut other = (b_srv, b_rtv);
        let Some(mut fx) = self.layers.remove(&id) else {
            return;
        };
        for e in &mut fx.effects {
            let mut named: HashMap<String, NamedRt> = HashMap::new();
            for (i, f) in e.fbos.iter().enumerate() {
                let (fw, fh) = ((rw / f.scale).max(1), (rh / f.scale).max(1));
                if let Some((r, s)) = self.rt(gfx, fw, fh, f.format, 2 + i) {
                    named.insert(f.name.clone(), (s, r, fw, fh));
                }
            }
            for p in &mut e.passes {
                if let Some((cmd, src, dst)) = &p.command {
                    if cmd == "swap" {
                        if let (Some(a), Some(b)) =
                            (named.get(src).cloned(), named.get(dst).cloned())
                        {
                            named.insert(src.clone(), b);
                            named.insert(dst.clone(), a);
                        }
                    } else if cmd == "copy" {
                        let s = if src == "previous" {
                            Some(cur.0.clone())
                        } else {
                            named.get(src).map(|x| x.0.clone())
                        };
                        if let (Some(s), Some((_, drtv, dw, dh))) = (s, named.get(dst).cloned()) {
                            gfx.bind_target(&drtv, dw, dh);
                            gfx.set_blend(Blend::Opaque);
                            gfx.draw_quad(
                                &QuadCB::default(),
                                Pixel::Rgba,
                                &[Some(s)],
                                &gfx.sampler_linear,
                            );
                        }
                    }
                    continue;
                }
                let Some(prog) = &p.program else { continue };
                let (out_rtv, ow, oh, to_named) = match p.target.as_ref().and_then(|n| named.get(n))
                {
                    Some((_, r, fw, fh)) => (r.clone(), *fw, *fh, true),
                    None => (other.1.clone(), rw, rh, false),
                };
                let mut srvs = std::array::from_fn::<_, 8, _>(|_| None);
                let mut samplers =
                    std::array::from_fn::<_, 8, _>(|_| Some(gfx.sampler_linear.clone()));
                let u = &mut p.uniforms;
                for (slot, s) in &p.slots {
                    let full = [rw as f32, rh as f32, rw as f32, rh as f32];
                    let (v, res, wrap) = match s {
                        TexSrc::Previous => (cur.0.clone(), full, false),
                        TexSrc::Rt(n) => match named.get(n) {
                            Some((sv, _, fw, fh)) => (
                                sv.clone(),
                                [*fw as f32, *fh as f32, *fw as f32, *fh as f32],
                                false,
                            ),
                            None => (cur.0.clone(), full, false),
                        },
                        TexSrc::Screen => (
                            screen.clone().unwrap_or_else(|| self.white.clone()),
                            [t.w as f32, t.h as f32, t.w as f32, t.h as f32],
                            false,
                        ),
                        TexSrc::Asset(n) => match self.textures.get(n).cloned().flatten() {
                            Some(gt) => {
                                let tw = gt.width as f32 / gt.uv[2].max(1e-6);
                                let th = gt.height as f32 / gt.uv[3].max(1e-6);
                                (
                                    gt.srvs[0].clone(),
                                    [tw, th, gt.width as f32, gt.height as f32],
                                    !gt.clamp,
                                )
                            }
                            None => (self.white.clone(), [1.0; 4], false),
                        },
                        TexSrc::White => (self.white.clone(), [1.0; 4], false),
                    };
                    if (*slot as usize) < 8 {
                        srvs[*slot as usize] = Some(v);
                        if wrap {
                            samplers[*slot as usize] = Some(gfx.sampler_wrap.clone());
                        }
                    }
                    const RES: [&str; 8] = [
                        "g_Texture0Resolution",
                        "g_Texture1Resolution",
                        "g_Texture2Resolution",
                        "g_Texture3Resolution",
                        "g_Texture4Resolution",
                        "g_Texture5Resolution",
                        "g_Texture6Resolution",
                        "g_Texture7Resolution",
                    ];
                    if let Some(key) = RES.get(*slot as usize) {
                        update_uniform(u, key, &res);
                    } else {
                        update_uniform(u, &format!("g_Texture{slot}Resolution"), &res);
                    }
                }
                if p.needs_resolution_fallback {
                    update_uniform(
                        u,
                        "g_Texture0Resolution",
                        &[rw as f32, rh as f32, rw as f32, rh as f32],
                    );
                }
                set_globals(u, time, ow, oh, t);
                gfx.bind_target(&out_rtv, ow, oh);
                if !to_named {
                    unsafe {
                        gfx.ctx
                            .ClearRenderTargetView(&out_rtv, &[0.0, 0.0, 0.0, 0.0])
                    };
                }
                gfx.set_blend(p.blend);
                prog.bind(gfx, u);
                unsafe {
                    gfx.ctx.PSSetShaderResources(0, Some(&srvs));
                    gfx.ctx.PSSetSamplers(0, Some(&samplers));
                    gfx.ctx.Draw(4, 0);
                    gfx.ctx.PSSetShaderResources(
                        0,
                        Some(&[None, None, None, None, None, None, None, None]),
                    );
                }
                if !to_named {
                    std::mem::swap(&mut cur, &mut other);
                }
            }
        }
        self.layers.insert(id, fx);

        // Composite the processed layer with the layer's transform / blend.
        gfx.bind_target(t.rtv, t.w, t.h);
        let mut cb = SceneContent::quad_for(m, w, h);
        cb.tint = [1.0, 1.0, 1.0, tint[3]];
        self.composite(gfx, t, &cb, &cur.0, blend, mode);
    }

    /// Draw a layer quad into the target, honouring WE's colour blend modes.
    pub fn composite(
        &mut self,
        gfx: &Gfx,
        t: &DrawTarget,
        cb: &QuadCB,
        srv: &ID3D11ShaderResourceView,
        blend: Blend,
        mode: i32,
    ) {
        if mode > 0 && mode != 31 && mode != 32 {
            if let Some(screen) = self.copy_screen(gfx, t) {
                gfx.bind_target(t.rtv, t.w, t.h);
                gfx.draw_blend_mode(cb, mode, srv, &screen, t.w, t.h);
                return;
            }
        }
        gfx.set_blend(blend);
        gfx.draw_quad(cb, Pixel::Rgba, &[Some(srv.clone())], &gfx.sampler_linear);
    }
}

#[test]
fn globals_reuse_storage_across_targets() {
    let gfx = Gfx::new().unwrap();
    let (_, rtv, _) = gfx
        .render_texture(8, 8, DXGI_FORMAT_R8G8B8A8_UNORM)
        .unwrap();
    let mut t = DrawTarget {
        rtv: &rtv,
        w: 8,
        h: 8,
        fit: crate::config::Fit::Cover,
        time: 0.0,
        screen: [0; 4],
    };
    let mut u = Uniforms::new();
    u.insert("g_Alpha".into(), vec![0.25]);
    set_globals(&mut u, 1.0, 8, 8, &t);
    let ptr = u["g_Time"].as_ptr();
    t.w = 4;
    set_globals(&mut u, 2.0, 4, 8, &t);
    assert_eq!(u["g_Time"], [2.0]);
    assert_eq!(u["g_Screen"], [4.0, 8.0, 0.5]);
    assert_eq!(u["g_TexelSize"], [0.25, 0.125]);
    assert_eq!(u["g_Alpha"], [0.25]);
    assert_eq!(ptr, u["g_Time"].as_ptr());
}

fn update_uniform(u: &mut Uniforms, key: &str, values: &[f32]) {
    if let Some(buf) = u.get_mut(key) {
        buf.clear();
        buf.extend_from_slice(values);
    } else {
        u.insert(key.into(), values.to_vec());
    }
}

fn set_globals(u: &mut Uniforms, time: f32, w: u32, h: u32, t: &DrawTarget) {
    let ident = [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ];
    for m in [
        "g_ModelViewProjectionMatrix",
        "g_ModelViewProjectionMatrixInverse",
        "g_EffectTextureProjectionMatrix",
        "g_EffectTextureProjectionMatrixInverse",
        "g_ModelMatrix",
        "g_ModelMatrixInverse",
        "g_ViewProjectionMatrix",
        "g_EffectModelViewProjectionMatrix",
        "g_EffectModelViewProjectionMatrixInverse",
        "g_EffectModelMatrix",
    ] {
        update_uniform(u, m, &ident);
    }
    update_uniform(u, "g_Time", &[time]);
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() % 86400)
        .unwrap_or(0);
    update_uniform(u, "g_Daytime", &[secs as f32 / 86400.0]);
    update_uniform(u, "g_TexelSize", &[1.0 / w as f32, 1.0 / h as f32]);
    update_uniform(u, "g_TexelSizeHalf", &[0.5 / w as f32, 0.5 / h as f32]);
    update_uniform(
        u,
        "g_Screen",
        &[t.w as f32, t.h as f32, t.w as f32 / t.h.max(1) as f32],
    );
    let c = cursor_uv(t);
    update_uniform(u, "g_PointerPosition", &c);
    update_uniform(u, "g_PointerPositionLast", &c);
    update_uniform(u, "g_ParallaxPosition", &[0.5, 0.5]);
    if !u.contains_key("g_Color") {
        u.insert("g_Color".into(), vec![1.0, 1.0, 1.0]);
    }
    if !u.contains_key("g_Alpha") {
        u.insert("g_Alpha".into(), vec![1.0]);
    }
    if !u.contains_key("g_UserAlpha") {
        u.insert("g_UserAlpha".into(), vec![1.0]);
    }
    if !u.contains_key("g_Brightness") {
        u.insert("g_Brightness".into(), vec![1.0]);
    }
}

/// Cursor position in the target's UV space (0.5,0.5 when unknown).
pub fn cursor_uv(t: &DrawTarget) -> [f32; 2] {
    let [l, tp, r, b] = t.screen;
    if r <= l || b <= tp {
        return [0.5, 0.5];
    }
    let mut p = windows::Win32::Foundation::POINT::default();
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) }.is_err() {
        return [0.5, 0.5];
    }
    [
        ((p.x - l) as f32 / (r - l) as f32).clamp(0.0, 1.0),
        ((p.y - tp) as f32 / (b - tp) as f32).clamp(0.0, 1.0),
    ]
}

/// Compile every effect in `assets/effects` with default settings (used by `litewall shaders`).
pub fn coverage(gfx: &Gfx, assets: &std::path::Path) -> Vec<(String, Result<usize, String>)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(assets.join("effects")) else {
        return out;
    };
    let mut dirs: Vec<_> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("effect.json").is_file())
        .collect();
    dirs.sort();
    for d in dirs {
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        let vfs = Vfs::new(Some(&d), None, Some(assets));
        let mut stack = EffectStack::empty(gfx);
        let mut progs = HashMap::new();
        let e = super::scene::EffectRef {
            file: "effect.json".into(),
            name: name.clone(),
            visible: true,
            passes: vec![],
        };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            stack
                .load_effect(gfx, &vfs, &mut progs, &e)
                .map(|ef| ef.passes.len())
        }))
        .unwrap_or_else(|_| Err("panic".into()));
        out.push((name, r));
    }
    out
}
