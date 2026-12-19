//! Static images (png/jpg/bmp/static webp) and animated GIF / WebP.
//!
//! Frames are decoded one at a time. Short animations upload every frame as its own texture.
//! Longer ones keep each frame LZ4-compressed in RAM (lossless) and refill a single texture
//! when the displayed frame changes, so VRAM holds one frame instead of the whole loop.

use crate::content::{Clock, Content, DrawTarget};
use crate::gfx::{fit, Gfx, Pixel, QuadCB};
use image::AnimationDecoder;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::*;

pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "bmp", "gif", "webp"];

/// Animations whose frames fit in this much RGBA8 stay fully resident on the GPU (no CPU
/// work per frame). Larger ones are streamed through one texture.
const ANIM_RESIDENT_BUDGET: u64 = 32 << 20;
/// RAM budget for LZ4-compressed frames of a streamed animation. Larger ones are rejected
/// rather than silently eating memory.
const ANIM_RAM_BUDGET: u64 = 512 << 20;

enum Frames {
    /// One texture per frame.
    Resident(Vec<(ID3D11Texture2D, ID3D11ShaderResourceView)>),
    /// One texture, refilled from compressed frames when the displayed frame changes.
    Streamed {
        tex: ID3D11Texture2D,
        srv: ID3D11ShaderResourceView,
        packed: Vec<Vec<u8>>,
        scratch: Vec<u8>,
        uploaded: usize,
    },
}

impl Frames {
    fn len(&self) -> usize {
        match self {
            Frames::Resident(v) => v.len(),
            Frames::Streamed { packed, .. } => packed.len(),
        }
    }

    fn srv(&self, i: usize) -> &ID3D11ShaderResourceView {
        match self {
            Frames::Resident(v) => &v[i].1,
            Frames::Streamed { srv, .. } => srv,
        }
    }

    /// Make frame `i` the one the streamed texture holds.
    fn upload(&mut self, gfx: &Gfx, i: usize, w: u32) -> Result<(), String> {
        if let Frames::Streamed {
            tex,
            packed,
            scratch,
            uploaded,
            ..
        } = self
        {
            if *uploaded != i {
                let n = lz4_flex::decompress_into(&packed[i], scratch)
                    .map_err(|e| format!("animation frame {i}: {e}"))?;
                if n != scratch.len() {
                    return Err(format!("animation frame {i}: {n} bytes"));
                }
                unsafe {
                    gfx.ctx.UpdateSubresource(
                        &*tex,
                        0,
                        None,
                        scratch.as_ptr() as *const _,
                        w * 4,
                        0,
                    )
                };
                *uploaded = i;
            }
        }
        Ok(())
    }
}

pub struct ImageContent {
    path: PathBuf,
    w: u32,
    h: u32,
    frames: Frames,
    /// Cumulative end time of each frame within the loop.
    ends: Vec<Duration>,
    total: Duration,
    clock: Clock,
    current: usize,
    playing: bool,
}

pub fn is_image_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn delay_of(d: image::Delay) -> Duration {
    let (n, dn) = d.numer_denom_ms();
    let ms = if dn == 0 {
        100
    } else {
        n as u64 / dn.max(1) as u64
    };
    // Browsers clamp tiny GIF delays (0/10ms) to 100ms; do the same.
    Duration::from_millis(if ms < 20 { 100 } else { ms })
}

