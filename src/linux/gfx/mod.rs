//! Linux renderer core: one OpenGL 3.3 core context (EGL), shared by every monitor surface.
//!
//! The API mirrors the Windows D3D11 `Gfx` closely (render textures, `begin`, `draw_quad`,
//! `set_blend`, `readback_rgba`) so the shared code and the Linux copies of the scene renderer
//! read like their Windows counterparts.
//!
//! Orientation: every render target is an FBO texture laid out like D3D (row 0 = top). Vertex
//! shaders negate clip-space y, so `gl_FragCoord` matches D3D's `SV_Position` and texture `v`
//! runs top to bottom exactly as on Windows. Window surfaces get the finished frame with one
//! flipped blit ([`Gfx::present`]).

#[path = "../../gfx/fit.rs"]
pub mod fit;

use glow::HasContext;
use khronos_egl as egl;
use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;

pub type Result<T> = std::result::Result<T, String>;
pub type Egl = egl::DynamicInstance<egl::EGL1_5>;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct QuadCB {
    pub m0: [f32; 4],
    pub m1: [f32; 4],
    pub uvr: [f32; 4],
    pub tint: [f32; 4],
    pub yuv: [[f32; 4]; 3],
}

impl Default for QuadCB {
    fn default() -> Self {
        QuadCB {
            m0: [2.0, 0.0, -1.0, 0.0],
            m1: [0.0, -2.0, 1.0, 0.0],
            uvr: [0.0, 0.0, 1.0, 1.0],
            tint: [1.0; 4],
            yuv: [[0.0; 4]; 3],
        }
    }
}

