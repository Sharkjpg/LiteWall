//! GPU side of particle systems: material/texture resolution and a batched renderer
//! (one dynamic vertex buffer + one draw call per system node).

use super::particles::{Animation, Renderer, Sim, SystemDesc};
use super::render::{texture_path, upload_tex, GpuTex};
use super::scene::Affine;
use super::vfs::Vfs;
use crate::gfx::{compile, werr, Blend, Gfx};
use std::collections::HashMap;
use std::rc::Rc;
use windows::core::PCSTR;
use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Vertex {
    pos: [f32; 2],
    uv: [f32; 2],
    color: [f32; 4],
}

/// Shared pipeline objects (one per scene).
/// The scene's perspective camera, for particle systems flagged as 3D.
/// WE places the camera so that the z = 0 plane matches the 2D (orthographic) view exactly.
#[derive(Clone, Copy, Debug)]
pub struct Perspective {
    /// Camera distance from the z = 0 plane, in object units: (scene height / 2) / tan(fov / 2).
    pub distance: f32,
    /// World-space z of the particle object's origin and its z scale.
    pub z0: f32,
    pub zscale: f32,
    /// Scene centre (camera axis) in NDC.
    pub center: [f32; 2],
}

impl Perspective {
    pub fn new(scene_height: f32, fov_deg: f32, z0: f32, zscale: f32, center: [f32; 2]) -> Self {
        let distance = (scene_height * 0.5) / (fov_deg.to_radians() * 0.5).tan().max(1e-3);
        Perspective {
            distance,
            z0,
            zscale,
            center,
        }
    }

    /// Screen scale for a particle at local depth `z` (towards the camera = positive), or `None`
    /// when it is behind the near plane.
    pub fn scale(&self, z: f32) -> Option<f32> {
        let depth = self.distance - (self.z0 + z * self.zscale);
        (depth > self.distance * 0.02).then(|| self.distance / depth)
    }
}

pub struct ParticleGpu {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    cb: ID3D11Buffer,
    ib: ID3D11Buffer,
    ib_quads: u32,
}

/// Index buffer capacity in quads (6 u32 indices each).
const IB_QUADS: u32 = super::particles::MAX_PER_SYSTEM;

