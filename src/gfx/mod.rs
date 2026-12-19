//! D3D11 device, core shaders and per-monitor swapchains.

pub mod fit;

use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

pub type Result<T> = std::result::Result<T, String>;

pub fn werr(ctx: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |e| format!("{ctx}: {e}")
}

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
    Yuv,
    YuvArray,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blend {
    Opaque,
    Alpha,
    Additive,
}

pub struct Gfx {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub factory: IDXGIFactory2,
    pub adapter_name: String,
    vs: ID3D11VertexShader,
    ps_rgba: ID3D11PixelShader,
    ps_yuv: ID3D11PixelShader,
    ps_array: ID3D11PixelShader,
    ps_blend: ID3D11PixelShader,
    cb: ID3D11Buffer,
    pub sampler_linear: ID3D11SamplerState,
    pub sampler_wrap: ID3D11SamplerState,
    blend_alpha: ID3D11BlendState,
    blend_add: ID3D11BlendState,
    raster: ID3D11RasterizerState,
}

pub fn compile(src: &str, name: &str, entry: &str, target: &str) -> Result<Vec<u8>> {
    let entry_c = format!("{entry}\0");
    let target_c = format!("{target}\0");
    let name_c = format!("{name}\0");
    let mut code: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    let r = unsafe {
        D3DCompile(
            src.as_ptr() as *const _,
            src.len(),
            PCSTR(name_c.as_ptr()),
            None,
            None,
            PCSTR(entry_c.as_ptr()),
            PCSTR(target_c.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errs),
        )
    };
    let blob_bytes = |b: &ID3DBlob| unsafe {
        std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec()
    };
    let msg = errs
        .map(|b| String::from_utf8_lossy(&blob_bytes(&b)).into_owned())
        .unwrap_or_default();
    let msg = msg.trim_end_matches(['\0', '\r', '\n']);
    match r {
        Ok(()) => {
            if !msg.is_empty() {
                crate::warn!("compile {name}:{entry}: {msg}");
            }
            Ok(blob_bytes(code.as_ref().unwrap()))
        }
        Err(e) => Err(format!("compile {name}:{entry} failed: {e} {msg}")),
    }
}

/// Bytes held by a 2D texture (all mips and slices), from its description.
pub fn tex2d_bytes(t: &ID3D11Texture2D) -> u64 {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    unsafe { t.GetDesc(&mut d) };
    crate::vram::tex_bytes(
        d.Format.0 as u32,
        d.Width,
        d.Height,
        d.MipLevels,
        d.ArraySize,
    )
}

/// Bytes of the texture a view points at (the whole resource, not just the viewed slice).
pub fn srv_bytes(v: &ID3D11ShaderResourceView) -> u64 {
    unsafe {
        v.GetResource()
            .ok()
            .and_then(|r| r.cast::<ID3D11Texture2D>().ok())
            .map(|t| tex2d_bytes(&t))
            .unwrap_or(0)
    }
}

/// This process's video memory use as DXGI reports it (bytes).
pub struct VideoMemory {
    pub local: u64,
    pub local_budget: u64,
    pub non_local: u64,
}