impl QuadCB {
    /// Axis-aligned quad covering the NDC rect (x0,y0)=top-left .. (x1,y1)=bottom-right.
    pub fn with_ndc_rect(mut self, x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        self.m0 = [x1 - x0, 0.0, x0, 0.0];
        self.m1 = [0.0, y1 - y0, y0, 0.0];
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixel {
    Rgba,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blend {
    Opaque,
    Alpha,
    Additive,
}

/// Texture formats (GL internal formats). Named like their DXGI counterparts so shared code
/// that picks a format reads the same on both platforms.
pub type Format = u32;
pub const DXGI_FORMAT_B8G8R8A8_UNORM: Format = glow::RGBA8;
pub const DXGI_FORMAT_R8G8B8A8_UNORM: Format = glow::RGBA8;
pub const DXGI_FORMAT_R16G16B16A16_FLOAT: Format = glow::RGBA16F;

/// A GL texture, deleted when the last reference goes away (like a COM texture + SRV).
pub struct TexObj {
    gl: Rc<glow::Context>,
    pub id: glow::Texture,
    pub w: u32,
    pub h: u32,
    pub format: Format,
    pub levels: u32,
}

impl Drop for TexObj {
    fn drop(&mut self) {
        unsafe { self.gl.delete_texture(self.id) };
    }
}

pub type Tex = Rc<TexObj>;
/// Shader resource view = the texture itself in GL.
pub type Srv = Tex;

/// Bytes of a texture as `crate::vram` counts them (GL internal format mapped to DXGI).
pub fn tex2d_bytes(t: &TexObj) -> u64 {
    let dxgi = match t.format {
        glow::RGBA16F => 10,
        glow::RG16F => 34,
        glow::RG8 => 49,
        glow::R16F => 54,
        glow::R8 => 61,
        glow::COMPRESSED_RGB_S3TC_DXT1_EXT | glow::COMPRESSED_RGBA_S3TC_DXT1_EXT => 71,
        glow::COMPRESSED_RGBA_S3TC_DXT3_EXT => 74,
        glow::COMPRESSED_RGBA_S3TC_DXT5_EXT => 77,
        _ => 28,
    };
    crate::vram::tex_bytes(dxgi, t.w, t.h, t.levels, 1)
}

/// A framebuffer with one colour texture (render target view).
pub struct RtObj {
    gl: Rc<glow::Context>,
    pub fbo: glow::Framebuffer,
    pub tex: Tex,
}

impl Drop for RtObj {
    fn drop(&mut self) {
        unsafe { self.gl.delete_framebuffer(self.fbo) };
    }
}

impl RtObj {
    pub fn width(&self) -> u32 {
        self.tex.w
    }
    pub fn height(&self) -> u32 {
        self.tex.h
    }
}

pub type Rtv = Rc<RtObj>;
pub type Sampler = glow::Sampler;

/// Where the EGL display comes from.
#[derive(Clone, Copy, Debug)]
pub enum Native {
    /// No windows: offscreen rendering only (CLI checks, tests, snapshots).
    Headless,
    /// Xlib `Display*`.
    X11(*mut c_void),
    /// `wl_display*`.
    Wayland(*mut c_void),
}

const PLATFORM_X11_KHR: egl::Enum = 0x31D5;
const PLATFORM_WAYLAND_KHR: egl::Enum = 0x31D8;
const PLATFORM_SURFACELESS_MESA: egl::Enum = 0x31DD;

struct QuadProg {
    prog: glow::Program,
    m0: Option<glow::UniformLocation>,
    m1: Option<glow::UniformLocation>,
    uvr: Option<glow::UniformLocation>,
    tint: Option<glow::UniformLocation>,
    p0: Option<glow::UniformLocation>,
}

pub struct Gfx {
    pub egl: Rc<Egl>,
    pub display: egl::Display,
    pub config: egl::Config,
    pub context: egl::Context,
    pub gl: Rc<glow::Context>,
    /// The native display the EGL display was created from.
    pub native: Native,
    pub adapter_name: String,
    /// The renderer is a CPU rasterizer (llvmpipe & co.). Only allowed when asked for.
    pub software: bool,
    pub sampler_linear: Sampler,
    pub sampler_wrap: Sampler,
    vao: glow::VertexArray,
    rgba: QuadProg,
    blend: QuadProg,
    has_s3tc: bool,
    has_copy_image: bool,
    current: Cell<Option<egl::Surface>>,
}

pub fn software_allowed() -> bool {
    std::env::var("LITEWALL_ALLOW_SOFTWARE")
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false)
}

pub fn is_software_renderer(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "llvmpipe",
        "softpipe",
        "swrast",
        "software rasterizer",
        "lavapipe",
    ]
    .iter()
    .any(|s| n.contains(s))
}

pub fn compile_program(
    gl: &glow::Context,
    name: &str,
    vs: &str,
    fs: &str,
) -> Result<glow::Program> {
    unsafe {
        let prog = gl.create_program()?;
        let mut shaders = Vec::new();
        for (kind, src, label) in [
            (glow::VERTEX_SHADER, vs, "vertex"),
            (glow::FRAGMENT_SHADER, fs, "fragment"),
        ] {
            let s = gl.create_shader(kind)?;
            gl.shader_source(s, src);
            gl.compile_shader(s);
            if !gl.get_shader_compile_status(s) {
                let log = gl.get_shader_info_log(s);
                gl.delete_shader(s);
                for s in shaders {
                    gl.delete_shader(s);
                }
                gl.delete_program(prog);
                dump_shader(name, label, src);
                return Err(format!("compile {name} ({label}): {}", log.trim()));
            }
            gl.attach_shader(prog, s);
            shaders.push(s);
        }
        gl.link_program(prog);
        for s in shaders {
            gl.detach_shader(prog, s);
            gl.delete_shader(s);
        }
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            dump_shader(name, "vertex", vs);
            dump_shader(name, "fragment", fs);
            return Err(format!("link {name}: {}", log.trim()));
        }
        if std::env::var_os("LITEWALL_DUMP_GLSL").is_some() {
            dump_shader(name, "vertex", vs);
            dump_shader(name, "fragment", fs);
        }
        Ok(prog)
    }
}

fn dump_shader(name: &str, stage: &str, src: &str) {
    if let Some(dir) = std::env::var_os("LITEWALL_DUMP_GLSL") {
        let f = std::path::Path::new(&dir).join(format!(
            "{}.{}.glsl",
            name.replace(['/', '\\'], "_"),
            &stage[..4]
        ));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(f, src);
    }
}

