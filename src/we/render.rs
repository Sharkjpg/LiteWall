//! GPU renderer for Wallpaper Engine 2D scenes (image / solid layers, sprite-sheet
//! animations). Effects are applied by `effects.rs` (Stage 3).

use super::scene::{Affine, AnimProp, BlendMode, LayerKind, SceneDesc};
use super::tex::{self, TexFormat};
use super::vfs::Vfs;
use crate::content::{Clock, Content, DrawTarget};
use crate::gfx::{fit, Blend, Gfx, Pixel, QuadCB};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// An MP4 embedded in a scene texture, decoded in hardware into a render texture that
/// layers sample like any other image.
struct SceneVideo {
    player: crate::media::video::VideoPlayer,
    rtv: ID3D11RenderTargetView,
    w: u32,
    h: u32,
}

impl SceneVideo {
    fn refresh(&mut self, gfx: &Gfx, now: Instant) -> Result<bool, String> {
        if !self.player.update(gfx, now)? {
            return Ok(false);
        }
        gfx.begin(&self.rtv, self.w, self.h, [0.0; 4]);
        self.player.draw(
            gfx,
            &DrawTarget {
                rtv: &self.rtv,
                w: self.w,
                h: self.h,
                fit: crate::config::Fit::Stretch,
                time: 0.0,
                screen: [0; 4],
            },
        );
        Ok(true)
    }
}

/// Write the embedded MP4 once to a content-addressed cache file Media Foundation can open.
fn video_cache_file(data: &[u8]) -> Result<std::path::PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    let dir = crate::config::log_path()
        .with_file_name("cache")
        .join("videotex");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{:016x}-{}.mp4", h.finish(), data.len()));
    let fresh = std::fs::metadata(&path).map_or(true, |m| m.len() != data.len() as u64);
    if fresh {
        let tmp = path.with_extension("part");
        std::fs::write(&tmp, data).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(path)
}

fn video_texture(
    gfx: &Gfx,
    mgr: &crate::media::video::DeviceManager,
    t: &tex::Tex,
) -> Result<(GpuTex, SceneVideo), String> {
    let data = &t
        .images
        .first()
        .and_then(|i| i.first())
        .ok_or("video texture without data")?
        .data;
    let player = crate::media::video::VideoPlayer::open(mgr, &video_cache_file(data)?)?;
    let (w, h) = (t.image_width.max(1), t.image_height.max(1));
    let (_, rtv, srv) = gfx.render_texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM)?;
    gfx.begin(&rtv, w, h, [0.0; 4]);
    Ok((
        GpuTex {
            srvs: vec![srv],
            width: w,
            height: h,
            uv: [0.0, 0.0, 1.0, 1.0],
            frames: vec![],
            total: 0.0,
            clamp: t.flags & tex::FLAG_CLAMP != 0,
            alpha_mask: false,
        },
        SceneVideo { player, rtv, w, h },
    ))
}

/// Uploaded scene textures by VFS path (`texture_path`), shared within one scene.
pub type TexCache = HashMap<String, Option<Rc<GpuTex>>>;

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
    /// Single-channel (R8) texture: WE treats it as an alpha mask (rgb = 1, a = r).
    pub alpha_mask: bool,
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

fn upload_bc(
    gfx: &Gfx,
    fmt: DXGI_FORMAT,
    mips: &[tex::Mip],
    bytes_per_block: u32,
) -> Result<ID3D11ShaderResourceView, String> {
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
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe {
        gfx.device
            .CreateTexture2D(&desc, Some(init.as_ptr()), Some(&mut t))
    }
    .map_err(|e| format!("CreateTexture2D(BC): {e}"))?;
    let t = t.unwrap();
    let sd = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: mips.len() as u32,
            },
        },
    };
    let mut v = None;
    unsafe {
        gfx.device
            .CreateShaderResourceView(&t, Some(&sd), Some(&mut v))
    }
    .map_err(|e| format!("SRV(BC): {e}"))?;
    Ok(v.unwrap())
}

