//! Hardware video playback: Media Foundation Source Reader + DXVA (D3D11) decode.
//!
//! The reader is given the shared D3D11 device through an IMFDXGIDeviceManager and
//! hardware transforms are enabled. Every decoded sample MUST be a DXGI (GPU) buffer:
//! if Media Foundation silently falls back to a CPU decoder the sample comes back as a
//! system-memory buffer and we refuse to play the file instead of burning CPU.

use crate::content::{Clock, Content, DrawTarget};
use crate::gfx::{fit, yuv_matrix, Gfx, Pixel, QuadCB};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID, HSTRING};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::{VT_I8, VT_UI8};

const FIRST_VIDEO: u32 = 0xFFFF_FFFC;
const ALL_STREAMS: u32 = 0xFFFF_FFFE;
const MEDIASOURCE: u32 = 0xFFFF_FFFF;
const RF_ERROR: u32 = 0x1;
const RF_EOS: u32 = 0x2;
const RF_TYPE_CHANGED: u32 = 0x20;

pub const VIDEO_EXTS: &[&str] = &["mp4", "m4v", "mov", "webm", "mkv", "wmv", "avi"];

static MF_INIT: std::sync::Once = std::sync::Once::new();

pub fn mf_startup() {
    MF_INIT.call_once(|| unsafe {
        // MF_VERSION = (MF_SDK_VERSION << 16) | MF_API_VERSION
        if let Err(e) = MFStartup(0x0002_0070, MFSTARTUP_LITE) {
            crate::error!("MFStartup failed: {e}");
        }
    });
}

/// Shared DXGI device manager (one per D3D device).
pub struct DeviceManager {
    pub mgr: IMFDXGIDeviceManager,
}

impl DeviceManager {
    pub fn new(gfx: &Gfx) -> Result<DeviceManager, String> {
        mf_startup();
        unsafe {
            let mut token = 0u32;
            let mut mgr = None;
            MFCreateDXGIDeviceManager(&mut token, &mut mgr)
                .map_err(|e| format!("MFCreateDXGIDeviceManager: {e}"))?;
            let mgr = mgr.unwrap();
            mgr.ResetDevice(&gfx.device, token)
                .map_err(|e| format!("ResetDevice: {e}"))?;
            Ok(DeviceManager { mgr })
        }
    }
}

struct Pending {
    sample: IMFSample,
    /// Presentation time on the looping timeline (100ns units).
    disp: i64,
}

struct Reader {
    reader: IMFSourceReader,
    frame_w: u32,
    frame_h: u32,
    format: DXGI_FORMAT,
    frame_dur: i64,
}

struct BridgeFrame {
    disp: i64,
    bytes: Vec<u8>,
    w: u32,
    h: u32,
}

pub struct VideoPlayer {
    bridge: std::collections::VecDeque<BridgeFrame>,
    bridging: bool,
    path: PathBuf,
    mgr: IMFDXGIDeviceManager,
    reader: Option<Reader>,
    // Keep the IMFSample alive until all cloned monitors have submitted their draws.
    displayed: Option<IMFSample>,
    slice: Option<u32>,
    planes: Vec<Option<(ID3D11ShaderResourceView, ID3D11ShaderResourceView)>>,
    tex: Option<(
        ID3D11Texture2D,
        ID3D11ShaderResourceView,
        ID3D11ShaderResourceView,
        u32,
        u32,
    )>,
    yuv: [[f32; 4]; 3],
    pending: Option<Pending>,
    clock: Clock,
    copy_format: Option<DXGI_FORMAT>,
    seeking: Option<Instant>,
    resync: bool,
    loop_offset: i64,
    last_ts: i64,
    last_shown: i64,
    duration: i64,
    pub frames_shown: u64,
    pub frames_dropped: u64,
    codec: String,
    playing: bool,
    vis: (u32, u32),
    read_max: Duration,
    last_dur: i64,
}

fn pv_i64(v: i64) -> PROPVARIANT {
    let mut p = PROPVARIANT::default();
    unsafe {
        let inner = &mut *p.Anonymous.Anonymous;
        inner.vt = VT_I8;
        inner.Anonymous.hVal = v;
    }
    p
}

fn pv_u64(p: &PROPVARIANT) -> u64 {
    unsafe {
        let inner = &*p.Anonymous.Anonymous;
        if inner.vt == VT_UI8 || inner.vt == VT_I8 {
            inner.Anonymous.uhVal
        } else {
            0
        }
    }
}