const QUAD_VS: &str = r#"#version 330 core
uniform vec4 m0;
uniform vec4 m1;
uniform vec4 uvr;
out vec2 v_uv;
void main() {
    // Triangle strip: (0,0) (1,0) (0,1) (1,1); c=(0,0) is the top-left texel.
    vec2 c = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    gl_Position = vec4(m0.x * c.x + m0.y * c.y + m0.z, -(m1.x * c.x + m1.y * c.y + m1.z), 0.0, 1.0);
    v_uv = mix(uvr.xy, uvr.zw, c);
}
"#;

const RGBA_FS: &str = r#"#version 330 core
uniform sampler2D t0;
uniform vec4 tint;
in vec2 v_uv;
out vec4 o_color;
void main() {
    o_color = texture(t0, v_uv) * tint;
}
"#;

const BLEND_FS: &str = include_str!("blend.glsl");

fn quad_prog(gl: &glow::Context, name: &str, fs: &str) -> Result<QuadProg> {
    let prog = compile_program(gl, name, QUAD_VS, fs)?;
    unsafe {
        gl.use_program(Some(prog));
        for (i, s) in ["t0", "t1"].iter().enumerate() {
            if let Some(l) = gl.get_uniform_location(prog, s) {
                gl.uniform_1_i32(Some(&l), i as i32);
            }
        }
        Ok(QuadProg {
            prog,
            m0: gl.get_uniform_location(prog, "m0"),
            m1: gl.get_uniform_location(prog, "m1"),
            uvr: gl.get_uniform_location(prog, "uvr"),
            tint: gl.get_uniform_location(prog, "tint"),
            p0: gl.get_uniform_location(prog, "p0"),
        })
    }
}

fn egl_err(ctx: &str) -> impl Fn(egl::Error) -> String + '_ {
    move |e| format!("{ctx}: {e}")
}

impl Gfx {
    /// Offscreen device (no windows).
    pub fn new() -> Result<Gfx> {
        Gfx::with_native(Native::Headless)
    }

