//! X11 backend: desktop-type windows behind everything, monitors from RandR 1.5,
//! occlusion from the EWMH client list. All of Xlib is loaded at runtime (x11-dl).

use super::{poll2, set_cursor_source, DSurface, DesktopEvent};
use crate::monitors::Monitor;
use crate::occlusion::{Rect, WindowFacts};
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_long, c_uchar, c_uint, c_ulong, c_void, CStr, CString};
use std::os::fd::RawFd;
use std::time::Duration;
use x11_dl::xfixes::Xlib as XFixes;
use x11_dl::xlib::{self, Atom, Display, Window, Xlib};
use x11_dl::xrandr::{self, Xrandr};

const SHAPE_INPUT: c_int = 2;

struct Atoms {
    wm_type: Atom,
    wm_type_desktop: Atom,
    wm_state: Atom,
    state_below: Atom,
    state_sticky: Atom,
    state_skip_taskbar: Atom,
    state_skip_pager: Atom,
    state_hidden: Atom,
    state_max_v: Atom,
    state_max_h: Atom,
    state_fullscreen: Atom,
    wm_desktop: Atom,
    current_desktop: Atom,
    client_list_stacking: Atom,
    active_window: Atom,
    frame_extents: Atom,
    motif_hints: Atom,
    wm_name: Atom,
    utf8: Atom,
}

pub struct X11 {
    xl: Xlib,
    xr: Option<Xrandr>,
    xf: Option<XFixes>,
    dpy: *mut Display,
    root: Window,
    screen: c_int,
    rr_event_base: Option<c_int>,
    a: Atoms,
    wins: HashMap<u32, Window>,
    next_id: u32,
    wm_name: Option<String>,
}

unsafe extern "C" fn ignore_errors(_: *mut Display, _: *mut xlib::XErrorEvent) -> c_int {
    // Windows vanish between listing and querying them; never let Xlib abort the daemon.
    0
}

impl X11 {
    pub fn connect() -> Result<X11, String> {
        let xl = Xlib::open().map_err(|e| format!("cannot load libX11: {e}"))?;
        unsafe {
            let dpy = (xl.XOpenDisplay)(std::ptr::null());
            if dpy.is_null() {
                return Err(format!(
                    "cannot open X display {:?}",
                    std::env::var("DISPLAY").unwrap_or_default()
                ));
            }
            (xl.XSetErrorHandler)(Some(ignore_errors));
            let screen = (xl.XDefaultScreen)(dpy);
            let root = (xl.XDefaultRootWindow)(dpy);
            let atom = |n: &str| {
                let c = CString::new(n).unwrap();
                (xl.XInternAtom)(dpy, c.as_ptr(), 0)
            };
            let a = Atoms {
                wm_type: atom("_NET_WM_WINDOW_TYPE"),
                wm_type_desktop: atom("_NET_WM_WINDOW_TYPE_DESKTOP"),
                wm_state: atom("_NET_WM_STATE"),
                state_below: atom("_NET_WM_STATE_BELOW"),
                state_sticky: atom("_NET_WM_STATE_STICKY"),
                state_skip_taskbar: atom("_NET_WM_STATE_SKIP_TASKBAR"),
                state_skip_pager: atom("_NET_WM_STATE_SKIP_PAGER"),
                state_hidden: atom("_NET_WM_STATE_HIDDEN"),
                state_max_v: atom("_NET_WM_STATE_MAXIMIZED_VERT"),
                state_max_h: atom("_NET_WM_STATE_MAXIMIZED_HORZ"),
                state_fullscreen: atom("_NET_WM_STATE_FULLSCREEN"),
                wm_desktop: atom("_NET_WM_DESKTOP"),
                current_desktop: atom("_NET_CURRENT_DESKTOP"),
                client_list_stacking: atom("_NET_CLIENT_LIST_STACKING"),
                active_window: atom("_NET_ACTIVE_WINDOW"),
                frame_extents: atom("_NET_FRAME_EXTENTS"),
                motif_hints: atom("_MOTIF_WM_HINTS"),
                wm_name: atom("_NET_WM_NAME"),
                utf8: atom("UTF8_STRING"),
            };
            let xr = Xrandr::open().ok();
            let mut rr_event_base = None;
            if let Some(xr) = &xr {
                let (mut ev, mut er) = (0, 0);
                if (xr.XRRQueryExtension)(dpy, &mut ev, &mut er) != 0 {
                    rr_event_base = Some(ev);
                    (xr.XRRSelectInput)(
                        dpy,
                        root,
                        xrandr::RRScreenChangeNotifyMask
                            | xrandr::RRCrtcChangeNotifyMask
                            | xrandr::RROutputChangeNotifyMask,
                    );
                }
            }
            let xf = XFixes::open().ok();
            // Window list / active window / desktop switches.
            (xl.XSelectInput)(
                dpy,
                root,
                xlib::PropertyChangeMask | xlib::StructureNotifyMask,
            );
            let mut x = X11 {
                xl,
                xr,
                xf,
                dpy,
                root,
                screen,
                rr_event_base,
                a,
                wins: HashMap::new(),
                next_id: 1,
                wm_name: None,
            };
            x.wm_name = x.window_manager_name();
            let (qp, d, r) = (x.xl.XQueryPointer, dpy, root);
            set_cursor_source(Some(Box::new(move || {
                let (mut rr, mut cw) = (0, 0);
                let (mut rx, mut ry, mut wx, mut wy, mut mask) = (0, 0, 0, 0, 0u32);
                let ok = qp(
                    d, r, &mut rr, &mut cw, &mut rx, &mut ry, &mut wx, &mut wy, &mut mask,
                );
                (ok != 0).then_some((rx, ry))
            })));
            Ok(x)
        }
    }