fn hns(d: Duration) -> i64 {
    (d.as_nanos() / 100) as i64
}
fn dur(h: i64) -> Duration {
    Duration::from_nanos((h.max(0) as u64) * 100)
}

fn fourcc_name(g: &GUID) -> String {
    let d1 = g.data1;
    let b = d1.to_le_bytes();
    if b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b' ') {
        String::from_utf8_lossy(&b).trim().to_string()
    } else {
        format!("{g:?}")
    }
}

impl VideoPlayer {
    pub fn open(mgr: &DeviceManager, path: &Path) -> Result<VideoPlayer, String> {
        if !path.is_file() {
            return Err(format!("video not found: {}", path.display()));
        }
        let mut v = VideoPlayer {
            bridge: Default::default(),
            bridging: false,
            path: path.to_path_buf(),
            mgr: mgr.mgr.clone(),
            reader: None,
            tex: None,
            displayed: None,
            slice: None,
            planes: Vec::new(),
            yuv: yuv_matrix(709, false),
            pending: None,
            clock: Clock::new(Instant::now()),
            copy_format: None,
            seeking: None,
            resync: true,
            loop_offset: 0,
            last_ts: 0,
            last_shown: 0,
            duration: 0,
            frames_shown: 0,
            frames_dropped: 0,
            codec: String::new(),
            playing: true,
            vis: (0, 0),
            read_max: Duration::ZERO,
            last_dur: 0,
        };
        v.open_reader(0)?;
        Ok(v)
    }

    pub(crate) fn buffered_bytes(&self) -> usize {
        self.bridge.iter().map(|frame| frame.bytes.len()).sum()
    }