impl Gfx {
    /// Dedicated (local) and shared (non-local) GPU memory used by this process.
    pub fn video_memory(&self) -> Option<VideoMemory> {
        unsafe {
            let adapter: IDXGIAdapter3 = self
                .device
                .cast::<IDXGIDevice>()
                .ok()?
                .GetAdapter()
                .ok()?
                .cast()
                .ok()?;
            let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut non_local)
                .ok()?;
            Some(VideoMemory {
                local: local.CurrentUsage,
                local_budget: local.Budget,
                non_local: non_local.CurrentUsage,
            })
        }
    }

    /// Release context-held references before asking the driver to trim caches.
    pub fn trim(&self) {
        unsafe {
            self.ctx.ClearState();
            self.ctx.Flush();
            match self.device.cast::<IDXGIDevice3>() {
                Ok(dxgi) => dxgi.Trim(),
                Err(e) => crate::warn!("IDXGIDevice3 unavailable: {e}"),
            }
        }
    }

    pub fn new() -> Result<Gfx> {
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))
                .map_err(werr("CreateDXGIFactory2"))?;
            // Prefer the high-performance GPU (the one driving the displays on desktops).
            let adapter: Option<IDXGIAdapter1> = factory
                .cast::<IDXGIFactory6>()
                .ok()
                .and_then(|f6| {
                    f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                        0,
                        DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                    )
                    .ok()
                })
                .or_else(|| factory.EnumAdapters1(0).ok());
            let adapter = adapter.ok_or("no DXGI adapter")?;
            let desc = adapter.GetDesc1().map_err(werr("GetDesc1"))?;
            let n = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let adapter_name = String::from_utf16_lossy(&desc.Description[..n]);
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                return Err(format!(
                    "adapter '{adapter_name}' is a software rasterizer; refusing"
                ));
            }

            let mut flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            if std::env::var_os("LITEWALL_D3D_DEBUG").is_some() {
                flags |= D3D11_CREATE_DEVICE_DEBUG;
            }
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .map_err(werr("D3D11CreateDevice"))?;
            let device: ID3D11Device = device.unwrap();
            let ctx: ID3D11DeviceContext = ctx.unwrap();
            // Media Foundation decodes on its own threads with the same device.
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let src = include_str!("core.hlsl");
            let vsb = compile(src, "core.hlsl", "vs_main", "vs_4_0")?;
            let psa = compile(src, "core.hlsl", "ps_rgba", "ps_4_0")?;
            let psy = compile(src, "core.hlsl", "ps_yuv", "ps_4_0")?;
            let mut vs = None;
            device
                .CreateVertexShader(&vsb, None, Some(&mut vs))
                .map_err(werr("CreateVertexShader"))?;
            let mut ps_rgba = None;
            device
                .CreatePixelShader(&psa, None, Some(&mut ps_rgba))
                .map_err(werr("CreatePixelShader"))?;
            let mut ps_yuv = None;
            device
                .CreatePixelShader(&psy, None, Some(&mut ps_yuv))
                .map_err(werr("CreatePixelShader"))?;
            let code = compile(src, "core.hlsl", "ps_yuv_array", "ps_4_0")?;
            let mut ps_array = None;
            device
                .CreatePixelShader(&code, None, Some(&mut ps_array))
                .map_err(werr("array shader"))?;
            let psb = compile(
                include_str!("blend.hlsl"),
                "blend.hlsl",
                "ps_blend",
                "ps_4_0",
            )?;
            let mut ps_blend = None;
            device
                .CreatePixelShader(&psb, None, Some(&mut ps_blend))
                .map_err(werr("CreatePixelShader(blend)"))?;

            let cbd = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<QuadCB>().next_multiple_of(16) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cb = None;
            device
                .CreateBuffer(&cbd, None, Some(&mut cb))
                .map_err(werr("CreateBuffer"))?;

            let mk_sampler = |addr: D3D11_TEXTURE_ADDRESS_MODE| -> Result<ID3D11SamplerState> {
                let sd = D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: addr,
                    AddressV: addr,
                    AddressW: addr,
                    MaxAnisotropy: 1,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                };
                let mut s = None;
                device
                    .CreateSamplerState(&sd, Some(&mut s))
                    .map_err(werr("CreateSamplerState"))?;
                Ok(s.unwrap())
            };
            let sampler_linear = mk_sampler(D3D11_TEXTURE_ADDRESS_CLAMP)?;
            let sampler_wrap = mk_sampler(D3D11_TEXTURE_ADDRESS_WRAP)?;

            let mk_blend = |src: D3D11_BLEND, dst: D3D11_BLEND| -> Result<ID3D11BlendState> {
                let mut bd = D3D11_BLEND_DESC::default();
                bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    SrcBlend: src,
                    DestBlend: dst,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_ONE,
                    DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                };
                let mut b = None;
                device
                    .CreateBlendState(&bd, Some(&mut b))
                    .map_err(werr("CreateBlendState"))?;
                Ok(b.unwrap())
            };
            let blend_alpha = mk_blend(D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_INV_SRC_ALPHA)?;
            let blend_add = mk_blend(D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_ONE)?;
            let rd = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            let mut raster = None;
            device
                .CreateRasterizerState(&rd, Some(&mut raster))
                .map_err(werr("CreateRasterizerState"))?;

            Ok(Gfx {
                device,
                ctx,
                factory,
                adapter_name,
                vs: vs.unwrap(),
                ps_rgba: ps_rgba.unwrap(),
                ps_yuv: ps_yuv.unwrap(),
                ps_array: ps_array.unwrap(),
                ps_blend: ps_blend.unwrap(),
                cb: cb.unwrap(),
                sampler_linear,
                sampler_wrap,
                blend_alpha,
                blend_add,
                raster: raster.unwrap(),
            })
        }
    }

    pub fn create_swapchain(&self, hwnd: HWND, w: u32, h: u32) -> Result<IDXGISwapChain1> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
            ..Default::default()
        };
        unsafe {
            let sc = self
                .factory
                .CreateSwapChainForHwnd(&self.device, hwnd, &desc, None, None)
                .map_err(werr("CreateSwapChainForHwnd"))?;
            let actual = sc.GetDesc1().map_err(werr("GetDesc1"))?;
            crate::info!(
                "swapchain {}x{} buffers={} format={:?}",
                actual.Width,
                actual.Height,
                actual.BufferCount,
                actual.Format
            );
            let _ = self
                .factory
                .MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES);
            Ok(sc)
        }
    }

    pub fn rtv_for(&self, tex: &ID3D11Texture2D) -> Result<ID3D11RenderTargetView> {
        let mut rtv = None;
        unsafe {
            self.device
                .CreateRenderTargetView(tex, None, Some(&mut rtv))
        }
        .map_err(werr("CreateRenderTargetView"))?;
        Ok(rtv.unwrap())
    }

    pub fn begin(&self, rtv: &ID3D11RenderTargetView, w: u32, h: u32, clear: [f32; 4]) {
        unsafe {
            self.ctx
                .OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.ctx.ClearRenderTargetView(rtv, &clear);
            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.ctx.RSSetViewports(Some(&[vp]));
            self.ctx.RSSetState(&self.raster);
            self.ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.ctx.IASetInputLayout(None);
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx
                .VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            self.ctx
                .PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
        }
    }

    /// Bind a render target + viewport without clearing (resume drawing after offscreen passes).
    pub fn bind_target(&self, rtv: &ID3D11RenderTargetView, w: u32, h: u32) {
        unsafe {
            self.ctx
                .OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.ctx.RSSetViewports(Some(&[vp]));
            self.ctx.RSSetState(&self.raster);
            self.ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.ctx.IASetInputLayout(None);
        }
    }

    pub fn set_blend(&self, b: Blend) {
        unsafe {
            match b {
                Blend::Opaque => self.ctx.OMSetBlendState(None, None, 0xffff_ffff),
                Blend::Alpha => self
                    .ctx
                    .OMSetBlendState(&self.blend_alpha, None, 0xffff_ffff),
                Blend::Additive => self.ctx.OMSetBlendState(&self.blend_add, None, 0xffff_ffff),
            }
        }
    }

    pub fn upload_cb<T: Copy>(&self, buf: &ID3D11Buffer, data: &T) {
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .ctx
                .Map(buf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))
                .is_ok()
            {
                std::ptr::copy_nonoverlapping(
                    data as *const T as *const u8,
                    m.pData as *mut u8,
                    std::mem::size_of::<T>(),
                );
                self.ctx.Unmap(buf, 0);
            }
        }
    }

    /// Draw a textured quad with the core pipeline.
    pub fn draw_quad(
        &self,
        cb: &QuadCB,
        pixel: Pixel,
        srvs: &[Option<ID3D11ShaderResourceView>],
        sampler: &ID3D11SamplerState,
    ) {
        self.upload_cb(&self.cb, cb);
        unsafe {
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx
                .VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            self.ctx
                .PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            match pixel {
                Pixel::Rgba => self.ctx.PSSetShader(&self.ps_rgba, None),
                Pixel::Yuv => self.ctx.PSSetShader(&self.ps_yuv, None),
                Pixel::YuvArray => self.ctx.PSSetShader(&self.ps_array, None),
            }
            let first = if pixel == Pixel::YuvArray { 2 } else { 0 };
            self.ctx.PSSetShaderResources(first, Some(srvs));
            self.ctx.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
            self.ctx.Draw(4, 0);
            if pixel != Pixel::Rgba {
                self.ctx.PSSetShaderResources(first, Some(&[None, None]));
            }
        }
    }

    /// Draw a layer quad with a WE colour blend mode against `screen` (a copy of the target).
    pub fn draw_blend_mode(
        &self,
        cb: &QuadCB,
        mode: i32,
        layer: &ID3D11ShaderResourceView,
        screen: &ID3D11ShaderResourceView,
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
        self.upload_cb(&self.cb, &c);
        unsafe {
            self.ctx.OMSetBlendState(None, None, 0xffff_ffff);
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx
                .VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            self.ctx
                .PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            self.ctx.PSSetShader(&self.ps_blend, None);
            self.ctx
                .PSSetShaderResources(0, Some(&[Some(layer.clone()), Some(screen.clone())]));
            self.ctx
                .PSSetSamplers(0, Some(&[Some(self.sampler_linear.clone())]));
            self.ctx.Draw(4, 0);
            self.ctx.PSSetShaderResources(0, Some(&[None, None]));
        }
    }

    pub fn video_plane(
        &self,
        tex: &ID3D11Texture2D,
        format: DXGI_FORMAT,
        count: u32,
        slice: u32,
    ) -> Result<ID3D11ShaderResourceView> {
        if count == 1 {
            return self.srv(tex, format);
        }
        let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    FirstArraySlice: slice,
                    ArraySize: 1,
                },
            },
        };
        let mut view = None;
        unsafe {
            self.device
                .CreateShaderResourceView(tex, Some(&desc), Some(&mut view))
        }
        .map_err(werr("decoder plane"))?;
        view.ok_or_else(|| "empty decoder view".into())
    }

    pub fn srv(
        &self,
        tex: &ID3D11Texture2D,
        format: DXGI_FORMAT,
    ) -> Result<ID3D11ShaderResourceView> {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut d) };
        let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: d.MipLevels,
                },
            },
        };
        let mut v = None;
        unsafe {
            self.device
                .CreateShaderResourceView(tex, Some(&desc), Some(&mut v))
        }
        .map_err(werr("CreateShaderResourceView"))?;
        Ok(v.unwrap())
    }

    /// Create an RGBA8 texture (with a full mip chain when `mips`) from tightly packed pixels.
    /// The mip chain is box-filtered on the CPU and the texture is IMMUTABLE: no
    /// render-target binding or GENERATE_MIPS flag, which made drivers keep extra backing
    /// memory and a writable layout for what is read-only data.
    pub fn texture_rgba(
        &self,
        w: u32,
        h: u32,
        rgba: &[u8],
        mips: bool,
    ) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
        let mut chain: Vec<(u32, u32, Vec<u8>)> = Vec::new();
        if mips {
            let (mut cw, mut ch) = (w, h);
            while cw > 1 || ch > 1 {
                let next = crate::vram::half_rgba(cw, ch, chain.last().map_or(rgba, |l| &l.2));
                (cw, ch) = (next.0, next.1);
                chain.push(next);
            }
        }
        let mut init = vec![D3D11_SUBRESOURCE_DATA {
            pSysMem: rgba.as_ptr() as *const _,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        }];
        init.extend(chain.iter().map(|(cw, _, d)| D3D11_SUBRESOURCE_DATA {
            pSysMem: d.as_ptr() as *const _,
            SysMemPitch: cw * 4,
            SysMemSlicePitch: 0,
        }));
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: init.len() as u32,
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
        let mut tex = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, Some(init.as_ptr()), Some(&mut tex))
                .map_err(werr("CreateTexture2D"))?;
        }
        let tex = tex.unwrap();
        let srv = self.srv(&tex, DXGI_FORMAT_R8G8B8A8_UNORM)?;
        Ok((tex, srv))
    }

    /// Single-mip RGBA8 texture meant to be refilled with `UpdateSubresource` (streamed
    /// animation frames).
    pub fn texture_rgba_updatable(
        &self,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: rgba.as_ptr() as *const _,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .map_err(werr("CreateTexture2D(updatable)"))?;
        }
        let tex = tex.unwrap();
        let srv = self.srv(&tex, DXGI_FORMAT_R8G8B8A8_UNORM)?;
        Ok((tex, srv))
    }

    /// Render target texture usable both as RTV and SRV (offscreen passes, snapshots).
    pub fn render_texture(
        &self,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
    ) -> Result<(
        ID3D11Texture2D,
        ID3D11RenderTargetView,
        ID3D11ShaderResourceView,
    )> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w.max(1),
            Height: h.max(1),
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .map_err(werr("CreateTexture2D(rt)"))?;
        let tex = tex.unwrap();
        let rtv = self.rtv_for(&tex)?;
        let srv = self.srv(&tex, format)?;
        Ok((tex, rtv, srv))
    }

    /// Copy a BGRA/RGBA render texture to CPU memory (tightly packed RGBA8).
    pub fn readback_rgba(&self, tex: &ID3D11Texture2D) -> Result<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            let bgra = d.Format == DXGI_FORMAT_B8G8R8A8_UNORM;
            let sd = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                MipLevels: 1,
                ..d
            };
            let mut st = None;
            self.device
                .CreateTexture2D(&sd, None, Some(&mut st))
                .map_err(werr("CreateTexture2D(staging)"))?;
            let st: ID3D11Texture2D = st.unwrap();
            self.ctx
                .CopySubresourceRegion(&st, 0, 0, 0, 0, tex, 0, None);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m))
                .map_err(werr("Map(staging)"))?;
            let mut out = Vec::with_capacity((d.Width * d.Height * 4) as usize);
            for y in 0..d.Height {
                let row = std::slice::from_raw_parts(
                    (m.pData as *const u8).add((y * m.RowPitch) as usize),
                    (d.Width * 4) as usize,
                );
                out.extend_from_slice(row);
            }
            self.ctx.Unmap(&st, 0);
            if bgra {
                for px in out.chunks_exact_mut(4) {
                    px.swap(0, 2);
                }
            }
            Ok((d.Width, d.Height, out))
        }
    }
}

