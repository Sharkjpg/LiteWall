//! Wayland backend: `wlr-layer-shell` surfaces on the background layer, one per output;
//! output names and logical layout from `xdg-output`; occlusion from
//! `wlr-foreign-toplevel-management` (a focused maximized or fullscreen window pauses the
//! display it is on; partial covering is not reported by the protocol).

use super::{poll2, DSurface, DesktopEvent};
use crate::monitors::Monitor;
use crate::occlusion::{Rect, WindowFacts};
use std::collections::HashMap;
use std::ffi::c_void;
use std::os::fd::{AsRawFd, RawFd};
use std::time::Duration;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_compositor::WlCompositor, wl_output, wl_output::WlOutput, wl_region::WlRegion, wl_registry,
    wl_surface::WlSurface,
};
use wayland_client::{
    delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_egl::WlEglSurface;
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1, zxdg_output_v1::ZxdgOutputV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as fth, zwlr_foreign_toplevel_manager_v1 as ftm,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};

struct Out {
    global: u32,
    wl: WlOutput,
    xdg: Option<ZxdgOutputV1>,
    name: Option<String>,
    geo_pos: (i32, i32),
    mode: (i32, i32, i32),
    scale: i32,
    logical_pos: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
}

impl Out {
    fn device(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("WL-{}", self.global))
    }
    fn rect(&self) -> Rect {
        let s = self.scale.max(1);
        let (x, y) = self.logical_pos.unwrap_or(self.geo_pos);
        let (w, h) = self
            .logical_size
            .unwrap_or((self.mode.0 / s, self.mode.1 / s));
        Rect::new(x, y, x + w.max(1), y + h.max(1))
    }
}

struct Surf {
    wl: WlSurface,
    layer: ZwlrLayerSurfaceV1,
    egl: Option<WlEglSurface>,
    configured: Option<(u32, u32)>,
    scale: i32,
    pixels: (u32, u32),
}

#[derive(Default)]
struct Toplevel {
    outputs: Vec<ObjectId>,
    state: Vec<u32>,
    app_id: String,
}

#[derive(Default)]
struct State {
    compositor: Option<WlCompositor>,
    layer_shell: Option<ZwlrLayerShellV1>,
    xdg_mgr: Option<ZxdgOutputManagerV1>,
    ftl_mgr: Option<ftm::ZwlrForeignToplevelManagerV1>,
    outputs: Vec<Out>,
    surfs: HashMap<u32, Surf>,
    toplevels: HashMap<ObjectId, Toplevel>,
    events: Vec<DesktopEvent>,
    ready: bool,
}

impl State {
    fn push(&mut self, e: DesktopEvent) {
        if !self.events.contains(&e) {
            self.events.push(e);
        }
    }
}

pub struct Wayland {
    conn: Connection,
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    st: State,
    next_id: u32,
}

