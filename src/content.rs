//! Renderable content: anything that can be shown on one or more monitor surfaces.

use crate::config::Fit;
use crate::gfx::Gfx;
#[cfg(not(windows))]
use crate::gfx::RtObj as ID3D11RenderTargetView;
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows::Win32::Graphics::Direct3D11::ID3D11RenderTargetView;

pub struct DrawTarget<'a> {
    pub rtv: &'a ID3D11RenderTargetView,
    pub w: u32,
    pub h: u32,
    pub fit: Fit,
    /// Seconds since content start (for shader time uniforms).
    pub time: f32,
    /// Monitor rectangle in virtual-screen pixels (for cursor parallax). Zero = unknown.
    pub screen: [i32; 4],
}

pub trait Content {
    /// Scene cadence only; video and image animations use media timestamps.
    fn set_scene_fps(&mut self, _fps: u32) {}
    /// Human readable one-liner for `litewall status`.
    fn describe(&self) -> String;
    /// Everything that loaded but is drawn differently from Wallpaper Engine.
    fn issues(&self) -> Vec<String> {
        Vec::new()
    }
    /// Advance to `now`. Returns true when the visible image changed (surfaces need a redraw).
    fn update(&mut self, gfx: &Gfx, now: Instant) -> Result<bool, String>;
    /// When `update` should next be called. `None` = static (never, until something changes).
    fn next_deadline(&self) -> Option<Instant>;
    /// Draw into a target (already bound and cleared by the caller).
    fn draw(&mut self, gfx: &Gfx, t: &DrawTarget);
    /// Pause / resume playback (decoders must stop doing work while paused).
    fn set_playing(&mut self, playing: bool, now: Instant);
    /// Called after content has been paused for a while: drop heavyweight resources
    /// (decoders) that can be recreated on resume.
    fn trim(&mut self) {}
    /// Only standalone players can migrate after releasing all device resources.
    fn web_ref(&self) -> bool {
        false
    }
    /// Web content draws itself into the surface windows (no swapchain).
    fn web(&mut self) -> Option<&mut crate::web::WebContent> {
        None
    }
    fn video(&mut self) -> Option<&mut crate::media::video::VideoPlayer> {
        None
    }
    /// Keep the previous composed frame visible until a resumed source has pixels.
    fn ready(&self) -> bool {
        true
    }
    /// Seconds of content time for shader animation.
    fn time(&self, _now: Instant) -> f32 {
        0.0
    }
    /// Add the GPU resources this content holds to `l` (for `litewall vram`).
    fn gpu_usage(&self, _l: &mut crate::vram::Ledger) {}
}

/// Pausable monotonic clock.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    origin: Instant,
    paused_at: Option<Instant>,
}

impl Clock {
    pub fn new(now: Instant) -> Clock {
        Clock {
            origin: now,
            paused_at: None,
        }
    }
    pub fn elapsed(&self, now: Instant) -> Duration {
        let t = self.paused_at.map_or(now, |p| p.min(now));
        t.saturating_duration_since(self.origin)
    }
    pub fn pause(&mut self, now: Instant) {
        if self.paused_at.is_none() {
            self.paused_at = Some(now);
        }
    }
    pub fn resume(&mut self, now: Instant) {
        if let Some(p) = self.paused_at.take() {
            self.origin += now.saturating_duration_since(p);
        }
    }
    pub fn paused(&self) -> bool {
        self.paused_at.is_some()
    }
    /// Re-anchor so that `elapsed(now) == at`.
    pub fn set(&mut self, now: Instant, at: Duration) {
        self.origin = now.checked_sub(at).unwrap_or(now);
        if self.paused_at.is_some() {
            self.paused_at = Some(now);
        }
    }
    /// Wall-clock instant at which elapsed() reaches `at` (assumes running).
    pub fn instant_at(&self, at: Duration) -> Instant {
        self.origin + at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_pause_resume() {
        let t0 = Instant::now();
        let mut c = Clock::new(t0);
        let ms = Duration::from_millis;
        assert_eq!(c.elapsed(t0 + ms(100)), ms(100));
        c.pause(t0 + ms(100));
        assert_eq!(c.elapsed(t0 + ms(500)), ms(100));
        c.resume(t0 + ms(500));
        assert_eq!(c.elapsed(t0 + ms(600)), ms(200));
        c.set(t0 + ms(600), ms(50));
        assert_eq!(c.elapsed(t0 + ms(650)), ms(100));
    }
}
