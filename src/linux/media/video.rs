//! Video wallpapers on Linux: libmpv decodes (VA-API / NVDEC / V4L2 hardware decoding) and
//! renders each new frame into one native-size OpenGL texture through mpv's render API. That
//! texture is then fitted onto every monitor showing the video, like the Windows player.
//!
//! As on Windows, software decoding is refused: a wallpaper that would burn CPU cores is an
//! error, not a fallback (override with `LITEWALL_ALLOW_SOFTWARE=1`, e.g. in a VM).

use super::mpv::{self, Handle, MpvRenderContext, OpenGlFbo, OpenGlInitParams, RenderParam};
use crate::content::{Clock, Content, DrawTarget};
use crate::gfx::{fit, Egl, Gfx, GlHandle, Native, Pixel, QuadCB, Rtv, DXGI_FORMAT_R8G8B8A8_UNORM};
use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub const VIDEO_EXTS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "ts", "m2ts", "mpg", "mpeg", "ogv",
];

pub fn is_video_path(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| VIDEO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Called (from mpv's threads) whenever any player has a new frame; the daemon uses it to
/// wake its event loop.
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

pub fn set_wakeup(f: Box<dyn Fn() + Send + Sync>) {
    let _ = WAKE.set(f);
}

fn wake() {
    if let Some(w) = WAKE.get() {
        w();
    }
}

unsafe extern "C" fn on_update(ctx: *mut c_void) {
    let flag = &*(ctx as *const AtomicBool);
    flag.store(true, Ordering::Release);
    wake();
}

unsafe extern "C" fn get_proc(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let egl = &*(ctx as *const Egl);
    let name = CStr::from_ptr(name).to_string_lossy();
    egl.get_proc_address(&name)
        .map_or(std::ptr::null_mut(), |p| p as *mut c_void)
}

/// What mpv needs from the renderer (the Windows build passes a DXGI device manager here).
pub struct DeviceManager {
    egl: Rc<Egl>,
    native: Native,
    gl: GlHandle,
}

impl DeviceManager {
    pub fn new(gfx: &Gfx) -> Result<DeviceManager, String> {
        Ok(DeviceManager {
            egl: gfx.egl.clone(),
            native: gfx.native,
            gl: gfx.handle(),
        })
    }
}

/// Hardware decoder selection: `LITEWALL_HWDEC` (mpv `--hwdec` syntax) or mpv's safe list.
fn hwdec_option() -> String {
    if let Ok(v) = std::env::var("LITEWALL_HWDEC") {
        return v;
    }
    if has_render_node() {
        "auto-safe".into()
    } else {
        "no".into()
    }
}

/// True when a DRM render node exists. Without one there is no hardware
/// decoder to find, and libva's Wayland backend can crash while probing.
fn has_render_node() -> bool {
    std::fs::read_dir("/dev/dri")
        .map(|d| {
            d.flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        })
        .unwrap_or(false)
}

const PROP_DWIDTH: u64 = 1;
const PROP_DHEIGHT: u64 = 2;

struct Player {
    // Field order matters: the render context must go before the handle.
    render: *mut MpvRenderContext,
    mpv: Handle,
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe { (self.mpv.lib.render_free)(self.render) };
    }
}

pub struct VideoPlayer {
    path: PathBuf,
    egl: Rc<Egl>,
    native: Native,
    gl: GlHandle,
    player: Option<Player>,
    frame_flag: Arc<AtomicBool>,
    /// Poll mpv at least this often even without a wake-up (events, end of file).
    backstop: Instant,
    target: Option<(Rtv, u32, u32)>,
    has_frame: bool,
    playing: bool,
    clock: Clock,
    /// Playback position saved when the decoder was released.
    resume_at: f64,
    codec: String,
    hwdec: String,
    fps: f64,
    /// Display size of the video, kept up to date from mpv property-change events (reading
    /// it synchronously stalls the whole render loop while mpv seeks at every loop point).
    dw: u32,
    dh: u32,
    pub frames_shown: u64,
    pub frames_dropped: u64,
    error: Option<String>,
}

impl VideoPlayer {
    pub fn open(mgr: &DeviceManager, path: &Path) -> Result<VideoPlayer, String> {
        if !path.is_file() {
            return Err(format!("video not found: {}", path.display()));
        }
        let mut v = VideoPlayer {
            path: path.to_path_buf(),
            egl: mgr.egl.clone(),
            native: mgr.native,
            gl: mgr.gl.clone(),
            player: None,
            frame_flag: Arc::new(AtomicBool::new(false)),
            backstop: Instant::now(),
            target: None,
            has_frame: false,
            playing: true,
            clock: Clock::new(Instant::now()),
            resume_at: 0.0,
            codec: String::new(),
            hwdec: String::new(),
            fps: 0.0,
            dw: 0,
            dh: 0,
            frames_shown: 0,
            frames_dropped: 0,
            error: None,
        };
        v.start(0.0)?;
        crate::info!(
            "video {}: {} {}x{} {:.2}fps hwdec={}",
            path.display(),
            v.codec,
            v.target.as_ref().map_or(0, |t| t.1),
            v.target.as_ref().map_or(0, |t| t.2),
            v.fps,
            v.hwdec
        );
        Ok(v)
    }

    fn create_player(&self) -> Result<Player, String> {
        let mpv = Handle::new()?;
        for (k, val) in [
            ("vo", "libmpv"),
            ("hwdec", hwdec_option().as_str()),
            ("audio", "no"),
            ("loop-file", "inf"),
            ("keep-open", "no"),
            ("terminal", "no"),
            ("msg-level", "all=error"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "no"),
            ("osc", "no"),
            ("sub", "no"),
            ("idle", "yes"),
            ("hr-seek", "yes"),
            ("video-timing-offset", "0"),
            // Wallpapers are muted, looping, never interactive: keep demuxer RAM small.
            ("demuxer-max-bytes", "16MiB"),
            ("demuxer-max-back-bytes", "1MiB"),
            ("cache", "no"),
            ("ytdl", "no"),
        ] {
            mpv.set_option(k, val)?;
        }
        mpv.initialize()?;
        mpv.observe_i64(PROP_DWIDTH, "dwidth")?;
        mpv.observe_i64(PROP_DHEIGHT, "dheight")?;
        let mut init = OpenGlInitParams {
            get_proc_address: get_proc,
            get_proc_address_ctx: Rc::as_ptr(&self.egl) as *mut c_void,
        };
        let mut api = *b"opengl\0";
        let mut params = vec![
            RenderParam {
                ty: mpv::RENDER_PARAM_API_TYPE,
                data: api.as_mut_ptr() as *mut c_void,
            },
            RenderParam {
                ty: mpv::RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: &mut init as *mut _ as *mut c_void,
            },
        ];
        // Hardware decoder interop (VA-API/EGL) needs the window system display.
        let interop = if hwdec_option() == "no" {
            Native::Headless
        } else {
            self.native
        };
        match interop {
            Native::X11(d) => params.push(RenderParam {
                ty: mpv::RENDER_PARAM_X11_DISPLAY,
                data: d,
            }),
            Native::Wayland(d) => params.push(RenderParam {
                ty: mpv::RENDER_PARAM_WL_DISPLAY,
                data: d,
            }),
            Native::Headless => {}
        }
        params.push(RenderParam {
            ty: mpv::RENDER_PARAM_INVALID,
            data: std::ptr::null_mut(),
        });
        let mut render: *mut MpvRenderContext = std::ptr::null_mut();
        let r = unsafe { (mpv.lib.render_create)(&mut render, mpv.h, params.as_mut_ptr()) };
        if r < 0 || render.is_null() {
            return Err(format!("mpv_render_context_create: {}", mpv.lib.err(r)));
        }
        unsafe {
            (mpv.lib.render_set_update_callback)(
                render,
                Some(on_update),
                Arc::as_ptr(&self.frame_flag) as *mut c_void,
            )
        };
        Ok(Player { render, mpv })
    }

    /// Create the decoder, load the file at `start` seconds and wait for the first frame.
    fn start(&mut self, start: f64) -> Result<(), String> {
        let player = self.create_player()?;
        let path = self.path.to_string_lossy().into_owned();
        let opts = format!("start={start:.3}");
        player
            .mpv
            .command(&["loadfile", &path, "replace", "0", &opts])
            .or_else(|_| player.mpv.command(&["loadfile", &path, "replace", &opts]))?;
        self.player = Some(player);
        // First frame (so `set` can report codec problems before the config is saved).
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            self.pump_events()?;
            if self.frame_flag.swap(false, Ordering::AcqRel) && self.render_frame()? {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if !self.has_frame {
            self.player = None;
            return Err(format!(
                "{}: no video frame after 8 s (unsupported or broken file)",
                self.path.display()
            ));
        }
        let p = self.player.as_ref().unwrap();
        self.codec = p.mpv.get("video-codec").unwrap_or_default();
        if self.codec.is_empty() {
            self.codec = p.mpv.get("video-format").unwrap_or_default();
        }
        self.hwdec = p.mpv.get("hwdec-current").unwrap_or_default();
        self.fps = p.mpv.get_f64("container-fps").unwrap_or(0.0);
        if (self.hwdec.is_empty() || self.hwdec == "no") && !crate::gfx::software_allowed() {
            self.player = None;
            return Err(format!(
                "no hardware decoder for {} on this GPU; LiteWall does not software-decode wallpapers (set LITEWALL_ALLOW_SOFTWARE=1 to allow)",
                if self.codec.is_empty() { "this video" } else { &self.codec }
            ));
        }
        if !self.playing {
            let _ = self
                .player
                .as_ref()
                .unwrap()
                .mpv
                .set_property("pause", "yes");
        }
        Ok(())
    }

    fn pump_events(&mut self) -> Result<(), String> {
        let Some(p) = &self.player else { return Ok(()) };
        loop {
            let ev = p.mpv.next_event(0.0);
            match ev.id {
                mpv::EVENT_NONE => return Ok(()),
                mpv::EVENT_PROPERTY_CHANGE => {
                    if let Some((prop, value)) = ev.property {
                        let v = value.and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                        match prop {
                            PROP_DWIDTH => self.dw = v,
                            PROP_DHEIGHT => self.dh = v,
                            _ => {}
                        }
                    }
                }
                mpv::EVENT_END_FILE => {
                    if let Some((reason, code)) = ev.end {
                        if reason == mpv::END_FILE_REASON_ERROR {
                            let e = format!(
                                "{}: playback failed: {}",
                                self.path.display(),
                                p.mpv.lib.err(code)
                            );
                            self.error = Some(e.clone());
                            return Err(e);
                        }
                    }
                }
                mpv::EVENT_SHUTDOWN => return Err("mpv shut down".into()),
                _ => {}
            }
        }
    }

    /// Render mpv's current frame into the native-size texture. True when a frame was drawn.
    fn render_frame(&mut self) -> Result<bool, String> {
        let Some(p) = &self.player else {
            return Ok(false);
        };
        let flags = unsafe { (p.mpv.lib.render_update)(p.render) };
        if flags & mpv::RENDER_UPDATE_FRAME == 0 {
            return Ok(false);
        }
        let (w, h) = (self.dw, self.dh);
        if w == 0 || h == 0 {
            return Ok(false);
        }
        {
            let gfx = &self.gl;
            if self.target.as_ref().is_none_or(|t| t.1 != w || t.2 != h) {
                let (_, rtv, _) = gfx.render_texture(w, h, DXGI_FORMAT_R8G8B8A8_UNORM)?;
                self.target = Some((rtv, w, h));
            }
            let (rtv, _, _) = self.target.as_ref().unwrap();
            let mut fbo = OpenGlFbo {
                fbo: rtv.fbo.0.get() as i32,
                w: w as i32,
                h: h as i32,
                internal_format: glow::RGBA8 as i32,
            };
            let mut flip: i32 = 0;
            let mut block: i32 = 0;
            let mut params = [
                RenderParam {
                    ty: mpv::RENDER_PARAM_OPENGL_FBO,
                    data: &mut fbo as *mut _ as *mut c_void,
                },
                RenderParam {
                    ty: mpv::RENDER_PARAM_FLIP_Y,
                    data: &mut flip as *mut _ as *mut c_void,
                },
                RenderParam {
                    ty: mpv::RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                    data: &mut block as *mut _ as *mut c_void,
                },
                RenderParam {
                    ty: mpv::RENDER_PARAM_INVALID,
                    data: std::ptr::null_mut(),
                },
            ];
            // Our sampler objects would override mpv's texture filtering.
            gfx.prepare_foreign();
            let r = unsafe { (p.mpv.lib.render_render)(p.render, params.as_mut_ptr()) };
            gfx.reset_state();
            if r < 0 {
                return Err(format!("mpv render: {}", p.mpv.lib.err(r)));
            }
        }
        self.has_frame = true;
        self.frames_shown += 1;
        Ok(true)
    }

    fn release(&mut self) {
        if let Some(p) = &self.player {
            self.resume_at = p.mpv.get_f64("time-pos").unwrap_or(self.resume_at);
        }
        self.player = None;
        (self.dw, self.dh) = (0, 0);
    }

    pub fn decoder_active(&self) -> bool {
        self.player.is_some()
    }

    pub fn hwdec(&self) -> &str {
        &self.hwdec
    }
}

impl Content for VideoPlayer {
    fn gpu_usage(&self, l: &mut crate::vram::Ledger) {
        // mpv's decoder surfaces and its own intermediate textures are not visible here;
        // they show up as untracked memory.
        if let Some((rt, ..)) = &self.target {
            l.add("video render target", crate::gfx::tex2d_bytes(&rt.tex));
        }
    }

    fn describe(&self) -> String {
        let (w, h) = self.target.as_ref().map_or((0, 0), |t| (t.1, t.2));
        format!(
            "video {} [{} {}x{} {:.1}fps, {}, shown={}{}]",
            self.path.display(),
            self.codec,
            w,
            h,
            self.fps,
            if self.hwdec.is_empty() || self.hwdec == "no" {
                "software decode".to_string()
            } else {
                format!("hw-decode ({})", self.hwdec)
            },
            self.frames_shown,
            if self.player.is_none() {
                ", decoder released"
            } else {
                ""
            }
        )
    }

    fn issues(&self) -> Vec<String> {
        self.error.iter().cloned().collect()
    }

    fn update(&mut self, _gfx: &Gfx, now: Instant) -> Result<bool, String> {
        self.backstop = now + Duration::from_millis(250);
        if !self.playing {
            return Ok(false);
        }
        if self.player.is_none() {
            let at = self.resume_at;
            self.start(at)?;
            return Ok(true);
        }
        self.pump_events()?;
        if !self.frame_flag.swap(false, Ordering::AcqRel) {
            return Ok(false);
        }
        self.render_frame()
    }

    fn next_deadline(&self) -> Option<Instant> {
        // mpv's update callback raises the flag and wakes the daemon when a frame is due.
        if !self.playing {
            return None;
        }
        // A released decoder restarts on the next update.
        if self.player.is_none() || self.frame_flag.load(Ordering::Acquire) {
            Some(Instant::now())
        } else {
            Some(self.backstop)
        }
    }

    fn draw(&mut self, gfx: &Gfx, t: &DrawTarget) {
        let Some((rtv, w, h)) = &self.target else {
            return;
        };
        let pl = fit::place(t.fit, *w, *h, t.w, t.h);
        let cb = QuadCB {
            uvr: pl.uv,
            ..Default::default()
        }
        .with_ndc_rect(pl.ndc[0], pl.ndc[1], pl.ndc[2], pl.ndc[3]);
        gfx.draw_quad(
            &cb,
            Pixel::Rgba,
            &[Some(rtv.tex.clone())],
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
        if let Some(p) = &self.player {
            let _ = p
                .mpv
                .set_property("pause", if playing { "no" } else { "yes" });
        }
    }

    fn video(&mut self) -> Option<&mut VideoPlayer> {
        Some(self)
    }

    fn ready(&self) -> bool {
        self.has_frame
    }

    /// Paused for a while: release the decoder (and its hardware surfaces). The last frame
    /// stays in the texture, and playback resumes from the same position.
    fn trim(&mut self) {
        if !self.playing && self.player.is_some() {
            self.release();
        }
    }

    fn time(&self, now: Instant) -> f32 {
        self.clock.elapsed(now).as_secs_f32()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: at every loop point mpv's core is busy seeking for ~200 ms; reading a
    /// property synchronously in the render path froze every monitor for that long.
    #[test]
    fn looping_video_never_blocks_the_render_loop() {
        let dir = std::env::temp_dir().join(format!("litewall-loop-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let clip = dir.join("loop.mp4");
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=1280x720:rate=60:duration=0.5")
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("skipping: ffmpeg/libx264 unavailable");
            return;
        }
        std::env::set_var("LITEWALL_ALLOW_SOFTWARE", "1");
        let gfx = match Gfx::new() {
            Ok(g) => g,
            Err(e) => return eprintln!("skipping: {e}"),
        };
        let mgr = DeviceManager::new(&gfx).unwrap();
        let mut v = match VideoPlayer::open(&mgr, &clip) {
            Ok(v) => v,
            Err(e) => return eprintln!("skipping: {e}"),
        };
        // Several loop points of the 0.5 s clip.
        let end = Instant::now() + Duration::from_secs(3);
        let mut worst = Duration::ZERO;
        let first = v.frames_shown;
        while Instant::now() < end {
            let t = Instant::now();
            v.update(&gfx, t).unwrap();
            worst = worst.max(t.elapsed());
            std::thread::sleep(Duration::from_millis(2));
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(v.frames_shown - first > 60, "video did not play");
        // The regression stalls for ~200 ms. CPU contention alone (parallel tests, software
        // rendering) reaches 50-95 ms, so the limit sits between the two.
        assert!(
            worst < Duration::from_millis(150),
            "update() blocked for {worst:?}"
        );
    }

    #[test]
    fn video_extensions() {
        assert!(is_video_path(Path::new("/a/b.MP4")));
        assert!(is_video_path(Path::new("x.webm")));
        assert!(!is_video_path(Path::new("x.png")));
    }
}
