//! The LiteWall daemon: owns the D3D device, one surface (window + swapchain) per monitor,
//! the content slots (shared between monitors showing the same wallpaper), occlusion
//! tracking, the tray icon and the IPC server.
//!
//! Single-threaded event loop: it sleeps on a high-resolution waitable timer until the next
//! frame deadline or a window message. Nothing runs while every surface is covered/paused.

use crate::config::{Assignment, Config, Fit};
use crate::content::{Content, DrawTarget};
use crate::desktop::{self, DesktopParent};
use crate::gfx::Gfx;
use crate::loader::{self, LoadCtx};
use crate::media::video::DeviceManager;
use crate::monitors::{self, Monitor};
use crate::occlusion::{self, CoverReason, OcclusionConfig};
use crate::tray::{self, Event, Tray};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static REDRAW_ALL: AtomicBool = AtomicBool::new(false);
static OCC_DIRTY: AtomicBool = AtomicBool::new(true);
static CONTROL_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn request_redraw_all() {
    REDRAW_ALL.store(true, Ordering::Relaxed);
}

/// Poll interval for the occlusion backstop while something is playing / while idle.
const OCC_POLL_ACTIVE: Duration = Duration::from_millis(250);
const OCC_POLL_IDLE: Duration = Duration::from_millis(500);
/// Release decoders after content has been paused this long.
const TRIM_AFTER: Duration = Duration::from_millis(250);

struct Surface {
    mon: Monitor,
    hwnd: HWND,
    output: Option<(IDXGISwapChain1, ID3D11RenderTargetView)>,
    resumed: Option<Instant>,
    still: Option<desktop::Still>,
    w: u32,
    h: u32,
    key: Option<String>,
    fit: Fit,
    error: Option<String>,
    covered: Option<CoverReason>,
    dirty: bool,
    presents: u64,
    /// The current assignment has been presented at least once. Until then a paused
    /// wallpaper still plays just long enough to put its first frame up (otherwise a
    /// daemon started or a wallpaper applied while paused leaves the display black).
    shown: bool,
    cap: u32,
    next_present: Option<Instant>,
    rotate_at: Option<Instant>,
}

struct Slot {
    content: Box<dyn Content>,
    playing: bool,
    paused_since: Option<Instant>,
    trimmed: bool,
}

impl Slot {
    fn trim_due(&self, now: Instant) -> bool {
        !self.playing && self.paused_since.is_some_and(|t| now >= t + TRIM_AFTER)
    }
}

// Retire the device only on the last pause. Charge retained frames even if
// their owner is playing again and hasn't finished the decoder handoff yet.
fn video_trim_plan(slots: &mut HashMap<String, Slot>, now: Instant) -> Option<(bool, usize)> {
    if !slots
        .values()
        .any(|s| !s.trimmed && s.trim_due(now) && !s.content.web_ref())
    {
        return None;
    }
    let mut retire = true;
    let mut budget = 96usize * 1024 * 1024;
    for slot in slots.values_mut() {
        if slot.content.web().is_some() {
            continue; // separate processes; never holds the D3D device
        }
        retire &= slot.trim_due(now);
        budget = budget.saturating_sub(slot.content.video()?.buffered_bytes());
    }
    Some((retire, budget))
}

#[test]
#[ignore = "requires the bench H.264 file and D3D11 hardware decoder"]
fn staggered_video_trim_reserves_existing_buffers() {
    use crate::media::video::VideoPlayer;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
    {
        let gfx = Gfx::new().unwrap();
        let mgr = DeviceManager::new(&gfx).unwrap();
        let mut slots = HashMap::new();
        for key in ["early", "late"] {
            let mut player =
                VideoPlayer::open(&mgr, std::path::Path::new("bench/media/h264_1440p60.mp4"))
                    .unwrap();
            assert!(player.update(&gfx, Instant::now()).unwrap());
            slots.insert(
                key.to_string(),
                Slot {
                    content: Box::new(player),
                    playing: true,
                    paused_since: None,
                    trimmed: false,
                },
            );
        }
        let now = Instant::now();
        let pause = |slot: &mut Slot| {
            slot.content.set_playing(false, now);
            slot.playing = false;
            slot.paused_since = Some(now);
        };
        pause(slots.get_mut("early").unwrap());
        let due = now + TRIM_AFTER;
        let limit = 96 * 1024 * 1024;
        assert_eq!(video_trim_plan(&mut slots, due), Some((false, limit)));
        let early = slots.get_mut("early").unwrap();
        let size = 2560 * 1440 * 3 / 2;
        let mut budget = size;
        early
            .content
            .video()
            .unwrap()
            .buffer_resume(&gfx, &mut budget);
        assert_eq!(budget, 0);
        early.content.trim();
        early.trimmed = true;
        assert!(!early.content.ready());
        pause(slots.get_mut("late").unwrap());
        assert_eq!(video_trim_plan(&mut slots, due), Some((true, limit - size)));
    }
    unsafe { CoUninitialize() };
}