    // Copy only at deep pause. No CPU decode or readback during steady playback.
    // A short run of actual upcoming samples covers the keyframe walk on resume.
    pub(crate) fn buffer_resume(&mut self, gfx: &Gfx, budget: &mut usize) {
        if self.seeking.is_some() || !self.bridge.is_empty() || self.reader.is_none() {
            return;
        }
        let Some((tex, ..)) = &self.tex else {
            return;
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_NV12 {
            return;
        }
        let (w, h) = (desc.Width, desc.Height);
        let size = w as usize * h as usize * 3 / 2;
        let staging_desc = D3D11_TEXTURE2D_DESC {
            ArraySize: 1,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..desc
        };
        let mut staging = None;
        if unsafe {
            gfx.device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
        }
        .is_err()
        {
            return;
        }
        let Some(staging) = staging else {
            return;
        };
        let end = Instant::now() + Duration::from_millis(160);
        while size <= *budget && self.bridge.len() < 24 && Instant::now() < end {
            let Some(p) = self.pending.take().or_else(|| self.read_next().ok()) else {
                break;
            };
            if p.disp <= self.last_shown || p.disp - self.last_shown > 3_000_000 {
                break;
            }
            let Ok(buf) =
                (unsafe { p.sample.GetBufferByIndex(0) }).and_then(|b| b.cast::<IMFDXGIBuffer>())
            else {
                break;
            };
            let mut bytes = Vec::with_capacity(size);
            unsafe {
                let mut raw = std::ptr::null_mut();
                if buf.GetResource(&ID3D11Texture2D::IID, &mut raw).is_err() {
                    break;
                }
                let src = ID3D11Texture2D::from_raw(raw);
                let Ok(slice) = buf.GetSubresourceIndex() else {
                    break;
                };
                let mut actual = D3D11_TEXTURE2D_DESC::default();
                src.GetDesc(&mut actual);
                if (actual.Width, actual.Height, actual.Format, actual.MipLevels)
                    != (w, h, desc.Format, 1)
                    || slice >= actual.ArraySize
                {
                    break;
                }
                gfx.ctx
                    .CopySubresourceRegion(&staging, 0, 0, 0, 0, &src, slice, None);
                let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                if gfx
                    .ctx
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
                    .is_err()
                {
                    break;
                }
                // NV12: height luma rows followed by height/2 interleaved UV rows at the same pitch.
                for row in 0..h as usize * 3 / 2 {
                    let ptr = map.pData.cast::<u8>().add(row * map.RowPitch as usize);
                    bytes.extend_from_slice(std::slice::from_raw_parts(ptr, w as usize));
                }
                gfx.ctx.Unmap(&staging, 0);
            }
            self.bridge.push_back(BridgeFrame {
                disp: p.disp,
                bytes,
                w,
                h,
            });
            *budget -= size;
        }
        crate::info!(
            "resume buffer: {} frames, {} bytes",
            self.bridge.len(),
            self.bridge.len() * size
        );
    }
    fn show_buffered(&mut self, gfx: &Gfx, now: Instant) -> Result<bool, String> {
        let due = hns(self.clock.elapsed(now));
        let mut selected = None;
        while let Some(frame) = self.bridge.front() {
            if frame.disp <= self.last_shown {
                self.bridge.pop_front();
                continue;
            }
            if self.bridging && frame.disp > due {
                break;
            }
            selected = self.bridge.pop_front();
            if !self.bridging {
                break;
            }
        }
        let Some(frame) = selected else {
            return Ok(false);
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: frame.w,
            Height: frame.h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: frame.bytes.as_ptr().cast(),
            SysMemPitch: frame.w,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        unsafe {
            gfx.device
                .CreateTexture2D(&desc, Some(&data), Some(&mut tex))
        }
        .map_err(|e| e.to_string())?;
        let tex = tex.ok_or("missing buffered frame")?;
        let y = gfx.srv(&tex, DXGI_FORMAT_R8_UNORM)?;
        let uv = gfx.srv(&tex, DXGI_FORMAT_R8G8_UNORM)?;
        self.tex = Some((tex, y, uv, frame.w, frame.h));
        if !self.bridging {
            self.clock.set(now, dur(frame.disp));
            self.bridging = true;
        }
        self.last_shown = frame.disp;
        self.frames_shown += 1;
        Ok(true)
    }
    pub(crate) fn rebind(&mut self, mgr: &DeviceManager) {
        debug_assert!(self.reader.is_none() && self.tex.is_none());
        self.mgr = mgr.mgr.clone();
    }
    fn open_reader(&mut self, start: i64) -> Result<(), String> {
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 4).map_err(|e| format!("MFCreateAttributes: {e}"))?;
            let attrs: IMFAttributes = attrs.unwrap();
            attrs
                .SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &self.mgr)
                .map_err(|e| format!("set D3D manager: {e}"))?;
            attrs
                .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                .ok();
            attrs.SetUINT32(&MF_SOURCE_READER_DISABLE_DXVA, 0).ok();
            attrs
                .SetUINT32(
                    &MF_SOURCE_READER_D3D11_BIND_FLAGS,
                    D3D11_BIND_SHADER_RESOURCE.0 as u32,
                )
                .map_err(|e| format!("MF bind flags: {e}"))?;
            let url = HSTRING::from(self.path.as_os_str());
            let reader = MFCreateSourceReaderFromURL(&url, &attrs).map_err(|e| {
                format!(
                    "cannot open {} (unsupported container/codec?): {e}",
                    self.path.display()
                )
            })?;
            reader.SetStreamSelection(ALL_STREAMS, false).ok();
            reader
                .SetStreamSelection(FIRST_VIDEO, true)
                .map_err(|e| format!("no video stream: {e}"))?;

            let native = reader
                .GetNativeMediaType(FIRST_VIDEO, 0)
                .map_err(|e| format!("GetNativeMediaType: {e}"))?;
            let sub = native.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
            self.codec = fourcc_name(&sub);

            // Ask the (hardware) decoder for NV12, then P010 for 10-bit content.
            let mut chosen = None;
            for (g, f) in [
                (MFVideoFormat_NV12, DXGI_FORMAT_NV12),
                (MFVideoFormat_P010, DXGI_FORMAT_P010),
            ] {
                let mt = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType: {e}"))?;
                mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
                mt.SetGUID(&MF_MT_SUBTYPE, &g).ok();
                if reader.SetCurrentMediaType(FIRST_VIDEO, None, &mt).is_ok() {
                    chosen = Some(f);
                    break;
                }
            }
            let format = chosen.ok_or_else(|| {
                format!(
                    "no hardware decoder output (NV12/P010) for codec {} in {}",
                    self.codec,
                    self.path.display()
                )
            })?;
            let cur = reader
                .GetCurrentMediaType(FIRST_VIDEO)
                .map_err(|e| format!("GetCurrentMediaType: {e}"))?;
            let fs = cur.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            let (mut frame_w, mut frame_h) = ((fs >> 32) as u32, fs as u32);
            // Prefer the display aperture (e.g. 1920x1080 inside a 1920x1088 coded frame).
            let mut ap = MFVideoArea::default();
            let ap_bytes = std::slice::from_raw_parts_mut(
                &mut ap as *mut MFVideoArea as *mut u8,
                std::mem::size_of::<MFVideoArea>(),
            );
            if cur
                .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, ap_bytes, None)
                .is_ok()
                && ap.Area.cx > 0
                && ap.Area.cy > 0
            {
                frame_w = ap.Area.cx as u32;
                frame_h = ap.Area.cy as u32;
            }
            // The container's native type carries the real frame rate; the decoder output
            // type sometimes reports a default.
            let fr = native
                .GetUINT64(&MF_MT_FRAME_RATE)
                .or_else(|_| cur.GetUINT64(&MF_MT_FRAME_RATE))
                .unwrap_or(0);
            let (num, den) = ((fr >> 32) as i64, (fr & 0xffff_ffff) as i64);
            let frame_dur = if num > 0 && den > 0 {
                10_000_000 * den / num
            } else {
                333_333
            };
            let matrix = match cur.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0) {
                2 => 601, // MFVideoTransferMatrix_BT601
                4 => 2020,
                1 => 709,
                _ => {
                    if frame_h >= 720 {
                        709
                    } else {
                        601
                    }
                }
            };
            let full = cur.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0) == 1; // MFNominalRange_0_255
            self.yuv = yuv_matrix(matrix, full);

            if let Ok(pv) = reader.GetPresentationAttribute(MEDIASOURCE, &MF_PD_DURATION) {
                self.duration = pv_u64(&pv) as i64;
            }
            if start > 0 {
                let pos = pv_i64(start);
                reader
                    .SetCurrentPosition(&GUID::zeroed(), &pos)
                    .map_err(|e| format!("resume seek: {e}"))?;
            }
            crate::info!(
                "video {}: codec={} {}x{} @{:.2}fps out={:?} matrix=BT.{} full_range={} duration={:.1}s",
                self.path.display(), self.codec, frame_w, frame_h, 1e7 / frame_dur as f64, format, matrix, full,
                self.duration as f64 / 1e7
            );
            self.vis = (frame_w, frame_h);
            self.reader = Some(Reader {
                reader,
                frame_w,
                frame_h,
                format,
                frame_dur,
            });
        }
        Ok(())
    }

    /// Read the next decoded sample, looping at end of stream.
    fn read_next(&mut self) -> Result<Pending, String> {
        let r = self.reader.as_ref().ok_or("reader closed")?;
        let mut eos_count = 0;
        for _ in 0..512 {
            let t_read = Instant::now();
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample = None;
            unsafe {
                r.reader
                    .ReadSample(
                        FIRST_VIDEO,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut ts),
                        Some(&mut sample),
                    )
                    .map_err(|e| format!("ReadSample: {e}"))?;
            }
            let el = t_read.elapsed();
            if el > self.read_max {
                self.read_max = el;
            }
            if flags & RF_ERROR != 0 {
                return Err("decoder reported a stream error".into());
            }
            if flags & RF_TYPE_CHANGED != 0 {
                // Normal once at start (decoder finalises its output type); re-read the size.
                if let Ok(cur) = unsafe { r.reader.GetCurrentMediaType(FIRST_VIDEO) } {
                    let fs = unsafe { cur.GetUINT64(&MF_MT_FRAME_SIZE) }.unwrap_or(0);
                    let mut vis = ((fs >> 32) as u32, fs as u32);
                    let mut ap = MFVideoArea::default();
                    let ap_bytes = unsafe {
                        std::slice::from_raw_parts_mut(
                            &mut ap as *mut MFVideoArea as *mut u8,
                            std::mem::size_of::<MFVideoArea>(),
                        )
                    };
                    if unsafe { cur.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, ap_bytes, None) }
                        .is_ok()
                        && ap.Area.cx > 0
                        && ap.Area.cy > 0
                    {
                        vis = (ap.Area.cx as u32, ap.Area.cy as u32);
                    }
                    if vis.0 > 0 && vis != self.vis {
                        crate::info!(
                            "{}: output size now {}x{}",
                            self.path.display(),
                            vis.0,
                            vis.1
                        );
                        self.vis = vis;
                    }
                }
            }
            if let Some(s) = sample {
                self.last_ts = ts;
                if let Ok(d) = unsafe { s.GetSampleDuration() } {
                    if d > 0 {
                        self.last_dur = d;
                    }
                }
                return Ok(Pending {
                    sample: s,
                    disp: ts + self.loop_offset,
                });
            }
            if flags & RF_EOS != 0 {
                eos_count += 1;
                if eos_count > 2 {
                    return Err("stream produced no frames".into());
                }
                // Seamless loop: continue the timeline right after the last frame.
                self.loop_offset += self.last_ts
                    + if self.last_dur > 0 {
                        self.last_dur
                    } else {
                        r.frame_dur
                    };
                self.last_ts = 0;
                unsafe {
                    r.reader
                        .SetCurrentPosition(&GUID::zeroed(), &pv_i64(0))
                        .map_err(|e| format!("loop seek: {e}"))?;
                }
            }
        }
        Err("decoder stalled".into())
    }

    fn show(&mut self, gfx: &Gfx, p: Pending) -> Result<(), String> {
        self.show_with_access(gfx, p, true)
    }
    fn show_with_access(
        &mut self,
        gfx: &Gfx,
        p: Pending,
        allow_direct: bool,
    ) -> Result<(), String> {
        unsafe {
            let buf = p
                .sample
                .GetBufferByIndex(0)
                .map_err(|e| format!("GetBufferByIndex: {e}"))?;
            let dx: IMFDXGIBuffer = buf.cast().map_err(|_| {
                format!(
                    "SOFTWARE DECODE DETECTED for {} (codec {}): Media Foundation returned a CPU buffer. \
                     LiteWall only plays hardware-decoded video; install the codec extension or re-encode (H.264/HEVC/VP9/AV1).",
                    self.path.display(),
                    self.codec
                )
            })?;
            let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
            dx.GetResource(&ID3D11Texture2D::IID, &mut raw)
                .map_err(|e| format!("IMFDXGIBuffer::GetResource: {e}"))?;
            let src = ID3D11Texture2D::from_raw(raw);
            let sub = dx
                .GetSubresourceIndex()
                .map_err(|e| format!("decoder slice: {e}"))?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut d);
            if self.frames_shown == 0 {
                crate::info!(
                    "MF output format {:?} pool {} flags {:#x}",
                    d.Format,
                    d.ArraySize,
                    d.BindFlags
                );
            }
            if d.MipLevels != 1 || sub >= d.ArraySize {
                return Err("invalid decoder subresource".into());
            }
            let (yf, cf) = match d.Format {
                DXGI_FORMAT_NV12 => (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM),
                DXGI_FORMAT_P010 => (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM),
                f => return Err(format!("unsupported decoder format {f:?}")),
            };
            let same = self.tex.as_ref().is_some_and(|(old, ..)| *old == src);
            let idx = sub as usize;
            let cached = (same && allow_direct)
                .then(|| self.planes.get(idx).cloned().flatten())
                .flatten();
            let views = cached.map(Ok).unwrap_or_else(|| {
                if !allow_direct || d.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 == 0 {
                    return Err("no shader access".to_string());
                }
                Ok((
                    gfx.video_plane(&src, yf, d.ArraySize, sub)?,
                    gfx.video_plane(&src, cf, d.ArraySize, sub)?,
                ))
            });
            match views {
                Ok((y, uv)) => {
                    if !same {
                        self.planes = vec![None; d.ArraySize as usize];
                    }
                    if self.planes[idx].is_none() {
                        self.planes[idx] = Some((y.clone(), uv.clone()));
                    }
                    self.tex = Some((src, y, uv, d.Width, d.Height));
                    self.slice = (d.ArraySize > 1).then_some(sub);
                    self.displayed = Some(p.sample);
                    self.copy_format = None;
                }
                Err(reason) => {
                    // Hardware-only fallback. Commit replacement only after both SRVs exist.
                    if self.copy_format != Some(d.Format)
                        || self
                            .tex
                            .as_ref()
                            .is_none_or(|(_, _, _, w, h)| (*w, *h) != (d.Width, d.Height))
                    {
                        crate::warn!("decoder plane unavailable ({reason}); using GPU copy");
                        d.ArraySize = 1;
                        d.MiscFlags = 0;
                        d.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
                        let mut dst = None;
                        gfx.device
                            .CreateTexture2D(&d, None, Some(&mut dst))
                            .map_err(|e| format!("copy texture: {e}"))?;
                        let dst = dst.ok_or("missing copy texture")?;
                        let y = gfx.srv(&dst, yf)?;
                        let uv = gfx.srv(&dst, cf)?;
                        self.tex = Some((dst, y, uv, d.Width, d.Height));
                        self.copy_format = Some(d.Format);
                        self.planes.clear();
                        self.slice = None;
                        self.displayed = None;
                    }
                    gfx.ctx.CopySubresourceRegion(
                        &self.tex.as_ref().unwrap().0,
                        0,
                        0,
                        0,
                        0,
                        &src,
                        sub,
                        None,
                    );
                }
            }
        }
        self.last_shown = p.disp;
        self.frames_shown += 1;
        Ok(())
    }
}

