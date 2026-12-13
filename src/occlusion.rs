//! Per-monitor occlusion detection.
//!
//! The decision logic ([`compute_coverage`]) is pure and unit-tested; the Win32
//! snapshot ([`snapshot_windows`]) only gathers facts about top-level windows.
//!
//! A monitor counts as *covered* (rendering + decoding must stop) when any of:
//!  * an eligible window is maximized and lives on that monitor,
//!  * an eligible window's rect contains the whole monitor rect (borderless/exclusive fullscreen),
//!  * the union of eligible windows covers >= `union_threshold` of the monitor area
//!    (e.g. two half-snapped windows).
//!
//! A window is eligible when it is visible, not minimized, not DWM-cloaked (other virtual
//! desktop / suspended UWP), not click-through (layered + transparent overlays such as
//! game/GPU overlays), not a tool window, and not part of the shell or LiteWall itself.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
    pub fn area(&self) -> i64 {
        if self.is_empty() {
            0
        } else {
            self.width() as i64 * self.height() as i64
        }
    }
    pub fn intersect(&self, o: &Rect) -> Rect {
        Rect {
            left: self.left.max(o.left),
            top: self.top.max(o.top),
            right: self.right.min(o.right),
            bottom: self.bottom.min(o.bottom),
        }
    }
    /// True when `self` contains `o`, allowing `tol` pixels of slack on each edge.
    pub fn contains_with_tolerance(&self, o: &Rect, tol: i32) -> bool {
        self.left <= o.left + tol
            && self.top <= o.top + tol
            && self.right >= o.right - tol
            && self.bottom >= o.bottom - tol
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct WindowFacts {
    pub rect: Rect,
    pub visible: bool,
    pub minimized: bool,
    pub maximized: bool,
    pub cloaked: bool,
    /// WS_EX_LAYERED + WS_EX_TRANSPARENT (click-through overlay) or fully transparent.
    pub click_through: bool,
    pub tool_window: bool,
    /// Shell surfaces (Progman, WorkerW) and LiteWall's own windows.
    pub ignored: bool,
    /// Window class (diagnostics only).
    pub class: String,
}

impl WindowFacts {
    pub fn eligible(&self) -> bool {
        self.visible
            && !self.minimized
            && !self.cloaked
            && !self.click_through
            && !self.tool_window
            && !self.ignored
            && !self.rect.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoverReason {
    Maximized,
    Fullscreen,
    Union,
}

#[derive(Clone, Copy, Debug)]
pub struct OcclusionConfig {
    /// Fraction (0..=1) of the monitor area that the window union must cover.
    pub union_threshold: f64,
    /// Pixel slack when testing for fullscreen containment.
    pub fullscreen_tolerance: i32,
}

impl Default for OcclusionConfig {
    fn default() -> Self {
        OcclusionConfig {
            union_threshold: 0.97,
            fullscreen_tolerance: 2,
        }
    }
}

/// Index of the monitor a window belongs to (largest overlap, like MonitorFromWindow).
pub fn owning_monitor(monitors: &[Rect], r: &Rect) -> Option<usize> {
    let mut best: Option<(usize, i64)> = None;
    for (i, m) in monitors.iter().enumerate() {
        let a = m.intersect(r).area();
        if a > 0 && best.map_or(true, |(_, ba)| a > ba) {
            best = Some((i, a));
        }
    }
    best.map(|(i, _)| i)
}

/// Area of the union of `rects` clipped to `clip` (coordinate-compressed sweep, O(n^2 log n),
/// n is tiny: number of top-level windows overlapping one monitor).
pub fn union_area(rects: &[Rect], clip: &Rect) -> i64 {
    let clipped: Vec<Rect> = rects
        .iter()
        .map(|r| r.intersect(clip))
        .filter(|r| !r.is_empty())
        .collect();
    if clipped.is_empty() {
        return 0;
    }
    let mut xs: Vec<i32> = clipped.iter().flat_map(|r| [r.left, r.right]).collect();
    xs.sort_unstable();
    xs.dedup();
    let mut total: i64 = 0;
    for w in xs.windows(2) {
        let (x0, x1) = (w[0], w[1]);
        let mut spans: Vec<(i32, i32)> = clipped
            .iter()
            .filter(|r| r.left <= x0 && r.right >= x1)
            .map(|r| (r.top, r.bottom))
            .collect();
        if spans.is_empty() {
            continue;
        }
        spans.sort_unstable();
        let mut covered: i64 = 0;
        let (mut cs, mut ce) = spans[0];
        for &(s, e) in &spans[1..] {
            if s > ce {
                covered += (ce - cs) as i64;
                cs = s;
                ce = e;
            } else if e > ce {
                ce = e;
            }
        }
        covered += (ce - cs) as i64;
        total += covered * (x1 - x0) as i64;
    }
    total
}

/// Fraction (0..=1) of each monitor covered by the union of eligible windows (diagnostics).
pub fn coverage_fractions(monitors: &[Rect], windows: &[WindowFacts]) -> Vec<f64> {
    let rects: Vec<Rect> = windows
        .iter()
        .filter(|w| w.eligible())
        .map(|w| w.rect)
        .collect();
    monitors
        .iter()
        .map(|m| {
            if m.is_empty() {
                0.0
            } else {
                union_area(&rects, m) as f64 / m.area() as f64
            }
        })
        .collect()
}

/// For each monitor, `Some(reason)` if it is covered and rendering must stop.
pub fn compute_coverage(
    monitors: &[Rect],
    windows: &[WindowFacts],
    cfg: &OcclusionConfig,
) -> Vec<Option<CoverReason>> {
    let eligible: Vec<&WindowFacts> = windows.iter().filter(|w| w.eligible()).collect();
    monitors
        .iter()
        .enumerate()
        .map(|(mi, m)| {
            if m.is_empty() {
                return None;
            }
            for w in &eligible {
                if w.maximized && owning_monitor(monitors, &w.rect) == Some(mi) {
                    return Some(CoverReason::Maximized);
                }
            }
            for w in &eligible {
                if w.rect.contains_with_tolerance(m, cfg.fullscreen_tolerance) {
                    return Some(CoverReason::Fullscreen);
                }
            }
            let rects: Vec<Rect> = eligible.iter().map(|w| w.rect).collect();
            let covered = union_area(&rects, m) as f64 / m.area() as f64;
            if covered >= cfg.union_threshold {
                Some(CoverReason::Union)
            } else {
                None
            }
        })
        .collect()
}

#[cfg(windows)]
pub mod win {
    use super::{Rect, WindowFacts};
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{
        DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;

    fn class_name(h: HWND) -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetClassNameW(h, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    const SHELL_CLASSES: &[&str] = &[
        "Progman",
        "WorkerW",
        "LiteWallSurface",
        "LiteWallTray",
        "WPEVideoWallpaper",
        "WPEDesktopDX11Window",
    ];

    struct Ctx {
        out: Vec<WindowFacts>,
        own_pid: u32,
    }

    unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        let visible = IsWindowVisible(h).as_bool();
        if !visible {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(h, &mut r);
        }
        let cls = class_name(h);
        // Taskbars are opaque and always on top of the wallpaper: they count toward the
        // union coverage (they can never be "maximized" or contain a whole monitor).
        let taskbar = cls == "Shell_TrayWnd" || cls == "Shell_SecondaryTrayWnd";
        let layered = ex & WS_EX_LAYERED.0 != 0;
        let transparent = ex & WS_EX_TRANSPARENT.0 != 0;
        let mut alpha_zero = false;
        if layered {
            let mut a = 0u8;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if GetLayeredWindowAttributes(h, None, Some(&mut a), Some(&mut flags)).is_ok()
                && flags.0 & LWA_ALPHA.0 != 0
                && a == 0
            {
                alpha_zero = true;
            }
        }
        ctx.out.push(WindowFacts {
            rect: Rect::new(r.left, r.top, r.right, r.bottom),
            visible,
            minimized: IsIconic(h).as_bool(),
            maximized: style & WS_MAXIMIZE.0 != 0,
            cloaked: cloaked != 0,
            click_through: (layered && transparent) || alpha_zero,
            tool_window: !taskbar && ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_APPWINDOW.0 == 0,
            ignored: pid == ctx.own_pid || SHELL_CLASSES.contains(&cls.as_str()),
            class: cls,
        });
        BOOL(1)
    }

    /// Gather facts about every top-level window (cheap: one EnumWindows pass).
    pub fn snapshot_windows() -> Vec<WindowFacts> {
        let mut ctx = Ctx {
            out: Vec::with_capacity(64),
            own_pid: std::process::id(),
        };
        unsafe {
            let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut Ctx as isize));
        }
        ctx.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    #[ignore = "timing probe against the live desktop"]
    fn snapshot_cost() {
        let t = std::time::Instant::now();
        let n = 200;
        let mut count = 0;
        for _ in 0..n {
            count = win::snapshot_windows().len();
        }
        eprintln!(
            "snapshot_windows: {count} visible windows, {:?} per call",
            t.elapsed() / n
        );
    }

    fn win(r: Rect) -> WindowFacts {
        WindowFacts {
            rect: r,
            visible: true,
            ..Default::default()
        }
    }

    // The user's real layout: 1080p left, 1440p primary, portrait 1080p right.
    fn mons() -> Vec<Rect> {
        vec![
            Rect::new(-1920, 0, 0, 1080),
            Rect::new(0, 0, 2560, 1440),
            Rect::new(2560, 0, 3640, 1920),
        ]
    }

    #[test]
    fn empty_desktop_uncovered() {
        assert_eq!(
            compute_coverage(&mons(), &[], &Default::default()),
            vec![None, None, None]
        );
    }

    #[test]
    fn maximized_window_covers_only_its_monitor() {
        // Maximized windows overhang the monitor by ~8px on each side.
        let mut w = win(Rect::new(-8, -8, 2568, 1400));
        w.maximized = true;
        let c = compute_coverage(&mons(), &[w], &Default::default());
        assert_eq!(c, vec![None, Some(CoverReason::Maximized), None]);
    }

    #[test]
    fn minimized_maximized_window_ignored() {
        let mut w = win(Rect::new(0, 0, 2560, 1440));
        w.maximized = true;
        w.minimized = true;
        assert_eq!(
            compute_coverage(&mons(), &[w], &Default::default()),
            vec![None, None, None]
        );
    }

    #[test]
    fn fullscreen_game_on_secondary() {
        let w = win(Rect::new(-1920, 0, 0, 1080));
        let c = compute_coverage(&mons(), &[w], &Default::default());
        assert_eq!(c, vec![Some(CoverReason::Fullscreen), None, None]);
    }

    #[test]
    fn portrait_monitor_fullscreen() {
        let w = win(Rect::new(2560, 0, 3640, 1920));
        let c = compute_coverage(&mons(), &[w], &Default::default());
        assert_eq!(c, vec![None, None, Some(CoverReason::Fullscreen)]);
    }

    #[test]
    fn cloaked_window_ignored() {
        let mut w = win(Rect::new(0, 0, 2560, 1440));
        w.cloaked = true;
        assert_eq!(
            compute_coverage(&mons(), &[w], &Default::default())[1],
            None
        );
    }

    #[test]
    fn click_through_overlay_ignored() {
        let mut w = win(Rect::new(0, 0, 2560, 1440));
        w.click_through = true;
        assert_eq!(
            compute_coverage(&mons(), &[w], &Default::default())[1],
            None
        );
    }

    #[test]
    fn tool_and_shell_windows_ignored() {
        let mut t = win(Rect::new(0, 0, 2560, 1440));
        t.tool_window = true;
        let mut s = win(Rect::new(-1920, 0, 3640, 1920));
        s.ignored = true;
        assert_eq!(
            compute_coverage(&mons(), &[t, s], &Default::default()),
            vec![None, None, None]
        );
    }

    #[test]
    fn invisible_window_ignored() {
        let mut w = win(Rect::new(0, 0, 2560, 1440));
        w.visible = false;
        assert_eq!(
            compute_coverage(&mons(), &[w], &Default::default())[1],
            None
        );
    }

    #[test]
    fn two_snapped_halves_cover_by_union() {
        let a = win(Rect::new(0, 0, 1280, 1392));
        let b = win(Rect::new(1280, 0, 2560, 1392));
        // Taskbar strip (48px) left uncovered: 1392/1440 = 96.7% < 97% → not covered
        let c = compute_coverage(&mons(), &[a.clone(), b.clone()], &Default::default());
        assert_eq!(c[1], None);
        let cfg = OcclusionConfig {
            union_threshold: 0.95,
            ..Default::default()
        };
        assert_eq!(
            compute_coverage(&mons(), &[a, b], &cfg)[1],
            Some(CoverReason::Union)
        );
    }

    #[test]
    fn portrait_stacked_windows_plus_taskbar_cover() {
        // Two windows snapped top/bottom on the portrait monitor + its 48px taskbar.
        let top = win(Rect::new(2560, 0, 3640, 936));
        let bottom = win(Rect::new(2560, 936, 3640, 1860));
        let taskbar = win(Rect::new(2560, 1872, 3640, 1920));
        let c = compute_coverage(&mons(), &[top.clone(), bottom.clone()], &Default::default());
        assert_eq!(
            c[2],
            None,
            "without the taskbar only 97.5% is covered by windows? {:?}",
            coverage_fractions(&mons(), &[top.clone(), bottom.clone()])
        );
        let c = compute_coverage(&mons(), &[top, bottom, taskbar], &Default::default());
        assert_eq!(c[2], Some(CoverReason::Union));
    }

    #[test]
    fn small_window_does_not_cover() {
        let w = win(Rect::new(100, 100, 1000, 800));
        assert_eq!(
            compute_coverage(&mons(), &[w], &Default::default()),
            vec![None, None, None]
        );
    }

    #[test]
    fn window_spanning_two_monitors_maximized_goes_to_largest_overlap() {
        let mut w = win(Rect::new(-100, 0, 2400, 1000));
        w.maximized = true;
        let c = compute_coverage(&mons(), &[w], &Default::default());
        assert_eq!(c, vec![None, Some(CoverReason::Maximized), None]);
    }

    #[test]
    fn union_area_overlapping() {
        let clip = Rect::new(0, 0, 100, 100);
        let r = [Rect::new(0, 0, 60, 60), Rect::new(40, 40, 100, 100)];
        assert_eq!(union_area(&r, &clip), 3600 + 3600 - 400);
        assert_eq!(union_area(&[Rect::new(-50, -50, 200, 200)], &clip), 10000);
        assert_eq!(union_area(&[], &clip), 0);
    }

    #[test]
    fn fullscreen_tolerance() {
        let w = win(Rect::new(1, 1, 2559, 1439));
        assert_eq!(
            compute_coverage(&mons(), &[w.clone()], &Default::default())[1],
            Some(CoverReason::Fullscreen)
        );
        let cfg = OcclusionConfig {
            fullscreen_tolerance: 0,
            union_threshold: 1.0,
        };
        assert_eq!(compute_coverage(&mons(), &[w], &cfg)[1], None);
    }
}
