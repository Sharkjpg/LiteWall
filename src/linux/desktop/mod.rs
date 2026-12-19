//! Linux desktop integration: one wallpaper window per monitor, placed behind everything else,
//! plus the facts the daemon needs to pause when a display is covered.
//!
//!  * Wayland: `wlr-layer-shell` surfaces on the `background` layer (Sway, Hyprland,
//!    KDE Plasma, river, niri, Wayfire, labwc, ...). GNOME's Mutter has no layer shell.
//!  * X11: override-free `_NET_WM_WINDOW_TYPE_DESKTOP` windows, kept below and sticky,
//!    input-transparent (i3, bspwm, Openbox, Xfce, MATE, Cinnamon, KDE X11, ...).
//!
//! `LITEWALL_BACKEND=x11|wayland` forces a backend (e.g. X11 through XWayland).

pub mod plasma;
mod wayland;
mod x11;

use crate::monitors::Monitor;
use crate::occlusion::WindowFacts;
use std::cell::RefCell;
use std::ffi::c_void;
use std::os::fd::RawFd;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    X11,
    Wayland,
}

/// A wallpaper window: `native_window` is what EGL wants (`Window` XID or `wl_egl_window*`).
pub struct DSurface {
    pub id: u32,
    pub native_window: *mut c_void,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopEvent {
    /// Outputs were added, removed, moved or resized: rebuild all surfaces.
    MonitorsChanged,
    /// Something about other windows changed: re-check occlusion soon.
    WindowsChanged,
    /// The compositor gave a surface a new size (pixels).
    Resized(u32, u32, u32),
    /// The compositor took a surface away.
    Closed(u32),
    /// A surface's contents were lost (X11 Expose): draw it again.
    Exposed(u32),
    /// The display server went away: the daemon exits (a supervisor may restart it).
    Disconnected,
}

pub enum Desktop {
    X11(x11::X11),
    Wayland(wayland::Wayland),
}

thread_local! {
    static CURSOR: RefCell<Option<Box<dyn Fn() -> Option<(i32, i32)>>>> = RefCell::new(None);
}

/// Pointer position in desktop coordinates, if the session tells us (scene parallax and
/// cursor effects). `None` without a desktop connection (CLI, tests).
pub fn cursor_pos() -> Option<(i32, i32)> {
    CURSOR.with(|c| c.borrow().as_ref().and_then(|f| f()))
}

fn set_cursor_source(f: Option<Box<dyn Fn() -> Option<(i32, i32)>>>) {
    CURSOR.with(|c| *c.borrow_mut() = f);
}

impl Desktop {
    pub fn connect() -> Result<Desktop, String> {
        let forced = std::env::var("LITEWALL_BACKEND").ok();
        let want_wl = match forced.as_deref() {
            Some("x11") => false,
            Some("wayland") => true,
            Some(o) => return Err(format!("LITEWALL_BACKEND={o}: expected x11 or wayland")),
            None => std::env::var_os("WAYLAND_DISPLAY").is_some(),
        };
        if want_wl {
            match wayland::Wayland::connect() {
                Ok(w) => return Ok(Desktop::Wayland(w)),
                Err(e) if forced.is_some() || std::env::var_os("DISPLAY").is_none() => {
                    return Err(e)
                }
                Err(e) => crate::warn!("Wayland: {e}; trying X11 (XWayland)"),
            }
        }
        if std::env::var_os("DISPLAY").is_none() && forced.is_none() {
            return Err(
                "no desktop session found (neither WAYLAND_DISPLAY nor DISPLAY is set)".into(),
            );
        }
        x11::X11::connect().map(Desktop::X11)
    }

    pub fn kind(&self) -> Kind {
        match self {
            Desktop::X11(_) => Kind::X11,
            Desktop::Wayland(_) => Kind::Wayland,
        }
    }

    /// Short description for `litewall status`.
    pub fn describe(&self) -> String {
        match self {
            Desktop::X11(x) => x.describe(),
            Desktop::Wayland(w) => w.describe(),
        }
    }

    pub fn native(&self) -> crate::gfx::Native {
        match self {
            Desktop::X11(x) => crate::gfx::Native::X11(x.display_ptr()),
            Desktop::Wayland(w) => crate::gfx::Native::Wayland(w.display_ptr()),
        }
    }

    pub fn monitors(&mut self) -> Vec<Monitor> {
        let mut m = match self {
            Desktop::X11(x) => x.monitors(),
            Desktop::Wayland(w) => w.monitors(),
        };
        crate::monitors::sort_monitors(&mut m);
        m
    }

    /// Create a wallpaper window covering `mon`. `visual` is the X visual EGL wants (X11 only).
    pub fn create_surface(
        &mut self,
        mon: &Monitor,
        visual: Option<u32>,
    ) -> Result<DSurface, String> {
        match self {
            Desktop::X11(x) => x.create_surface(mon, visual),
            Desktop::Wayland(w) => w.create_surface(mon),
        }
    }

    pub fn destroy_surface(&mut self, id: u32) {
        match self {
            Desktop::X11(x) => x.destroy_surface(id),
            Desktop::Wayland(w) => w.destroy_surface(id),
        }
    }

    /// Facts about other windows for occlusion (see `occlusion::compute_coverage`).
    pub fn windows(&mut self, monitors: &[Monitor]) -> Vec<WindowFacts> {
        match self {
            Desktop::X11(x) => x.windows(),
            Desktop::Wayland(w) => w.windows(monitors),
        }
    }

    /// Sleep until the desktop has events, `wake_fd` is readable, or `timeout` passes;
    /// then return what happened. `timeout = Some(ZERO)` just drains pending events.
    pub fn wait(&mut self, wake_fd: RawFd, timeout: Option<Duration>) -> Vec<DesktopEvent> {
        match self {
            Desktop::X11(x) => x.wait(wake_fd, timeout),
            Desktop::Wayland(w) => w.wait(wake_fd, timeout),
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        set_cursor_source(None);
    }
}

/// poll(2) on up to two fds. Returns readable flags.
pub(crate) fn poll2(a: RawFd, b: RawFd, timeout: Option<Duration>) -> (bool, bool) {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    extern "C" {
        fn poll(fds: *mut PollFd, n: u64, timeout: i32) -> i32;
    }
    const POLLIN: i16 = 1;
    let mut fds = [
        PollFd {
            fd: a,
            events: POLLIN,
            revents: 0,
        },
        PollFd {
            fd: b,
            events: POLLIN,
            revents: 0,
        },
    ];
    let ms = match timeout {
        None => -1,
        // Round up so a 0.4 ms deadline doesn't become a busy loop.
        Some(d) => d.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32,
    };
    let r = unsafe { poll(fds.as_mut_ptr(), 2, ms) };
    if r <= 0 {
        return (false, false);
    }
    (fds[0].revents != 0, fds[1].revents != 0)
}