    pub fn with_native(native: Native) -> Result<Gfx> {
        let egl = unsafe { Egl::load_required() }.map_err(|e| {
            format!("cannot load libEGL (install libegl1 / Mesa or your GPU driver's EGL): {e}")
        })?;
        let egl = Rc::new(egl);
        let display = unsafe {
            match native {
                Native::X11(d) => {
                    egl.get_platform_display(PLATFORM_X11_KHR, d, &[egl::ATTRIB_NONE])
                }
                Native::Wayland(d) => {
                    egl.get_platform_display(PLATFORM_WAYLAND_KHR, d, &[egl::ATTRIB_NONE])
                }
                Native::Headless => egl
                    .get_platform_display(
                        PLATFORM_SURFACELESS_MESA,
                        egl::DEFAULT_DISPLAY,
                        &[egl::ATTRIB_NONE],
                    )
                    .or_else(|_| {
                        egl.get_display(egl::DEFAULT_DISPLAY)
                            .ok_or(egl::Error::BadDisplay)
                    }),
            }
        }
        .map_err(egl_err("eglGetPlatformDisplay"))?;
        egl.initialize(display).map_err(egl_err("eglInitialize"))?;
        egl.bind_api(egl::OPENGL_API)
            .map_err(egl_err("eglBindAPI(OpenGL)"))?;
        let surface_bit = match native {
            Native::Headless => egl::PBUFFER_BIT,
            _ => egl::WINDOW_BIT,
        };
        let attrs = [
            egl::SURFACE_TYPE,
            surface_bit,
            egl::RENDERABLE_TYPE,
            egl::OPENGL_BIT,
            egl::RED_SIZE,
            8,
            egl::GREEN_SIZE,
            8,
            egl::BLUE_SIZE,
            8,
            egl::NONE,
        ];
        let config = egl
            .choose_first_config(display, &attrs)
            .map_err(egl_err("eglChooseConfig"))?
            .or_else(|| {
                // Surfaceless platforms may expose configs without PBUFFER_BIT.
                let a = [egl::RENDERABLE_TYPE, egl::OPENGL_BIT, egl::NONE];
                egl.choose_first_config(display, &a).ok().flatten()
            })
            .ok_or("no EGL config with OpenGL support")?;
        let ctx_attrs = [
            egl::CONTEXT_MAJOR_VERSION,
            3,
            egl::CONTEXT_MINOR_VERSION,
            3,
            egl::CONTEXT_OPENGL_PROFILE_MASK,
            egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
            egl::NONE,
        ];
        let context = egl
            .create_context(display, config, None, &ctx_attrs)
            .map_err(egl_err("eglCreateContext(OpenGL 3.3 core)"))?;
        egl.make_current(display, None, None, Some(context))
            .map_err(egl_err("eglMakeCurrent(surfaceless)"))?;
        let gl = unsafe {
            glow::Context::from_loader_function(|s| {
                egl.get_proc_address(s)
                    .map_or(std::ptr::null(), |p| p as *const c_void)
            })
        };
        let gl = Rc::new(gl);
        let (renderer, version, exts) = unsafe {
            (
                gl.get_parameter_string(glow::RENDERER),
                gl.get_parameter_string(glow::VERSION),
                gl.supported_extensions().clone(),
            )
        };
        let software = is_software_renderer(&renderer);
        if software && !software_allowed() {
            return Err(format!(
                "OpenGL renderer '{renderer}' is a software rasterizer; refusing (set LITEWALL_ALLOW_SOFTWARE=1 to allow)"
            ));
        }
        crate::info!("gfx: {renderer} | OpenGL {version}");
        let has_s3tc = exts.contains("GL_EXT_texture_compression_s3tc");
        let has_copy_image = exts.contains("GL_ARB_copy_image")
            || gl.version().major >= 4 && gl.version().minor >= 3;
        unsafe {
            let vao = gl.create_vertex_array()?;
            let mk_sampler = |wrap: i32| -> Result<Sampler> {
                let s = gl.create_sampler()?;
                gl.sampler_parameter_i32(
                    s,
                    glow::TEXTURE_MIN_FILTER,
                    glow::LINEAR_MIPMAP_LINEAR as i32,
                );
                gl.sampler_parameter_i32(s, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                gl.sampler_parameter_i32(s, glow::TEXTURE_WRAP_S, wrap);
                gl.sampler_parameter_i32(s, glow::TEXTURE_WRAP_T, wrap);
                Ok(s)
            };
            let sampler_linear = mk_sampler(glow::CLAMP_TO_EDGE as i32)?;
            let sampler_wrap = mk_sampler(glow::REPEAT as i32)?;
            let rgba = quad_prog(&gl, "core_rgba", RGBA_FS)?;
            let blend = quad_prog(&gl, "core_blend", BLEND_FS)?;
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::FRAMEBUFFER_SRGB);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            Ok(Gfx {
                egl,
                display,
                config,
                context,
                gl,
                native,
                adapter_name: renderer,
                software,
                sampler_linear,
                sampler_wrap,
                vao,
                rgba,
                blend,
                has_s3tc,
                has_copy_image,
                current: Cell::new(None),
            })
        }
    }

    /// Free cached driver memory where possible.
    pub fn trim(&self) {
        unsafe { self.gl.flush() };
    }

    pub fn has_s3tc(&self) -> bool {
        self.has_s3tc
    }

    /// The X visual EGL renders with (X11 windows must be created with it).
    pub fn native_visual_id(&self) -> Option<u32> {
        self.egl
            .get_config_attrib(self.display, self.config, egl::NATIVE_VISUAL_ID)
            .ok()
            .filter(|v| *v > 0)
            .map(|v| v as u32)
    }

    /// Create an EGL window surface for a native window (`Window` XID or `wl_egl_window*`).
    ///
    /// # Safety
    /// `native_window` must be a live native window of this EGL display's platform: EGL
    /// dereferences a `wl_egl_window*` without being able to check it.
    pub unsafe fn create_window_surface(&self, native_window: *mut c_void) -> Result<egl::Surface> {
        let s = unsafe {
            self.egl
                .create_window_surface(self.display, self.config, native_window, None)
        }
        .map_err(egl_err("eglCreateWindowSurface"))?;
        // Never block in SwapBuffers: the daemon paces presents itself, and one surface
        // waiting for vblank must not delay the others.
        if self.make_current(Some(s)).is_ok() {
            let _ = self.egl.swap_interval(self.display, 0);
        }
        Ok(s)
    }