impl Content for VideoPlayer {
    fn gpu_usage(&self, l: &mut crate::vram::Ledger) {
        // Every cached plane view points into the decoder's own surface array (MF-owned DPB).
        let mut seen: Vec<*mut std::ffi::c_void> = Vec::new();
        for (y, _) in self.planes.iter().flatten() {
            if let Ok(r) = unsafe { y.GetResource() } {
                let raw = r.as_raw();
                if !seen.contains(&raw) {
                    seen.push(raw);
                    l.add("video decoder surfaces (MF pool)", crate::gfx::srv_bytes(y));
                }
            }
        }
        if let Some((t, ..)) = &self.tex {
            l.add("video copy texture", crate::gfx::tex2d_bytes(t));
        }
    }

    fn describe(&self) -> String {
        let (w, h, fd) = self
            .reader
            .as_ref()
            .map_or((0, 0, 0), |r| (r.frame_w, r.frame_h, r.frame_dur));
        format!(
            "video {} [{} {}x{} {:.1}fps, hw-decode, shown={} dropped={}{}]",
            self.path.display(),
            self.codec,
            w,
            h,
            if self.last_dur > 0 {
                1e7 / self.last_dur as f64
            } else if fd > 0 {
                1e7 / fd as f64
            } else {
                0.0
            },
            self.frames_shown,
            self.frames_dropped,
            if self.bridging {
                ", buffered NV12"
            } else if self.reader.is_none() {
                ", decoder released"
            } else {
                match &self.reader {
                    _ if self.copy_format.is_some() => ", GPU copy",
                    Some(r) if self.displayed.is_some() && r.format == DXGI_FORMAT_NV12 => {
                        ", direct NV12"
                    }
                    Some(_) if self.displayed.is_some() => ", direct P010",
                    _ => "",
                }
            }
        )
    }

