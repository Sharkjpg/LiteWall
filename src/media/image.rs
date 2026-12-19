//! Static images (png/jpg/bmp/static webp) and animated GIF / WebP.
//!
//! Frames are decoded one at a time and uploaded straight to GPU textures, so CPU RAM only
//! ever holds a single decoded frame; the decoded pixels are freed after upload.

use crate::content::{Clock, Content, DrawTarget};
use crate::gfx::{fit, Gfx, Pixel, QuadCB};
use image::AnimationDecoder;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::*;

pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "bmp", "gif", "webp"];

/// GPU memory budget for animated frames (RGBA8). Longer/larger animations are rejected
/// rather than silently eating VRAM.
const ANIM_VRAM_BUDGET: u64 = 768 << 20;

struct Frame {
    _tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    /// Cumulative end time of this frame within the loop.
    end: Duration,
}

pub struct ImageContent {
    path: PathBuf,
    w: u32,
    h: u32,
    frames: Vec<Frame>,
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
        let mut frames = Vec::new();
        let mut n_frames = 0usize;
        let (mut w, mut h) = (0, 0);
        let mut total = Duration::ZERO;
        let mut push =
            |gfx: &Gfx, buf: image::RgbaImage, delay: Duration, mips: bool| -> Result<(), String> {
                w = buf.width();
                h = buf.height();
                let (tex, srv) = gfx.texture_rgba(w, h, buf.as_raw(), mips)?;
                total += delay;
                frames.push(Frame {
                    _tex: tex,
                    srv,
                    end: total,
                });
                Ok(())
            };
        let budget_check = |w: u32, h: u32, n: usize, path: &Path| -> Result<(), String> {
            if (w as u64 * h as u64 * 4) * n as u64 > ANIM_VRAM_BUDGET {
                Err(format!(
                    "animation {} exceeds the {} MB frame budget after {n} frames",
                    path.display(),
                    ANIM_VRAM_BUDGET >> 20
                ))
            } else {
                Ok(())
            }
        };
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
        match animated {
            Some(it) => {
                for f in it {
                    let f = f.map_err(|e| format!("decode frame: {e}"))?;
                    let delay = delay_of(f.delay());
                    let buf = f.into_buffer();
                    n_frames += 1;
                    budget_check(buf.width(), buf.height(), n_frames, path)?;
                    push(gfx, buf, delay, false)?;
                }
            }
            None => {
                let img = image::ImageReader::new(file()?)
                    .with_guessed_format()
                    .map_err(|e| format!("{}: {e}", path.display()))?
                    .decode()
                    .map_err(|e| format!("decode {}: {e}", path.display()))?;
                push(gfx, img.into_rgba8(), Duration::from_secs(3600), true)?;
            }
        }
        if frames.is_empty() {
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
        self.frames
            .partition_point(|f| f.end <= t)
            .min(self.frames.len() - 1)
    }
}

impl Content for ImageContent {
    fn gpu_usage(&self, l: &mut crate::vram::Ledger) {
        for f in &self.frames {
            l.add("image frames", crate::gfx::tex2d_bytes(&f._tex));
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

    fn update(&mut self, _gfx: &Gfx, now: Instant) -> Result<bool, String> {
        if !self.animated() || !self.playing {
            return Ok(false);
        }
        let i = self.frame_at(self.clock.elapsed(now));
        let changed = i != self.current;
        self.current = i;
        Ok(changed)
    }

    fn next_deadline(&self) -> Option<Instant> {
        if !self.animated() || !self.playing {
            return None;
        }
        let el = self.clock.elapsed(Instant::now());
        let loops = el.as_nanos() / self.total.as_nanos().max(1);
        let base = Duration::from_nanos((loops * self.total.as_nanos()) as u64);
        Some(self.clock.instant_at(base + self.frames[self.current].end))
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
            &[Some(self.frames[self.current].srv.clone())],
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