    pub fn destroy_surface(&self, s: egl::Surface) {
        if self.current.get() == Some(s) {
            let _ = self.make_current(None);
        }
        let _ = self.egl.destroy_surface(self.display, s);
    }

    pub fn make_current(&self, s: Option<egl::Surface>) -> Result<()> {
        if self.current.get() == s {
            return Ok(());
        }
        self.egl
            .make_current(self.display, s, s, Some(self.context))
            .map_err(egl_err("eglMakeCurrent"))?;
        self.current.set(s);
        Ok(())
    }

    /// Copy a finished frame to a window surface (flipping to GL's bottom-up window origin)
    /// and swap.
    pub fn present(&self, rt: &RtObj, s: egl::Surface, w: u32, h: u32) -> Result<()> {
        self.make_current(Some(s))?;
        unsafe {
            let gl = &self.gl;
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(rt.fbo));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, None);
            gl.viewport(0, 0, w as i32, h as i32);
            gl.blit_framebuffer(
                0,
                0,
                rt.width() as i32,
                rt.height() as i32,
                0,
                h as i32,
                w as i32,
                0,
                glow::COLOR_BUFFER_BIT,
                if rt.width() == w && rt.height() == h {
                    glow::NEAREST
                } else {
                    glow::LINEAR
                },
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        self.egl
            .swap_buffers(self.display, s)
            .map_err(egl_err("eglSwapBuffers"))
    }