    fn update(&mut self, gfx: &Gfx, now: Instant) -> Result<bool, String> {
        if !self.playing {
            return Ok(false);
        }
        let mut now = now;
        // Only the first buffered Present bypasses decoder work. Later ticks
        // must advance preroll even when every tick has a due bridge frame.
        let first = !self.bridging;
        let buffered = match self.show_buffered(gfx, now) {
            Ok(true) if first => return Ok(true),
            Ok(shown) => shown,
            Err(e) => {
                crate::warn!("resume buffer unavailable: {e}");
                self.bridge.clear();
                false
            }
        };
        if self.reader.is_none() {
            // SourceReader seeks to a random access point, not necessarily the requested
            // frame. Never present preroll. Keep the monotonic timeline over loop wraps.
            let pos = if self.duration > 0 {
                self.last_shown.rem_euclid(self.duration)
            } else {
                (self.last_shown - self.loop_offset).max(0)
            };
            self.loop_offset = self.last_shown - pos;
            self.last_ts = 0;
            self.open_reader(pos)?;
            self.seeking = Some(Instant::now() + Duration::from_secs(5));
        }
        if let Some(deadline) = self.seeking {
            // Yield to IPC and other displays between small batches. A synchronous
            // ReadSample itself may still block. Never publish an earlier keyframe.
            let batch = Instant::now() + Duration::from_millis(3);
            loop {
                let result = if Instant::now() >= deadline {
                    Err("video seek preroll timed out".into())
                } else {
                    self.read_next()
                };
                let pending = match result {
                    Ok(p) => p,
                    Err(e) => {
                        self.reader = None;
                        self.seeking = None;
                        return Err(e);
                    }
                };
                if pending.disp > self.last_shown
                    || (!self.bridging && pending.disp == self.last_shown)
                {
                    self.pending = Some(pending);
                    self.seeking = None;
                    now = Instant::now();
                    self.resync = !self.bridging
                        || hns(self.clock.elapsed(now)) - self.pending.as_ref().unwrap().disp
                            > self.last_dur;
                    self.bridge.clear();
                    self.bridging = false;
                    break;
                }
                if Instant::now() >= batch {
                    return Ok(buffered);
                }
            }
        }
        let mut changed = false;
        for _ in 0..240 {
            if self.pending.is_none() {
                self.pending = Some(self.read_next()?);
            }
            let disp = self.pending.as_ref().unwrap().disp;
            if self.resync {
                self.clock.set(now, dur(disp));
                self.resync = false;
            }
            let media_now = hns(self.clock.elapsed(now));
            if disp > media_now {
                break;
            }
            let p = self.pending.take().unwrap();
            if media_now - disp > 5_000_000 {
                // >0.5s behind (system stall): re-anchor instead of decoding a backlog.
                crate::warn!(
                    "{}: {}ms behind, resyncing",
                    self.path.display(),
                    (media_now - disp) / 10_000
                );
                self.clock.set(now, dur(disp));
            }
            if changed {
                self.frames_dropped += 1;
                if self.frames_dropped <= 50 {
                    crate::info!(
                        "drop: media_now={}ms disp={}ms late={:.1}ms read_max={:.1}ms",
                        media_now / 10_000,
                        disp / 10_000,
                        (media_now - disp) as f64 / 1e4,
                        self.read_max.as_secs_f64() * 1e3
                    );
                }
            }
            self.show(gfx, p)?;
            changed = true;
        }
        Ok(changed || buffered)
    }