impl ImageContent {
    pub fn open(gfx: &Gfx, path: &Path) -> Result<ImageContent, String> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let file = || {
            std::fs::File::open(path)
                .map(BufReader::new)
                .map_err(|e| format!("open {}: {e}", path.display()))
        };
        let (mut w, mut h) = (0, 0);
        let mut ends = Vec::new();
        let mut total = Duration::ZERO;
        let animated: Option<image::Frames> = match ext.as_str() {
            "gif" => Some(
                image::codecs::gif::GifDecoder::new(file()?)
                    .map_err(|e| format!("gif: {e}"))?
                    .into_frames(),
            ),
            "webp" => {
                let d = image::codecs::webp::WebPDecoder::new(file()?)
                    .map_err(|e| format!("webp: {e}"))?;
                if d.has_animation() {
                    Some(d.into_frames())
                } else {
                    None
                }
            }
            _ => None,
        };
        let frames = match animated {
            Some(it) => {
                let mut packed: Vec<Vec<u8>> = Vec::new();
                let mut packed_bytes = 0u64;
                for f in it {
                    let f = f.map_err(|e| format!("decode frame: {e}"))?;
                    let delay = delay_of(f.delay());
                    let buf = f.into_buffer();
                    if packed.is_empty() {
                        (w, h) = buf.dimensions();
                    } else if buf.dimensions() != (w, h) {
                        return Err(format!("{}: frame size changed", path.display()));
                    }
                    let p = lz4_flex::compress(buf.as_raw());
                    packed_bytes += p.len() as u64;
                    if packed_bytes > ANIM_RAM_BUDGET {
                        return Err(format!(
                            "animation {} exceeds the {} MB compressed frame budget after {} frames",
                            path.display(),
                            ANIM_RAM_BUDGET >> 20,
                            packed.len() + 1
                        ));
                    }
                    packed.push(p);
                    total += delay;
                    ends.push(total);
                }
                let frame_bytes = w as u64 * h as u64 * 4;
                let mut scratch = vec![0u8; frame_bytes as usize];
                if frame_bytes * packed.len() as u64 <= ANIM_RESIDENT_BUDGET {
                    let mut v = Vec::with_capacity(packed.len());
                    for p in &packed {
                        lz4_flex::decompress_into(p, &mut scratch)
                            .map_err(|e| format!("animation frame: {e}"))?;
                        v.push(gfx.texture_rgba(w, h, &scratch, false)?);
                    }
                    Frames::Resident(v)
                } else if packed.is_empty() {
                    Frames::Resident(vec![])
                } else {
                    lz4_flex::decompress_into(&packed[0], &mut scratch)
                        .map_err(|e| format!("animation frame: {e}"))?;
                    let (tex, srv) = gfx.texture_rgba_updatable(w, h, &scratch)?;
                    crate::info!(
                        "image {}: streaming {} frames through one texture ({:.1} MB compressed in RAM, {:.1} MB would be resident)",
                        path.display(),
                        packed.len(),
                        packed_bytes as f64 / 1048576.0,
                        (frame_bytes * packed.len() as u64) as f64 / 1048576.0
                    );
                    Frames::Streamed {
                        tex,
                        srv,
                        packed,
                        scratch,
                        uploaded: 0,
                    }
                }
            }
            None => {
                let img = image::ImageReader::new(file()?)
                    .with_guessed_format()
                    .map_err(|e| format!("{}: {e}", path.display()))?
                    .decode()
                    .map_err(|e| format!("decode {}: {e}", path.display()))?
                    .into_rgba8();
                (w, h) = img.dimensions();
                total = Duration::from_secs(3600);
                ends.push(total);
                Frames::Resident(vec![gfx.texture_rgba(w, h, img.as_raw(), true)?])
            }
        };
        if frames.len() == 0 {
            return Err(format!("{}: no frames", path.display()));
        }
        crate::info!(
            "image {}: {}x{} frames={} loop={:?}",
            path.display(),
            w,
            h,
            frames.len(),
            total
        );
        Ok(ImageContent {
            path: path.to_path_buf(),
            w,
            h,
            frames,
            ends,
            total,
            clock: Clock::new(Instant::now()),
            current: 0,
            playing: true,
        })
    }

    fn animated(&self) -> bool {
        self.frames.len() > 1
    }

    fn frame_at(&self, t: Duration) -> usize {
        if !self.animated() || self.total.is_zero() {
            return 0;
        }
        let t = Duration::from_nanos((t.as_nanos() % self.total.as_nanos()) as u64);
        self.ends
            .partition_point(|e| *e <= t)
            .min(self.ends.len() - 1)
    }
}

impl Content for ImageContent {
    fn gpu_usage(&self, l: &mut crate::vram::Ledger) {
        match &self.frames {
            Frames::Resident(v) => {
                for (t, _) in v {
                    l.add("image frames", crate::gfx::tex2d_bytes(t));
                }
            }
            Frames::Streamed { tex, .. } => {
                l.add("image frames (streamed)", crate::gfx::tex2d_bytes(tex))
            }
        }
    }

    fn describe(&self) -> String {
        if self.animated() {
            format!(
                "animation {} [{}x{}, {} frames, {:.1}s loop]",
                self.path.display(),
                self.w,
                self.h,
                self.frames.len(),
                self.total.as_secs_f32()
            )
        } else {
            format!("image {} [{}x{}]", self.path.display(), self.w, self.h)
        }
    }

    fn update(&mut self, gfx: &Gfx, now: Instant) -> Result<bool, String> {
        if !self.animated() || !self.playing {
            return Ok(false);
        }
        let i = self.frame_at(self.clock.elapsed(now));
        let changed = i != self.current;
        self.current = i;
        if changed {
            self.frames.upload(gfx, i, self.w)?;
        }
        Ok(changed)
    }

    fn next_deadline(&self) -> Option<Instant> {
        if !self.animated() || !self.playing {
            return None;
        }
        let now = Instant::now();
        let el = self.clock.elapsed(now);
        // Due now if the loop has moved past the frame on screen; otherwise when the frame
        // that should be showing ends. (Using `self.current` alone pointed a wrapped loop's
        // last frame at the end of the *next* loop, freezing the animation for a full loop.)
        let i = self.frame_at(el);
        if i != self.current {
            return Some(now);
        }
        let loops = el.as_nanos() / self.total.as_nanos().max(1);
        let base = Duration::from_nanos((loops * self.total.as_nanos()) as u64);
        Some(self.clock.instant_at(base + self.ends[i]))
    }

    fn draw(&mut self, gfx: &Gfx, t: &DrawTarget) {
        let pl = fit::place(t.fit, self.w, self.h, t.w, t.h);
        let cb = QuadCB {
            uvr: pl.uv,
            ..Default::default()
        }
        .with_ndc_rect(pl.ndc[0], pl.ndc[1], pl.ndc[2], pl.ndc[3]);
        gfx.draw_quad(
            &cb,
            Pixel::Rgba,
            &[Some(self.frames.srv(self.current).clone())],
            &gfx.sampler_linear,
        );
    }

    fn set_playing(&mut self, playing: bool, now: Instant) {
        self.playing = playing;
        if playing {
            self.clock.resume(now)
        } else {
            self.clock.pause(now)
        }
    }

    fn time(&self, now: Instant) -> f32 {
        self.clock.elapsed(now).as_secs_f32()
    }
}
