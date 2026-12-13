//! Minimal libmpv client + render API bindings, loaded at runtime (libmpv.so.2).
//!
//! Only what the video player needs: create/initialize a handle, set options and properties,
//! run commands, read events, and render frames into an OpenGL framebuffer.
#![allow(dead_code)] // complete binding table; not every entry is used

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::OnceLock;

#[repr(C)]
pub struct MpvHandle {
    _p: [u8; 0],
}
#[repr(C)]
pub struct MpvRenderContext {
    _p: [u8; 0],
}

#[repr(C)]
pub struct RenderParam {
    pub ty: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct OpenGlInitParams {
    pub get_proc_address:
        unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
pub struct OpenGlFbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

#[repr(C)]
pub struct Event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct EventEndFile {
    pub reason: c_int,
    pub error: c_int,
}

pub const RENDER_PARAM_INVALID: c_int = 0;
pub const RENDER_PARAM_API_TYPE: c_int = 1;
pub const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const RENDER_PARAM_FLIP_Y: c_int = 4;
pub const RENDER_PARAM_X11_DISPLAY: c_int = 8;
pub const RENDER_PARAM_WL_DISPLAY: c_int = 9;
pub const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
pub const RENDER_UPDATE_FRAME: u64 = 1;

pub const EVENT_NONE: c_int = 0;
pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_FILE_LOADED: c_int = 8;
pub const EVENT_VIDEO_RECONFIG: c_int = 17;
pub const EVENT_PLAYBACK_RESTART: c_int = 21;
pub const END_FILE_REASON_ERROR: c_int = 4;

type FnCreate = unsafe extern "C" fn() -> *mut MpvHandle;
type FnInitialize = unsafe extern "C" fn(*mut MpvHandle) -> c_int;
type FnTerminateDestroy = unsafe extern "C" fn(*mut MpvHandle);
type FnSetOptionString =
    unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int;
type FnSetPropertyString = FnSetOptionString;
type FnGetPropertyString = unsafe extern "C" fn(*mut MpvHandle, *const c_char) -> *mut c_char;
type FnFree = unsafe extern "C" fn(*mut c_void);
type FnCommand = unsafe extern "C" fn(*mut MpvHandle, *mut *const c_char) -> c_int;
type FnWaitEvent = unsafe extern "C" fn(*mut MpvHandle, f64) -> *mut Event;
type FnErrorString = unsafe extern "C" fn(c_int) -> *const c_char;
type FnClientApiVersion = unsafe extern "C" fn() -> u64;
type FnRenderCreate =
    unsafe extern "C" fn(*mut *mut MpvRenderContext, *mut MpvHandle, *mut RenderParam) -> c_int;
type FnRenderSetUpdateCallback = unsafe extern "C" fn(
    *mut MpvRenderContext,
    Option<unsafe extern "C" fn(*mut c_void)>,
    *mut c_void,
);
type FnRenderUpdate = unsafe extern "C" fn(*mut MpvRenderContext) -> u64;
type FnRenderRender = unsafe extern "C" fn(*mut MpvRenderContext, *mut RenderParam) -> c_int;
type FnRenderFree = unsafe extern "C" fn(*mut MpvRenderContext);

pub struct Lib {
    _lib: libloading::Library,
    pub create: FnCreate,
    pub initialize: FnInitialize,
    pub terminate_destroy: FnTerminateDestroy,
    pub set_option_string: FnSetOptionString,
    pub set_property_string: FnSetPropertyString,
    pub get_property_string: FnGetPropertyString,
    pub free: FnFree,
    pub command: FnCommand,
    pub wait_event: FnWaitEvent,
    pub error_string: FnErrorString,
    pub client_api_version: FnClientApiVersion,
    pub render_create: FnRenderCreate,
    pub render_set_update_callback: FnRenderSetUpdateCallback,
    pub render_update: FnRenderUpdate,
    pub render_render: FnRenderRender,
    pub render_free: FnRenderFree,
}

// The function pointers are plain C entry points; libmpv documents which are thread-safe.
unsafe impl Send for Lib {}
unsafe impl Sync for Lib {}

fn load() -> Result<Lib, String> {
    let names = ["libmpv.so.2", "libmpv.so.1", "libmpv.so"];
    let mut last = String::new();
    for n in names {
        match unsafe { libloading::Library::new(n) } {
            Ok(lib) => unsafe {
                macro_rules! sym {
                    ($name:literal) => {
                        *lib.get(concat!($name, "\0").as_bytes())
                            .map_err(|e| format!("{n}: {}: {e}", $name))?
                    };
                }
                return Ok(Lib {
                    create: sym!("mpv_create"),
                    initialize: sym!("mpv_initialize"),
                    terminate_destroy: sym!("mpv_terminate_destroy"),
                    set_option_string: sym!("mpv_set_option_string"),
                    set_property_string: sym!("mpv_set_property_string"),
                    get_property_string: sym!("mpv_get_property_string"),
                    free: sym!("mpv_free"),
                    command: sym!("mpv_command"),
                    wait_event: sym!("mpv_wait_event"),
                    error_string: sym!("mpv_error_string"),
                    client_api_version: sym!("mpv_client_api_version"),
                    render_create: sym!("mpv_render_context_create"),
                    render_set_update_callback: sym!("mpv_render_context_set_update_callback"),
                    render_update: sym!("mpv_render_context_update"),
                    render_render: sym!("mpv_render_context_render"),
                    render_free: sym!("mpv_render_context_free"),
                    _lib: lib,
                });
            },
            Err(e) => last = format!("{n}: {e}"),
        }
    }
    Err(format!(
        "libmpv not found ({last}); install libmpv2 (Debian/Ubuntu), mpv-libs (Fedora) or mpv (Arch)"
    ))
}

pub fn lib() -> Result<&'static Lib, String> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(load).as_ref().map_err(|e| e.clone())
}

pub fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}