    fn next_deadline(&self) -> Option<Instant> {
        if !self.playing {
            return None;
        }
        match &self.pending {
            Some(p) => Some(self.clock.instant_at(dur(p.disp))),
            None => Some(Instant::now()),
        }
    }

    fn draw(&mut self, gfx: &Gfx, t: &DrawTarget) {
        let Some((_, ysrv, csrv, tw, th)) = &self.tex else {
            return;
        };
        let (vw, vh) = self.vis;
        let pl = fit::place(t.fit, vw, vh, t.w, t.h);
        let su = vw as f32 / *tw as f32;
        let sv = vh as f32 / *th as f32;
        let cb = QuadCB {
            uvr: [pl.uv[0] * su, pl.uv[1] * sv, pl.uv[2] * su, pl.uv[3] * sv],
            yuv: self.yuv,
            ..Default::default()
        }
        .with_ndc_rect(pl.ndc[0], pl.ndc[1], pl.ndc[2], pl.ndc[3]);

        gfx.draw_quad(
            &cb,
            if self.slice.is_some() {
                Pixel::YuvArray
            } else {
                Pixel::Yuv
            },
            &[Some(ysrv.clone()), Some(csrv.clone())],
            &gfx.sampler_linear,
        );
    }

    fn set_playing(&mut self, playing: bool, now: Instant) {
        if playing == self.playing {
            return;
        }
        self.playing = playing;
        if playing {
            self.clock.resume(now);
        } else {
            self.clock.pause(now);
        }
    }

