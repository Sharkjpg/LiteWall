//! The LiteWall daemon (Linux): owns the OpenGL context, one wallpaper window per assigned
//! monitor, the content slots (shared between monitors showing the same wallpaper),
//! occlusion tracking, the tray icon and the IPC socket.
//!
//! Same design as the Windows daemon: a single-threaded loop that sleeps in poll(2) on the
//! display connection and a wake pipe until the next frame deadline. Nothing runs while every
//! display is covered or paused.

use crate::config::{Assignment, Config, Fit};
use crate::content::{Content, DrawTarget};
use crate::desktop::{DSurface, Desktop, DesktopEvent};
use crate::gfx::{Gfx, Rtv, DXGI_FORMAT_B8G8R8A8_UNORM};
use crate::loader::{self, LoadCtx};
use crate::media::video::DeviceManager;
use crate::monitors::{self, Monitor};
use crate::occlusion::{self, CoverReason, OcclusionConfig};
use crate::tray::{Event, Tray};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::os::fd::RawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

static REDRAW_ALL: AtomicBool = AtomicBool::new(false);
static OCC_DIRTY: AtomicBool = AtomicBool::new(true);
static WAKE_W: AtomicI32 = AtomicI32::new(-1);

pub fn request_redraw_all() {
    REDRAW_ALL.store(true, Ordering::Relaxed);
    wake();
}

/// Wake the daemon loop from any thread (IPC, tray, decoder callbacks).
pub fn wake() {
    let fd = WAKE_W.load(Ordering::Relaxed);
    if fd >= 0 {
        let b = 1u8;
        unsafe {
            write(fd, &b, 1);
        }
    }
}

extern "C" {
    fn pipe2(fds: *mut i32, flags: i32) -> i32;
    fn write(fd: i32, buf: *const u8, n: usize) -> isize;
    fn read(fd: i32, buf: *mut u8, n: usize) -> isize;
    fn close(fd: i32) -> i32;
    fn malloc_trim(pad: usize) -> i32;
}
const O_NONBLOCK: i32 = 0o4000;
const O_CLOEXEC: i32 = 0o2000000;

fn drain_pipe(fd: RawFd) {
    let mut buf = [0u8; 64];
    while unsafe { read(fd, buf.as_mut_ptr(), buf.len()) } > 0 {}
}

/// Poll interval for the occlusion backstop while something is playing / while idle.
const OCC_POLL_ACTIVE: Duration = Duration::from_millis(250);
const OCC_POLL_IDLE: Duration = Duration::from_millis(500);
/// Release decoders after content has been paused this long.
const TRIM_AFTER: Duration = Duration::from_millis(250);
/// Where the kernel lists power supplies, and how rarely it is read.
const POWER_SUPPLY_DIR: &str = "/sys/class/power_supply";
const BATTERY_POLL: Duration = Duration::from_secs(5);

/// Whether the machine runs on battery according to the supplies listed in `dir`: a system
/// battery is discharging and no system Mains/USB supply is online. Anything missing or
/// unreadable counts as "not on battery", so a desktop never pauses by mistake.
fn on_battery(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut discharging = false;
    // Look at every listed supply: any online external one ends the search, a discharging battery is remembered.
    for supply in entries.flatten().map(|e| e.path()) {
        // One sysfs attribute, without its trailing newline ("" if it cannot be read).
        let attr = |name: &str| {
            std::fs::read_to_string(supply.join(name))
                .map(|s| s.trim().to_owned())
                .unwrap_or_default()
        };
        // Mice, headsets and the like have batteries that say nothing about this machine.
        if attr("scope") == "Device" {
            continue;
        }
        match attr("type").as_str() {
            "Battery" => discharging |= attr("status") == "Discharging",
            // External power wins, even if a battery still reports discharging.
            "Mains" | "USB" if attr("online") == "1" => return false,
            _ => {}
        }
    }
    discharging
}

/// Whether this PC runs on battery right now (for `litewall battery`).
pub fn on_battery_now() -> bool {
    on_battery(Path::new(POWER_SUPPLY_DIR))
}

/// `litewall battery on|off`: store `req["on"]` through `save` and return the reply. `cfg` keeps
/// its old value if saving fails. The daemon's next `step`, which follows every request, then
/// pauses or resumes through `BatteryPause::poll`, so other pause reasons are not touched.
pub fn battery_command(
    cfg: &mut Config,
    req: &Value,
    save: impl FnOnce(&Config) -> std::io::Result<()>,
) -> Value {
    // A malformed request must not count as "off".
    let Some(on) = req["on"].as_bool() else {
        return fail("expected on: true or false");
    };
    let old = std::mem::replace(&mut cfg.pause_on_battery, on);
    // Persist before replying, so success is only reported once the setting is stored.
    if let Err(e) = save(cfg) {
        cfg.pause_on_battery = old; // Not saved: keep using the previous value.
        return fail(format!("save config: {e}"));
    }
    let state = if on { "on" } else { "off" };
    ok(format!("pause on battery {state}"))
}

/// The battery pause reason, kept apart from the manual pause and occlusion so that
/// plugging in only lifts what unplugging caused.
#[derive(Default)]
struct BatteryPause {
    active: bool,
    /// Earliest next read of the supplies (`None` = read at the next chance).
    next_poll: Option<Instant>,
}

impl BatteryPause {
    /// Refresh `active`, at most once per `BATTERY_POLL`. Returns true when it changed.
    fn poll(&mut self, enabled: bool, dir: &Path, now: Instant) -> bool {
        let was = self.active;
        if !enabled {
            // Setting off: never touch `dir`, and drop a pause left over from before.
            *self = Self::default();
        } else if self.next_poll.is_none_or(|t| now >= t) {
            self.next_poll = Some(now + BATTERY_POLL);
            self.active = on_battery(dir);
        }
        was != self.active
    }

    /// `next`, pulled earlier if the supplies are due for a read before then, so plugging in
    /// or unplugging is noticed even when nothing else would wake the daemon.
    fn wake_by(&self, next: Instant) -> Instant {
        self.next_poll.map_or(next, |t| t.min(next))
    }

    /// Whether everything is paused: by the user, by the battery, or both.
    fn or_manual(&self, user_paused: bool) -> bool {
        user_paused || self.active
    }
}

/// Whether an output still lacks a frame of wallpaper `key`. `shown` is `None` when there is
/// no output at all: nothing could be drawn into it, so it must not keep a decoder running.
fn lacks_frame(shown: Option<Option<&str>>, key: &str) -> bool {
    shown.is_some_and(|frame| frame != Some(key))
}

/// A window on screen plus the offscreen frame it shows.
struct Output {
    /// Key of the wallpaper whose frame this output holds (`None` until one is drawn).
    shown: Option<String>,
    ds: DSurface,
    egl: khronos_egl::Surface,
    frame: Rtv,
}

struct Surface {
    mon: Monitor,
    output: Option<Output>,
    retry_at: Option<Instant>,
    resumed: Option<Instant>,
    w: u32,
    h: u32,
    key: Option<String>,
    fit: Fit,
    error: Option<String>,
    covered: Option<CoverReason>,
    dirty: bool,
    /// The window lost its contents (X11 Expose): show the last frame again.
    exposed: bool,
    presents: u64,
    cap: u32,
    next_present: Option<Instant>,
    /// Next playlist change on this monitor (`Some` while its playlist is active).
    rotate_at: Option<Instant>,
}

struct Slot {
    content: Box<dyn Content>,
    playing: bool,
    paused_since: Option<Instant>,
    trimmed: bool,
}

pub struct Options {
    pub tray: bool,
    /// Benchmark mode: never pause for covered monitors.
    pub ignore_occlusion: bool,
}