fn mip_chain_ok(mips: &[tex::Mip]) -> bool {
    let Some(m0) = mips.first() else { return false };
    let (mut w, mut h) = (m0.width, m0.height);
    for m in mips {
        if m.width != w || m.height != h {
            return false;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    true
}

fn upload_rgba_chain(
    gfx: &Gfx,
    mips: &[tex::Mip],
    levels: &[Vec<u8>],
) -> Result<ID3D11ShaderResourceView, String> {
    let init: Vec<D3D11_SUBRESOURCE_DATA> = mips
        .iter()
        .zip(levels)
        .map(|(m, d)| D3D11_SUBRESOURCE_DATA {
            pSysMem: d.as_ptr() as *const _,
            SysMemPitch: m.width * 4,
            SysMemSlicePitch: 0,
        })
        .collect();
    let desc = D3D11_TEXTURE2D_DESC {
        Width: mips[0].width,
        Height: mips[0].height,
        MipLevels: levels.len() as u32,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe {
        gfx.device
            .CreateTexture2D(&desc, Some(init.as_ptr()), Some(&mut t))
    }
    .map_err(|e| format!("CreateTexture2D(rgba chain): {e}"))?;
    gfx.srv(&t.unwrap(), DXGI_FORMAT_R8G8B8A8_UNORM)
}

/// Check that a BC mip chain is well-formed for D3D (sizes and payload lengths).
fn bc_chain_ok(fmt: TexFormat, mips: &[tex::Mip]) -> bool {
    if mips.is_empty() || mips[0].width % 4 != 0 || mips[0].height % 4 != 0 {
        return false;
    }
    let mut w = mips[0].width;
    let mut h = mips[0].height;
    for m in mips {
        if m.width != w || m.height != h || m.data.len() < fmt.mip_bytes(w, h).unwrap_or(usize::MAX)
        {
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
    // Per-image (atlas page) pixel size: sprite sheets may span pages of different sizes.
    let mut page_sizes: Vec<(f32, f32)> = Vec::new();
    let (mut w0, mut h0) = (0, 0);
    for img in &t.images {
        let Some(m0) = img.first() else { continue };
        let srv = if t.is_encoded() {
            let dec = image::load_from_memory(&m0.data)
                .map_err(|e| format!("embedded image: {e}"))?
                .into_rgba8();
            let (w, h) = dec.dimensions();
            w0 = w;
            h0 = h;
            gfx.texture_rgba(w, h, dec.as_raw(), true)?.1
        } else if let (Some(f), true) = (bc_format(t.format), bc_chain_ok(t.format, img)) {
            w0 = m0.width;
            h0 = m0.height;
            upload_bc(
                gfx,
                f,
                img,
                if t.format == TexFormat::Dxt1 { 8 } else { 16 },
            )?
        } else if t.format.is_block_compressed() {
            let rgba = tex::decode_bc(t.format, m0.width, m0.height, &m0.data)?;
            w0 = m0.width;
            h0 = m0.height;
            gfx.texture_rgba(m0.width, m0.height, &rgba, true)?.1
        } else {
            w0 = m0.width;
            h0 = m0.height;
            // Use the file's own mip chain as an IMMUTABLE texture: no GenerateMips, no
            // render-target flag (which made drivers keep extra backing memory).
            let chain: Option<Vec<Vec<u8>>> = mip_chain_ok(img)
                .then(|| {
                    img.iter()
                        .map(|m| t.mip_to_rgba(m))
                        .collect::<Option<Vec<_>>>()
                })
                .flatten();
            match chain {
                Some(levels) if levels.len() > 1 => upload_rgba_chain(gfx, img, &levels)?,
                _ => {
                    let rgba = t
                        .mip_to_rgba(m0)
                        .ok_or_else(|| format!("unsupported texture format {:?}", t.format))?;
                    gfx.texture_rgba(m0.width, m0.height, &rgba, true)?.1
                }
            }
        };
        srvs.push(srv);
        page_sizes.push((w0.max(1) as f32, h0.max(1) as f32));
    }
    if srvs.is_empty() {
        return Err("texture has no images".into());
    }
    // For encoded images the decoded size is the "texture" size; the header image size is
    // the visible portion of it.
    let (tw, th) = if t.is_encoded() {
        (w0.max(1), h0.max(1))
    } else {
        (t.tex_width.max(1), t.tex_height.max(1))
    };
    let uv = [
        0.0,
        0.0,
        (t.image_width as f32 / tw as f32).clamp(0.0, 1.0),
        (t.image_height as f32 / th as f32).clamp(0.0, 1.0),
    ];
    let uv = if t.image_width == 0 {
        [0.0, 0.0, 1.0, 1.0]
    } else {
        uv
    };
    // Sprite-sheet frame rectangles are in pixels of the stored atlas (the first mip), which can
    // be larger than the header's texture size (e.g. 480x270 GIF frames packed into 2048x2048).
    let frames: Vec<SpriteUv> = t
        .frames
        .iter()
        .map(|f| {
            let image = (f.image as usize).min(srvs.len() - 1);
            let (aw, ah) = page_sizes
                .get(image)
                .copied()
                .unwrap_or((tw as f32, th as f32));
            SpriteUv {
                image,
                uv: [
                    f.x / aw,
                    f.y / ah,
                    (f.x + f.width) / aw,
                    (f.y + f.height) / ah,
                ],
                frametime: f.frametime.max(1.0 / 240.0),
            }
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
        alpha_mask: t.format == TexFormat::R8 && !t.is_encoded(),
    })
}

/// Add the texture behind `srv` to the ledger once, however many layers, effects or
/// particle systems reference it.
pub fn ledger_srv(
    l: &mut crate::vram::Ledger,
    seen: &mut std::collections::HashSet<usize>,
    category: &'static str,
    srv: &ID3D11ShaderResourceView,
) {
    use windows::core::Interface;
    if let Ok(r) = unsafe { srv.GetResource() } {
        if seen.insert(r.as_raw() as usize) {
            l.add(category, crate::gfx::srv_bytes(srv));
        }
    }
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

/// Scene-space parallax offset (per unit layer depth) for a cursor at `c` (virtual-screen px)
/// on a monitor `rect` [l,t,r,b]. Layers move against the cursor; amount 1.0 shifts by 5% of
/// the scene size when the cursor is at a monitor edge.
pub fn parallax_from(c: (f32, f32), rect: [i32; 4], amount: f32, w: f32, h: f32) -> (f32, f32) {
    let [l, tp, r, b] = rect;
    let u = (c.0 - l as f32) / (r - l).max(1) as f32 - 0.5;
    let v = (c.1 - tp as f32) / (b - tp).max(1) as f32 - 0.5;
    let a = amount * 0.1;
    (-u * a * w, v * a * h)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parallax_math() {
        let r = [0, 0, 2560, 1440];
        assert_eq!(
            parallax_from((1280.0, 720.0), r, 1.0, 1920.0, 1080.0),
            (0.0, 0.0)
        );
        let (x, y) = parallax_from((2560.0, 0.0), r, 1.0, 1920.0, 1080.0);
        // cursor top-right → layers shift left and down (against the cursor; scene y is up)
        assert!(
            (x + 96.0).abs() < 1e-3 && (y + 54.0).abs() < 1e-3,
            "{x},{y}"
        );
        // Half a monitor outside the left edge must not saturate there.
        assert_eq!(
            parallax_from((-1280.0, 720.0), r, 0.5, 1000.0, 1000.0),
            (50.0, 0.0)
        );
        let portrait = [2560, -960, 3640, 960];
        assert_eq!(
            parallax_from((3100.0, 1920.0), portrait, 1.0, 100.0, 100.0),
            (0.0, 10.0)
        );
    }
}

fn target_size(t: &DrawTarget) -> (u32, u32) {
    unsafe {
        let Ok(res) = t.rtv.GetResource() else {
            return (t.w, t.h);
        };
        let Ok(tex) = windows::core::Interface::cast::<
            windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        >(&res) else {
            return (t.w, t.h);
        };
        let mut d = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut d);
        (d.Width, d.Height)
    }
}

fn fn_wants_mouse(d: &super::particles::SystemDesc) -> bool {
    d.control_points.iter().any(|c| c.follow_mouse)
        || d.children.iter().any(|c| fn_wants_mouse(&c.desc))
}

pub struct SceneContent {
    pub title: String,
    pub desc: SceneDesc,
    vfs: Vfs,
    textures: HashMap<String, Option<Rc<GpuTex>>>,
    white: ID3D11ShaderResourceView,
    clock: Clock,
    playing: bool,
    animated: bool,
    frame_interval: Duration,
    next: Instant,
    pub warnings: Vec<String>,
    pub effects: super::effects::EffectStack,
    /// Smoothed cursor position (virtual-screen pixels) for camera parallax.
    cursor: Option<(f32, f32)>,
    last_update: Instant,
    particles: Vec<ParticleLayer>,
    particle_gpu: Option<super::particle_gpu::ParticleGpu>,
    last_step: Instant,
    has_anims: bool,
    videos: Vec<SceneVideo>,
}

struct ParticleLayer {
    id: i64,
    sim: super::particles::Sim,
    node: super::particle_gpu::RenderNode,
    /// Last object→NDC transform and monitor rect, to map the cursor into object space.
    last_m: Option<(Affine, [i32; 4])>,
    wants_mouse: bool,
}

impl SceneContent {
    pub fn load(
        gfx: &Gfx,
        mgr: Option<&crate::media::video::DeviceManager>,
        title: &str,
        desc: SceneDesc,
        vfs: Vfs,
        fps: u32,
    ) -> Result<SceneContent, String> {
        let (_, white) = gfx.texture_rgba(1, 1, &[255, 255, 255, 255], false)?;
        let mut textures: HashMap<String, Option<Rc<GpuTex>>> = HashMap::new();
        // One upload per texture file, shared by image layers, effects and particles.
        let mut cache: TexCache = HashMap::new();
        let mut warnings: Vec<String> = desc.skipped.clone();
        let mut videos = Vec::new();
        let mut drawn = 0;
        for (_, l) in desc.drawable() {
            if l.kind == LayerKind::Particle {
                continue; // handled below
            }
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
            let r = match cache.get(&path) {
                Some(Some(t)) => Ok(t.clone()),
                _ => vfs
                    .read(&path)
                    .ok_or_else(|| format!("missing {path}"))
                    .and_then(|b| tex::parse(&b))
                    .and_then(|t| match (t.is_mp4, mgr) {
                        // Each video texture is its own player: never shared.
                        (true, Some(mgr)) => video_texture(gfx, mgr, &t).map(|(gt, v)| {
                            videos.push(v);
                            Rc::new(gt)
                        }),
                        _ => upload_tex(gfx, &t).map(|gt| {
                            let gt = Rc::new(gt);
                            cache.insert(path.clone(), Some(gt.clone()));
                            gt
                        }),
                    }),
            };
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
                warnings.push(format!(
                    "#{} '{}': puppet warp animation not supported (drawn static)",
                    l.id, l.name
                ));
            }
        }
        // Particle systems.
        let mut particles = Vec::new();
        for (_, l) in desc.drawable() {
            if l.kind != LayerKind::Particle {
                continue;
            }
            let Some(pf) = &l.particle else { continue };
            let load = |p: &str| vfs.read_json(p).ok();
            let parsed = vfs
                .read_json(pf)
                .and_then(|v| super::particles::parse_system(&v, &load, 0));
            match parsed {
                Ok(d) => {
                    for u in &d.unsupported {
                        warnings.push(format!("#{} '{}': particles: {u} ignored", l.id, l.name));
                    }
                    let node = super::particle_gpu::RenderNode::build(
                        gfx,
                        &vfs,
                        &d,
                        &mut cache,
                        &mut warnings,
                        &desc.user_props,
                    );
                    let wants_mouse = fn_wants_mouse(&d);
                    let start = d.starttime;
                    let mut sim = super::particles::Sim::new(
                        d,
                        super::particles::Overrides::parse(&l.instance_override),
                        l.id as u64,
                    );
                    if start > 0.0 {
                        sim.prewarm(start);
                    }
                    particles.push(ParticleLayer {
                        id: l.id,
                        sim,
                        node,
                        last_m: None,
                        wants_mouse,
                    });
                    drawn += 1;
                }
                Err(e) => {
                    warnings.push(format!("#{} '{}': particle system {pf}: {e}", l.id, l.name))
                }
            }
        }
        let particle_gpu = if particles.is_empty() {
            None
        } else {
            match super::particle_gpu::ParticleGpu::new(gfx) {
                Ok(p) => Some(p),
                Err(e) => {
                    warnings.push(format!("particle pipeline: {e}"));
                    particles.clear();
                    None
                }
            }
        };
        if drawn == 0 {
            return Err(format!(
                "scene '{title}' has no drawable layers ({} skipped: {})",
                warnings.len(),
                warnings
                    .iter()
                    .take(3)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        let effects =
            super::effects::EffectStack::build(gfx, &desc, &vfs, &mut cache, &mut warnings);
        drop(cache);
        for name in &effects.audio {
            warnings.push(format!(
                "audio-reactive shader {name} renders as if silent (no audio input)"
            ));
        }
        let has_anims = desc.layers.iter().any(|l| !l.anims.is_empty());
        let animated = textures.values().flatten().any(|t| !t.frames.is_empty())
            || effects.animated()
            || desc.camera_shake
            || !particles.is_empty()
            || has_anims
            || !videos.is_empty();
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
            cursor: None,
            last_update: now,
            particles,
            particle_gpu,
            last_step: now,
            has_anims,
            videos,
        })
    }

    /// Affine from scene NDC to target NDC for the requested fit.
    fn fit_affine(&self, t: &DrawTarget) -> Affine {
        let pl = fit::place(
            t.fit,
            self.desc.width as u32,
            self.desc.height as u32,
            t.w,
            t.h,
        );
        let [u0, v0, u1, v1] = pl.uv;
        let [x0, y0, x1, y1] = pl.ndc;
        let (du, dv) = ((u1 - u0).max(1e-6), (v1 - v0).max(1e-6));
        let (dx, dy) = (x1 - x0, y1 - y0);
        Affine {
            m: [
                dx / (2.0 * du),
                0.0,
                x0 + (0.5 - u0) * dx / du,
                0.0,
                -dy / (2.0 * dv),
                y0 + (0.5 - v0) * dy / dv,
            ],
        }
    }

    /// Scene space (pixels, y up, origin bottom-left) → target NDC.
    pub fn scene_to_ndc(&self, t: &DrawTarget) -> Affine {
        let p = Affine {
            m: [
                2.0 / self.desc.width,
                0.0,
                -1.0,
                0.0,
                2.0 / self.desc.height,
                -1.0,
            ],
        };
        self.fit_affine(t).mul(&p)
    }

    pub fn quad_for(m: &Affine, w: f32, h: f32) -> QuadCB {
        // unit square c (0,0 = top-left) → local ((c.x-0.5)w, (0.5-c.y)h)
        let q = Affine {
            m: [w, 0.0, -w / 2.0, 0.0, -h, h / 2.0],
        };
        let t = m.mul(&q);
        QuadCB {
            m0: [t.m[0], t.m[1], t.m[2], 0.0],
            m1: [t.m[3], t.m[4], t.m[5], 0.0],
            ..Default::default()
        }
    }

    fn blend_of(b: BlendMode) -> Blend {
        match b {
            BlendMode::Opaque => Blend::Opaque,
            BlendMode::Translucent => Blend::Alpha,
            BlendMode::Additive => Blend::Additive,
        }
    }

    /// Camera parallax: scene-space offset per unit of layer parallax depth.
    fn parallax_offset(&self, t: &DrawTarget) -> Option<(f32, f32)> {
        if !self.desc.camera_parallax {
            return None;
        }
        let (cx, cy) = self.cursor?;
        let [l, tp, r, b] = t.screen;
        if r <= l || b <= tp {
            return None;
        }
        Some(parallax_from(
            (cx, cy),
            t.screen,
            self.desc.parallax_amount,
            self.desc.width,
            self.desc.height,
        ))
    }

    pub fn camera_offset(&self, time: f32) -> (f32, f32) {
        if !self.desc.camera_shake {
            return (0.0, 0.0);
        }
        // Gentle deterministic shake (amplitude in scene pixels).
        let a = self.desc.width * 0.002;
        (
            (time * 1.7).sin() * a + (time * 3.1).sin() * a * 0.5,
            (time * 1.3).cos() * a + (time * 2.3).sin() * a * 0.5,
        )
    }
}

impl Content for SceneContent {
    fn gpu_usage(&self, l: &mut crate::vram::Ledger) {
        let mut seen = std::collections::HashSet::new();
        for t in self.textures.values().flatten() {
            for srv in &t.srvs {
                ledger_srv(l, &mut seen, "scene textures", srv);
            }
        }
        self.effects.gpu_usage(l, &mut seen);
        for p in &self.particles {
            p.node.gpu_usage(l, &mut seen);
        }
        for v in &self.videos {
            if let Ok(r) = unsafe { v.rtv.GetResource() } {
                if let Ok(t) = windows::core::Interface::cast::<ID3D11Texture2D>(&r) {
                    l.add("scene video targets", crate::gfx::tex2d_bytes(&t));
                }
            }
            v.player.gpu_usage(l);
        }
    }

    fn issues(&self) -> Vec<String> {
        self.warnings.clone()
    }
    fn set_scene_fps(&mut self, fps: u32) {
        let rate = if fps == 0 { 30 } else { fps.clamp(1, 240) };
        self.frame_interval = Duration::from_secs_f64(1.0 / rate as f64);
        self.next = Instant::now();
    }

    fn describe(&self) -> String {
        format!(
            "scene '{}' [{}x{}, {} layers drawn, {} effects active, {} particle systems / {} particles, {} warnings{}]",
            self.title,
            self.desc.width,
            self.desc.height,
            self.desc.drawable().count(),
            self.effects.active_count(),
            self.particles.len(),
            self.particles.iter().map(|p| p.sim.total_count()).sum::<usize>(),
            self.warnings.len(),
            if self.animated { ", animated" } else { ", static" }
        )
    }

    fn update(&mut self, gfx: &Gfx, now: Instant) -> Result<bool, String> {
        if !self.playing {
            return Ok(false);
        }
        if now >= self.next {
            let mut failed = None;
            for (i, v) in self.videos.iter_mut().enumerate() {
                if let Err(e) = v.refresh(gfx, now) {
                    failed = Some((i, e));
                }
            }
            // A broken embedded video keeps its last frame; the rest of the scene goes on.
            if let Some((i, e)) = failed {
                crate::warn!("scene '{}': video texture stopped: {e}", self.title);
                self.videos.remove(i);
            }
        }
        let mut parallax_changed = false;
        if self.desc.camera_parallax {
            let dt = now
                .saturating_duration_since(self.last_update)
                .as_secs_f32();
            self.last_update = now;
            let mut p = windows::Win32::Foundation::POINT::default();
            if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) }.is_ok() {
                let target = (p.x as f32, p.y as f32);
                let cur = self.cursor.get_or_insert(target);
                // Exponential follow with WE's "parallax delay" as the time constant.
                let k = 1.0 - (-dt / self.desc.parallax_delay.max(0.01)).exp();
                let (nx, ny) = (
                    cur.0 + (target.0 - cur.0) * k,
                    cur.1 + (target.1 - cur.1) * k,
                );
                if (nx - cur.0).abs() > 0.05 || (ny - cur.1).abs() > 0.05 {
                    parallax_changed = true;
                }
                *cur = (nx, ny);
            }
        }
        if !self.particles.is_empty() && now >= self.next {
            let dt = now.saturating_duration_since(self.last_step).as_secs_f32();
            self.last_step = now;
            let mut cur = windows::Win32::Foundation::POINT::default();
            let have_cursor =
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cur) }.is_ok();
            for pl in &mut self.particles {
                let mut cps: [Option<[f32; 3]>; 8] = [None; 8];
                if pl.wants_mouse && have_cursor {
                    if let Some((m, [l, t, r, b])) = pl.last_m {
                        if r > l && b > t {
                            let x = (cur.x - l) as f32 / (r - l) as f32 * 2.0 - 1.0;
                            let y = 1.0 - (cur.y - t) as f32 / (b - t) as f32 * 2.0;
                            if let Some(inv) = m.inverse() {
                                let (lx, ly) = inv.apply(x, y);
                                cps = [Some([lx, ly, 0.0]); 8];
                            }
                        }
                    }
                }
                pl.sim.step(dt, &cps);
            }
        }
        if !self.animated {
            if now >= self.next {
                self.next = now + self.frame_interval;
            }
            return Ok(parallax_changed);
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
        ((self.animated || self.desc.camera_parallax) && self.playing).then_some(self.next)
    }

    fn draw(&mut self, gfx: &Gfx, t: &DrawTarget) {
        self.effects.next_frame();
        // Timeline keyframe animations (origin/scale/angles/alpha).
        if self.has_anims {
            for l in &mut self.desc.layers {
                for a in &l.anims {
                    let v = a.eval(t.time);
                    match a.prop {
                        AnimProp::Origin => l.origin = v,
                        AnimProp::Scale => l.scale = v,
                        AnimProp::Angles => l.angles = v,
                        AnimProp::Alpha => l.alpha = v[0],
                    }
                }
            }
        }
        let time = self.clock.elapsed(Instant::now()).as_secs_f32();
        let to_ndc = self.scene_to_ndc(t);
        let (sx, sy) = self.camera_offset(time);
        let to_ndc = to_ndc.mul(&Affine::translate(sx, sy));
        let parallax = self.parallax_offset(t);
        // Clear colour over the scene rectangle.
        let c = self.desc.clear;
        let mut cb = Self::quad_for(
            &to_ndc.mul(&Affine::translate(
                self.desc.width / 2.0,
                self.desc.height / 2.0,
            )),
            self.desc.width,
            self.desc.height,
        );
        cb.tint = [c[0], c[1], c[2], 1.0];
        gfx.set_blend(Blend::Opaque);
        gfx.draw_quad(
            &cb,
            Pixel::Rgba,
            &[Some(self.white.clone())],
            &gfx.sampler_linear,
        );

        let drawable: Vec<usize> = self
            .desc
            .layers
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                l.visible && (l.kind != LayerKind::Compose || self.effects.has_layer(l.id))
            })
            .map(|(i, _)| i)
            .collect();
        // One frame copy shared by consecutive REFRACT particle layers (re-taken after any other
        // layer draws): a scene with 100+ refracting systems would otherwise copy the frame 100+ times.
        let mut refract_copy: Option<
            windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView,
        > = None;
        for i in drawable {
            let l = &self.desc.layers[i];
            if l.kind != LayerKind::Particle {
                refract_copy = None;
            }
            let mut world = self.desc.world(i);
            if let Some((px, py)) = parallax {
                world = Affine::translate(px * l.parallax_depth[0], py * l.parallax_depth[1])
                    .mul(&world);
            }
            let m = to_ndc.mul(&world);
            let (srv, uv, w, h) = match l.kind {
                LayerKind::Solid => (
                    self.white.clone(),
                    [0.0, 0.0, 1.0, 1.0],
                    l.size[0],
                    l.size[1],
                ),
                LayerKind::Image => {
                    let Some(Some(gt)) = l.texture.as_ref().and_then(|n| self.textures.get(n))
                    else {
                        continue;
                    };
                    let (img, uv) = gt.frame_at(time);
                    let (w, h) = if l.size[0] > 0.0 {
                        (l.size[0], l.size[1])
                    } else {
                        (gt.width as f32, gt.height as f32)
                    };
                    (gt.srvs[img].clone(), uv, w, h)
                }
                LayerKind::Particle => {
                    let m = to_ndc.mul(&world);
                    let b = l.brightness;
                    let tint = [
                        l.color[0] * b,
                        l.color[1] * b,
                        l.color[2] * b,
                        l.alpha.clamp(0.0, 1.0),
                    ];
                    let id = l.id;
                    if let (Some(pg), Some(pl)) = (
                        self.particle_gpu.as_ref(),
                        self.particles.iter_mut().find(|p| p.id == id),
                    ) {
                        let (cx, cy) = to_ndc.apply(self.desc.width / 2.0, self.desc.height / 2.0);
                        let persp = super::particle_gpu::Perspective::new(
                            self.desc.height,
                            self.desc.fov,
                            l.origin[2],
                            l.scale[2],
                            [cx, cy],
                        );
                        // REFRACT particles need the frame drawn so far (one copy, only for them).
                        let screen = if pl.node.needs_screen() {
                            if refract_copy.is_none() {
                                refract_copy = self.effects.copy_screen(gfx, t);
                                gfx.bind_target(t.rtv, t.w, t.h);
                            }
                            refract_copy.clone()
                        } else {
                            None
                        };
                        let (sw, sh) = target_size(t);
                        pl.node.draw(
                            gfx,
                            pg,
                            &self.white,
                            &pl.sim,
                            &m,
                            tint,
                            &persp,
                            screen.as_ref().map(|s| (s, sw, sh)),
                        );
                        pl.last_m = Some((m, t.screen));
                    }
                    continue;
                }
                LayerKind::Compose => {
                    // Effects applied to whatever is already drawn underneath this layer.
                    let (w, h) = if l.size[0] > 0.0 {
                        (l.size[0], l.size[1])
                    } else {
                        (self.desc.width, self.desc.height)
                    };
                    let (mut w, mut h, mut m) = (w, h, m);
                    if l.origin[0] == 0.0 && l.origin[1] == 0.0 && l.parent.is_none() {
                        // fullscreenlayer: covers the whole scene regardless of origin.
                        w = self.desc.width;
                        h = self.desc.height;
                        m = to_ndc.mul(&Affine::translate(w / 2.0, h / 2.0));
                    }
                    let Some(screen) = self.effects.copy_screen(gfx, t) else {
                        continue;
                    };
                    gfx.bind_target(t.rtv, t.w, t.h);
                    let (x0, y0) = m.apply(-w / 2.0, h / 2.0);
                    let (x1, y1) = m.apply(w / 2.0, -h / 2.0);
                    let uv = [
                        (x0 + 1.0) / 2.0,
                        (1.0 - y0) / 2.0,
                        (x1 + 1.0) / 2.0,
                        (1.0 - y1) / 2.0,
                    ];
                    let tint = [1.0, 1.0, 1.0, l.alpha.clamp(0.0, 1.0)];
                    self.effects.draw_layer(
                        gfx,
                        l.id,
                        &screen,
                        uv,
                        &m,
                        w,
                        h,
                        tint,
                        Blend::Alpha,
                        0,
                        time,
                        t,
                    );
                    continue;
                }
            };
            let b = l.brightness;
            let tint = [
                l.color[0] * b,
                l.color[1] * b,
                l.color[2] * b,
                l.alpha.clamp(0.0, 1.0),
            ];
            if self.effects.has_layer(l.id) {
                self.effects.draw_layer(
                    gfx,
                    l.id,
                    &srv,
                    uv,
                    &m,
                    w,
                    h,
                    tint,
                    Self::blend_of(l.blend),
                    l.color_blend_mode,
                    time,
                    t,
                );
                continue;
            }
            let mut cb = Self::quad_for(&m, w, h);
            cb.uvr = uv;
            cb.tint = tint;
            self.effects.composite(
                gfx,
                t,
                &cb,
                &srv,
                Self::blend_of(l.blend),
                l.color_blend_mode,
            );
        }
        gfx.set_blend(Blend::Opaque);
        let _ = &self.vfs;
    }

    fn trim(&mut self) {
        if !self.playing {
            self.effects.trim();
            for v in &mut self.videos {
                v.player.trim();
            }
        }
    }

    fn set_playing(&mut self, playing: bool, now: Instant) {
        self.playing = playing;
        for v in &mut self.videos {
            v.player.set_playing(playing, now);
        }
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