/// YUV->RGB affine matrix rows for `dot((Y,Cb,Cr,1))`.
/// `matrix`: 601 / 709 / 2020. `full_range`: JPEG-style 0..255 instead of 16..235.
pub fn yuv_matrix(matrix: u32, full_range: bool) -> [[f32; 4]; 3] {
    let (kr, kb) = match matrix {
        601 => (0.299f32, 0.114f32),
        2020 => (0.2627, 0.0593),
        _ => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;
    let (ys, yo, cs) = if full_range {
        (1.0, 0.0, 1.0)
    } else {
        (255.0 / 219.0, 16.0 / 255.0, 255.0 / 224.0)
    };
    let r_cr = cs * 2.0 * (1.0 - kr);
    let b_cb = cs * 2.0 * (1.0 - kb);
    let g_cb = -cs * 2.0 * (1.0 - kb) * kb / kg;
    let g_cr = -cs * 2.0 * (1.0 - kr) * kr / kg;
    let base = -ys * yo;
    [
        [ys, 0.0, r_cr, base - 0.5 * r_cr],
        [ys, g_cb, g_cr, base - 0.5 * (g_cb + g_cr)],
        [ys, b_cb, 0.0, base - 0.5 * b_cb],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    fn apply(m: &[[f32; 4]; 3], y: f32, cb: f32, cr: f32) -> [f32; 3] {
        let v = [y, cb, cr, 1.0];
        let d = |r: &[f32; 4]| r.iter().zip(v.iter()).map(|(a, b)| a * b).sum::<f32>();
        [d(&m[0]), d(&m[1]), d(&m[2])]
    }
    /// GPU test: WE colour blend modes against a known background (skips without a GPU).
    #[test]
    fn blend_modes_on_gpu() {
        let Ok(gfx) = Gfx::new() else { return };
        let (tex, rtv, _) = gfx
            .render_texture(4, 4, DXGI_FORMAT_B8G8R8A8_UNORM)
            .unwrap();
        let (_, white) = gfx
            .texture_rgba(1, 1, &[255, 255, 255, 255], false)
            .unwrap();
        let (_, layer) = gfx.texture_rgba(1, 1, &[128, 255, 0, 255], false).unwrap();
        let (_, layer_half) = gfx.texture_rgba(1, 1, &[128, 255, 0, 128], false).unwrap();
        let (bg_tex, bg_rtv, bg_srv) = gfx
            .render_texture(4, 4, DXGI_FORMAT_B8G8R8A8_UNORM)
            .unwrap();
        // background colour (0.5, 0.5, 1.0)
        gfx.begin(&bg_rtv, 4, 4, [0.0; 4]);
        let mut cb = QuadCB::default();
        cb.tint = [0.5, 0.5, 1.0, 1.0];
        gfx.draw_quad(
            &cb,
            Pixel::Rgba,
            &[Some(white.clone())],
            &gfx.sampler_linear,
        );
        let _ = bg_tex;
        let run = |mode: i32, l: &ID3D11ShaderResourceView| -> [u8; 4] {
            gfx.begin(&rtv, 4, 4, [0.0; 4]);
            gfx.draw_blend_mode(&QuadCB::default(), mode, l, &bg_srv, 4, 4);
            let (_, _, px) = gfx.readback_rgba(&tex).unwrap();
            [px[0], px[1], px[2], px[3]]
        };
        let near = |a: [u8; 4], b: [u8; 3]| {
            a.iter()
                .zip(b.iter())
                .all(|(x, y)| (*x as i32 - *y as i32).abs() <= 3)
        };
        // layer = (0.502, 1, 0)
        assert!(
            near(run(0, &layer), [128, 255, 0]),
            "normal {:?}",
            run(0, &layer)
        );
        assert!(
            near(run(2, &layer), [64, 128, 0]),
            "multiply {:?}",
            run(2, &layer)
        );
        assert!(
            near(run(7, &layer), [191, 255, 255]),
            "screen {:?}",
            run(7, &layer)
        );
        assert!(
            near(run(9, &layer), [255, 255, 255]),
            "add {:?}",
            run(9, &layer)
        );
        assert!(
            near(run(18, &layer), [0, 128, 255]),
            "difference {:?}",
            run(18, &layer)
        );
        // 50% alpha multiply = lerp(bg, multiply, 0.5)
        // bg (0.5,0.5,1), multiply (0.25,0.5,0) → lerp 0.5 = (0.375,0.5,0.5)
        assert!(
            near(run(2, &layer_half), [96, 128, 128]),
            "multiply 50% {:?}",
            run(2, &layer_half)
        );
    }

    #[test]
    fn yuv_black_white_limited() {
        let m = yuv_matrix(709, false);
        let w = apply(&m, 235.0 / 255.0, 0.5, 0.5);
        let b = apply(&m, 16.0 / 255.0, 0.5, 0.5);
        for c in 0..3 {
            assert!((w[c] - 1.0).abs() < 1e-3, "{w:?}");
            assert!(b[c].abs() < 1e-3, "{b:?}");
        }
    }
    #[test]
    fn yuv_red_709_full() {
        // Pure red in BT.709 full range: Y=0.2126, Cb=0.5-0.1146, Cr=1.0
        let m = yuv_matrix(709, true);
        let y = 0.2126f32;
        let cb = 0.5 + (0.0 - y) / (2.0 * (1.0 - 0.0722));
        let cr = 0.5 + (1.0 - y) / (2.0 * (1.0 - 0.2126));
        let rgb = apply(&m, y, cb, cr);
        assert!(
            (rgb[0] - 1.0).abs() < 1e-3 && rgb[1].abs() < 1e-3 && rgb[2].abs() < 1e-3,
            "{rgb:?}"
        );
    }
}