    pub fn display_ptr(&self) -> *mut c_void {
        self.dpy.cast()
    }

    pub fn describe(&self) -> String {
        match &self.wm_name {
            Some(n) => format!("X11 ({n})"),
            None => "X11 (no EWMH window manager)".into(),
        }
    }

    fn window_manager_name(&self) -> Option<String> {
        let check = unsafe {
            let c = CString::new("_NET_SUPPORTING_WM_CHECK").unwrap();
            (self.xl.XInternAtom)(self.dpy, c.as_ptr(), 0)
        };
        let w = *self.prop_u32s(self.root, check, xlib::XA_WINDOW)?.first()? as Window;
        let bytes = self.prop_bytes(w, self.a.wm_name, self.a.utf8)?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Read a 32-bit-format property (returned by Xlib as longs).
    fn prop_u32s(&self, w: Window, prop: Atom, ty: Atom) -> Option<Vec<u32>> {
        unsafe {
            let (mut at, mut af, mut n, mut after) = (0, 0, 0, 0);
            let mut data: *mut c_uchar = std::ptr::null_mut();
            let r = (self.xl.XGetWindowProperty)(
                self.dpy, w, prop, 0, 4096, 0, ty, &mut at, &mut af, &mut n, &mut after, &mut data,
            );
            if r != 0 || data.is_null() {
                return None;
            }
            let out = if af == 32 {
                Some(
                    std::slice::from_raw_parts(data as *const c_ulong, n as usize)
                        .iter()
                        .map(|v| *v as u32)
                        .collect(),
                )
            } else {
                None
            };
            (self.xl.XFree)(data.cast());
            out
        }
    }

    fn prop_bytes(&self, w: Window, prop: Atom, ty: Atom) -> Option<Vec<u8>> {
        unsafe {
            let (mut at, mut af, mut n, mut after) = (0, 0, 0, 0);
            let mut data: *mut c_uchar = std::ptr::null_mut();
            let r = (self.xl.XGetWindowProperty)(
                self.dpy, w, prop, 0, 1024, 0, ty, &mut at, &mut af, &mut n, &mut after, &mut data,
            );
            if r != 0 || data.is_null() {
                return None;
            }
            let out = (af == 8).then(|| std::slice::from_raw_parts(data, n as usize).to_vec());
            (self.xl.XFree)(data.cast());
            out
        }
    }

    fn atom_name(&self, a: Atom) -> String {
        unsafe {
            let p = (self.xl.XGetAtomName)(self.dpy, a);
            if p.is_null() {
                return format!("atom{a}");
            }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            (self.xl.XFree)(p.cast());
            s
        }
    }

    pub fn monitors(&mut self) -> Vec<Monitor> {
        let mut out = Vec::new();
        if let (Some(xr), Some(_)) = (&self.xr, self.rr_event_base) {
            unsafe {
                let rates = self.refresh_rates(xr);
                let mut n: c_int = 0;
                let mons = (xr.XRRGetMonitors)(self.dpy, self.root, 1, &mut n);
                if !mons.is_null() {
                    for m in std::slice::from_raw_parts(mons, n.max(0) as usize) {
                        let r = Rect::new(m.x, m.y, m.x + m.width, m.y + m.height);
                        let hz = rates
                            .iter()
                            .find(|(cr, _)| *cr == r)
                            .map(|(_, hz)| *hz)
                            .unwrap_or(60);
                        out.push(Monitor {
                            device: self.atom_name(m.name),
                            rect: r,
                            work: r,
                            primary: m.primary != 0,
                            refresh_hz: hz,
                            hmonitor: 0,
                        });
                    }
                    (xr.XRRFreeMonitors)(mons);
                }
            }
        }
        if out.is_empty() {
            let (w, h) = unsafe {
                (
                    (self.xl.XDisplayWidth)(self.dpy, self.screen),
                    (self.xl.XDisplayHeight)(self.dpy, self.screen),
                )
            };
            let r = Rect::new(0, 0, w, h);
            out.push(Monitor {
                device: "SCREEN".into(),
                rect: r,
                work: r,
                primary: true,
                refresh_hz: 60,
                hmonitor: 0,
            });
        }
        if !out.iter().any(|m| m.primary) {
            out[0].primary = true;
        }
        out
    }

    /// (crtc rect, refresh Hz) for every active CRTC.
    unsafe fn refresh_rates(&self, xr: &Xrandr) -> Vec<(Rect, u32)> {
        let mut v = Vec::new();
        let res = (xr.XRRGetScreenResourcesCurrent)(self.dpy, self.root);
        if res.is_null() {
            return v;
        }
        let r = &*res;
        let modes = std::slice::from_raw_parts(r.modes, r.nmode.max(0) as usize);
        for &crtc in std::slice::from_raw_parts(r.crtcs, r.ncrtc.max(0) as usize) {
            let ci = (xr.XRRGetCrtcInfo)(self.dpy, res, crtc);
            if ci.is_null() {
                continue;
            }
            let c = &*ci;
            if c.mode != 0 {
                if let Some(m) = modes.iter().find(|m| m.id == c.mode) {
                    let denom = m.hTotal as f64 * m.vTotal as f64;
                    if denom > 0.0 {
                        let hz = (m.dotClock as f64 / denom).round() as u32;
                        v.push((
                            Rect::new(c.x, c.y, c.x + c.width as i32, c.y + c.height as i32),
                            hz.max(1),
                        ));
                    }
                }
            }
            (xr.XRRFreeCrtcInfo)(ci);
        }
        (xr.XRRFreeScreenResources)(res);
        v
    }

    pub fn create_surface(
        &mut self,
        mon: &Monitor,
        visual: Option<u32>,
    ) -> Result<DSurface, String> {
        let (w, h) = (
            mon.rect.width().max(1) as u32,
            mon.rect.height().max(1) as u32,
        );
        unsafe {
            let xl = &self.xl;
            // Use the visual EGL asked for, else the screen default.
            let mut vis: *mut xlib::Visual = std::ptr::null_mut();
            let mut depth = xlib::CopyFromParent;
            let mut cmap = 0;
            let mut vi_ptr: *mut xlib::XVisualInfo = std::ptr::null_mut();
            if let Some(id) = visual.filter(|v| *v != 0) {
                let mut tmpl: xlib::XVisualInfo = std::mem::zeroed();
                tmpl.visualid = id as c_ulong;
                let mut n = 0;
                vi_ptr = (xl.XGetVisualInfo)(self.dpy, xlib::VisualIDMask, &mut tmpl, &mut n);
                if !vi_ptr.is_null() && n > 0 {
                    vis = (*vi_ptr).visual;
                    depth = (*vi_ptr).depth;
                    cmap = (xl.XCreateColormap)(self.dpy, self.root, vis, xlib::AllocNone);
                }
            }
            let mut attrs: xlib::XSetWindowAttributes = std::mem::zeroed();
            attrs.background_pixel = 0;
            attrs.border_pixel = 0;
            attrs.event_mask = xlib::ExposureMask | xlib::StructureNotifyMask;
            attrs.colormap = cmap;
            let mut mask = xlib::CWBackPixel | xlib::CWBorderPixel | xlib::CWEventMask;
            if cmap != 0 {
                mask |= xlib::CWColormap;
            }
            let win = (xl.XCreateWindow)(
                self.dpy,
                self.root,
                mon.rect.left,
                mon.rect.top,
                w,
                h,
                0,
                depth,
                xlib::InputOutput as c_uint,
                vis,
                mask,
                &mut attrs,
            );
            if !vi_ptr.is_null() {
                (xl.XFree)(vi_ptr.cast());
            }
            if win == 0 {
                return Err("XCreateWindow failed".into());
            }
            let name = CString::new("LiteWall").unwrap();
            (xl.XStoreName)(self.dpy, win, name.as_ptr());
            self.set_utf8(win, self.a.wm_name, "LiteWall");
            let hint = (xl.XAllocClassHint)();
            if !hint.is_null() {
                let cls = CString::new("litewall").unwrap();
                (*hint).res_name = cls.as_ptr() as *mut c_char;
                (*hint).res_class = cls.as_ptr() as *mut c_char;
                (xl.XSetClassHint)(self.dpy, win, hint);
                (xl.XFree)(hint.cast());
            }
            self.set_atoms(win, self.a.wm_type, &[self.a.wm_type_desktop]);
            self.set_atoms(
                win,
                self.a.wm_state,
                &[
                    self.a.state_below,
                    self.a.state_sticky,
                    self.a.state_skip_taskbar,
                    self.a.state_skip_pager,
                ],
            );
            self.set_cardinals(win, self.a.wm_desktop, &[0xFFFF_FFFF]);
            // No decorations (Motif hints: flags=decorations, decorations=0).
            let motif: [c_long; 5] = [2, 0, 0, 0, 0];
            (xl.XChangeProperty)(
                self.dpy,
                win,
                self.a.motif_hints,
                self.a.motif_hints,
                32,
                xlib::PropModeReplace,
                motif.as_ptr().cast(),
                5,
            );
            // Clicks go through to whatever is behind (the WM's root / desktop menu).
            if let Some(xf) = &self.xf {
                let region = (xf.XFixesCreateRegion)(self.dpy, std::ptr::null_mut(), 0);
                (xf.XFixesSetWindowShapeRegion)(self.dpy, win, SHAPE_INPUT, 0, 0, region);
                (xf.XFixesDestroyRegion)(self.dpy, region);
            }
            (xl.XMapWindow)(self.dpy, win);
            (xl.XLowerWindow)(self.dpy, win);
            (xl.XFlush)(self.dpy);
            let id = self.next_id;
            self.next_id += 1;
            self.wins.insert(id, win);
            Ok(DSurface {
                id,
                native_window: win as *mut c_void,
                w,
                h,
            })
        }
    }

    pub fn destroy_surface(&mut self, id: u32) {
        if let Some(w) = self.wins.remove(&id) {
            unsafe {
                (self.xl.XDestroyWindow)(self.dpy, w);
                (self.xl.XFlush)(self.dpy);
            }
        }
    }

    unsafe fn set_atoms(&self, w: Window, prop: Atom, vals: &[Atom]) {
        let v: Vec<c_long> = vals.iter().map(|a| *a as c_long).collect();
        (self.xl.XChangeProperty)(
            self.dpy,
            w,
            prop,
            xlib::XA_ATOM,
            32,
            xlib::PropModeReplace,
            v.as_ptr().cast(),
            v.len() as c_int,
        );
    }
    unsafe fn set_cardinals(&self, w: Window, prop: Atom, vals: &[u32]) {
        let v: Vec<c_long> = vals.iter().map(|a| *a as c_long).collect();
        (self.xl.XChangeProperty)(
            self.dpy,
            w,
            prop,
            xlib::XA_CARDINAL,
            32,
            xlib::PropModeReplace,
            v.as_ptr().cast(),
            v.len() as c_int,
        );
    }
    unsafe fn set_utf8(&self, w: Window, prop: Atom, s: &str) {
        (self.xl.XChangeProperty)(
            self.dpy,
            w,
            prop,
            self.a.utf8,
            8,
            xlib::PropModeReplace,
            s.as_ptr(),
            s.len() as c_int,
        );
    }

    /// Top-level windows, bottom to top.
    fn client_list(&self) -> Vec<Window> {
        if let Some(v) = self.prop_u32s(self.root, self.a.client_list_stacking, xlib::XA_WINDOW) {
            return v.into_iter().map(|w| w as Window).collect();
        }
        // No EWMH window manager: the root's mapped children are the top-levels.
        unsafe {
            let (mut r, mut p) = (0, 0);
            let mut kids: *mut Window = std::ptr::null_mut();
            let mut n: c_uint = 0;
            if (self.xl.XQueryTree)(self.dpy, self.root, &mut r, &mut p, &mut kids, &mut n) == 0
                || kids.is_null()
            {
                return Vec::new();
            }
            let v = std::slice::from_raw_parts(kids, n as usize).to_vec();
            (self.xl.XFree)(kids.cast());
            v
        }
    }

    pub fn windows(&mut self) -> Vec<WindowFacts> {
        let ours: Vec<Window> = self.wins.values().copied().collect();
        let current = self
            .prop_u32s(self.root, self.a.current_desktop, xlib::XA_CARDINAL)
            .and_then(|v| v.first().copied());
        let mut out = Vec::new();
        for w in self.client_list() {
            unsafe {
                let mut wa: xlib::XWindowAttributes = std::mem::zeroed();
                if (self.xl.XGetWindowAttributes)(self.dpy, w, &mut wa) == 0 {
                    continue;
                }
                if wa.class == xlib::InputOnly {
                    continue;
                }
                let (mut x, mut y, mut child) = (0, 0, 0);
                (self.xl.XTranslateCoordinates)(
                    self.dpy, w, self.root, 0, 0, &mut x, &mut y, &mut child,
                );
                let mut r = Rect::new(x, y, x + wa.width, y + wa.height);
                if let Some(e) = self.prop_u32s(w, self.a.frame_extents, xlib::XA_CARDINAL) {
                    if e.len() == 4 {
                        r = Rect::new(
                            r.left - e[0] as i32,
                            r.top - e[2] as i32,
                            r.right + e[1] as i32,
                            r.bottom + e[3] as i32,
                        );
                    }
                }
                let state = self
                    .prop_u32s(w, self.a.wm_state, xlib::XA_ATOM)
                    .unwrap_or_default();
                let has = |a: Atom| state.contains(&(a as u32));
                let types = self
                    .prop_u32s(w, self.a.wm_type, xlib::XA_ATOM)
                    .unwrap_or_default();
                let desktop_type = types.contains(&(self.a.wm_type_desktop as u32));
                let on_desktop = self
                    .prop_u32s(w, self.a.wm_desktop, xlib::XA_CARDINAL)
                    .and_then(|v| v.first().copied());
                let other_workspace = match (on_desktop, current) {
                    (Some(d), Some(c)) => d != 0xFFFF_FFFF && d != c,
                    _ => false,
                };
                let fullscreen = has(self.a.state_fullscreen);
                out.push(WindowFacts {
                    rect: r,
                    visible: wa.map_state == xlib::IsViewable && !other_workspace,
                    minimized: has(self.a.state_hidden),
                    maximized: (has(self.a.state_max_v) && has(self.a.state_max_h)) || fullscreen,
                    cloaked: false,
                    click_through: false,
                    tool_window: false,
                    ignored: ours.contains(&w) || desktop_type || wa.override_redirect != 0,
                    class: self.class_of(w),
                });
            }
        }
        out
    }

    fn class_of(&self, w: Window) -> String {
        unsafe {
            let mut h: xlib::XClassHint = std::mem::zeroed();
            if (self.xl.XGetClassHint)(self.dpy, w, &mut h) == 0 {
                return String::new();
            }
            let s = if h.res_class.is_null() {
                String::new()
            } else {
                CStr::from_ptr(h.res_class).to_string_lossy().into_owned()
            };
            if !h.res_name.is_null() {
                (self.xl.XFree)(h.res_name.cast());
            }
            if !h.res_class.is_null() {
                (self.xl.XFree)(h.res_class.cast());
            }
            s
        }
    }

    pub fn wait(&mut self, wake_fd: RawFd, timeout: Option<Duration>) -> Vec<DesktopEvent> {
        unsafe {
            (self.xl.XFlush)(self.dpy);
            if (self.xl.XPending)(self.dpy) == 0 && timeout != Some(Duration::ZERO) {
                poll2((self.xl.XConnectionNumber)(self.dpy), wake_fd, timeout);
            }
            let mut out = Vec::new();
            let push = |out: &mut Vec<DesktopEvent>, e: DesktopEvent| {
                if !out.contains(&e) {
                    out.push(e)
                }
            };
            while (self.xl.XPending)(self.dpy) > 0 {
                let mut ev: xlib::XEvent = std::mem::zeroed();
                (self.xl.XNextEvent)(self.dpy, &mut ev);
                let ty = ev.get_type();
                if let Some(base) = self.rr_event_base {
                    if ty == base + xrandr::RRScreenChangeNotify || ty == base + xrandr::RRNotify {
                        if let Some(xr) = &self.xr {
                            (xr.XRRUpdateConfiguration)(&mut ev);
                        }
                        push(&mut out, DesktopEvent::MonitorsChanged);
                        continue;
                    }
                }
                match ty {
                    xlib::PropertyNotify if ev.property.window == self.root => {
                        let a = ev.property.atom;
                        if a == self.a.client_list_stacking
                            || a == self.a.active_window
                            || a == self.a.current_desktop
                        {
                            push(&mut out, DesktopEvent::WindowsChanged);
                        }
                    }
                    xlib::ConfigureNotify if ev.configure.window == self.root => {
                        push(&mut out, DesktopEvent::MonitorsChanged);
                    }
                    xlib::Expose if ev.expose.count == 0 => {
                        if let Some((id, _)) =
                            self.wins.iter().find(|(_, w)| **w == ev.expose.window)
                        {
                            push(&mut out, DesktopEvent::Exposed(*id));
                        }
                    }
                    _ => {}
                }
            }
            out
        }
    }
}

impl Drop for X11 {
    fn drop(&mut self) {
        set_cursor_source(None);
        unsafe {
            for (_, w) in self.wins.drain() {
                (self.xl.XDestroyWindow)(self.dpy, w);
            }
            (self.xl.XCloseDisplay)(self.dpy);
        }
    }
}