    fn bind_common(&self, rtv: &RtObj, w: u32, h: u32) {
        unsafe {
            let gl = &self.gl;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(rtv.fbo));
            gl.viewport(0, 0, w as i32, h as i32);
            gl.bind_vertex_array(Some(self.vao));
        }
    }

    pub fn begin(&self, rtv: &RtObj, w: u32, h: u32, clear: [f32; 4]) {
        self.bind_common(rtv, w, h);
        unsafe {
            self.gl.disable(glow::BLEND);
            self.gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }

    /// Bind a render target + viewport without clearing (resume drawing after offscreen passes).
    pub fn bind_target(&self, rtv: &RtObj, w: u32, h: u32) {
        self.bind_common(rtv, w, h);
    }

    /// Clear the bound target.
    pub fn clear(&self, rgba: [f32; 4]) {
        unsafe {
            self.gl.clear_color(rgba[0], rgba[1], rgba[2], rgba[3]);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }

    pub fn set_blend(&self, b: Blend) {
        let gl = &self.gl;
        unsafe {
            match b {
                Blend::Opaque => gl.disable(glow::BLEND),
                Blend::Alpha => {
                    gl.enable(glow::BLEND);
                    gl.blend_equation(glow::FUNC_ADD);
                    gl.blend_func_separate(
                        glow::SRC_ALPHA,
                        glow::ONE_MINUS_SRC_ALPHA,
                        glow::ONE,
                        glow::ONE_MINUS_SRC_ALPHA,
                    );
                }
                Blend::Additive => {
                    gl.enable(glow::BLEND);
                    gl.blend_equation(glow::FUNC_ADD);
                    gl.blend_func_separate(
                        glow::SRC_ALPHA,
                        glow::ONE,
                        glow::ONE,
                        glow::ONE_MINUS_SRC_ALPHA,
                    );
                }
            }
        }
    }

    /// Bind textures and samplers to units 0.. (None = unbind).
    pub fn bind_textures(&self, first: u32, srvs: &[Option<Srv>], sampler: Option<Sampler>) {
        unsafe {
            for (i, t) in srvs.iter().enumerate() {
                let unit = first + i as u32;
                self.gl.active_texture(glow::TEXTURE0 + unit);
                self.gl
                    .bind_texture(glow::TEXTURE_2D, t.as_ref().map(|t| t.id));
                self.gl.bind_sampler(unit, sampler);
            }
            self.gl.active_texture(glow::TEXTURE0);
        }
    }

    fn set_quad_uniforms(&self, p: &QuadProg, cb: &QuadCB) {
        unsafe {
            let gl = &self.gl;
            gl.use_program(Some(p.prog));
            gl.uniform_4_f32_slice(p.m0.as_ref(), &cb.m0);
            gl.uniform_4_f32_slice(p.m1.as_ref(), &cb.m1);
            gl.uniform_4_f32_slice(p.uvr.as_ref(), &cb.uvr);
            gl.uniform_4_f32_slice(p.tint.as_ref(), &cb.tint);
            if p.p0.is_some() {
                gl.uniform_4_f32_slice(p.p0.as_ref(), &cb.yuv[0]);
            }
        }
    }

    /// Draw the full-screen-ish quad (4-vertex strip) with whatever program is bound.
    pub fn draw_strip(&self) {
        unsafe {
            self.gl.bind_vertex_array(Some(self.vao));
            self.gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }

    /// Draw a textured quad with the core pipeline.
    pub fn draw_quad(&self, cb: &QuadCB, _pixel: Pixel, srvs: &[Option<Srv>], sampler: &Sampler) {
        self.set_quad_uniforms(&self.rgba, cb);
        self.bind_textures(0, srvs, Some(*sampler));
        self.draw_strip();
    }

    /// Draw a layer quad with a WE colour blend mode against `screen` (a copy of the target).
    pub fn draw_blend_mode(
        &self,
        cb: &QuadCB,
        mode: i32,
        layer: &Srv,
        screen: &Srv,
        tw: u32,
        th: u32,
    ) {
        let mut c = *cb;
        c.yuv[0] = [
            mode as f32,
            1.0 / tw.max(1) as f32,
            1.0 / th.max(1) as f32,
            0.0,
        ];
        self.set_blend(Blend::Opaque);
        self.set_quad_uniforms(&self.blend, &c);
        self.bind_textures(
            0,
            &[Some(layer.clone()), Some(screen.clone())],
            Some(self.sampler_linear),
        );
        self.draw_strip();
    }

    fn new_tex(&self, w: u32, h: u32, format: Format, levels: u32) -> Result<Tex> {
        self.handle().new_tex(w, h, format, levels)
    }

    /// Create an RGBA8 texture (with a full mip chain when `mips`) from tightly packed pixels.
    pub fn texture_rgba(&self, w: u32, h: u32, rgba: &[u8], mips: bool) -> Result<(Tex, Srv)> {
        let levels = if mips {
            32 - (w.max(h)).leading_zeros()
        } else {
            1
        };
        let t = self.new_tex(w, h, glow::RGBA8, levels)?;
        unsafe {
            let gl = &self.gl;
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                w as i32,
                h as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(rgba)),
            );
            if mips {
                gl.generate_mipmap(glow::TEXTURE_2D);
            }
        }
        Ok((t.clone(), t))
    }

    /// Replace mip 0 of a single-level RGBA8 texture (streamed animation frames).
    pub fn update_rgba(&self, t: &TexObj, rgba: &[u8]) {
        unsafe {
            let gl = &self.gl;
            gl.bind_texture(glow::TEXTURE_2D, Some(t.id));
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                t.w as i32,
                t.h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(rgba)),
            );
        }
    }

    /// Upload a texture with an explicit mip chain. `levels[i]` = (w, h, data); `format` is
    /// RGBA8, R8 or one of the S3TC (BC1-3) compressed formats.
    pub fn texture_levels(&self, format: Format, levels: &[(u32, u32, &[u8])]) -> Result<Srv> {
        let (w, h, _) = levels.first().copied().ok_or("no mip levels")?;
        let t = self.new_tex(w, h, format, levels.len() as u32)?;
        unsafe {
            let gl = &self.gl;
            for (i, (lw, lh, data)) in levels.iter().enumerate() {
                match format {
                    glow::RGBA8 => gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        i as i32,
                        glow::RGBA8 as i32,
                        *lw as i32,
                        *lh as i32,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(data)),
                    ),
                    glow::R8 => gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        i as i32,
                        glow::R8 as i32,
                        *lw as i32,
                        *lh as i32,
                        0,
                        glow::RED,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(data)),
                    ),
                    f => gl.compressed_tex_image_2d(
                        glow::TEXTURE_2D,
                        i as i32,
                        f as i32,
                        *lw as i32,
                        *lh as i32,
                        0,
                        data.len() as i32,
                        data,
                    ),
                }
            }
            let e = gl.get_error();
            if e != glow::NO_ERROR {
                return Err(format!("texture upload failed (GL error 0x{e:x})"));
            }
        }
        Ok(t)
    }

    /// Render target texture usable both as RTV and SRV (offscreen passes, snapshots).
    pub fn render_texture(&self, w: u32, h: u32, format: Format) -> Result<(Tex, Rtv, Srv)> {
        self.handle().render_texture(w, h, format)
    }

    /// Copy one render target into another of the same size (D3D CopyResource).
    pub fn copy_rt(&self, dst: &RtObj, src: &RtObj) {
        unsafe {
            let gl = &self.gl;
            if self.has_copy_image && dst.tex.format == src.tex.format {
                gl.copy_image_sub_data(
                    src.tex.id,
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    0,
                    dst.tex.id,
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    0,
                    src.width().min(dst.width()) as i32,
                    src.height().min(dst.height()) as i32,
                    1,
                );
                return;
            }
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(src.fbo));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(dst.fbo));
            gl.blit_framebuffer(
                0,
                0,
                src.width() as i32,
                src.height() as i32,
                0,
                0,
                dst.width() as i32,
                dst.height() as i32,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(dst.fbo));
        }
    }

    /// Copy a render texture to CPU memory (tightly packed RGBA8, row 0 = top).
    pub fn readback_rgba(&self, tex: &TexObj) -> Result<(u32, u32, Vec<u8>)> {
        unsafe {
            let gl = &self.gl;
            let fbo = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex.id),
                0,
            );
            let mut out = vec![0u8; (tex.w * tex.h * 4) as usize];
            gl.read_pixels(
                0,
                0,
                tex.w as i32,
                tex.h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut out)),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fbo);
            Ok((tex.w, tex.h, out))
        }
    }

    /// Put back the GL state the renderer relies on after foreign code (libmpv) drew.
    pub fn reset_state(&self) {
        self.handle().reset_state()
    }

    pub fn handle(&self) -> GlHandle {
        GlHandle {
            gl: self.gl.clone(),
            vao: self.vao,
        }
    }

    /// Wait for the GPU (tests, snapshots).
    pub fn finish(&self) {
        unsafe { self.gl.finish() };
    }
}

