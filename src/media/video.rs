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

pub struct VideoPlayer {
    path: PathBuf,
    mgr: IMFDXGIDeviceManager,
    reader: Option<Reader>,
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
            path: path.to_path_buf(),
            mgr: mgr.mgr.clone(),
            reader: None,
            tex: None,
            yuv: yuv_matrix(709, false),
            pending: None,
            clock: Clock::new(Instant::now()),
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
            let sub = dx.GetSubresourceIndex().unwrap_or(0);
            let mut d = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut d);
            let need_new = match &self.tex {
                Some((_, _, _, w, h)) => *w != d.Width || *h != d.Height,
                None => true,
            };
            if need_new {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: d.Width,
                    Height: d.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: d.Format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut t = None;
                gfx.device
                    .CreateTexture2D(&desc, None, Some(&mut t))
                    .map_err(|e| format!("CreateTexture2D(video): {e}"))?;
                let t = t.unwrap();
                let (yf, cf) = if d.Format == DXGI_FORMAT_P010 {
                    (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM)
                } else {
                    (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM)
                };
                let ysrv = gfx.srv(&t, yf)?;
                let csrv = gfx.srv(&t, cf)?;
                crate::info!(
                    "video texture {}x{} {:?} (decoder pool texture, array size {})",
                    d.Width,
                    d.Height,
                    d.Format,
                    d.ArraySize
                );
                self.tex = Some((t, ysrv, csrv, d.Width, d.Height));
            }
            let (t, ..) = self.tex.as_ref().unwrap();
            gfx.ctx
                .CopySubresourceRegion(t, 0, 0, 0, 0, &src, sub, None);
        }
        self.last_shown = p.disp;
        self.frames_shown += 1;
        Ok(())
    }
}

impl Content for VideoPlayer {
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
            if self.reader.is_none() {
                ", decoder released"
            } else {
                ""
            }
        )
    }

    fn update(&mut self, gfx: &Gfx, now: Instant) -> Result<bool, String> {
        if !self.playing {
            return Ok(false);
        }
        let mut now = now;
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
            let mut pending = self.read_next()?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while pending.disp < self.last_shown {
                if Instant::now() >= deadline {
                    return Err("video seek preroll timed out".into());
                }
                drop(pending);
                pending = self.read_next()?;
            }
            self.pending = Some(pending);
            now = Instant::now();
            self.resync = true;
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
        Ok(changed)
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
            Pixel::Yuv,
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

    fn trim(&mut self) {
        if !self.playing && self.reader.is_some() {
            // Drop the decoder + its surface pool; recreated (and seeked) on resume.
            self.pending = None;
            self.tex = None;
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

pub fn is_video_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| VIDEO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}