    fn video(&mut self) -> Option<&mut VideoPlayer> {
        Some(self)
    }
    fn ready(&self) -> bool {
        self.tex.is_some()
    }
    fn trim(&mut self) {
        if !self.playing && (self.reader.is_some() || self.tex.is_some()) {
            self.bridging = false;
            // Drop the decoder + its surface pool; recreated (and seeked) on resume.
            self.pending = None;
            self.tex = None;
            self.copy_format = None;
            self.seeking = None;
            self.displayed = None;
            self.slice = None;
            self.planes.clear();
            if let Some(r) = self.reader.take() {
                unsafe {
                    if let Err(e) = r.reader.Flush(ALL_STREAMS) {
                        crate::warn!("Flush video: {e}");
                    }
                    if let Ok(ex) = r.reader.cast::<IMFSourceReaderEx>() {
                        if let Err(e) = ex.RemoveAllTransformsForStream(FIRST_VIDEO) {
                            crate::warn!("Remove video transforms: {e}");
                        }
                    }
                    if let Err(e) = r.reader.SetStreamSelection(ALL_STREAMS, false) {
                        crate::warn!("Deselect video: {e}");
                    }
                }
            }
            crate::info!("{}: decoder released while paused", self.path.display());
        }
    }

    fn time(&self, now: Instant) -> f32 {
        self.clock.elapsed(now).as_secs_f32()
    }
}