impl ParticleGpu {
    pub fn new(gfx: &Gfx) -> Result<ParticleGpu, String> {
        let src = include_str!("../gfx/particle.hlsl");
        let vsb = compile(src, "particle.hlsl", "vs_particle", "vs_4_0")?;
        let psb = compile(src, "particle.hlsl", "ps_particle", "ps_4_0")?;
        unsafe {
            let mut vs = None;
            gfx.device
                .CreateVertexShader(&vsb, None, Some(&mut vs))
                .map_err(werr("CreateVertexShader(particle)"))?;
            let mut ps = None;
            gfx.device
                .CreatePixelShader(&psb, None, Some(&mut ps))
                .map_err(werr("CreatePixelShader(particle)"))?;
            let elems = [
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"POSITION\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 8,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"COLOR\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 16,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let mut layout = None;
            gfx.device
                .CreateInputLayout(&elems, &vsb, Some(&mut layout))
                .map_err(werr("CreateInputLayout(particle)"))?;
            let cbd = D3D11_BUFFER_DESC {
                ByteWidth: 32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cb = None;
            gfx.device
                .CreateBuffer(&cbd, None, Some(&mut cb))
                .map_err(werr("CreateBuffer(particle cb)"))?;
            let mut idx: Vec<u32> = Vec::with_capacity(IB_QUADS as usize * 6);
            for q in 0..IB_QUADS {
                let b = q * 4;
                idx.extend_from_slice(&[b, b + 1, b + 2, b + 2, b + 1, b + 3]);
            }
            let ibd = D3D11_BUFFER_DESC {
                ByteWidth: (idx.len() * 4) as u32,
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
                ..Default::default()
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: idx.as_ptr() as *const _,
                SysMemPitch: 0,
                SysMemSlicePitch: 0,
            };
            let mut ib = None;
            gfx.device
                .CreateBuffer(&ibd, Some(&init), Some(&mut ib))
                .map_err(werr("CreateBuffer(particle ib)"))?;
            Ok(ParticleGpu {
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                layout: layout.unwrap(),
                cb: cb.unwrap(),
                ib: ib.unwrap(),
                ib_quads: IB_QUADS,
            })
        }
    }
}

/// Render state for one system node (mirrors `SystemDesc::children`).
pub struct RenderNode {
    tex: Option<Rc<GpuTex>>,
    blend: Blend,
    overbright: f32,
    /// Material uses the REFRACT combo: multiply by the frame behind the particle.
    refract: bool,
    /// Custom shaders that recolour particles as mix(color1, color2, particle.r) with alpha * 0.5
    /// (WE's "user colour blend" particle shader, e.g. Shimmering Particles).
    user_colors: Option<([f32; 3], [f32; 3])>,
    vb: Option<(ID3D11Buffer, u32)>,
    verts: Vec<Vertex>,
    children: Vec<RenderNode>,
}

impl RenderNode {
    pub fn gpu_usage(
        &self,
        l: &mut crate::vram::Ledger,
        seen: &mut std::collections::HashSet<usize>,
    ) {
        if let Some(t) = &self.tex {
            for srv in &t.srvs {
                super::render::ledger_srv(l, seen, "particle textures", srv);
            }
        }
        if let Some((_, cap)) = &self.vb {
            l.add(
                "particle vertex buffers",
                *cap as u64 * std::mem::size_of::<Vertex>() as u64,
            );
        }
        for c in &self.children {
            c.gpu_usage(l, seen);
        }
    }
}

fn material_user_colors(
    vfs: &Vfs,
    desc: &SystemDesc,
    props: &serde_json::Map<String, serde_json::Value>,
) -> Option<([f32; 3], [f32; 3])> {
    let mp = desc.material.as_ref().and_then(|m| vfs.read_json(m).ok())?;
    let pass = mp
        .get("passes")
        .and_then(|p| p.as_array())
        .and_then(|a| a.first())?
        .clone();
    let uc = pass
        .get("combos")
        .and_then(|c| c.get("USERCOLORBLEND"))
        .and_then(super::scene::f32_of)
        .unwrap_or(0.0);
    if uc == 0.0 {
        return None;
    }
    let vals = super::effects::user_shader_values(&pass, props);
    let c = |k: &str| super::scene::vecn(vals.get(k), [1.0; 3]);
    Some((c("color1"), c("color2")))
}

fn material_refracts(vfs: &Vfs, desc: &SystemDesc) -> bool {
    let Some(mp) = &desc.material else {
        return false;
    };
    let Ok(m) = vfs.read_json(mp) else {
        return false;
    };
    m.get("passes")
        .and_then(|p| p.as_array())
        .and_then(|a| a.first())
        .and_then(|p| p.get("combos"))
        .and_then(|c| c.get("REFRACT"))
        .and_then(super::scene::f32_of)
        .is_some_and(|v| v != 0.0)
}

fn material_of(vfs: &Vfs, desc: &SystemDesc) -> (Option<String>, Blend, f32, String) {
    let none = (None, Blend::Additive, 1.0, "genericparticle".to_string());
    let Some(mp) = &desc.material else {
        return none;
    };
    let Ok(m) = vfs.read_json(mp) else {
        return none;
    };
    let Some(pass) = m
        .get("passes")
        .and_then(|p| p.as_array())
        .and_then(|a| a.first())
    else {
        return none;
    };
    let shader = pass
        .get("shader")
        .and_then(|s| s.as_str())
        .unwrap_or("genericparticle")
        .to_string();
    let tex = pass
        .get("textures")
        .and_then(|t| t.as_array())
        .and_then(|a| a.first())
        .and_then(|t| t.as_str())
        .map(String::from);
    let blend = match pass
        .get("blending")
        .and_then(|b| b.as_str())
        .unwrap_or("additive")
    {
        "additive" => Blend::Additive,
        _ => Blend::Alpha,
    };
    let consts = pass.get("constantshadervalues");
    let ob = consts
        .and_then(|c| {
            c.get("ui_editor_properties_overbright")
                .or_else(|| c.get("overbright"))
        })
        .and_then(super::scene::f32_of)
        .unwrap_or(1.0);
    (tex, blend, ob, shader)
}

impl RenderNode {
    pub fn build(
        gfx: &Gfx,
        vfs: &Vfs,
        desc: &SystemDesc,
        cache: &mut HashMap<String, Option<Rc<GpuTex>>>,
        warnings: &mut Vec<String>,
        props: &serde_json::Map<String, serde_json::Value>,
    ) -> RenderNode {
        let (tex_name, blend, overbright, shader) = material_of(vfs, desc);
        if shader != "genericparticle" {
            warnings.push(format!("particle material uses custom shader '{shader}': drawn with the generic particle shader (colours may differ)"));
        }
        let tex = tex_name.and_then(|n| {
            cache
                .entry(n.clone())
                .or_insert_with(|| {
                    let path = texture_path(&n);
                    match vfs
                        .read(&path)
                        .ok_or_else(|| format!("missing {path}"))
                        .and_then(|b| super::tex::parse(&b))
                        .and_then(|t| upload_tex(gfx, &t))
                    {
                        Ok(t) => Some(Rc::new(t)),
                        Err(e) => {
                            warnings.push(format!("particle texture {n}: {e}"));
                            None
                        }
                    }
                })
                .clone()
        });
        let children = desc
            .children
            .iter()
            .map(|c| RenderNode::build(gfx, vfs, &c.desc, cache, warnings, props))
            .collect();
        let refract = material_refracts(vfs, desc);
        let user_colors = if shader != "genericparticle" {
            material_user_colors(vfs, desc, props)
        } else {
            None
        };
        RenderNode {
            tex,
            blend,
            overbright,
            refract,
            user_colors,
            vb: None,
            verts: Vec::new(),
            children,
        }
    }

    /// True if this node or a child needs a copy of the frame (REFRACT materials).
    pub fn needs_screen(&self) -> bool {
        self.refract || self.children.iter().any(|c| c.needs_screen())
    }

    /// Draw `sim` (and its children) with the object→NDC transform `m`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        gfx: &Gfx,
        pg: &ParticleGpu,
        white: &ID3D11ShaderResourceView,
        sim: &Sim,
        m: &Affine,
        tint: [f32; 4],
        persp: &Perspective,
        screen: Option<(&ID3D11ShaderResourceView, u32, u32)>,
    ) {
        self.build_vertices(sim, m, tint, persp);
        let n = (self.verts.len() / 4) as u32;
        if n > 0 {
            self.upload_and_draw(gfx, pg, white, n.min(pg.ib_quads), screen);
        }
        for (node, child) in self.children.iter_mut().zip(sim.children()) {
            node.draw(gfx, pg, white, child, m, tint, persp, screen);
        }
    }

    fn build_vertices(&mut self, sim: &Sim, m: &Affine, tint: [f32; 4], persp: &Perspective) {
        self.verts.clear();
        let tex = self.tex.as_deref();
        let nframes = tex.map_or(0, |t| t.frames.len());
        let desc = &sim.desc;
        for p in &sim.particles {
            // Perspective particles: scale about the camera axis by d / (d - z); drop the ones at
            // or behind the near plane (WE culls them too).
            let s = if desc.perspective {
                match persp.scale(p.pos[2]) {
                    Some(s) => s,
                    None => continue,
                }
            } else {
                1.0
            };
            let a = p.alpha * tint[3];
            if a <= 0.002 || p.size <= 0.0 {
                continue;
            }
            let color = match self.user_colors {
                Some((c1, c2)) => {
                    let r = p.color[0];
                    let mix = |i: usize| c1[i] + (c2[i] - c1[i]) * r;
                    [
                        mix(0) * tint[0],
                        mix(1) * tint[1],
                        mix(2) * tint[2],
                        a * 0.5,
                    ]
                }
                None => [
                    p.color[0] * tint[0],
                    p.color[1] * tint[1],
                    p.color[2] * tint[2],
                    a,
                ],
            };
            let uv = match tex {
                Some(t) if nframes > 0 => {
                    let (_, uv) = match desc.animation {
                        Animation::RandomFrame => {
                            let f = &t.frames[(super::particles::hash01(p.seed, 99)
                                * nframes as f32)
                                as usize
                                % nframes];
                            (f.image, f.uv)
                        }
                        Animation::Sequence => t.frame_at(p.age * desc.sequence_multiplier),
                        Animation::Lifetime => {
                            let f =
                                &t.frames[((p.age / p.life) * nframes as f32) as usize % nframes];
                            (f.image, f.uv)
                        }
                    };
                    uv
                }
                Some(t) => t.uv,
                None => [0.0, 0.0, 1.0, 1.0],
            };
            let h = p.size * 0.5;
            // Local quad: corners (c = 0/1) → offsets, rotated by the particle's z angle.
            let (ax, ay, bx, by) = match desc.renderer {
                Renderer::Sprite => {
                    let (s, c) = p.rot[2].sin_cos();
                    (c * h, s * h, -s * h, c * h)
                }
                Renderer::Trail { length, min, max } => {
                    let sp = (p.vel[0] * p.vel[0] + p.vel[1] * p.vel[1]).sqrt();
                    let (dx, dy) = if sp > 1e-3 {
                        (p.vel[0] / sp, p.vel[1] / sp)
                    } else {
                        (0.0, 1.0)
                    };
                    let l = (sp * length).clamp(min.max(h), max.max(h)) * 0.5;
                    // a = width axis, b = along velocity
                    (-dy * h, dx * h, dx * l, dy * l)
                }
            };
            let (cx, cy) = match desc.renderer {
                Renderer::Sprite => (p.pos[0], p.pos[1]),
                Renderer::Trail { .. } => (p.pos[0] - bx, p.pos[1] - by), // tail trails behind
            };
            // TL, TR, BL, BR in uv space (v down) ↔ local (+b is "up")
            for (sx, sy, u, v) in [
                (-1.0, 1.0, uv[0], uv[1]),
                (1.0, 1.0, uv[2], uv[1]),
                (-1.0, -1.0, uv[0], uv[3]),
                (1.0, -1.0, uv[2], uv[3]),
            ] {
                let lx = cx + ax * sx + bx * sy;
                let ly = cy + ay * sx + by * sy;
                let (x, y) = m.apply(lx, ly);
                let (x, y) = if s != 1.0 {
                    (
                        persp.center[0] + (x - persp.center[0]) * s,
                        persp.center[1] + (y - persp.center[1]) * s,
                    )
                } else {
                    (x, y)
                };
                self.verts.push(Vertex {
                    pos: [x, y],
                    uv: [u, v],
                    color,
                });
            }
        }
    }

    fn upload_and_draw(
        &mut self,
        gfx: &Gfx,
        pg: &ParticleGpu,
        white: &ID3D11ShaderResourceView,
        quads: u32,
        screen: Option<(&ID3D11ShaderResourceView, u32, u32)>,
    ) {
        let need = quads * 4;
        if self.vb.as_ref().is_none_or(|(_, cap)| *cap < need) {
            let cap = need.next_power_of_two().max(256);
            let d = D3D11_BUFFER_DESC {
                ByteWidth: cap * std::mem::size_of::<Vertex>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut b = None;
            if unsafe { gfx.device.CreateBuffer(&d, None, Some(&mut b)) }.is_err() {
                return;
            }
            self.vb = Some((b.unwrap(), cap));
        }
        let (vb, _) = self.vb.as_ref().unwrap();
        let alpha_mask = self.tex.as_ref().is_some_and(|t| t.alpha_mask);
        let refract = self.refract.then_some(screen).flatten();
        let (iw, ih) = refract.map_or((0.0, 0.0), |(_, w, h)| {
            (1.0 / w.max(1) as f32, 1.0 / h.max(1) as f32)
        });
        let cbv: [f32; 8] = [
            if alpha_mask { 1.0 } else { 0.0 },
            self.overbright,
            if refract.is_some() { 1.0 } else { 0.0 },
            0.0,
            iw,
            ih,
            0.0,
            0.0,
        ];
        unsafe {
            let mut mp = D3D11_MAPPED_SUBRESOURCE::default();
            if gfx
                .ctx
                .Map(vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mp))
                .is_err()
            {
                return;
            }
            std::ptr::copy_nonoverlapping(
                self.verts.as_ptr(),
                mp.pData as *mut Vertex,
                need as usize,
            );
            gfx.ctx.Unmap(vb, 0);
            if gfx
                .ctx
                .Map(&pg.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mp))
                .is_ok()
            {
                std::ptr::copy_nonoverlapping(cbv.as_ptr(), mp.pData as *mut f32, 8);
                gfx.ctx.Unmap(&pg.cb, 0);
            }
            let srv = self
                .tex
                .as_ref()
                .map(|t| t.srvs[0].clone())
                .unwrap_or_else(|| white.clone());
            gfx.set_blend(self.blend);
            gfx.ctx.IASetInputLayout(&pg.layout);
            gfx.ctx
                .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let stride = std::mem::size_of::<Vertex>() as u32;
            let offset = 0u32;
            gfx.ctx
                .IASetVertexBuffers(0, 1, Some(&Some(vb.clone())), Some(&stride), Some(&offset));
            gfx.ctx.IASetIndexBuffer(&pg.ib, DXGI_FORMAT_R32_UINT, 0);
            gfx.ctx.VSSetShader(&pg.vs, None);
            gfx.ctx.PSSetShader(&pg.ps, None);
            gfx.ctx
                .PSSetConstantBuffers(0, Some(&[Some(pg.cb.clone())]));
            gfx.ctx
                .PSSetShaderResources(0, Some(&[Some(srv), refract.map(|(s, _, _)| s.clone())]));
            gfx.ctx
                .PSSetSamplers(0, Some(&[Some(gfx.sampler_linear.clone())]));
            gfx.ctx.DrawIndexed(quads * 6, 0, 0);
            // Restore the quad pipeline's expectations (no input layout, strip topology).
            gfx.ctx.IASetInputLayout(None);
            gfx.ctx.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            );
        }
    }
}