impl Wayland {
    pub fn connect() -> Result<Wayland, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("Wayland connect: {e}"))?;
        let mut queue = conn.new_event_queue::<State>();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut st = State::default();
        let rt = |q: &mut EventQueue<State>, st: &mut State| {
            q.roundtrip(st)
                .map_err(|e| format!("Wayland roundtrip: {e}"))
        };
        rt(&mut queue, &mut st)?;
        if st.layer_shell.is_none() {
            return Err(
                "this compositor has no wlr-layer-shell (GNOME's Mutter doesn't; \
                        Sway, Hyprland, KDE Plasma, river, niri, Wayfire and labwc do)"
                    .into(),
            );
        }
        if st.compositor.is_none() {
            return Err("no wl_compositor".into());
        }
        if let Some(m) = st.xdg_mgr.clone() {
            for o in st.outputs.iter_mut().filter(|o| o.xdg.is_none()) {
                o.xdg = Some(m.get_xdg_output(&o.wl, &qh, o.global));
            }
        }
        rt(&mut queue, &mut st)?;
        st.ready = true;
        st.events.clear();
        Ok(Wayland {
            conn,
            queue,
            qh,
            st,
            next_id: 1,
        })
    }

    pub fn display_ptr(&self) -> *mut c_void {
        self.conn.backend().display_ptr().cast()
    }

    pub fn describe(&self) -> String {
        format!(
            "Wayland (layer-shell{})",
            if self.st.ftl_mgr.is_some() {
                ", foreign-toplevel"
            } else {
                "; no foreign-toplevel: never pauses for covering windows"
            }
        )
    }

    pub fn monitors(&mut self) -> Vec<Monitor> {
        let mut v: Vec<Monitor> = self
            .st
            .outputs
            .iter()
            .filter(|o| o.mode.0 > 0)
            .map(|o| Monitor {
                device: o.device(),
                rect: o.rect(),
                work: o.rect(),
                primary: false,
                refresh_hz: ((o.mode.2 + 500) / 1000).max(1) as u32,
                hmonitor: 0,
            })
            .collect();
        // Wayland has no primary output; call the one at the origin primary.
        if let Some(i) = v
            .iter()
            .position(|m| m.rect.left == 0 && m.rect.top == 0)
            .or(if v.is_empty() { None } else { Some(0) })
        {
            v[i].primary = true;
        }
        v
    }

    pub fn create_surface(&mut self, mon: &Monitor) -> Result<DSurface, String> {
        let o = self
            .st
            .outputs
            .iter()
            .find(|o| o.device() == mon.device)
            .ok_or_else(|| format!("output {} is gone", mon.device))?;
        let (wl_out, scale) = (o.wl.clone(), o.scale.max(1));
        let compositor = self.st.compositor.as_ref().unwrap();
        let shell = self.st.layer_shell.as_ref().unwrap();
        let id = self.next_id;
        self.next_id += 1;
        let surface = compositor.create_surface(&self.qh, ());
        let layer = shell.get_layer_surface(
            &surface,
            Some(&wl_out),
            zwlr_layer_shell_v1::Layer::Background,
            "litewall".into(),
            &self.qh,
            id,
        );
        use zwlr_layer_surface_v1::Anchor;
        layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
        // Never take pointer input: clicks belong to whatever the desktop does with them.
        let region: WlRegion = compositor.create_region(&self.qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();
        if surface.version() >= 3 {
            surface.set_buffer_scale(scale);
        }
        surface.commit();
        self.st.surfs.insert(
            id,
            Surf {
                wl: surface,
                layer,
                egl: None,
                configured: None,
                scale,
                pixels: (0, 0),
            },
        );
        // Wait for the first configure (it carries the size).
        for _ in 0..20 {
            self.queue
                .roundtrip(&mut self.st)
                .map_err(|e| format!("Wayland roundtrip: {e}"))?;
            if self
                .st
                .surfs
                .get(&id)
                .is_some_and(|s| s.configured.is_some())
            {
                break;
            }
        }
        let s = self.st.surfs.get_mut(&id).unwrap();
        let Some((lw, lh)) = s.configured else {
            self.destroy_surface(id);
            return Err(format!(
                "{}: compositor never configured the layer surface",
                mon.device
            ));
        };
        let (lw, lh) = if lw == 0 || lh == 0 {
            (mon.rect.width() as u32, mon.rect.height() as u32)
        } else {
            (lw, lh)
        };
        let (pw, ph) = (lw * scale as u32, lh * scale as u32);
        let egl = WlEglSurface::new(s.wl.id(), pw as i32, ph as i32)
            .map_err(|e| format!("wl_egl_window: {e}"))?;
        let ptr = egl.ptr() as *mut c_void;
        s.egl = Some(egl);
        s.pixels = (pw, ph);
        // Stale events (e.g. the configure we just handled) must not trigger a rebuild.
        self.st
            .events
            .retain(|e| !matches!(e, DesktopEvent::Resized(i, ..) if *i == id));
        Ok(DSurface {
            id,
            native_window: ptr,
            w: pw,
            h: ph,
        })
    }

    pub fn destroy_surface(&mut self, id: u32) {
        if let Some(s) = self.st.surfs.remove(&id) {
            drop(s.egl);
            s.layer.destroy();
            s.wl.destroy();
            let _ = self.queue.flush();
        }
    }

    pub fn windows(&mut self, monitors: &[Monitor]) -> Vec<WindowFacts> {
        let mut out = Vec::new();
        for t in self.st.toplevels.values() {
            let has = |s: u32| t.state.contains(&s);
            let (maximized, minimized, activated, fullscreen) = (has(0), has(1), has(2), has(3));
            for oid in &t.outputs {
                let Some(o) = self.st.outputs.iter().find(|o| o.wl.id() == *oid) else {
                    continue;
                };
                let dev = o.device();
                let Some(m) = monitors.iter().find(|m| m.device == dev) else {
                    continue;
                };
                // Only a focused window is known to be on the visible workspace.
                out.push(WindowFacts {
                    rect: m.rect,
                    visible: activated,
                    minimized,
                    maximized: maximized || fullscreen,
                    cloaked: false,
                    click_through: false,
                    tool_window: !(maximized || fullscreen),
                    ignored: false,
                    class: t.app_id.clone(),
                });
            }
        }
        out
    }

    pub fn wait(&mut self, wake_fd: RawFd, timeout: Option<Duration>) -> Vec<DesktopEvent> {
        let _ = self.queue.flush();
        if let Err(e) = self.queue.dispatch_pending(&mut self.st) {
            crate::error!("Wayland: {e}");
            self.st.push(DesktopEvent::Disconnected);
        }
        let block = self.st.events.is_empty() && timeout != Some(Duration::ZERO);
        if let Some(guard) = self.queue.prepare_read() {
            let fd = guard.connection_fd().as_raw_fd();
            let (readable, _) = poll2(
                fd,
                if block { wake_fd } else { -1 },
                if block { timeout } else { Some(Duration::ZERO) },
            );
            if readable {
                if let Err(e) = guard.read() {
                    crate::error!("Wayland connection lost: {e}");
                    self.st.push(DesktopEvent::Disconnected);
                }
            }
        }
        if let Err(e) = self.queue.dispatch_pending(&mut self.st) {
            crate::error!("Wayland: {e}");
            self.st.push(DesktopEvent::Disconnected);
        }
        let _ = self.queue.flush();
        std::mem::take(&mut self.st.events)
    }
}