pub struct Options {
    pub tray: bool,
    /// Benchmark mode: never pause for covered monitors.
    pub ignore_occlusion: bool,
}

pub struct Daemon {
    gfx: Gfx,
    mgr: DeviceManager,
    cfg: Config,
    tray: Tray,
    parent: Option<DesktopParent>,
    surfaces: Vec<Surface>,
    slots: HashMap<String, Slot>,
    user_paused: bool,
    locked: bool,
    timer: HANDLE,
    ipc_rx: Receiver<(Value, Sender<Value>)>,
    next_occ_poll: Instant,
    occ_followups: Vec<Instant>,
    started: Instant,
    quit: bool,
    ignore_occlusion: bool,
    device_lost: bool,
    ws_trimmed: bool,
    trim_after_load: Option<Instant>,
    web_trim: crate::web::Trimmer,
    /// Trim web processes at this time regardless of budget (set shortly after a pause).
    web_trim_force: Option<Instant>,
    occ_checks: u64,
    occ_time: Duration,
    hooks: Vec<HWINEVENTHOOK>,
}

unsafe extern "system" fn win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Only top-level window changes matter.
    if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    if event == EVENT_OBJECT_SHOW
        || event == EVENT_OBJECT_HIDE
        || event == EVENT_OBJECT_LOCATIONCHANGE
    {
        if GetAncestor(hwnd, GA_ROOT) != hwnd {
            return;
        }
    }
    OCC_DIRTY.store(true, Ordering::Relaxed);
}

fn mem_info() -> (u64, u64, u64) {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            pmc.cb,
        );
        (
            pmc.WorkingSetSize as u64,
            pmc.PrivateUsage as u64,
            pmc.PeakWorkingSetSize as u64,
        )
    }
}

fn mem_info_private_ws() -> u64 {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX2 as *mut PROCESS_MEMORY_COUNTERS,
            pmc.cb,
        );
        pmc.PrivateWorkingSetSize as u64
    }
}

fn ok(msg: impl Into<String>) -> Value {
    json!({"ok": true, "msg": msg.into()})
}
fn fail(msg: impl Into<String>) -> Value {
    json!({"ok": false, "msg": msg.into()})
}