pub struct Daemon {
    // Field order is drop order: content before the GL context before the display.
    slots: HashMap<String, Slot>,
    surfaces: Vec<Surface>,
    mgr: DeviceManager,
    gfx: Gfx,
    desktop: Desktop,
    cfg: Config,
    tray: Tray,
    user_paused: bool,
    battery: BatteryPause,
    ipc_rx: Receiver<(Value, Sender<Value>)>,
    wake_r: RawFd,
    next_occ_poll: Instant,
    occ_followups: Vec<Instant>,
    rebuild_at: Option<Instant>,
    started: Instant,
    quit: bool,
    ignore_occlusion: bool,
    ws_trimmed: bool,
    trim_after_load: Option<Instant>,
    /// Next preview frame for Plasma's edit mode (`Some` while it is on).
    edit_frames_at: Option<Instant>,
    /// KDE Plasma integration (KWin script, wallpaper plugin markers); undone on drop.
    _plasma: Option<crate::desktop::plasma::PlasmaIntegration>,
    occ_checks: u64,
    occ_time: Duration,
}

/// (resident, anonymous resident ~ private, peak resident) in bytes.
fn mem_info() -> (u64, u64, u64) {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |k: &str| {
        s.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l[k.len()..].split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    (field("VmRSS:"), field("RssAnon:"), field("VmHWM:"))
}

/// GPU memory this process's DRM clients hold, from `/proc/self/fdinfo` (amdgpu, i915/xe,
/// nouveau... report `drm-total-<region>`): (vram, gtt) bytes. The kernel's equivalent of
/// DXGI's per-process dedicated / shared usage. None if no fd reports it.
fn drm_memory() -> Option<(u64, u64)> {
    let mut seen = std::collections::HashSet::new();
    let (mut vram, mut gtt, mut any) = (0u64, 0u64, false);
    for e in std::fs::read_dir("/proc/self/fdinfo").ok()?.flatten() {
        let Ok(s) = std::fs::read_to_string(e.path()) else {
            continue;
        };
        let mut id = None;
        let (mut v, mut g) = (None, None);
        for l in s.lines() {
            let Some((k, val)) = l.split_once(':') else {
                continue;
            };
            let bytes = || {
                let mut it = val.split_whitespace();
                let n: u64 = it.next()?.parse().ok()?;
                Some(match it.next() {
                    Some("KiB") => n << 10,
                    Some("MiB") => n << 20,
                    Some("GiB") => n << 30,
                    _ => n,
                })
            };
            match k.trim() {
                "drm-client-id" => id = Some(val.trim().to_string()),
                "drm-total-vram" | "drm-memory-vram" => v = bytes(),
                "drm-total-gtt" | "drm-memory-gtt" => g = bytes(),
                _ => {}
            }
        }
        // Several fds can share one client (dup'd fds); count each client once.
        if let Some(id) = id {
            if (v.is_some() || g.is_some()) && seen.insert(id) {
                any = true;
                vram += v.unwrap_or(0);
                gtt += g.unwrap_or(0);
            }
        }
    }
    any.then_some((vram, gtt))
}

fn trim_heap() {
    unsafe {
        malloc_trim(0);
    }
}

fn ok(msg: impl Into<String>) -> Value {
    json!({"ok": true, "msg": msg.into()})
}
fn fail(msg: impl Into<String>) -> Value {
    json!({"ok": false, "msg": msg.into()})
}

impl Daemon {
    pub fn new(opts: &Options) -> Result<Daemon, String> {
        let listener = crate::ipc::bind().map_err(|e| format!("IPC socket: {e}"))?;
        let desktop = Desktop::connect()?;
        crate::info!("desktop: {}", desktop.describe());
        // KDE Plasma (Wayland): draw behind Plasma's see-through desktop. Only the daemon
        // owns this: other processes that connect to the desktop (the browser window, the
        // compatibility checker) must not touch Plasma or the markers.
        let plasma = (desktop.kind() == crate::desktop::Kind::Wayland)
            .then(|| {
                crate::desktop::plasma::PlasmaIntegration::start(Config::load().plasma_integration)
            })
            .flatten();
        let gfx = Gfx::with_native(desktop.native())?;
        crate::info!("GPU: {}", gfx.adapter_name);
        let mgr = DeviceManager::new(&gfx)?;
        let mut cfg = Config::load();
        // A saved pause is not restored: a wallpaper engine that boots frozen looks broken.
        cfg.paused = false;

        let mut fds = [-1i32; 2];
        if unsafe { pipe2(fds.as_mut_ptr(), O_NONBLOCK | O_CLOEXEC) } != 0 {
            return Err(format!("pipe2: {}", std::io::Error::last_os_error()));
        }
        let old = WAKE_W.swap(fds[1], Ordering::Relaxed);
        if old >= 0 {
            unsafe { close(old) };
        }
        crate::media::video::set_wakeup(Box::new(wake));

        let tray = Tray::create(opts.tray);

        let (tx, rx) = std::sync::mpsc::channel::<(Value, Sender<Value>)>();
        crate::ipc::serve(listener, move |req| {
            let (rtx, rrx) = std::sync::mpsc::channel();
            if tx.send((req, rtx)).is_err() {
                return fail("daemon shutting down");
            }
            wake();
            rrx.recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| fail("daemon did not answer in time"))
        })
        .map_err(|e| format!("IPC server: {e}"))?;

        let now = Instant::now();
        let user_paused = false;
        let mut d = Daemon {
            _plasma: plasma,
            slots: HashMap::new(),
            surfaces: Vec::new(),
            mgr,
            gfx,
            desktop,
            cfg,
            tray,
            user_paused,
            battery: BatteryPause::default(),
            ipc_rx: rx,
            wake_r: fds[0],
            next_occ_poll: now,
            occ_followups: Vec::new(),
            rebuild_at: None,
            started: now,
            quit: false,
            ignore_occlusion: opts.ignore_occlusion,
            ws_trimmed: false,
            trim_after_load: None,
            edit_frames_at: None,
            occ_checks: 0,
            occ_time: Duration::ZERO,
        };
        d.rebuild_surfaces();
        d.tray.set_paused(d.user_paused);
        Ok(d)
    }

    fn load_ctx(&self) -> LoadCtx<'_> {
        LoadCtx {
            gfx: &self.gfx,
            mgr: &self.mgr,
            cfg: &self.cfg,
        }
    }

    fn drop_output(gfx: &Gfx, desktop: &mut Desktop, out: Output) {
        gfx.destroy_surface(out.egl);
        desktop.destroy_surface(out.ds.id);
    }

    /// Re-read the monitor layout and (re)assign content. Windows are created lazily, only
    /// for monitors that show something.
    fn rebuild_surfaces(&mut self) {
        for mut s in self.surfaces.drain(..) {
            if let Some(o) = s.output.take() {
                Self::drop_output(&self.gfx, &mut self.desktop, o);
            }
        }
        let _ = self.gfx.make_current(None);
        let mons = self.desktop.monitors();
        crate::info!("{} monitor(s)", mons.len());
        for m in mons {
            let (w, h) = (m.rect.width().max(1) as u32, m.rect.height().max(1) as u32);
            crate::info!(
                "monitor {} {}x{} @{}Hz at ({},{}){}",
                m.short_name(),
                w,
                h,
                m.refresh_hz,
                m.rect.left,
                m.rect.top,
                if m.primary { " primary" } else { "" }
            );
            self.surfaces.push(Surface {
                rotate_at: self
                    .cfg
                    .playlists
                    .get(m.short_name())
                    .filter(|p| p.active && p.valid())
                    .map(|p| Instant::now() + Duration::from_secs(p.seconds)),
                mon: m,
                output: None,
                retry_at: None,
                resumed: None,
                w,
                h,
                key: None,
                fit: Fit::Cover,
                error: None,
                covered: None,
                dirty: true,
                exposed: false,
                presents: 0,
                cap: 0,
                next_present: None,
            });
        }
        self.assign_all();
        OCC_DIRTY.store(true, Ordering::Relaxed);
    }

    fn ensure_slot(&mut self, spec: &str) -> Result<String, String> {
        let key = loader::canonical_key(spec);
        if !self.slots.contains_key(&key) {
            let t0 = Instant::now();
            let _ = self.gfx.make_current(None);
            let content = loader::load(&self.load_ctx(), spec)?;
            crate::info!(
                "loaded {} in {:?}: {}",
                key,
                t0.elapsed(),
                content.describe()
            );
            self.slots.insert(
                key.clone(),
                Slot {
                    content,
                    playing: true,
                    paused_since: None,
                    trimmed: false,
                },
            );
            self.trim_after_load = Some(Instant::now() + Duration::from_secs(2));
        }
        Ok(key)
    }

    fn assign_all(&mut self) {
        // Release wallpapers no surface will show *before* loading new ones, so a switch
        // never holds the old and the new content on the GPU at the same time. Outputs keep
        // their last frame meanwhile.
        let wanted: Vec<String> = self
            .surfaces
            .iter()
            .filter_map(|s| {
                self.cfg
                    .monitors
                    .get(s.mon.short_name())
                    .map(|a| loader::canonical_key(&a.path))
            })
            .collect();
        if self.slots.keys().any(|k| !wanted.contains(k)) {
            let _ = self.gfx.make_current(None);
            self.slots.retain(|k, _| wanted.contains(k));
            for s in &mut self.surfaces {
                if s.key.as_ref().is_some_and(|k| !self.slots.contains_key(k)) {
                    s.key = None;
                }
            }
            self.gfx.trim();
        }
        for i in 0..self.surfaces.len() {
            let a = self
                .cfg
                .monitors
                .get(self.surfaces[i].mon.short_name())
                .cloned();
            let s = &mut self.surfaces[i];
            s.dirty = true;
            s.error = None;
            s.retry_at = None;
            s.cap = self
                .cfg
                .monitor_fps
                .get(s.mon.short_name())
                .copied()
                .unwrap_or(0)
                .min(1000);
            s.next_present = None;
            match a {
                // Monitors without a LiteWall wallpaper keep showing the normal desktop.
                None => {
                    s.key = None;
                    if let Some(o) = s.output.take() {
                        Self::drop_output(&self.gfx, &mut self.desktop, o);
                        self.gfx.trim();
                    }
                }
                Some(a) => {
                    s.fit = a.fit;
                    match self.ensure_slot(&a.path) {
                        Ok(k) => self.surfaces[i].key = Some(k),
                        Err(e) => {
                            crate::error!("{}: {e}", self.surfaces[i].mon.short_name());
                            self.surfaces[i].key = None;
                            self.surfaces[i].error = Some(e);
                        }
                    }
                }
            }
        }
        let used: Vec<String> = self.surfaces.iter().filter_map(|s| s.key.clone()).collect();
        self.slots.retain(|k, _| used.contains(k));
        self.update_play_states(Instant::now());
        // KDE Plasma: tell LiteWall's Plasma wallpaper plugin which monitors to leave
        // see-through (the others show Plasma's previous wallpaper).
        let live: Vec<(String, bool)> = self
            .surfaces
            .iter()
            .map(|s| (s.mon.short_name().to_string(), s.key.is_some()))
            .collect();
        crate::desktop::plasma::publish(&live);
    }

    /// Decide for each slot whether it should be decoding.
    fn update_play_states(&mut self, now: Instant) {
        let global_pause = self.battery.or_manual(self.user_paused);
        // On battery only: rendering is what normally creates an output, and paused content is
        // never rendered. Create missing ones here so they can receive their first frame.
        if self.battery.active && !self.user_paused {
            for i in 0..self.surfaces.len() {
                let s = &self.surfaces[i];
                if s.key.is_some() && s.covered.is_none() && s.output.is_none() {
                    // A failed creation leaves no output until its retry time has passed.
                    self.ensure_output(i, now);
                }
            }
        }
        for (key, slot) in self.slots.iter_mut() {
            let visible = self
                .surfaces
                .iter()
                .any(|s| s.key.as_deref() == Some(key) && s.covered.is_none());
            // On battery only: a wallpaper some visible output has no frame of yet (daemon
            // start, new wallpaper, resize) plays until it is drawn, instead of freezing blank.
            let first_frame = !self.user_paused
                && self.surfaces.iter().any(|s| {
                    s.key.as_deref() == Some(key)
                        && s.covered.is_none()
                        && lacks_frame(s.output.as_ref().map(|o| o.shown.as_deref()), key)
                });
            let want = visible && (!global_pause || first_frame);
            if want != slot.playing {
                slot.content.set_playing(want, now);
                slot.playing = want;
                if want {
                    slot.paused_since = None;
                    for s in &mut self.surfaces {
                        if s.key.as_ref() == Some(key) && s.covered.is_none() {
                            s.resumed = Some(now);
                            s.next_present = None;
                            s.dirty = true;
                        }
                    }
                    slot.trimmed = false;
                    crate::info!("resume {key}");
                } else {
                    slot.paused_since = Some(now);
                    crate::info!("pause {key}");
                }
            }
        }
        if self.slots.values().any(|s| s.playing) {
            self.ws_trimmed = false;
        }
    }

    fn check_occlusion(&mut self, now: Instant) {
        let t0 = Instant::now();
        let mons: Vec<Monitor> = self.surfaces.iter().map(|s| s.mon.clone()).collect();
        let rects: Vec<_> = mons.iter().map(|m| m.rect).collect();
        let wins = self.desktop.windows(&mons);
        let cfg = OcclusionConfig {
            union_threshold: self.cfg.occlusion_threshold,
            ..Default::default()
        };
        let mut cov = occlusion::compute_coverage(&rects, &wins, &cfg);
        if self.ignore_occlusion {
            cov.iter_mut().for_each(|c| *c = None);
        }
        self.occ_checks += 1;
        self.occ_time += t0.elapsed();
        let mut changed = false;
        for (s, c) in self.surfaces.iter_mut().zip(cov) {
            if s.covered != c {
                crate::info!(
                    "{} {}",
                    s.mon.short_name(),
                    match c {
                        Some(r) => format!("covered ({r:?}) -> rendering frozen"),
                        None => "uncovered -> rendering resumed".into(),
                    }
                );
                if c.is_none() {
                    s.next_present = None;
                    s.dirty = true;
                }
                s.covered = c;
                changed = true;
            }
        }
        if changed {
            self.update_play_states(now);
        }
    }

    /// Create the window, its EGL surface and its offscreen frame.
    fn open_output(&mut self, i: usize) -> Result<(), String> {
        let visual = self.gfx.native_visual_id();
        let s = &mut self.surfaces[i];
        let ds = self.desktop.create_surface(&s.mon, visual)?;
        // SAFETY: `ds` was just created by the desktop backend and is not destroyed before this call returns.
        let created = unsafe { self.gfx.create_window_surface(ds.native_window) };
        // Without an EGL surface the new window is useless: remove it and report why.
        let egl = match created {
            Ok(e) => e,
            Err(e) => {
                self.desktop.destroy_surface(ds.id);
                return Err(e);
            }
        };
        let frame = match self
            .gfx
            .render_texture(ds.w, ds.h, DXGI_FORMAT_B8G8R8A8_UNORM)
        {
            Ok((_, rtv, _)) => rtv,
            Err(e) => {
                self.gfx.destroy_surface(egl);
                self.desktop.destroy_surface(ds.id);
                return Err(e);
            }
        };
        let s = &mut self.surfaces[i];
        crate::info!(
            "window for {}: {}x{} pixels",
            s.mon.short_name(),
            ds.w,
            ds.h
        );
        s.w = ds.w;
        s.h = ds.h;
        // The window and its EGL surface were created: keep them so this monitor is drawn from now on.
        s.output = Some(Output {
            shown: None,
            ds,
            egl,
            frame,
        });
        Ok(())
    }

    /// Make sure surface `i` has an output. False while creation is failing.
    fn ensure_output(&mut self, i: usize, now: Instant) -> bool {
        if self.surfaces[i].output.is_some() {
            return true;
        }
        // A recent failure: wait for the retry time instead of hammering the display server.
        if self.surfaces[i].retry_at.is_some_and(|t| now < t) {
            return false;
        }
        let _ = self.gfx.make_current(None);
        let opened = self.open_output(i);
        let s = &mut self.surfaces[i];
        match opened {
            // The new window is empty, so it needs a draw.
            Ok(()) => s.dirty = true,
            Err(e) => {
                crate::error!("{}: {e}", s.mon.short_name());
                s.error = Some(e);
                s.retry_at = Some(now + Duration::from_secs(5));
                s.dirty = false;
            }
        }
        // Report whether there is a window to draw into, so callers can skip this surface if not.
        s.output.is_some()
    }

    // Draw the surface's current wallpaper frame (black if it has none) and present it, creating the window first if needed.
    fn render_surface(&mut self, i: usize, now: Instant) {
        // Nothing to draw into until the window exists.
        if !self.ensure_output(i, now) {
            return;
        }
        let s = &mut self.surfaces[i];
        let out = s.output.as_ref().unwrap();
        let _ = self.gfx.make_current(None);
        self.gfx.begin(&out.frame, s.w, s.h, [0.0, 0.0, 0.0, 1.0]);
        if let Some(slot) = s.key.as_ref().and_then(|k| self.slots.get_mut(k)) {
            let time = slot.content.time(now);
            let t = DrawTarget {
                rtv: &out.frame,
                w: s.w,
                h: s.h,
                fit: s.fit,
                time,
                screen: [
                    s.mon.rect.left,
                    s.mon.rect.top,
                    s.mon.rect.right,
                    s.mon.rect.bottom,
                ],
            };
            slot.content.draw(&self.gfx, &t);
            // Remember what this output now holds (see `update_play_states`).
            if let Some(o) = s.output.as_mut() {
                o.shown = s.key.clone();
            }
        }
        self.present(i, now);
    }

    /// Show surface `i`'s frame in its window.
    fn present(&mut self, i: usize, now: Instant) {
        let s = &mut self.surfaces[i];
        let Some(out) = s.output.as_ref() else {
            return;
        };
        let r = self.gfx.present(&out.frame, out.egl, s.w, s.h);
        let _ = self.gfx.make_current(None);
        s.dirty = false;
        s.exposed = false;
        match r {
            Ok(()) => {
                if let Some(start) = s.resumed.take() {
                    crate::info!(
                        "{} resume to present {:.2} ms",
                        s.mon.short_name(),
                        start.elapsed().as_secs_f64() * 1000.0
                    );
                }
                s.presents += 1;
                if s.cap != 0 {
                    let period = Duration::from_secs_f64(1.0 / s.cap as f64);
                    let due = s.next_present.unwrap_or(now) + period;
                    s.next_present = Some(if due <= now { now + period } else { due });
                }
            }
            Err(e) => {
                crate::error!(
                    "{}: present: {e}; recreating the window",
                    s.mon.short_name()
                );
                let o = s.output.take().unwrap();
                s.error = Some(e);
                s.retry_at = Some(now + Duration::from_secs(2));
                s.dirty = true;
                Self::drop_output(&self.gfx, &mut self.desktop, o);
            }
        }
    }

    fn capture(&mut self, i: usize) -> Result<(u32, u32, Vec<u8>), String> {
        let now = Instant::now();
        let s = &self.surfaces[i];
        let _ = self.gfx.make_current(None);
        let (tex, rtv, _srv) = self
            .gfx
            .render_texture(s.w, s.h, DXGI_FORMAT_B8G8R8A8_UNORM)?;
        self.gfx.begin(&rtv, s.w, s.h, [0.0, 0.0, 0.0, 1.0]);
        if let Some(slot) = s.key.as_ref().and_then(|k| self.slots.get_mut(k)) {
            if !slot.content.ready() {
                // A released decoder: the window still shows the last frame.
                if let Some(o) = &s.output {
                    return self.gfx.readback_rgba(&o.frame.tex);
                }
            }
            let time = slot.content.time(now);
            let t = DrawTarget {
                rtv: &rtv,
                w: s.w,
                h: s.h,
                fit: s.fit,
                time,
                screen: [
                    s.mon.rect.left,
                    s.mon.rect.top,
                    s.mon.rect.right,
                    s.mon.rect.bottom,
                ],
            };
            slot.content.draw(&self.gfx, &t);
        }
        self.gfx.readback_rgba(&tex)
    }

    /// The last frame shown on every monitor LiteWall draws on, for Plasma's edit mode.
    fn write_edit_frames(&mut self) {
        let _ = self.gfx.make_current(None);
        let frames: Vec<(String, u32, u32, Vec<u8>)> = self
            .surfaces
            .iter()
            .filter(|s| s.key.is_some())
            .filter_map(|s| {
                let o = s.output.as_ref()?;
                let (w, h, px) = self.gfx.readback_rgba(&o.frame.tex).ok()?;
                Some((s.mon.short_name().to_string(), w, h, px))
            })
            .collect();
        crate::desktop::plasma::write_frames(frames);
    }

    fn snapshot(&mut self, i: usize, out: &str) -> Result<String, String> {
        let (w, h, px) = self.capture(i)?;
        image::save_buffer(out, &px, w, h, image::ExtendedColorType::Rgba8)
            .map_err(|e| format!("save {out}: {e}"))?;
        Ok(format!("wrote {out} ({w}x{h})"))
    }

    /// Tracked GPU allocations by category vs. what the kernel charges this process.
    fn vram(&self) -> Value {
        use crate::vram::{mb, Ledger};
        let mut l = Ledger::default();
        for s in &self.surfaces {
            if let Some(o) = &s.output {
                l.add("output frames", crate::gfx::tex2d_bytes(&o.frame.tex));
            }
        }
        let mut per_slot = serde_json::Map::new();
        for (key, slot) in &self.slots {
            let mut sl = Ledger::default();
            slot.content.gpu_usage(&mut sl);
            for (k, (n, b)) in &sl.items {
                let e = l.items.entry(k).or_default();
                e.0 += n;
                e.1 += b;
            }
            per_slot.insert(
                key.clone(),
                json!({"tracked_mb": mb(sl.total()), "playing": slot.playing, "trimmed": slot.trimmed, "categories": sl.to_json()}),
            );
        }
        let tracked = l.total();
        let vm = drm_memory();
        json!({
            "ok": true,
            "dedicated_mb": vm.map(|v| mb(v.0)),
            "shared_mb": vm.map(|v| mb(v.1)),
            "tracked_mb": mb(tracked),
            "untracked_mb": vm.map(|v| mb(v.0.saturating_sub(tracked))),
            "note": "dedicated/shared = drm-total-vram/gtt of this process; untracked includes window-surface buffers, mpv's decoder surfaces and driver allocations",
            "categories": l.to_json(),
            "slots": per_slot,
        })
    }

    /// Start (`playlist`) or stop (`stop_playlist`) the playlist of the selected monitors.
    fn playlist_command(&mut self, req: &Value) -> Result<String, String> {
        let mons: Vec<Monitor> = self.surfaces.iter().map(|s| s.mon.clone()).collect();
        let idx =
            monitors::resolve_selector(&mons, req["monitor"].as_str().ok_or("Missing monitor")?)?;
        let mut cfg = self.cfg.clone();
        let mut delay = None;
        if req["cmd"] == "playlist" {
            let mut p: crate::config::Playlist =
                serde_json::from_value(req["playlist"].clone()).map_err(|e| e.to_string())?;
            if !p.valid() {
                return Err(
                    "Choose at least two different wallpapers and a valid interval.".into(),
                );
            }
            p.active = true;
            // Starting a playlist means "play": clear a global pause so it rotates.
            cfg.paused = false;
            let fit = req["fit"].as_str().unwrap_or("cover").parse::<Fit>()?;
            self.ensure_slot(&p.items[0])?;
            for &i in &idx {
                let name = mons[i].short_name();
                cfg.monitors.insert(
                    name.into(),
                    Assignment {
                        path: p.items[0].clone(),
                        fit,
                    },
                );
                cfg.playlists.insert(name.into(), p.clone());
            }
            delay = Some(Duration::from_secs(p.seconds));
        } else {
            for &i in &idx {
                if let Some(p) = cfg.playlists.get_mut(mons[i].short_name()) {
                    p.active = false;
                }
            }
        }
        cfg.save()
            .map_err(|e| format!("Saving playlist failed: {e}"))?;
        self.cfg = cfg;
        let now = Instant::now();
        for &i in &idx {
            self.surfaces[i].rotate_at = delay.map(|d| now + d);
        }
        if delay.is_some() {
            self.user_paused = false;
            self.tray.set_paused(false);
            self.assign_all();
        }
        Ok("Playlist updated".into())
    }

    /// Move every monitor whose playlist is due to its next wallpaper. Covered monitors wait
    /// until they can be seen again.
    fn rotate(&mut self, now: Instant) {
        let mut changed = false;
        for i in 0..self.surfaces.len() {
            if self.surfaces[i].covered.is_some()
                || !self.surfaces[i].rotate_at.is_some_and(|t| t <= now)
            {
                continue;
            }
            let name = self.surfaces[i].mon.short_name().to_owned();
            let Some(p) = self.cfg.playlists.get(&name).cloned() else {
                self.surfaces[i].rotate_at = None;
                continue;
            };
            self.surfaces[i].rotate_at = Some(now + Duration::from_secs(p.seconds));
            let Some(current) = self.cfg.monitors.get(&name).map(|a| a.path.clone()) else {
                continue;
            };
            let start = p.next_index(&current);
            let n = p.items.len();
            for offset in 0..n {
                let path = p.items[(start + offset) % n].clone();
                if path == current {
                    continue;
                }
                match self.ensure_slot(&path) {
                    Ok(_) => {
                        if let Some(a) = self.cfg.monitors.get_mut(&name) {
                            a.path = path;
                        }
                        changed = true;
                        break;
                    }
                    Err(e) => crate::warn!("Playlist {name} skipped {path}: {e}"),
                }
            }
        }
        if changed {
            // Like on Windows, no config write per change: the queue itself is saved.
            self.assign_all();
        }
    }

    fn status(&self) -> Value {
        let (rss, private, peak) = mem_info();
        let mons: Vec<Value> = self
            .surfaces
            .iter()
            .enumerate()
            .map(|(i, s)| {
                json!({
                    "index": i + 1,
                    "device": s.mon.short_name(),
                    "rect": [s.mon.rect.left, s.mon.rect.top, s.mon.rect.right, s.mon.rect.bottom],
                    "size": [s.w, s.h],
                    "refresh_hz": s.mon.refresh_hz,
                    "primary": s.mon.primary,
                    "wallpaper": self.cfg.monitors.get(s.mon.short_name()).map(|a| a.path.clone()),
                    "fit": s.fit,
                    "position_ms": s.key.as_ref().and_then(|k| self.slots.get(k)).map(|sl| sl.content.time(Instant::now())*1000.0),
                    "content": s.key.as_ref().and_then(|k| self.slots.get(k)).map(|sl| sl.content.describe()),
                    "playing": s.key.as_ref().and_then(|k| self.slots.get(k)).map(|sl| sl.playing),
                    "covered": s.covered.map(|c| format!("{c:?}")),
                    "window": s.output.is_some(),
                    "presents": s.presents,
                    "fps_cap": s.cap,
                    "playlist_active": s.rotate_at.is_some(),
                    "error": s.error,
                })
            })
            .collect();
        json!({
            "ok": true,
            "pid": std::process::id(),
            "gpu": self.gfx.adapter_name,
            "desktop": self.desktop.describe(),
            "paused": self.user_paused,
            "fps_cap": self.cfg.fps_cap,
            "session_locked": false,
            "uptime_s": self.started.elapsed().as_secs(),
            "working_set_mb": rss as f64 / 1048576.0,
            "private_mb": private as f64 / 1048576.0,
            "peak_working_set_mb": peak as f64 / 1048576.0,
            "dedicated_vram_mb": drm_memory().map(|v| crate::vram::mb(v.0)),
            "shared_vram_mb": drm_memory().map(|v| crate::vram::mb(v.1)),
            "web": Value::Null,
            "decoders_active": self.slots.values().filter(|s| !s.trimmed).count(),
            "occlusion_checks": self.occ_checks,
            "occlusion_avg_us": if self.occ_checks > 0 { self.occ_time.as_micros() as u64 / self.occ_checks } else { 0 },
            "monitors": mons,
        })
    }

    fn handle_ipc(&mut self, req: Value) -> Value {
        let cmd = req.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        let now = Instant::now();
        match cmd {
            "ping" => ok("pong"),
            "status" | "list" => self.status(),
            "vram" => self.vram(),
            "scene_fps" => {
                let Some(rate @ 0..=240) = req["fps_cap"].as_u64() else {
                    return fail("expected scene fps_cap from 0 to 240");
                };
                let mut cfg = self.cfg.clone();
                cfg.fps_cap = rate as u32;
                if let Err(e) = cfg.save() {
                    return fail(format!("saving scene FPS: {e}"));
                }
                self.cfg = cfg;
                for slot in self.slots.values_mut() {
                    slot.content.set_scene_fps(self.cfg.fps_cap);
                }
                ok("Scene FPS updated")
            }
            "pause" | "resume" | "toggle" => {
                self.user_paused = match cmd {
                    "pause" => true,
                    "resume" => false,
                    _ => !self.user_paused,
                };
                self.cfg.paused = self.user_paused;
                let _ = self.cfg.save();
                self.update_play_states(now);
                self.tray.set_paused(self.user_paused);
                ok(if self.user_paused {
                    "paused"
                } else {
                    "resumed"
                })
            }
            "set" | "clear" => {
                let sel = req.get("monitor").and_then(|v| v.as_str()).unwrap_or("all");
                let mons: Vec<Monitor> = self.surfaces.iter().map(|s| s.mon.clone()).collect();
                let idx = match monitors::resolve_selector(&mons, sel) {
                    Ok(i) => i,
                    Err(e) => return fail(e),
                };
                if cmd == "clear" {
                    for i in &idx {
                        self.cfg.monitors.remove(mons[*i].short_name());
                    }
                } else {
                    let Some(path) = req.get("path").and_then(|v| v.as_str()) else {
                        return fail("missing path");
                    };
                    let fit: Fit = match req.get("fit").and_then(|v| v.as_str()).map(|f| f.parse())
                    {
                        Some(Ok(f)) => f,
                        Some(Err(e)) => return fail(e),
                        None => Fit::Cover,
                    };
                    // Validate before persisting: the CLI gets the real load error.
                    if let Err(e) = self.ensure_slot(path) {
                        return fail(e);
                    }
                    // Choosing a wallpaper means "play this": clear a global pause.
                    self.user_paused = false;
                    self.cfg.paused = false;
                    for i in &idx {
                        self.cfg.monitors.insert(
                            mons[*i].short_name().to_string(),
                            Assignment {
                                path: path.to_string(),
                                fit,
                            },
                        );
                    }
                }
                // Picking or clearing a wallpaper by hand ends that monitor's playlist.
                for &i in &idx {
                    self.surfaces[i].rotate_at = None;
                    if let Some(p) = self.cfg.playlists.get_mut(mons[i].short_name()) {
                        p.active = false;
                    }
                }
                if let Err(e) = self.cfg.save() {
                    crate::warn!("saving config: {e}");
                }
                self.assign_all();
                self.tray.set_paused(self.user_paused);
                let names: Vec<&str> = idx.iter().map(|i| mons[*i].short_name()).collect();
                let errs: Vec<String> = idx
                    .iter()
                    .filter_map(|i| self.surfaces[*i].error.clone())
                    .collect();
                if errs.is_empty() {
                    ok(format!(
                        "{} on {}",
                        if cmd == "clear" { "cleared" } else { "set" },
                        names.join(", ")
                    ))
                } else {
                    fail(errs.join("; "))
                }
            }
            "playlist" | "stop_playlist" => match self.playlist_command(&req) {
                Ok(msg) => ok(msg),
                Err(e) => fail(e),
            },
            "web" => fail(crate::web::UNSUPPORTED),
            // Takes effect in the `step` that follows this request.
            "battery" => battery_command(&mut self.cfg, &req, Config::save),
            "wallpaper_dir" => {
                // `path`: the folder holding the wallpapers; null = auto-detect.
                let dir = req
                    .get("path")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| crate::we::steam::normalize_wallpaper_dir(std::path::Path::new(s)));
                self.cfg.wallpaper_dir = dir;
                if let Err(e) = self.cfg.save() {
                    return fail(format!("save config: {e}"));
                }
                self.slots.clear();
                self.rebuild_surfaces();
                ok(crate::we::steam::describe_location(&self.cfg))
            }
            "reload" => {
                self.cfg = Config::load();
                self.user_paused = self.cfg.paused;
                self.tray.set_paused(self.user_paused);
                self.slots.clear();
                self.rebuild_surfaces();
                ok("reloaded")
            }
            "snapshot" => {
                let sel = req.get("monitor").and_then(|v| v.as_str()).unwrap_or("1");
                let out = req
                    .get("out")
                    .and_then(|v| v.as_str())
                    .unwrap_or("litewall-snapshot.png")
                    .to_string();
                let mons: Vec<Monitor> = self.surfaces.iter().map(|s| s.mon.clone()).collect();
                match monitors::resolve_selector(&mons, sel) {
                    Ok(i) => match self.snapshot(i[0], &out) {
                        Ok(m) => ok(m),
                        Err(e) => fail(e),
                    },
                    Err(e) => fail(e),
                }
            }
            "occlusion" => {
                self.check_occlusion(now);
                let mons: Vec<Monitor> = self.surfaces.iter().map(|s| s.mon.clone()).collect();
                let rects: Vec<_> = mons.iter().map(|m| m.rect).collect();
                let wins = self.desktop.windows(&mons);
                let fr = occlusion::coverage_fractions(&rects, &wins);
                let cov: Vec<Value> = self
                    .surfaces
                    .iter()
                    .zip(fr)
                    .map(|(s, f)| {
                        let on: Vec<Value> = wins
                            .iter()
                            .filter(|w| w.eligible() && w.rect.intersect(&s.mon.rect).area() > 0)
                            .map(|w| json!({"class": w.class, "rect": [w.rect.left, w.rect.top, w.rect.right, w.rect.bottom], "maximized": w.maximized}))
                            .collect();
                        json!({"device": s.mon.short_name(), "covered": s.covered.map(|c| format!("{c:?}")), "union_fraction": f, "windows": on})
                    })
                    .collect();
                json!({"ok": true, "monitors": cov})
            }
            "quit" => {
                self.quit = true;
                ok("bye")
            }
            other => fail(format!("unknown command '{other}'")),
        }
    }

    fn handle_events(&mut self) {
        for ev in self.tray.drain() {
            match ev {
                Event::TogglePause => {
                    self.handle_ipc(json!({"cmd": "toggle"}));
                }
                Event::Reload => {
                    self.handle_ipc(json!({"cmd": "reload"}));
                }
                Event::Quit => self.quit = true,
                Event::OpenBrowser => {
                    // litewall-ui sits next to the daemon; it is a single-instance GTK app, so
                    // a second click just raises the open window.
                    let exe = std::env::current_exe()
                        .map(|p| p.with_file_name("litewall-ui"))
                        .unwrap_or_else(|_| "litewall-ui".into());
                    match std::process::Command::new(&exe)
                        .stdin(std::process::Stdio::null())
                        .spawn()
                    {
                        // Reap it when it exits so no zombie is left behind.
                        Ok(mut child) => {
                            std::thread::spawn(move || child.wait());
                        }
                        Err(e) => crate::warn!("cannot start {}: {e}", exe.display()),
                    }
                }
                Event::OpenLog => {
                    let p = crate::config::log_path();
                    if let Err(e) = std::process::Command::new("xdg-open").arg(p).spawn() {
                        crate::warn!("xdg-open: {e}");
                    }
                }
            }
        }
        while let Ok((req, reply)) = self.ipc_rx.try_recv() {
            let resp = self.handle_ipc(req);
            let _ = reply.send(resp);
        }
    }

    fn handle_desktop(&mut self, evs: Vec<DesktopEvent>) {
        let now = Instant::now();
        for ev in evs {
            match ev {
                DesktopEvent::MonitorsChanged => {
                    // Outputs change in bursts (hotplug, mode set): settle first.
                    self.rebuild_at = Some(now + Duration::from_millis(300));
                }
                DesktopEvent::WindowsChanged => OCC_DIRTY.store(true, Ordering::Relaxed),
                DesktopEvent::Exposed(id) => {
                    if let Some(s) = self
                        .surfaces
                        .iter_mut()
                        .find(|s| s.output.as_ref().is_some_and(|o| o.ds.id == id))
                    {
                        s.exposed = true;
                    }
                }
                DesktopEvent::Resized(id, w, h) => {
                    let Some(i) = self
                        .surfaces
                        .iter()
                        .position(|s| s.output.as_ref().is_some_and(|o| o.ds.id == id))
                    else {
                        continue;
                    };
                    let _ = self.gfx.make_current(None);
                    match self.gfx.render_texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM) {
                        Ok((_, rtv, _)) => {
                            let s = &mut self.surfaces[i];
                            let o = s.output.as_mut().unwrap();
                            o.frame = rtv;
                            // The new frame texture is empty until drawn again.
                            o.shown = None;
                            o.ds.w = w;
                            o.ds.h = h;
                            s.w = w;
                            s.h = h;
                            s.dirty = true;
                            s.next_present = None;
                            crate::info!("{} resized to {w}x{h}", s.mon.short_name());
                        }
                        Err(e) => crate::error!("resize: {e}"),
                    }
                }
                DesktopEvent::Closed(id) => {
                    if let Some(s) = self
                        .surfaces
                        .iter_mut()
                        .find(|s| s.output.as_ref().is_some_and(|o| o.ds.id == id))
                    {
                        crate::warn!(
                            "{}: the compositor closed the wallpaper surface",
                            s.mon.short_name()
                        );
                        let o = s.output.take().unwrap();
                        s.retry_at = Some(now + Duration::from_secs(2));
                        s.dirty = true;
                        Self::drop_output(&self.gfx, &mut self.desktop, o);
                    }
                }
                DesktopEvent::Disconnected => {
                    crate::error!("lost the display connection; exiting");
                    self.quit = true;
                }
            }
        }
    }

    /// One iteration of work. Returns the next instant we must wake up at.
    fn step(&mut self) -> Instant {
        let now = Instant::now();
        // Unplugging or plugging in goes through the same pause path as a manual pause.
        let dir = Path::new(POWER_SUPPLY_DIR);
        if self.battery.poll(self.cfg.pause_on_battery, dir, now) {
            crate::info!("on battery: {}", self.battery.active);
            self.update_play_states(now);
        }
        // Playlists hold still under either pause.
        let rotating = !self.battery.or_manual(self.user_paused);
        if rotating
            && self
                .surfaces
                .iter()
                .any(|s| s.covered.is_none() && s.rotate_at.is_some_and(|t| t <= now))
        {
            self.rotate(now);
        }
        if self.rebuild_at.is_some_and(|t| now >= t) {
            self.rebuild_at = None;
            crate::info!("display layout changed: rebuilding windows");
            self.rebuild_surfaces();
        }
        if OCC_DIRTY.swap(false, Ordering::Relaxed) {
            self.check_occlusion(now);
            // Window animations (maximize/restore) take a few hundred ms to settle.
            self.occ_followups = vec![
                now + Duration::from_millis(120),
                now + Duration::from_millis(400),
            ];
        } else if now >= self.next_occ_poll || self.occ_followups.iter().any(|t| *t <= now) {
            self.occ_followups.retain(|t| *t > now);
            self.check_occlusion(now);
        }
        if now >= self.next_occ_poll {
            let active = self.slots.values().any(|s| s.playing);
            self.next_occ_poll = now
                + if active {
                    OCC_POLL_ACTIVE
                } else {
                    OCC_POLL_IDLE
                };
        }

        if REDRAW_ALL.swap(false, Ordering::Relaxed) {
            for s in &mut self.surfaces {
                s.dirty = true;
            }
        }

        // Advance playing content whose deadline has arrived (1ms early is fine).
        let horizon = now + Duration::from_millis(1);
        let mut changed_keys: Vec<String> = Vec::new();
        let mut failed: Vec<(String, String)> = Vec::new();
        let _ = self.gfx.make_current(None);
        for (k, slot) in self.slots.iter_mut() {
            if !slot.playing {
                continue;
            }
            if slot.content.next_deadline().is_some_and(|d| d <= horizon) {
                match slot.content.update(&self.gfx, horizon) {
                    Ok(true) => changed_keys.push(k.clone()),
                    Ok(false) => {}
                    Err(e) => failed.push((k.clone(), e)),
                }
            }
        }
        for (k, e) in failed {
            crate::error!("{k}: {e}");
            self.slots.remove(&k);
            for s in &mut self.surfaces {
                if s.key.as_deref() == Some(&k) {
                    s.key = None;
                    s.error = Some(e.clone());
                    s.dirty = true;
                }
            }
        }
        for s in &mut self.surfaces {
            if let Some(k) = &s.key {
                if changed_keys.contains(k) {
                    s.dirty = true;
                }
            }
        }
        let mut pending_present: Option<Instant> = None;
        for i in 0..self.surfaces.len() {
            let s = &self.surfaces[i];
            let live = s.covered.is_none()
                && s.key
                    .as_ref()
                    .and_then(|k| self.slots.get(k))
                    .is_some_and(|slot| slot.playing && slot.content.ready());
            if s.dirty && live {
                if let Some(t) = s.retry_at.filter(|t| *t > now) {
                    pending_present = Some(pending_present.map_or(t, |p| p.min(t)));
                    continue;
                }
                if let Some(deadline) = s.next_present.filter(|t| *t > horizon) {
                    pending_present = Some(pending_present.map_or(deadline, |p| p.min(deadline)));
                    continue;
                }
                self.render_surface(i, now);
            } else if s.exposed {
                // Paused or covered: put the last frame back without drawing a new one.
                self.present(i, now);
            }
        }

        // First frames drawn above while on battery can be frozen now.
        if self.battery.active {
            self.update_play_states(now);
        }

        // Release decoders of content that has been paused for a while.
        let mut trimmed = false;
        let mut next_trim: Option<Instant> = None;
        for slot in self.slots.values_mut() {
            if let (false, Some(since), false) = (slot.playing, slot.paused_since, slot.trimmed) {
                let due = since + TRIM_AFTER;
                if now >= due {
                    slot.content.trim();
                    trimmed = true;
                    slot.trimmed = true;
                } else {
                    next_trim = Some(next_trim.map_or(due, |t: Instant| t.min(due)));
                }
            }
        }
        if trimmed {
            self.gfx.trim();
        }

        // Idle = nothing will need another frame until something changes.
        let all_idle = self.slots.values().all(|s| {
            (!s.playing && s.trimmed) || (s.playing && s.content.next_deadline().is_none())
        }) && !self
            .surfaces
            .iter()
            .any(|s| s.dirty && s.covered.is_none() && s.key.is_some());
        // Loading leaves a large transient heap; give it back once shortly after each load.
        if self.trim_after_load.is_some_and(|t| now >= t) {
            self.trim_after_load = None;
            trim_heap();
            let (rss, private, _) = mem_info();
            crate::info!(
                "post-load trim: resident {:.1} MB (anonymous {:.1} MB)",
                rss as f64 / 1048576.0,
                private as f64 / 1048576.0
            );
        }
        if all_idle && !self.ws_trimmed && now.duration_since(self.started) > Duration::from_secs(2)
        {
            trim_heap();
            self.ws_trimmed = true;
            let (rss, private, _) = mem_info();
            crate::info!(
                "idle: resident {:.1} MB (anonymous {:.1} MB)",
                rss as f64 / 1048576.0,
                private as f64 / 1048576.0
            );
        }

        // Plasma edit mode paints the shrunken desktop over our surfaces: feed LiteWall's
        // Plasma plugin a few preview frames a second meanwhile.
        if crate::desktop::plasma::edit_mode() {
            if self.edit_frames_at.is_none_or(|t| now >= t) {
                self.write_edit_frames();
                self.edit_frames_at = Some(now + Duration::from_millis(400));
            }
        } else if self.edit_frames_at.take().is_some() {
            crate::desktop::plasma::clear_frames();
        }

        let mut next = self.next_occ_poll;
        if rotating {
            for t in self
                .surfaces
                .iter()
                .filter(|s| s.covered.is_none())
                .filter_map(|s| s.rotate_at)
            {
                next = next.min(t);
            }
        }
        if let Some(t) = self.edit_frames_at {
            next = next.min(t);
        }
        if let Some(t) = pending_present {
            next = next.min(t);
        }
        if let Some(t) = self.rebuild_at {
            next = next.min(t);
        }
        for t in &self.occ_followups {
            next = next.min(*t);
        }
        if let Some(t) = next_trim {
            next = next.min(t);
        }
        if let Some(t) = self.trim_after_load {
            next = next.min(t);
        }
        // With the setting on, wake for the next supply read even when paused or idle.
        if self.cfg.pause_on_battery {
            next = self.battery.wake_by(next);
        }
        let trim_check = self.started + Duration::from_secs(3);
        if all_idle && !self.ws_trimmed && trim_check > now {
            next = next.min(trim_check);
        }
        for slot in self.slots.values() {
            if slot.playing {
                if let Some(d) = slot.content.next_deadline() {
                    next = next.min(d);
                }
            }
        }
        next
    }

    /// Run until quit. Returns true when the renderer must be recreated.
    pub fn run(&mut self) -> bool {
        crate::info!("daemon running (pid {})", std::process::id());
        loop {
            self.handle_events();
            if self.quit {
                break;
            }
            let next = self.step();
            if self.quit {
                break;
            }
            let wait = next.saturating_duration_since(Instant::now());
            let evs = self.desktop.wait(self.wake_r, Some(wait));
            drain_pipe(self.wake_r);
            self.handle_desktop(evs);
            if self.quit {
                break;
            }
        }
        crate::info!("daemon stopping");
        false
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.gfx.make_current(None);
        self.slots.clear();
        for mut s in self.surfaces.drain(..) {
            if let Some(o) = s.output.take() {
                Self::drop_output(&self.gfx, &mut self.desktop, o);
            }
        }
        let w = WAKE_W.swap(-1, Ordering::Relaxed);
        unsafe {
            if w >= 0 {
                close(w);
            }
            close(self.wake_r);
        }
        let _ = std::fs::remove_file(crate::ipc::pipe_name());
    }
}