impl Drop for Wayland {
    fn drop(&mut self) {
        let ids: Vec<u32> = self.st.surfs.keys().copied().collect();
        for id in ids {
            self.destroy_surface(id);
        }
        let _ = self.queue.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        st: &mut State,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<State>,
    ) {
        match ev {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" => st.compositor = Some(reg.bind(name, version.min(4), qh, ())),
                "zwlr_layer_shell_v1" => {
                    st.layer_shell = Some(reg.bind(name, version.min(4), qh, ()))
                }
                "zxdg_output_manager_v1" => {
                    st.xdg_mgr = Some(reg.bind(name, version.min(3), qh, ()))
                }
                "zwlr_foreign_toplevel_manager_v1" => {
                    st.ftl_mgr = Some(reg.bind(name, version.min(3), qh, ()))
                }
                "wl_output" => {
                    let wl: WlOutput = reg.bind(name, version.min(4), qh, name);
                    let xdg = st.xdg_mgr.as_ref().map(|m| m.get_xdg_output(&wl, qh, name));
                    st.outputs.push(Out {
                        global: name,
                        wl,
                        xdg,
                        name: None,
                        geo_pos: (0, 0),
                        mode: (0, 0, 60000),
                        scale: 1,
                        logical_pos: None,
                        logical_size: None,
                    });
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(i) = st.outputs.iter().position(|o| o.global == name) {
                    let o = st.outputs.remove(i);
                    if let Some(x) = o.xdg {
                        x.destroy();
                    }
                    if o.wl.version() >= 3 {
                        o.wl.release();
                    }
                    st.push(DesktopEvent::MonitorsChanged);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for State {
    fn event(
        st: &mut State,
        _: &WlOutput,
        ev: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let ready = st.ready;
        let Some(o) = st.outputs.iter_mut().find(|o| o.global == *global) else {
            return;
        };
        match ev {
            wl_output::Event::Geometry { x, y, .. } => o.geo_pos = (x, y),
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                if let WEnum::Value(f) = flags {
                    if f.contains(wl_output::Mode::Current) {
                        o.mode = (width, height, if refresh > 0 { refresh } else { 60000 });
                    }
                }
            }
            wl_output::Event::Scale { factor } => o.scale = factor.max(1),
            wl_output::Event::Name { name } => o.name = Some(name),
            wl_output::Event::Done => {
                if ready {
                    st.push(DesktopEvent::MonitorsChanged);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for State {
    fn event(
        st: &mut State,
        _: &ZxdgOutputV1,
        ev: zxdg_output_v1::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let Some(o) = st.outputs.iter_mut().find(|o| o.global == *global) else {
            return;
        };
        match ev {
            zxdg_output_v1::Event::LogicalPosition { x, y } => o.logical_pos = Some((x, y)),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                o.logical_size = Some((width, height))
            }
            zxdg_output_v1::Event::Name { name } => {
                if o.name.is_none() {
                    o.name = Some(name)
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, u32> for State {
    fn event(
        st: &mut State,
        layer: &ZwlrLayerSurfaceV1,
        ev: zwlr_layer_surface_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match ev {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer.ack_configure(serial);
                let Some(s) = st.surfs.get_mut(id) else {
                    return;
                };
                let first = s.configured.is_none();
                s.configured = Some((width, height));
                let mut resized = None;
                if !first && width > 0 && height > 0 {
                    let px = (width * s.scale as u32, height * s.scale as u32);
                    if px != s.pixels {
                        s.pixels = px;
                        if let Some(e) = &s.egl {
                            e.resize(px.0 as i32, px.1 as i32, 0, 0);
                        }
                        resized = Some(px);
                    }
                }
                if let Some(px) = resized {
                    st.push(DesktopEvent::Resized(*id, px.0, px.1));
                }
            }
            zwlr_layer_surface_v1::Event::Closed => st.push(DesktopEvent::Closed(*id)),
            _ => {}
        }
    }
}

impl Dispatch<ftm::ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        st: &mut State,
        _: &ftm::ZwlrForeignToplevelManagerV1,
        ev: ftm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match ev {
            ftm::Event::Toplevel { toplevel } => {
                st.toplevels.insert(toplevel.id(), Toplevel::default());
            }
            ftm::Event::Finished => {
                st.ftl_mgr = None;
                st.toplevels.clear();
            }
            _ => {}
        }
    }
    event_created_child!(State, ftm::ZwlrForeignToplevelManagerV1, [
        ftm::EVT_TOPLEVEL_OPCODE => (fth::ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<fth::ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        st: &mut State,
        h: &fth::ZwlrForeignToplevelHandleV1,
        ev: fth::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        let id = h.id();
        match ev {
            fth::Event::Closed => {
                st.toplevels.remove(&id);
                h.destroy();
                st.push(DesktopEvent::WindowsChanged);
                return;
            }
            fth::Event::Done => {
                st.push(DesktopEvent::WindowsChanged);
                return;
            }
            _ => {}
        }
        let t = st.toplevels.entry(id).or_default();
        match ev {
            fth::Event::State { state } => {
                t.state = state
                    .chunks_exact(4)
                    .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
            }
            fth::Event::OutputEnter { output } => {
                if !t.outputs.contains(&output.id()) {
                    t.outputs.push(output.id());
                }
            }
            fth::Event::OutputLeave { output } => t.outputs.retain(|o| *o != output.id()),
            fth::Event::AppId { app_id } => t.app_id = app_id,
            _ => {}
        }
    }
}

delegate_noop!(State: WlCompositor);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: WlRegion);
delegate_noop!(State: ZwlrLayerShellV1);
delegate_noop!(State: ZxdgOutputManagerV1);