impl Daemon {
    fn graphics() -> Result<(Gfx, DeviceManager), String> {
        let gfx = Gfx::new()?;
        crate::info!("GPU: {}", gfx.adapter_name);
        unsafe {
            // Wallpaper work yields to games/foreground apps on the GPU scheduler.
            if let Ok(dxgi_dev) = gfx.device.cast::<IDXGIDevice>() {
                let _ = dxgi_dev.SetGPUThreadPriority(-7);
            }
            if let Ok(d1) = gfx.device.cast::<IDXGIDevice1>() {
                let _ = d1.SetMaximumFrameLatency(1);
            }
        }
        let mgr = DeviceManager::new(&gfx)?;
        Ok((gfx, mgr))
    }
    pub fn new(opts: &Options) -> Result<Daemon, String> {
        let (gfx, mgr) = Self::graphics()?;
        let mut cfg = Config::load();
        // A saved pause is not restored: a wallpaper engine that boots frozen looks broken.
        cfg.paused = false;
        desktop::register_class()?;
        let tray = Tray::create(opts.tray)?;
        CONTROL_HWND.store(tray.hwnd.0 as isize, Ordering::Relaxed);

        let (tx, rx) = std::sync::mpsc::channel::<(Value, Sender<Value>)>();
        crate::ipc::serve(move |req| {
            let (rtx, rrx) = std::sync::mpsc::channel();
            if tx.send((req, rtx)).is_err() {
                return fail("daemon shutting down");
            }
            let h = CONTROL_HWND.load(Ordering::Relaxed);
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), tray::WM_IPC, WPARAM(0), LPARAM(0));
            }
            rrx.recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| fail("daemon did not answer in time"))
        })
        .map_err(|e| format!("IPC server: {e}"))?;

        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .or_else(|_| CreateWaitableTimerExW(None, None, 0, TIMER_ALL_ACCESS.0))
            .map_err(|e| format!("CreateWaitableTimerExW: {e}"))?
        };

        let mut hooks = Vec::new();
        unsafe {
            for (a, b) in [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
                (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE),
                (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            ] {
                let h = SetWinEventHook(
                    a,
                    b,
                    None,
                    Some(win_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                if !h.is_invalid() {
                    hooks.push(h);
                }
            }
        }

        let now = Instant::now();
        let user_paused = false;
        let mut d = Daemon {
            gfx,
            mgr,
            cfg,
            tray,
            parent: None,
            surfaces: Vec::new(),
            slots: HashMap::new(),
            user_paused,
            locked: false,
            timer,
            ipc_rx: rx,
            next_occ_poll: now,
            occ_followups: Vec::new(),
            started: now,
            quit: false,
            ignore_occlusion: opts.ignore_occlusion,
            device_lost: false,
            ws_trimmed: false,
            trim_after_load: None,
            web_trim: Default::default(),
            web_trim_force: None,
            occ_checks: 0,
            occ_time: Duration::ZERO,
            hooks,
        };
        d.rebuild_surfaces()?;
        d.tray_tip();
        Ok(d)
    }

    fn tray_tip(&mut self) {
        tray::set_paused_label(self.user_paused);
        let s = if self.user_paused {
            "LiteWall (paused)"
        } else {
            "LiteWall"
        };
        self.tray.set_tip(s);
    }

    fn load_ctx(&self) -> LoadCtx<'_> {
        LoadCtx {
            gfx: &self.gfx,
            mgr: &self.mgr,
            cfg: &self.cfg,
        }
    }

    /// (Re)create one window + swapchain per monitor and (re)assign content.
    fn rebuild_surfaces(&mut self) -> Result<(), String> {
        for s in self.surfaces.drain(..) {
            desktop::destroy_surface(s.hwnd);
        }
        let mons = monitors::enumerate();
        let parent = desktop::find_parent()?;
        crate::info!(
            "desktop parent {:?} layout={:?}; {} monitor(s)",
            parent.hwnd,
            parent.layout,
            mons.len()
        );
        for m in mons {
            let (w, h) = (m.rect.width().max(1) as u32, m.rect.height().max(1) as u32);
            let hwnd = desktop::create_surface(&parent, m.rect)?;

            crate::info!(
                "surface {} {}x{} @{}Hz at ({},{}){}",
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
                hwnd,
                output: None,
                resumed: None,
                still: None,
                w,
                h,
                key: None,
                fit: Fit::Cover,
                error: None,
                covered: None,
                dirty: true,
                presents: 0,
                shown: false,
                cap: 0,
                next_present: None,
            });
        }
        self.parent = Some(parent);
        self.assign_all();
        OCC_DIRTY.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn ensure_slot(&mut self, spec: &str) -> Result<String, String> {
        let key = loader::canonical_key(spec);
        if !self.slots.contains_key(&key) {
            let t0 = Instant::now();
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
        self.assign_selected(None);
    }
    fn assign_selected(&mut self, indices: Option<&[usize]>) {
        // Release wallpapers no surface will show *before* loading new ones, so a switch
        // never holds the old and the new content on the GPU at the same time.
        let wanted: Vec<String> = (0..self.surfaces.len())
            .filter_map(|i| {
                if indices.is_some_and(|v| !v.contains(&i)) {
                    self.surfaces[i].key.clone()
                } else {
                    self.cfg
                        .monitors
                        .get(self.surfaces[i].mon.short_name())
                        .map(|a| loader::canonical_key(&a.path))
                }
            })
            .collect();
        let before = self.slots.len();
        self.slots.retain(|k, _| wanted.contains(k));
        if self.slots.len() != before {
            for s in &mut self.surfaces {
                if s.key.as_ref().is_some_and(|k| !self.slots.contains_key(k)) {
                    s.key = None;
                }
            }
            self.gfx.trim();
        }
        for i in 0..self.surfaces.len() {
            if indices.is_some_and(|v| !v.contains(&i)) {
                continue;
            }
            let a = self
                .cfg
                .monitors
                .get(self.surfaces[i].mon.short_name())
                .cloned();
            // Monitors without a LiteWall wallpaper keep showing the normal desktop.
            unsafe {
                let _ = ShowWindow(
                    self.surfaces[i].hwnd,
                    if a.is_some() { SW_SHOWNA } else { SW_HIDE },
                );
            }
            let s = &mut self.surfaces[i];
            s.dirty = true;
            s.error = None;
            s.still = None;
            s.shown = false;
            s.cap = self
                .cfg
                .monitor_fps
                .get(s.mon.short_name())
                .copied()
                .unwrap_or(0)
                .min(1000);
            s.next_present = None;
            match a {
                None => {
                    s.key = None;
                    if s.output.take().is_some() {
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
    }

    /// Decide for each slot whether it should be decoding.
    fn update_play_states(&mut self, now: Instant) {
        let global_pause = self.user_paused || self.locked;
        for (key, slot) in self.slots.iter_mut() {
            let visible = self
                .surfaces
                .iter()
                .any(|s| s.key.as_deref() == Some(key) && s.covered.is_none());
            // A user pause keeps the desktop in view: anything that has never been drawn
            // runs until its first Present, then pauses on that frame.
            let needs_first_frame = !self.locked
                && !slot.content.web_ref()
                && self.surfaces.iter().any(|s| {
                    s.key.as_deref() == Some(key)
                        && s.covered.is_none()
                        && !s.shown
                        && s.still.is_none()
                        && s.error.is_none()
                });
            let want = (!global_pause && visible) || needs_first_frame;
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
                    if slot.content.web_ref() {
                        self.web_trim_force = Some(now + Duration::from_millis(1500));
                    }
                    crate::info!("pause {key}");
                }
            }
        }
        if self.slots.values().any(|s| s.playing) {
            self.ws_trimmed = false;
        }
        self.sync_web();
    }

    /// Web wallpapers draw into their own child windows: give every display showing one a
    /// view sized to it, visible only while that display is uncovered and not paused.
    fn sync_web(&mut self) {
        let global_pause = self.user_paused || self.locked;
        let default_fps = if self.cfg.fps_cap > 0 {
            self.cfg.fps_cap
        } else {
            crate::web::DEFAULT_FPS
        };
        let mut released = false;
        let mut boost = false;
        for (key, slot) in self.slots.iter_mut() {
            let Some(web) = slot.content.web() else {
                continue;
            };
            let mut targets = vec![];
            for s in self
                .surfaces
                .iter_mut()
                .filter(|s| s.key.as_deref() == Some(key))
            {
                released |= s.output.take().is_some();
                let visible = !global_pause && s.covered.is_none();
                // Only a user pause leaves the desktop in view; covered/locked need no still.
                let still = !visible && self.user_paused && !self.locked && s.covered.is_none();
                if !still {
                    s.still = None;
                }
                targets.push(crate::web::Target {
                    hwnd: s.hwnd,
                    w: s.w,
                    h: s.h,
                    fps: if s.cap > 0 { s.cap } else { default_fps },
                    visible,
                    still,
                });
            }
            web.sync(&targets);
            boost = true;
        }
        if boost {
            self.web_trim.boost(Instant::now());
        }
        if released {
            self.gfx.trim();
        }
    }

    fn check_occlusion(&mut self, now: Instant) {
        let t0 = Instant::now();
        let rects: Vec<_> = self.surfaces.iter().map(|s| s.mon.rect).collect();
        let wins = occlusion::win::snapshot_windows();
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

    fn render_surface(&mut self, i: usize, now: Instant) {
        let s = &mut self.surfaces[i];
        if let Some(slot) = s.key.as_ref().and_then(|k| self.slots.get_mut(k)) {
            if slot.content.web().is_some() {
                s.dirty = false;
                return;
            }
        }
        // No allocations for unassigned monitors. Keep the last presented image
        // resident during pause so Explorer never sees an empty video frame.
        if s.output.is_none() {
            let result = self
                .gfx
                .create_swapchain(s.hwnd, s.w, s.h)
                .and_then(|swap| {
                    let bb: ID3D11Texture2D =
                        unsafe { swap.GetBuffer(0) }.map_err(|e| format!("GetBuffer: {e}"))?;
                    let rtv = self.gfx.rtv_for(&bb)?;
                    Ok((swap, rtv))
                });
            match result {
                Ok(output) => s.output = Some(output),
                Err(e) => {
                    crate::error!("swapchain: {e}");
                    s.error = Some(e);
                    s.dirty = false;
                    return;
                }
            }
        }
        let (swap, rtv) = s.output.as_ref().unwrap();
        let clear = [0.0, 0.0, 0.0, 1.0];
        self.gfx.begin(rtv, s.w, s.h, clear);
        if let Some(slot) = s.key.as_ref().and_then(|k| self.slots.get_mut(k)) {
            let time = slot.content.time(now);
            let t = DrawTarget {
                rtv,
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
        let hr = unsafe { swap.Present(0, DXGI_PRESENT(0)) };
        if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
            crate::error!("GPU device lost ({hr:?}); restarting renderer");
            self.device_lost = true;
            self.quit = true; // the outer supervisor in main() recreates the daemon
        }
        let s = &mut self.surfaces[i];
        if hr.is_ok() {
            s.still = None;
            s.shown = true;
            if let Some(start) = s.resumed.take() {
                crate::info!(
                    "{} resume to Present {:.2} ms",
                    s.mon.short_name(),
                    start.elapsed().as_secs_f64() * 1000.0
                );
            }
            s.presents += 1;
            if s.cap != 0 {
                let period = Duration::from_secs_f64(1.0 / s.cap as f64);
                // Advance from the prior deadline to avoid drift; never replay a backlog.
                let due = s.next_present.unwrap_or(now) + period;
                s.next_present = Some(if due <= now { now + period } else { due });
            }
        }
        s.dirty = false;
    }

    // Prepare every replacement before releasing anything. Mixed scenes and
    // active clones still own device resources and must keep the current device.
    fn park_video(&mut self, now: Instant, retire: bool, mut budget: usize) -> Result<(), String> {
        self.parent.as_ref().ok_or("no wallpaper parent")?;
        let mut stills = Vec::new();
        for i in 0..self.surfaces.len() {
            if self.surfaces[i].output.is_none() {
                continue;
            }
            let slot = self.surfaces[i]
                .key
                .as_ref()
                .and_then(|k| self.slots.get(k))
                .ok_or("output without video")?;
            if !slot.trim_due(now) {
                continue;
            }
            if !slot.content.ready() {
                return Err("cannot freeze an unready output".into());
            }
            let (_, _, pixels) = self.capture(i)?;
            stills.push((
                i,
                desktop::Still::new(
                    self.parent.as_ref().unwrap(),
                    self.surfaces[i].mon.rect,
                    pixels,
                )?,
            ));
        }
        let replacement = retire.then(Self::graphics).transpose()?;
        for (i, still) in stills {
            self.surfaces[i].still = Some(still);
            self.surfaces[i].output = None;
        }
        for s in self.slots.values_mut() {
            if s.content.web().is_some() {
                continue;
            }
            if !s.trimmed && s.trim_due(now) {
                s.content
                    .video()
                    .unwrap()
                    .buffer_resume(&self.gfx, &mut budget);
                s.content.trim();
                s.trimmed = true;
            }
            if let Some((_, mgr)) = &replacement {
                s.content.video().unwrap().rebind(mgr);
            }
        }
        self.gfx.trim();
        if let Some((gfx, mgr)) = replacement {
            self.mgr = mgr;
            self.gfx = gfx;
            crate::info!("parked video; retired decoder device");
        }
        Ok(())
    }
    fn capture(&mut self, i: usize) -> Result<(u32, u32, Vec<u8>), String> {
        let now = Instant::now();
        let s = &self.surfaces[i];
        let (tex, rtv, _srv) = self
            .gfx
            .render_texture(s.w, s.h, DXGI_FORMAT_B8G8R8A8_UNORM)?;
        self.gfx.begin(&rtv, s.w, s.h, [0.0, 0.0, 0.0, 1.0]);
        if let Some(slot) = s.key.as_ref().and_then(|k| self.slots.get_mut(k)) {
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
    fn snapshot(&mut self, i: usize, out: &str) -> Result<String, String> {
        let (w, h, px) = match self.surfaces[i]
            .still
            .as_ref()
            .and_then(desktop::Still::pixels)
        {
            Some(image) => image,
            None if self.surfaces[i]
                .key
                .as_ref()
                .and_then(|k| self.slots.get(k))
                .is_some_and(|s| s.content.web_ref()) =>
            {
                return Err(
                    "a playing web wallpaper can't be snapshotted; pause first (the paused frame is saved)".into(),
                )
            }
            None => self.capture(i)?,
        };
        image::save_buffer(out, &px, w, h, image::ExtendedColorType::Rgba8)
            .map_err(|e| format!("save {out}: {e}"))?;
        Ok(format!("wrote {out} ({w}x{h})"))
    }

    /// Tracked GPU allocations by category vs. what DXGI charges this process.
    fn vram(&self) -> Value {
        use crate::vram::{mb, Ledger};
        let mut l = Ledger::default();
        for s in &self.surfaces {
            if let Some((sc, _)) = &s.output {
                if let Ok(d) = unsafe { sc.GetDesc1() } {
                    l.add(
                        "swapchain buffers",
                        crate::vram::tex_bytes(d.Format.0 as u32, d.Width, d.Height, 1, 1)
                            * d.BufferCount as u64,
                    );
                }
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
        let vm = self.gfx.video_memory();
        json!({
            "ok": true,
            "dedicated_mb": vm.as_ref().map(|v| mb(v.local)),
            "dedicated_budget_mb": vm.as_ref().map(|v| mb(v.local_budget)),
            "shared_mb": vm.as_ref().map(|v| mb(v.non_local)),
            "tracked_mb": mb(tracked),
            "untracked_mb": vm.as_ref().map(|v| mb(v.local.saturating_sub(tracked))),
            "categories": l.to_json(),
            "slots": per_slot,
        })
    }

    fn status(&self) -> Value {
        let (ws, private, peak) = mem_info();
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
                    "playlist_active": s.rotate_at.is_some(),
                    "position_ms": s.key.as_ref().and_then(|k| self.slots.get(k)).map(|sl| sl.content.time(Instant::now())*1000.0),
                    "content": s.key.as_ref().and_then(|k| self.slots.get(k)).map(|sl| sl.content.describe()),
                    "playing": s.key.as_ref().and_then(|k| self.slots.get(k)).map(|sl| sl.playing),
                    "covered": s.covered.map(|c| format!("{c:?}")),
                    "presents": s.presents,
                    "fps_cap":s.cap,
                    "error": s.error,
                })
            })
            .collect();
        json!({
            "ok": true,
            "pid": std::process::id(),
            "gpu": self.gfx.adapter_name,
            "paused": self.user_paused,
            "fps_cap": self.cfg.fps_cap,
            "session_locked": self.locked,
            "uptime_s": self.started.elapsed().as_secs(),
            "working_set_mb": ws as f64 / 1048576.0,
            "private_mb": private as f64 / 1048576.0,
            "peak_working_set_mb": peak as f64 / 1048576.0,
            "dedicated_vram_mb": self.gfx.video_memory().map(|v| crate::vram::mb(v.local)),
            "shared_vram_mb": self.gfx.video_memory().map(|v| crate::vram::mb(v.non_local)),
            "web": if self.slots.values().any(|s| s.content.web_ref()) {
                let m = crate::web::child_memory();
                json!({
                    "daemon_private_working_set_mb": mem_info_private_ws() as f64 / 1048576.0,
                    "budget_mb": self.cfg.web_memory_mb,
                    "trims": self.web_trim.trims,
                    "over_budget_trims": self.web_trim.over_budget,
                    "processes": m.processes,
                    "private_working_set_mb": m.private_ws as f64 / 1048576.0,
                    "commit_mb": m.commit as f64 / 1048576.0,
                    "working_set_mb": m.working_set as f64 / 1048576.0,
                })
            } else {
                Value::Null
            },
            "decoders_active": self.slots.values().filter(|s| !s.trimmed).count(),
            "occlusion_checks": self.occ_checks,
            "occlusion_avg_us": if self.occ_checks > 0 { self.occ_time.as_micros() as u64 / self.occ_checks } else { 0 },
            "desktop_layout": self.parent.as_ref().map(|p| format!("{:?}", p.layout)),
            "monitors": mons,
        })
    }

    fn playlist_command(&mut self, req: &Value) -> Result<String, String> {
        let mons: Vec<_> = self.surfaces.iter().map(|s| s.mon.clone()).collect();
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
        if let Err(e) = cfg.save() {
            self.assign_selected(Some(&[]));
            return Err(format!("Saving playlist failed: {e}"));
        }
        self.cfg = cfg;
        if delay.is_some() && self.user_paused {
            self.user_paused = false;
            self.tray_tip();
        }
        let now = Instant::now();
        for &i in &idx {
            self.surfaces[i].rotate_at = delay.map(|d| now + d);
        }
        if delay.is_some() {
            self.assign_selected(Some(&idx));
        }
        Ok("Playlist updated".into())
    }

    // Share the renderer wait timer. No worker, file writes or preloaded decoders per tick.
    fn rotate(&mut self, now: Instant) {
        let mut changed = Vec::new();
        for i in 0..self.surfaces.len() {
            if self.surfaces[i].covered.is_some()
                || !self.surfaces[i].rotate_at.is_some_and(|t| t <= now)
            {
                continue;
            }
            let name = self.surfaces[i].mon.short_name().to_owned();
            let p = &self.cfg.playlists[&name];
            self.surfaces[i].rotate_at = Some(now + Duration::from_secs(p.seconds));
            let Some(a) = self.cfg.monitors.get(&name) else {
                continue;
            };
            let start = p.next_index(&a.path);
            let n = p.items.len();
            for offset in 0..n {
                let path = self.cfg.playlists[&name].items[(start + offset) % n].clone();
                if path == self.cfg.monitors[&name].path {
                    continue;
                }
                match self.ensure_slot(&path) {
                    Ok(_) => {
                        self.cfg.monitors.get_mut(&name).unwrap().path = path;
                        changed.push(i);
                        break;
                    }
                    Err(e) => crate::warn!("Playlist {name} skipped {path}: {e}"),
                }
            }
        }
        if !changed.is_empty() {
            self.assign_selected(Some(&changed));
        }
    }

    fn handle_ipc(&mut self, req: Value) -> Value {
        let cmd = req.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        let now = Instant::now();
        match cmd {
            "ping" => ok("pong"),
            "playlist" | "stop_playlist" => match self.playlist_command(&req) {
                Ok(msg) => ok(msg),
                Err(e) => fail(e),
            },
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
                self.tray_tip();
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
                self.tray_tip();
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
            "web" => {
                let on = req.get("on").and_then(|v| v.as_bool()).unwrap_or(false);
                self.cfg.web_wallpapers = on;
                if let Err(e) = self.cfg.save() {
                    return fail(format!("save config: {e}"));
                }
                self.slots.clear();
                match self.rebuild_surfaces() {
                    Ok(()) => ok(format!("web wallpapers {}", if on { "on" } else { "off" })),
                    Err(e) => fail(e),
                }
            }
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
                match self.rebuild_surfaces() {
                    Ok(()) => ok(crate::we::steam::describe_location(&self.cfg)),
                    Err(e) => fail(e),
                }
            }
            "reload" => {
                self.cfg = Config::load();
                self.user_paused = self.cfg.paused;
                self.slots.clear();
                match self.rebuild_surfaces() {
                    Ok(()) => ok("reloaded"),
                    Err(e) => fail(e),
                }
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
                let rects: Vec<_> = self.surfaces.iter().map(|s| s.mon.rect).collect();
                let wins = occlusion::win::snapshot_windows();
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
        for ev in tray::drain_events() {
            let now = Instant::now();
            match ev {
                Event::TogglePause => {
                    self.handle_ipc(json!({"cmd": "toggle"}));
                }
                Event::Reload => {
                    self.handle_ipc(json!({"cmd": "reload"}));
                }
                Event::Quit => self.quit = true,
                Event::OpenUi => {
                    if let Err(e) = crate::tray::open_ui() {
                        crate::error!("{e}");
                    }
                }
                Event::OpenLog => {
                    let p = crate::config::log_path();
                    let _ = std::process::Command::new("notepad.exe").arg(p).spawn();
                }
                Event::DisplayChanged | Event::ExplorerRestarted => {
                    crate::info!("{ev:?}: rebuilding surfaces");
                    if ev == Event::ExplorerRestarted {
                        self.tray.add_icon();
                    }
                    // Give Explorer a moment to recreate its desktop windows.
                    std::thread::sleep(Duration::from_millis(300));
                    if let Err(e) = self.rebuild_surfaces() {
                        crate::error!("rebuild failed: {e}");
                    }
                }
                Event::SessionLock(l) => {
                    self.locked = l;
                    self.update_play_states(now);
                }
                Event::Ipc => {}
            }
        }
        while let Ok((req, reply)) = self.ipc_rx.try_recv() {
            let resp = self.handle_ipc(req);
            let _ = reply.send(resp);
        }
    }

    /// One iteration of work. Returns the next instant we must wake up at.
    fn step(&mut self) -> Instant {
        let now = Instant::now();
        let rotating = !self.user_paused && !self.locked;
        if rotating
            && self
                .surfaces
                .iter()
                .any(|s| s.covered.is_none() && s.rotate_at.is_some_and(|t| t <= now))
        {
            self.rotate(now);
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
        for (k, slot) in self.slots.iter_mut() {
            if !slot.playing {
                continue;
            }
            if slot.content.next_deadline().map_or(false, |d| d <= horizon) {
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
        let mut first_frames = false;
        for i in 0..self.surfaces.len() {
            if self.surfaces[i].dirty
                && self.surfaces[i].covered.is_none()
                && self.surfaces[i]
                    .key
                    .as_ref()
                    .and_then(|k| self.slots.get(k))
                    .is_some_and(|slot| slot.playing && slot.content.ready())
            {
                if let Some(deadline) = self.surfaces[i].next_present.filter(|t| *t > horizon) {
                    pending_present = Some(pending_present.map_or(deadline, |p| p.min(deadline)));
                    continue;
                }
                let first = !self.surfaces[i].shown;
                self.render_surface(i, now);
                first_frames |= first && self.surfaces[i].shown;
            }
        }
        // Content primed while paused has its frame up now: pause it on that frame.
        if first_frames && (self.user_paused || self.locked) {
            self.update_play_states(now);
        }

        // Release decoders of content that has been paused for a while.
        if let Some((retire, budget)) = video_trim_plan(&mut self.slots, now) {
            if let Err(e) = self.park_video(now, retire, budget) {
                crate::warn!("retaining device: {e}");
            }
        }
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

        // Idle = nothing will ever need another frame until something changes: content is
        // paused (and its decoder released) or static (still image).
        let all_idle = self.slots.values().all(|s| {
            (!s.playing && s.trimmed) || (s.playing && s.content.next_deadline().is_none())
        }) && !self
            .surfaces
            .iter()
            .any(|s| s.dirty && s.covered.is_none() && s.key.is_some());
        // Loading (texture decode, shader compilation) leaves a large transient working set;
        // trim once shortly after every load even when content keeps animating.
        if self.trim_after_load.is_some_and(|t| now >= t) {
            self.trim_after_load = None;
            unsafe {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
            let (ws, private, _) = mem_info();
            crate::info!(
                "post-load trim: working set {:.1} MB (private {:.1} MB)",
                ws as f64 / 1048576.0,
                private as f64 / 1048576.0
            );
        }
        if all_idle && !self.ws_trimmed && now.duration_since(self.started) > Duration::from_secs(2)
        {
            unsafe {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
            self.ws_trimmed = true;
            let (ws, private, _) = mem_info();
            crate::info!(
                "idle: working set trimmed to {:.1} MB (private {:.1} MB)",
                ws as f64 / 1048576.0,
                private as f64 / 1048576.0
            );
        }

        // Pages created while paused have rendered long enough: capture their stills.
        let web_prime = self
            .slots
            .values_mut()
            .filter_map(|s| s.content.web())
            .filter_map(|w| w.next_prime())
            .min();
        if web_prime.is_some_and(|t| now >= t) {
            self.sync_web();
        }

        // Paused web pages: put their captured frame up, then let them hide and suspend.
        let caps: Vec<crate::web::Captured> = self
            .slots
            .values_mut()
            .filter_map(|s| s.content.web())
            .flat_map(|w| w.take_stills())
            .collect();
        if !caps.is_empty() {
            for c in caps {
                let Some(s) = self.surfaces.iter_mut().find(|s| s.hwnd == c.hwnd) else {
                    continue;
                };
                if c.rgba.is_empty() || !self.user_paused || s.covered.is_some() {
                    continue;
                }
                let Some(parent) = self.parent.as_ref() else {
                    continue;
                };
                match desktop::Still::new(parent, s.mon.rect, c.rgba) {
                    Ok(still) => s.still = Some(still),
                    Err(e) => crate::warn!("web still: {e}"),
                }
            }
            // The still is painted; its pixels needn't stay resident.
            unsafe {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
            self.sync_web();
            // The page only hides and suspends now; trim once it has settled.
            self.web_trim_force = Some(now + Duration::from_secs(1));
        }

        // Web engine RAM budget (see web::Trimmer).
        if self.slots.values().any(|s| s.content.web_ref()) {
            let force = self.web_trim_force.is_some_and(|t| now >= t);
            if force || self.web_trim.next_check.is_none_or(|t| now >= t) {
                if force {
                    self.web_trim_force = None;
                }
                let own = mem_info_private_ws();
                if self.web_trim.tick(now, self.cfg.web_memory_mb, own, force) {
                    let m = crate::web::child_memory();
                    crate::info!(
                        "web: trimmed{} -> {:.1} MB in {} process(es) + daemon {:.1} MB",
                        if force { " (paused)" } else { " (over budget)" },
                        m.private_ws as f64 / 1048576.0,
                        m.processes,
                        mem_info_private_ws() as f64 / 1048576.0
                    );
                }
                if !self
                    .slots
                    .values()
                    .any(|s| s.playing && s.content.web_ref())
                {
                    // Nothing is running; pages stay cold. Check rarely.
                    self.web_trim.next_check = Some(now + Duration::from_secs(30));
                }
            }
        } else {
            self.web_trim.next_check = None;
            self.web_trim_force = None;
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
        if let Some(t) = self.web_trim.next_check {
            next = next.min(t);
        }
        if let Some(t) = self.web_trim_force {
            next = next.min(t);
        }
        if let Some(t) = pending_present {
            next = next.min(t);
        }
        if let Some(t) = web_prime.filter(|t| *t > now) {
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

    /// Run until quit. Returns true when the renderer must be recreated (GPU device lost).
    pub fn run(&mut self) -> bool {
        crate::info!("daemon running (pid {})", std::process::id());
        loop {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        self.quit = true;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            self.handle_events();
            if self.quit {
                break;
            }
            let next = self.step();
            if self.quit {
                break;
            }
            let wait = next.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                continue;
            }
            unsafe {
                let due: i64 = -((wait.as_nanos() / 100).max(1) as i64);
                let _ = SetWaitableTimer(self.timer, &due, 0, None, None, false);
                MsgWaitForMultipleObjectsEx(
                    Some(&[self.timer]),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
            }
        }
        crate::info!("daemon stopping");
        self.device_lost
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        unsafe {
            for h in self.hooks.drain(..) {
                let _ = UnhookWinEvent(h);
            }
        }
        self.slots.clear();
        for s in self.surfaces.drain(..) {
            desktop::destroy_surface(s.hwnd);
        }
        if let Some(p) = &self.parent {
            desktop::refresh_desktop(p.hwnd);
        }
        unsafe {
            let _ = CloseHandle(self.timer);
        }
    }
}