#[test]
#[ignore = "requires the bench H.264 file and D3D11 hardware decoder"]
fn nv12_direct_matches_copy_and_trims() {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
    {
        let gfx = Gfx::new().unwrap();
        let mgr = DeviceManager::new(&gfx).unwrap();
        let mut player =
            VideoPlayer::open(&mgr, Path::new("bench/media/h264_1440p60.mp4")).unwrap();
        let (target, rtv, _) = gfx
            .render_texture(256, 144, DXGI_FORMAT_R8G8B8A8_UNORM)
            .unwrap();
        let draw = DrawTarget {
            rtv: &rtv,
            w: 256,
            h: 144,
            fit: crate::config::Fit::Stretch,
            time: 0.0,
            screen: [0; 4],
        };
        let mut slices = std::collections::HashSet::new();
        for _ in 0..16 {
            let p = player.read_next().unwrap();
            let dx: IMFDXGIBuffer =
                unsafe { p.sample.GetBufferByIndex(0).unwrap().cast().unwrap() };
            let sub = unsafe { dx.GetSubresourceIndex().unwrap() };
            slices.insert(sub);
            let copy_sample = Pending {
                sample: p.sample.clone(),
                disp: p.disp,
            };
            player.show(&gfx, p).unwrap();
            assert!(player.displayed.is_some());
            gfx.begin(&rtv, 256, 144, [0.0; 4]);
            player.draw(&gfx, &draw);
            let direct = gfx.readback_rgba(&target).unwrap().2;
            // Test oracle only: original copied-surface path on this exact sample.
            let (src, ..) = player.tex.as_ref().unwrap();
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src.GetDesc(&mut desc) };
            assert_eq!(desc.Format, DXGI_FORMAT_NV12);
            desc.ArraySize = 1;
            desc.MiscFlags = 0;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            let mut tmp = None;
            unsafe {
                gfx.device
                    .CreateTexture2D(&desc, None, Some(&mut tmp))
                    .unwrap()
            };
            let tmp = tmp.unwrap();
            unsafe {
                gfx.ctx
                    .CopySubresourceRegion(&tmp, 0, 0, 0, 0, src, sub, None)
            };
            let y = gfx.srv(&tmp, DXGI_FORMAT_R8_UNORM).unwrap();
            let uv = gfx.srv(&tmp, DXGI_FORMAT_R8G8_UNORM).unwrap();
            gfx.begin(&rtv, 256, 144, [0.0; 4]);
            gfx.draw_quad(
                &QuadCB {
                    yuv: player.yuv,
                    ..Default::default()
                },
                Pixel::Yuv,
                &[Some(y), Some(uv)],
                &gfx.sampler_linear,
            );
            let reference = gfx.readback_rgba(&target).unwrap().2;
            assert!(reference == direct, "decoder slice {sub} differs");
            assert!(reference.chunks_exact(4).any(|p| p[0] > 64));
            player.show_with_access(&gfx, copy_sample, false).unwrap();
            assert!(player.describe().contains("GPU copy"));
            gfx.begin(&rtv, 256, 144, [0.0; 4]);
            player.draw(&gfx, &draw);
            assert!(gfx.readback_rgba(&target).unwrap().2 == reference);
        }
        assert!(slices.len() > 1);
        // Compare a buffered resume frame with *the identical* DXVA sample.
        let next = player.read_next().unwrap();
        let timestamp = next.disp;
        let oracle = Pending {
            sample: next.sample.clone(),
            disp: timestamp,
        };
        player.pending = Some(next);
        let mut budget = 4 * 2560 * 1440 * 3 / 2;
        player.set_playing(false, Instant::now());
        player.buffer_resume(&gfx, &mut budget);
        assert_eq!(budget, 0);
        assert_eq!(player.bridge.len(), 4);
        let last_buffered = player.bridge.back().unwrap().disp;
        let paused_at = player.last_shown;
        player.show(&gfx, oracle).unwrap();
        player.last_shown = paused_at;
        gfx.begin(&rtv, 256, 144, [0.0; 4]);
        player.draw(&gfx, &draw);
        let expected = gfx.readback_rgba(&target).unwrap().2;
        player.trim();
        player.set_playing(true, Instant::now());
        assert!(player.update(&gfx, Instant::now()).unwrap());
        assert_eq!(player.last_shown, timestamp);
        gfx.begin(&rtv, 256, 144, [0.0; 4]);
        player.draw(&gfx, &draw);
        assert!(
            gfx.readback_rgba(&target).unwrap().2 == expected,
            "resume buffer changed pixel values"
        );
        assert!(player.reader.is_none());
        // A slow second tick must skip overdue frames AND start preroll.
        let late = Instant::now() + Duration::from_millis(100);
        assert!(player.update(&gfx, late).unwrap());
        assert!(player.reader.is_some(), "due frames starved decoder reopen");
        assert!(player.last_shown >= last_buffered);
        assert!(player.bridge.is_empty());
        for _ in 0..100 {
            let previous = player.last_shown;
            if player
                .update(&gfx, late + Duration::from_millis(50))
                .unwrap()
            {
                assert!(player.last_shown > previous);
            }
            if !player.bridging {
                break;
            }
        }
        assert!(!player.bridging && player.seeking.is_none());
        player.set_playing(false, Instant::now());
        player.trim();
        assert!(
            player.reader.is_none()
                && player.tex.is_none()
                && player.displayed.is_none()
                && player.pending.is_none()
                && player.planes.is_empty()
        );
    }
    unsafe { CoUninitialize() };
}

pub fn is_video_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| VIDEO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}