/// The parts of the renderer that other owners (the mpv video player) need to keep: the GL
/// context and the shared state. Cheap to clone.
#[derive(Clone)]
pub struct GlHandle {
    pub gl: Rc<glow::Context>,
    vao: glow::VertexArray,
}

impl GlHandle {
    pub fn new_tex(&self, w: u32, h: u32, format: Format, levels: u32) -> Result<Tex> {
        unsafe {
            let gl = &self.gl;
            let id = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(id));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, levels as i32 - 1);
            // Defaults for draws that bind no sampler object.
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            Ok(Rc::new(TexObj {
                gl: self.gl.clone(),
                id,
                w,
                h,
                format,
                levels,
            }))
        }
    }

    /// Render target texture usable both as RTV and SRV (offscreen passes, snapshots).
    pub fn render_texture(&self, w: u32, h: u32, format: Format) -> Result<(Tex, Rtv, Srv)> {
        let (w, h) = (w.max(1), h.max(1));
        let t = self.new_tex(w, h, format, 1)?;
        unsafe {
            let gl = &self.gl;
            let (fmt, ty) = match format {
                glow::RGBA16F => (glow::RGBA, glow::HALF_FLOAT),
                glow::RG16F => (glow::RG, glow::HALF_FLOAT),
                glow::R16F => (glow::RED, glow::HALF_FLOAT),
                _ => (glow::RGBA, glow::UNSIGNED_BYTE),
            };
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                format as i32,
                w as i32,
                h as i32,
                0,
                fmt,
                ty,
                glow::PixelUnpackData::Slice(None),
            );
            let fbo = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(t.id),
                0,
            );
            let st = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if st != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(fbo);
                return Err(format!(
                    "framebuffer {w}x{h} format 0x{format:x} incomplete (0x{st:x})"
                ));
            }
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            let rtv = Rc::new(RtObj {
                gl: self.gl.clone(),
                fbo,
                tex: t.clone(),
            });
            Ok((t.clone(), rtv, t))
        }
    }

    /// Hand the context to foreign code (libmpv): no sampler objects (they override its
    /// texture filtering), no blending or scissoring, nothing bound it might draw with.
    pub fn prepare_foreign(&self) {
        unsafe {
            let gl = &self.gl;
            for unit in 0..16 {
                gl.bind_sampler(unit, None);
            }
            gl.use_program(None);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::CULL_FACE);
            gl.color_mask(true, true, true, true);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_vertex_array(None);
        }
    }

    /// Put back the GL state the renderer relies on after foreign code (libmpv) drew.
    pub fn reset_state(&self) {
        unsafe {
            let gl = &self.gl;
            gl.use_program(None);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::FRAMEBUFFER_SRGB);
            gl.color_mask(true, true, true, true);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }
}