impl Lib {
    pub fn err(&self, code: c_int) -> String {
        unsafe {
            let p = (self.error_string)(code);
            if p.is_null() {
                format!("mpv error {code}")
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }
    }

    pub fn version(&self) -> (u32, u32) {
        let v = unsafe { (self.client_api_version)() };
        ((v >> 16) as u32, (v & 0xffff) as u32)
    }
}

/// An mpv player handle (destroyed on drop).
pub struct Handle {
    pub lib: &'static Lib,
    pub h: *mut MpvHandle,
}

impl Handle {
    pub fn new() -> Result<Handle, String> {
        let lib = lib()?;
        let h = unsafe { (lib.create)() };
        if h.is_null() {
            return Err("mpv_create failed".into());
        }
        Ok(Handle { lib, h })
    }

    pub fn set_option(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name), cstr(value));
        let r = unsafe { (self.lib.set_option_string)(self.h, n.as_ptr(), v.as_ptr()) };
        if r < 0 {
            Err(format!("mpv option {name}={value}: {}", self.lib.err(r)))
        } else {
            Ok(())
        }
    }

    pub fn initialize(&self) -> Result<(), String> {
        let r = unsafe { (self.lib.initialize)(self.h) };
        if r < 0 {
            Err(format!("mpv_initialize: {}", self.lib.err(r)))
        } else {
            Ok(())
        }
    }

    pub fn set_property(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name), cstr(value));
        let r = unsafe { (self.lib.set_property_string)(self.h, n.as_ptr(), v.as_ptr()) };
        if r < 0 {
            Err(format!("mpv set {name}={value}: {}", self.lib.err(r)))
        } else {
            Ok(())
        }
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let n = cstr(name);
        unsafe {
            let p = (self.lib.get_property_string)(self.h, n.as_ptr());
            if p.is_null() {
                return None;
            }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            (self.lib.free)(p as *mut c_void);
            Some(s)
        }
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        self.get(name)?.parse().ok()
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let cs: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = cs.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let r = unsafe { (self.lib.command)(self.h, ptrs.as_mut_ptr()) };
        if r < 0 {
            Err(format!("mpv {}: {}", args.join(" "), self.lib.err(r)))
        } else {
            Ok(())
        }
    }

    /// Next pending event (non-blocking with `timeout = 0`). `EVENT_NONE` when there is none.
    pub fn next_event(&self, timeout: f64) -> (c_int, c_int, Option<(c_int, c_int)>) {
        unsafe {
            let e = (self.lib.wait_event)(self.h, timeout);
            if e.is_null() {
                return (EVENT_NONE, 0, None);
            }
            let e = &*e;
            let end = if e.event_id == EVENT_END_FILE && !e.data.is_null() {
                let d = &*(e.data as *const EventEndFile);
                Some((d.reason, d.error))
            } else {
                None
            };
            (e.event_id, e.error, end)
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { (self.lib.terminate_destroy)(self.h) };
    }
}