// Battery detection and pause tests, run against fake sysfs folders so no real battery is needed.
#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway power_supply folder, removed on drop.
    struct Fake(std::path::PathBuf);
    impl Fake {
        /// Create it empty; `name` keeps parallel tests apart.
        fn new(name: &str) -> Fake {
            let dir = format!("litewall-battery-{}-{name}", std::process::id());
            let dir = std::env::temp_dir().join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            Fake(dir)
        }
        /// Add or update one supply from (attribute, value) pairs.
        fn supply(&self, name: &str, attrs: &[(&str, &str)]) {
            let dir = self.0.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for (file, value) in attrs {
                std::fs::write(dir.join(file), format!("{value}\n")).unwrap();
            }
        }
        /// A laptop's own battery, discharging.
        fn discharging(name: &str) -> Fake {
            let f = Fake::new(name);
            f.supply("BAT0", &[("type", "Battery"), ("status", "Discharging")]);
            f
        }
    }
    impl Drop for Fake {
        // Delete the temporary folder even when a test fails, so runs leave nothing behind.
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    // An unplugged laptop (battery discharging, mains offline) counts as on battery.
    fn battery_discharging() {
        let f = Fake::discharging("discharging");
        f.supply("AC", &[("type", "Mains"), ("online", "0")]);
        assert!(on_battery(&f.0));
    }

    #[test]
    // An online charger must override a battery that still reports discharging.
    fn battery_external_power_online() {
        // Both kinds of external supply the detector accepts.
        for kind in ["Mains", "USB"] {
            let f = Fake::discharging(kind);
            f.supply("AC", &[("type", kind), ("online", "1")]);
            assert!(!on_battery(&f.0), "{kind}");
        }
    }

    #[test]
    // A desktop with no battery never counts as on battery, even with its mains reported offline.
    fn battery_absent() {
        let f = Fake::new("absent");
        f.supply("AC", &[("type", "Mains"), ("online", "0")]);
        assert!(!on_battery(&f.0));
    }

    #[test]
    // A peripheral's own battery (scope Device) must not pause the wallpaper.
    fn battery_wireless_mouse_only() {
        let f = Fake::new("mouse");
        let mouse = [
            ("type", "Battery"),
            ("status", "Discharging"),
            ("scope", "Device"),
        ];
        f.supply("hidpp_battery_0", &mouse);
        assert!(!on_battery(&f.0));
    }

    #[test]
    // An unreadable folder or a supply without attributes falls back to "not on battery".
    fn battery_missing_folder_or_files() {
        let f = Fake::new("missing");
        assert!(!on_battery(&f.0.join("nope")));
        f.supply("BAT0", &[]);
        assert!(!on_battery(&f.0));
    }

    #[test]
    // Plugging in lifts only the battery reason; a manual pause stays in force.
    fn battery_manual_pause_survives_plugging_in() {
        let f = Fake::discharging("manual");
        let (mut b, now) = (BatteryPause::default(), Instant::now());
        assert!(b.poll(true, &f.0, now) && b.or_manual(false));
        f.supply("BAT0", &[("status", "Charging")]);
        assert!(b.poll(true, &f.0, now + BATTERY_POLL));
        assert!(b.or_manual(true) && !b.or_manual(false));
    }

    #[test]
    // The setting defaults to off, and sysfs is re-read only once BATTERY_POLL has passed.
    fn battery_poll_is_throttled_and_off_by_default() {
        let f = Fake::discharging("throttle");
        let (mut b, now) = (BatteryPause::default(), Instant::now());
        let enabled = serde_json::from_str::<Config>("{}")
            .unwrap()
            .pause_on_battery;
        assert!(!b.poll(enabled, &f.0, now) && !b.active);
        assert!(b.poll(true, &f.0, now));
        f.supply("BAT0", &[("status", "Full")]);
        assert!(!b.poll(true, &f.0, now + BATTERY_POLL / 2) && b.active);
        // Turning the setting off lifts the battery pause at once.
        assert!(b.poll(false, &f.0, now) && !b.active);
    }

    #[test]
    // Turning it on while unplugged pauses at the very next poll.
    fn battery_cmd_on() {
        let f = Fake::discharging("cmd-on");
        let (mut cfg, mut b, now) = (Config::default(), BatteryPause::default(), Instant::now());
        b.poll(cfg.pause_on_battery, &f.0, now);
        let r = battery_command(&mut cfg, &json!({"on": true}), |_| Ok(()));
        assert_eq!(r, ok("pause on battery on"));
        assert!(b.poll(cfg.pause_on_battery, &f.0, now) && b.or_manual(false));
    }

    #[test]
    // Turning it off lifts the battery pause at once, but never a manual one.
    fn battery_cmd_off_while_manually_paused_stays_paused() {
        let f = Fake::discharging("cmd-off");
        let (mut cfg, mut b, now) = (Config::default(), BatteryPause::default(), Instant::now());
        (cfg.pause_on_battery, cfg.paused) = (true, true);
        assert!(b.poll(cfg.pause_on_battery, &f.0, now));
        let r = battery_command(&mut cfg, &json!({"on": false}), |_| Ok(()));
        assert_eq!(r, ok("pause on battery off"));
        assert!(b.poll(cfg.pause_on_battery, &f.0, now) && !b.or_manual(false));
        assert!(cfg.paused && b.or_manual(cfg.paused));
    }

    #[test]
    // A failed save or a malformed request reports an error and keeps the old value.
    fn battery_cmd_failure_keeps_the_value() {
        let mut cfg = Config::default();
        let full = |_: &Config| Err(std::io::Error::other("disk full"));
        let r = battery_command(&mut cfg, &json!({"on": true}), full);
        assert_eq!(r, fail("save config: disk full"));
        let r = battery_command(&mut cfg, &json!({}), |_| panic!("must not save"));
        assert!(r["ok"] == false && !cfg.pause_on_battery);
    }

    #[test]
    // Only an existing output without this wallpaper's frame keeps the decoder running.
    fn battery_first_frame_needs_an_output() {
        assert!(!lacks_frame(None, "a"));
        assert!(lacks_frame(Some(None), "a"));
        assert!(lacks_frame(Some(Some("b")), "a"));
        assert!(!lacks_frame(Some(Some("a")), "a"));
    }

    #[test]
    // An idle daemon's far-off deadline is pulled in to the next supply read.
    fn battery_poll_bounds_the_wakeup() {
        let f = Fake::new("wakeup");
        let (mut b, now) = (BatteryPause::default(), Instant::now());
        let far = now + BATTERY_POLL * 10;
        assert_eq!(b.wake_by(far), far);
        b.poll(true, &f.0, now);
        assert_eq!(b.wake_by(far), now + BATTERY_POLL);
        assert_eq!(b.wake_by(now), now);
    }
}