impl Drop for Gfx {
    fn drop(&mut self) {
        unsafe {
            self.gl.delete_vertex_array(self.vao);
            self.gl.delete_program(self.rgba.prog);
            self.gl.delete_program(self.blend.prog);
            self.gl.delete_sampler(self.sampler_linear);
            self.gl.delete_sampler(self.sampler_wrap);
        }
        // Textures still referenced elsewhere die with the context.
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gfx() -> Option<Gfx> {
        std::env::set_var("LITEWALL_ALLOW_SOFTWARE", "1");
        match Gfx::new() {
            Ok(g) => Some(g),
            Err(e) => {
                eprintln!("skipping GL test: {e}");
                None
            }
        }
    }

    #[test]
    fn quad_draw_orientation_and_readback() {
        let Some(g) = gfx() else { return };
        // 2x2 texture: top row red/green, bottom row blue/white.
        let px = [
            255, 0, 0, 255, 0, 255, 0, 255, //
            0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let (_, srv) = g.texture_rgba(2, 2, &px, false).unwrap();
        let (tex, rtv, _) = g.render_texture(4, 4, DXGI_FORMAT_B8G8R8A8_UNORM).unwrap();
        g.begin(&rtv, 4, 4, [0.0, 0.0, 0.0, 1.0]);
        g.set_blend(Blend::Opaque);
        let mut cb = QuadCB::default();
        cb.uvr = [0.0, 0.0, 1.0, 1.0];
        g.draw_quad(&cb, Pixel::Rgba, &[Some(srv)], &g.sampler_linear);
        let (w, h, out) = g.readback_rgba(&tex).unwrap();
        assert_eq!((w, h), (4, 4));
        let at = |x: usize, y: usize| &out[(y * 4 + x) * 4..(y * 4 + x) * 4 + 3];
        // Readback row 0 is the top of the image, exactly like D3D.
        assert_eq!(at(0, 0), &[255, 0, 0]);
        assert_eq!(at(3, 0), &[0, 255, 0]);
        assert_eq!(at(0, 3), &[0, 0, 255]);
        assert_eq!(at(3, 3), &[255, 255, 255]);
    }

    #[test]
    fn blend_mode_multiply() {
        let Some(g) = gfx() else { return };
        let (_, layer) = g.texture_rgba(1, 1, &[128, 255, 255, 255], false).unwrap();
        let (_, screen) = g.texture_rgba(1, 1, &[255, 128, 64, 255], false).unwrap();
        let (tex, rtv, _) = g.render_texture(2, 2, DXGI_FORMAT_R8G8B8A8_UNORM).unwrap();
        g.begin(&rtv, 2, 2, [0.0; 4]);
        g.draw_blend_mode(&QuadCB::default(), 2, &layer, &screen, 2, 2);
        let (_, _, out) = g.readback_rgba(&tex).unwrap();
        assert!((out[0] as i32 - 128).abs() <= 2, "{:?}", &out[..4]);
        assert!((out[1] as i32 - 128).abs() <= 2, "{:?}", &out[..4]);
        assert!((out[2] as i32 - 64).abs() <= 2, "{:?}", &out[..4]);
    }
}
