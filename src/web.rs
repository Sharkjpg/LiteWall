//! Opt-in web wallpapers (`"type": "web"`), hosted in the system WebView2 runtime.
//!
//! Off by default (`web_wallpapers` in config.json, `litewall web on`). Design goals are low
//! RAM/CPU/GPU, not feature parity:
//! * one browser process for every web wallpaper; renderer, GPU and network share as few
//!   processes as Chromium allows (`BROWSER_ARGS`),
//! * `requestAnimationFrame` is capped (30 fps unless the display has its own cap) and the
//!   page goes fully idle between frames,
//! * a covered or paused display hides and suspends its page (no JS, timers or GPU work)
//!   and asks Chromium to drop caches,
//! * the Wallpaper Engine web API is shimmed (`wallpaperPropertyListener` receives the
//!   project's properties); audio and mouse input are not provided.
//!
//! Each display gets its own view (a child of its surface window); the daemon calls
//! [`WebContent::sync`] whenever displays, coverage or caps change.

use crate::content::{Content, DrawTarget};
use crate::gfx::Gfx;
use crate::we::project::Preset;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, CapturePreviewCompletedHandler,
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DownloadStartingEventHandler,
    ExecuteScriptCompletedHandler, NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
    TrySuspendCompletedHandler,
};
use windows::core::{Interface, HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Memory::{
    SetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MAX_ENABLE, QUOTA_LIMITS_HARDWS_MIN_DISABLE,
};
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::*;

/// Frame-rate cap for web pages on displays without their own cap.
pub const DEFAULT_FPS: u32 = 30;
const HOST: &str = "litewall.web";

/// Chromium switches that cut process count and background work. All keep the sandbox.
const BROWSER_ARGS: &str = concat!(
    "--in-process-gpu ",
    "--renderer-process-limit=1 ",
    "--disable-features=msSmartScreenProtection,msWebOOUI,msPdfOOUI,SpareRendererForSitePerProcess,",
    "BackForwardCache,Translate,OptimizationHints,MediaRouter,AutofillServerCommunication,",
    "CalculateNativeWinOcclusion,CertificateTransparencyComponentUpdater,",
    "msEdgeShoppingUI,msImplicitSignin,AudioServiceOutOfProcess,",
    // One renderer even for cross-site iframes (YouTube embeds etc.). The profile is
    // LiteWall's own and holds no user logins, so isolation would protect nothing here.
    "site-per-process,IsolateOrigins ",
    "--disable-site-isolation-trials ",
    "--enable-features=NetworkServiceInProcess2 ",
    "--disable-background-networking --disable-component-update --disable-sync ",
    "--disable-default-apps --disable-extensions --no-first-run --no-default-browser-check ",
    "--disable-breakpad --disable-crash-reporter --disable-domain-reliability ",
    "--disable-client-side-phishing-detection --disable-hang-monitor --disable-print-preview ",
    "--disable-speech-api --disable-notifications ",
    "--autoplay-policy=no-user-gesture-required --disk-cache-size=8388608"
);

pub fn browser_args() -> String {
    std::env::var("LITEWALL_WEB_ARGS").unwrap_or_else(|_| BROWSER_ARGS.to_string())
}

/// Installed WebView2 runtime version, if any.
pub fn runtime_version() -> Option<String> {
    unsafe {
        let mut v = PWSTR::null();
        GetAvailableCoreWebView2BrowserVersionString(None, &mut v).ok()?;
        if v.is_null() {
            return None;
        }
        let s = v.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(v.0 as _));
        s
    }
}

fn user_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("LiteWall").join("WebView2")
}

// ---------------------------------------------------------------------------------------
// Shared environment (one browser process for all web wallpapers on this thread).

enum EnvState {
    Idle,
    Creating,
    Ready(ICoreWebView2Environment),
    Failed(String),
}

struct Env {
    state: EnvState,
    waiting: Vec<Weak<RefCell<Inner>>>,
}

thread_local! {
    static ENV: Rc<RefCell<Env>> = Rc::new(RefCell::new(Env { state: EnvState::Idle, waiting: vec![] }));
}

fn with_env(inner: &Rc<RefCell<Inner>>) {
    let env = ENV.with(|e| e.clone());
    let ready = match &env.borrow().state {
        EnvState::Ready(e) => Some(Ok(e.clone())),
        EnvState::Failed(e) => Some(Err(e.clone())),
        _ => None,
    };
    match ready {
        Some(Ok(e)) => Inner::create_views(inner, &e),
        Some(Err(e)) => inner.borrow_mut().error = Some(e),
        None => {
            let start = matches!(env.borrow().state, EnvState::Idle);
            env.borrow_mut().waiting.push(Rc::downgrade(inner));
            if start {
                env.borrow_mut().state = EnvState::Creating;
                if let Err(e) = start_env(env.clone()) {
                    env_done(&env, Err(e));
                }
            }
        }
    }
}

fn start_env(env: Rc<RefCell<Env>>) -> Result<(), String> {
    let opts = CoreWebView2EnvironmentOptions::default();
    unsafe {
        opts.set_additional_browser_arguments(browser_args());
        opts.set_are_browser_extensions_enabled(false);
        opts.set_enable_tracking_prevention(false);
        opts.set_is_custom_crash_reporting_enabled(true);
    }
    let opts: ICoreWebView2EnvironmentOptions = opts.into();
    let dir = user_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    crate::info!("web: starting WebView2 (args: {})", browser_args());
    let t0 = Instant::now();
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |hr, e: Option<ICoreWebView2Environment>| {
            let r = match (hr, e) {
                (Ok(()), Some(e)) => Ok(e),
                (Err(err), _) => Err(format!("WebView2 environment: {err}")),
                _ => Err("WebView2 environment: none returned".into()),
            };
            crate::info!("web: environment ready in {:?}", t0.elapsed());
            env_done(&env, r);
            Ok(())
        },
    ));
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            None,
            &HSTRING::from(dir.as_os_str()),
            &opts,
            &handler,
        )
    }
    .map_err(|e| {
        format!("WebView2 runtime unavailable ({e}); install the Evergreen WebView2 Runtime")
    })
}

fn env_done(env: &Rc<RefCell<Env>>, r: Result<ICoreWebView2Environment, String>) {
    let waiting = std::mem::take(&mut env.borrow_mut().waiting);
    env.borrow_mut().state = match &r {
        Ok(e) => EnvState::Ready(e.clone()),
        Err(e) => {
            crate::error!("web: {e}");
            EnvState::Failed(e.clone())
        }
    };
    for w in waiting.iter().filter_map(Weak::upgrade) {
        match &r {
            Ok(e) => Inner::create_views(&w, e),
            Err(e) => w.borrow_mut().error = Some(e.clone()),
        }
    }
}

/// Drop the environment once no web wallpaper uses it so the browser process exits.
fn release_env_if_unused() {
    ENV.with(|e| {
        let mut e = e.borrow_mut();
        if e.waiting.iter().all(|w| w.upgrade().is_none()) && matches!(e.state, EnvState::Ready(_))
        {
            e.state = EnvState::Idle;
            e.waiting.clear();
        }
    });
}

// ---------------------------------------------------------------------------------------

/// What the daemon wants on one display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub hwnd: HWND,
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub visible: bool,
    /// While hidden, show a still of the page (user pause: the desktop is visible).
    pub still: bool,
}

/// A captured frame for a paused display (`rgba` empty if the capture failed).
pub struct Captured {
    pub hwnd: HWND,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

struct View {
    target: Target,
    controller: Option<ICoreWebView2Controller>,
    /// Requested but not yet created.
    pending: bool,
    applied_fps: u32,
    applied_visible: Option<bool>,
    capturing: bool,
    has_still: bool,
    /// Created while user-paused: the page shows until this time so the paused still
    /// has something in it, then it is captured and hidden.
    prime: Option<Instant>,
    /// The page has been shown (or primed) at least once, so a capture has content.
    warm: bool,
}

/// How long a page created while paused renders before its still is captured.
const PRIME: Duration = Duration::from_millis(1500);

struct Inner {
    dir: PathBuf,
    entry: String,
    props: Value,
    views: Vec<View>,
    error: Option<String>,
    navigated: u32,
    stills: Vec<Captured>,
}

impl Inner {
    fn create_views(this: &Rc<RefCell<Inner>>, env: &ICoreWebView2Environment) {
        let todo: Vec<HWND> = this
            .borrow_mut()
            .views
            .iter_mut()
            .filter(|v| v.controller.is_none() && !v.pending)
            .map(|v| {
                v.pending = true;
                v.target.hwnd
            })
            .collect();
        for hwnd in todo {
            let weak = Rc::downgrade(this);
            let t0 = Instant::now();
            let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |hr, c: Option<ICoreWebView2Controller>| {
                    let Some(this) = weak.upgrade() else {
                        if let Some(c) = c {
                            let _ = unsafe { c.Close() };
                        }
                        return Ok(());
                    };
                    match (hr, c) {
                        (Ok(()), Some(c)) => {
                            crate::info!("web: view ready in {:?}", t0.elapsed());
                            Inner::adopt(&this, hwnd, c)
                        }
                        (r, _) => {
                            let e = format!("WebView2 controller: {:?}", r.err());
                            crate::error!("web: {e}");
                            let mut me = this.borrow_mut();
                            me.error = Some(e);
                            me.views.retain(|v| v.target.hwnd != hwnd);
                        }
                    }
                    Ok(())
                },
            ));
            if let Err(e) = unsafe { env.CreateCoreWebView2Controller(hwnd, &handler) } {
                let mut me = this.borrow_mut();
                me.error = Some(format!("CreateCoreWebView2Controller: {e}"));
                me.views.retain(|v| v.target.hwnd != hwnd);
            }
        }
    }

    fn adopt(this: &Rc<RefCell<Inner>>, hwnd: HWND, c: ICoreWebView2Controller) {
        let mut me = this.borrow_mut();
        let Some(i) = me.views.iter().position(|v| v.target.hwnd == hwnd) else {
            let _ = unsafe { c.Close() };
            return;
        };
        let target = me.views[i].target;
        if let Err(e) = unsafe { me.setup(&c, target) } {
            crate::error!("web: setup: {e}");
            me.error = Some(format!("web view setup: {e}"));
            let _ = unsafe { c.Close() };
            me.views.remove(i);
            return;
        }
        me.navigated += 1;
        let v = &mut me.views[i];
        v.pending = false;
        v.applied_fps = target.fps;
        v.controller = Some(c);
        v.applied_visible = None;
        let c = v.controller.clone().unwrap();
        // Paused before the page ever showed: let it render briefly for the still.
        let prime = !target.visible && target.still;
        v.prime = prime.then(|| Instant::now() + PRIME);
        v.warm = target.visible || prime;
        apply_visibility(&c, target.visible || prime);
        me.views[i].applied_visible = Some(target.visible || prime);
    }

    unsafe fn setup(&self, c: &ICoreWebView2Controller, t: Target) -> windows::core::Result<()> {
        if let Ok(c2) = c.cast::<ICoreWebView2Controller2>() {
            c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                A: 255,
                R: 0,
                G: 0,
                B: 0,
            })?;
        }
        c.SetBounds(RECT {
            left: 0,
            top: 0,
            right: t.w as i32,
            bottom: t.h as i32,
        })?;
        let wv = c.CoreWebView2()?;
        let s = wv.Settings()?;
        s.SetAreDefaultContextMenusEnabled(false)?;
        s.SetAreDevToolsEnabled(false)?;
        s.SetIsZoomControlEnabled(false)?;
        s.SetIsStatusBarEnabled(false)?;
        s.SetAreDefaultScriptDialogsEnabled(false)?;
        s.SetIsBuiltInErrorPageEnabled(false)?;
        if let Ok(s3) = s.cast::<ICoreWebView2Settings3>() {
            s3.SetAreBrowserAcceleratorKeysEnabled(false)?;
        }
        if let Ok(s4) = s.cast::<ICoreWebView2Settings4>() {
            s4.SetIsPasswordAutosaveEnabled(false)?;
            s4.SetIsGeneralAutofillEnabled(false)?;
        }
        // No popups, downloads or permission prompts from a wallpaper.
        let mut tok = 0i64;
        wv.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, a| {
                if let Some(a) = a {
                    a.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut tok,
        )?;
        wv.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, a| {
                if let Some(a) = a {
                    a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                }
                Ok(())
            })),
            &mut tok,
        )?;
        if let Ok(w4) = wv.cast::<ICoreWebView2_4>() {
            w4.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(|_, a| {
                    if let Some(a) = a {
                        a.SetCancel(true)?;
                    }
                    Ok(())
                })),
                &mut tok,
            )?;
        }
        let w3: ICoreWebView2_3 = wv.cast()?;
        w3.SetVirtualHostNameToFolderMapping(
            &HSTRING::from(HOST),
            &HSTRING::from(self.dir.as_os_str()),
            COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
        )?;
        let script = shim_script(&self.props, t.fps);
        wv.AddScriptToExecuteOnDocumentCreated(
            &HSTRING::from(script),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(()))),
        )?;
        let url = format!("https://{HOST}/{}", url_path(&self.entry));
        wv.Navigate(&HSTRING::from(url))?;
        Ok(())
    }
}

fn url_path(entry: &str) -> String {
    entry
        .replace('\\', "/")
        .split('/')
        .map(|seg| {
            seg.bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                        (b as char).to_string()
                    }
                    _ => format!("%{b:02X}"),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn apply_visibility(c: &ICoreWebView2Controller, visible: bool) {
    unsafe {
        let wv = c.CoreWebView2().ok();
        let level = if visible {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        } else {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
        };
        if let Some(w19) = wv.as_ref().and_then(|w| w.cast::<ICoreWebView2_19>().ok()) {
            let _ = w19.SetMemoryUsageTargetLevel(level);
        }
        let _ = c.SetIsVisible(visible);
        if !visible {
            if let Some(w3) = wv.and_then(|w| w.cast::<ICoreWebView2_3>().ok()) {
                let _ = w3.TrySuspend(&TrySuspendCompletedHandler::create(Box::new(|hr, ok| {
                    crate::info!(
                        "web: suspend {}",
                        if hr.is_ok() && ok {
                            "ok"
                        } else {
                            "refused (page busy)"
                        }
                    );
                    Ok(())
                })));
            }
        }
    }
}

fn start_capture(
    weak: Weak<RefCell<Inner>>,
    hwnd: HWND,
    c: &ICoreWebView2Controller,
    w: u32,
    h: u32,
) {
    let finish = move |weak: &Weak<RefCell<Inner>>, rgba: Vec<u8>| {
        if let Some(this) = weak.upgrade() {
            let mut me = this.borrow_mut();
            if let Some(v) = me.views.iter_mut().find(|v| v.target.hwnd == hwnd) {
                v.capturing = false;
                v.has_still = true;
            }
            me.stills.push(Captured { hwnd, w, h, rgba });
        }
    };
    let result = (|| -> windows::core::Result<()> {
        use windows::Win32::System::Com::StructuredStorage::*;
        crate::info!("web: capturing paused frame {w}x{h}");
        let wv = unsafe { c.CoreWebView2()? };
        let stream = unsafe { CreateStreamOnHGlobal(Default::default(), true)? };
        let s2 = stream.clone();
        let weak2 = weak.clone();
        let t0 = Instant::now();
        let handler = CapturePreviewCompletedHandler::create(Box::new(move |hr| {
            let rgba = hr
                .ok()
                .and_then(|_| unsafe { read_png(&s2, w, h) })
                .unwrap_or_default();
            crate::info!(
                "web: paused frame captured in {:?}{}",
                t0.elapsed(),
                if rgba.is_empty() { " (failed)" } else { "" }
            );
            finish(&weak2, rgba);
            Ok(())
        }));
        unsafe {
            wv.CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &handler,
            )
        }
    })();
    if let Err(e) = result {
        crate::warn!("web: capture: {e}");
        finish(&weak, vec![]);
    }
}

/// Decode the PNG in an HGLOBAL stream to RGBA at exactly `w`x`h`.
unsafe fn read_png(
    stream: &windows::Win32::System::Com::IStream,
    w: u32,
    h: u32,
) -> Option<Vec<u8>> {
    use windows::Win32::System::Com::StructuredStorage::GetHGlobalFromStream;
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    let g = GetHGlobalFromStream(stream).ok()?;
    let n = GlobalSize(g);
    let p = GlobalLock(g) as *const u8;
    if p.is_null() || n == 0 {
        return None;
    }
    let img = image::load_from_memory_with_format(
        std::slice::from_raw_parts(p, n),
        image::ImageFormat::Png,
    );
    let _ = GlobalUnlock(g);
    let mut img = img.ok()?.to_rgba8();
    if img.dimensions() != (w, h) {
        img = image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle);
    }
    Some(img.into_raw())
}

/// The page-side half: Wallpaper Engine API shim plus the frame-rate cap.
pub fn shim_script(props: &Value, fps: u32) -> String {
    let cfg = json!({ "props": props, "fps": fps });
    format!("(()=>{{const cfg={cfg};{SHIM}}})();")
}

const SHIM: &str = r#"
const W=window;let L;
const deliver=()=>{if(!L)return;
 try{L.applyGeneralProperties&&L.applyGeneralProperties({fps:cfg.fps});}catch(e){console.error(e)}
 try{L.applyUserProperties&&L.applyUserProperties(cfg.props);}catch(e){console.error(e)}};
Object.defineProperty(W,'wallpaperPropertyListener',{configurable:true,get(){return L},set(v){L=v;setTimeout(deliver,0)}});
const noop=()=>{};
for(const n of['wallpaperRegisterAudioListener','wallpaperRegisterMediaStatusListener','wallpaperRegisterMediaPropertiesListener',
 'wallpaperRegisterMediaThumbnailListener','wallpaperRegisterMediaPlaybackListener','wallpaperRegisterMediaTimelineListener',
 'wallpaperRequestRandomFileForProperty','wallpaperPluginListener'])if(!(n in W))W[n]=noop;
let iv=cfg.fps>0?1000/cfg.fps:0,last=-1e9,next=1,armed=0;const q=new Map();
const raf=W.requestAnimationFrame.bind(W);
const arm=()=>{if(armed)return;armed=1;const wait=iv?last+iv-performance.now()-2:0;
 if(wait>1)setTimeout(()=>raf(run),wait);else raf(run)};
function run(t){armed=0;if(iv&&t-last<iv-2){arm();return}
 last=iv&&t-last<iv*2?last+iv:t;const cbs=[...q.values()];q.clear();
 for(const cb of cbs){try{cb(t)}catch(e){setTimeout(()=>{throw e})}}}
W.requestAnimationFrame=cb=>{const id=next++;q.set(id,cb);arm();return id};
W.cancelAnimationFrame=id=>{q.delete(id)};
W.__litewall={setFps(f){iv=f>0?1000/f:0;cfg.fps=f;try{L&&L.applyGeneralProperties&&L.applyGeneralProperties({fps:f})}catch(e){}}};
"#;

// ---------------------------------------------------------------------------------------

pub struct WebContent {
    title: String,
    inner: Rc<RefCell<Inner>>,
    issues: Vec<String>,
}

/// Merge project.json properties with a property preset's overrides into the object
/// `applyUserProperties` receives: `{name: {type, value, ...}}`.
pub fn user_properties(project: &Value, overrides: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    if let Some(props) = project
        .pointer("/general/properties")
        .and_then(Value::as_object)
    {
        for (k, v) in props {
            let mut p = v.as_object().cloned().unwrap_or_default();
            if let Some(o) = overrides.get(k) {
                p.insert(
                    "value".into(),
                    o.get("value").cloned().unwrap_or_else(|| o.clone()),
                );
            }
            out.insert(k.clone(), Value::Object(p));
        }
    }
    Value::Object(out)
}

/// Source files are UTF-8 or (Notepad-saved) UTF-16 with a BOM.
fn decode_text(b: &[u8]) -> String {
    let utf16 = |le: bool| {
        let units: Vec<u16> = b[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| {
                if le {
                    u16::from_le_bytes(*c)
                } else {
                    u16::from_be_bytes(*c)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match b {
        [0xFF, 0xFE, ..] => utf16(true),
        [0xFE, 0xFF, ..] => utf16(false),
        _ => String::from_utf8_lossy(b).into_owned(),
    }
}

/// Reasons a web wallpaper runs differently from Wallpaper Engine (static scan).
pub fn issues_for(dir: &Path, entry: &str, project: &Value) -> Vec<String> {
    let mut text = String::new();
    let mut files = vec![dir.join(entry)];
    let mut seen = 0;
    while let Some(f) = files.pop() {
        if seen > 400 {
            break;
        }
        seen += 1;
        if f.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&f) {
                files.extend(rd.flatten().map(|e| e.path()));
            }
            continue;
        }
        let ext = f
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(ext.as_str(), "js" | "html" | "htm" | "mjs") {
            if let Ok(b) = std::fs::read(&f) {
                if b.len() < 8 << 20 {
                    text.push_str(&decode_text(&b));
                }
            }
        }
        if f == dir.join(entry) {
            if let Ok(rd) = std::fs::read_dir(dir) {
                files.extend(
                    rd.flatten()
                        .map(|e| e.path())
                        .filter(|p| *p != dir.join(entry)),
                );
            }
        }
    }
    let mut out = vec![];
    if text.contains("wallpaperRegisterAudioListener") {
        out.push("audio visualisation stays still (no audio input)".into());
    }
    if text.contains("wallpaperRegisterMedia") {
        out.push("media (now playing) integration is not provided".into());
    }
    let interactive = [
        "mousemove",
        "onclick",
        "\"click\"",
        "'click'",
        "mousedown",
        "pointermove",
    ]
    .iter()
    .any(|k| text.contains(k));
    if interactive {
        out.push("mouse interaction is not forwarded".into());
    }
    let user_files = project
        .pointer("/general/properties")
        .and_then(Value::as_object)
        .is_some_and(|p| {
            p.values().any(|v| {
                matches!(
                    v.get("type").and_then(Value::as_str),
                    Some("file" | "directory")
                )
            })
        });
    if user_files || text.contains("wallpaperRequestRandomFileForProperty") {
        out.push("user-chosen files/folders are not supported".into());
    }
    out
}

pub fn load(p: &Preset, overrides: &Map<String, Value>) -> Result<WebContent, String> {
    let entry = p.file.clone().ok_or("web wallpaper without a file")?;
    if !p.dir.join(&entry).is_file() {
        return Err(format!("missing {}", p.dir.join(&entry).display()));
    }
    if runtime_version().is_none() {
        return Err("the Microsoft Edge WebView2 Runtime is not installed".into());
    }
    let project = std::fs::read(p.dir.join("project.json"))
        .ok()
        .and_then(|b| crate::we::project::parse_json_lenient(&b).ok())
        .unwrap_or(Value::Null);
    Ok(WebContent {
        title: p.title.clone(),
        issues: issues_for(&p.dir, &entry, &project),
        inner: Rc::new(RefCell::new(Inner {
            dir: p.dir.clone(),
            entry,
            props: user_properties(&project, overrides),
            views: vec![],
            error: None,
            navigated: 0,
            stills: vec![],
        })),
    })
}

impl WebContent {
    /// Make the set of views match `targets` (one per display showing this wallpaper).
    pub fn sync(&mut self, targets: &[Target]) {
        let mut close = vec![];
        let mut capture = vec![];
        let mut need_create = false;
        {
            let mut me = self.inner.borrow_mut();
            me.views.retain(|v| {
                let keep = targets.iter().any(|t| t.hwnd == v.target.hwnd);
                if !keep {
                    close.extend(v.controller.clone());
                }
                keep
            });
            for t in targets {
                match me.views.iter_mut().find(|v| v.target.hwnd == t.hwnd) {
                    None => {
                        me.views.push(View {
                            target: *t,
                            controller: None,
                            pending: false,
                            applied_fps: t.fps,
                            applied_visible: None,
                            capturing: false,
                            has_still: false,
                            prime: None,
                            warm: false,
                        });
                        need_create = true;
                    }
                    Some(v) => {
                        let old = v.target;
                        v.target = *t;
                        let Some(c) = v.controller.clone() else {
                            continue;
                        };
                        if (old.w, old.h) != (t.w, t.h) {
                            let _ = unsafe {
                                c.SetBounds(RECT {
                                    left: 0,
                                    top: 0,
                                    right: t.w as i32,
                                    bottom: t.h as i32,
                                })
                            };
                        }
                        if t.visible {
                            v.has_still = false;
                            v.warm = true;
                        }
                        if t.visible || !t.still {
                            v.prime = None;
                        }
                        if v.prime.is_some_and(|p| Instant::now() < p) {
                            // Still priming: stays visible until the still is due.
                        } else if !t.visible && t.still && !v.has_still && !v.capturing && !v.warm {
                            // Never rendered (created while covered): show it, capture later.
                            v.warm = true;
                            v.prime = Some(Instant::now() + PRIME);
                            apply_visibility(&c, true);
                            v.applied_visible = Some(true);
                        } else if !t.visible && t.still && !v.has_still && !v.capturing {
                            v.prime = None;
                            // Hide only after the daemon has put the still up.
                            v.capturing = true;
                            if v.applied_visible == Some(false) {
                                apply_visibility(&c, true);
                                v.applied_visible = Some(true);
                            }
                            capture.push((t.hwnd, c.clone(), t.w, t.h));
                        } else if v.applied_visible != Some(t.visible) && !v.capturing {
                            apply_visibility(&c, t.visible);
                            v.applied_visible = Some(t.visible);
                        }
                        if v.applied_fps != t.fps {
                            v.applied_fps = t.fps;
                            if let Ok(wv) = unsafe { c.CoreWebView2() } {
                                let js = format!("window.__litewall&&__litewall.setFps({})", t.fps);
                                let _ = unsafe {
                                    wv.ExecuteScript(
                                        &HSTRING::from(js),
                                        &ExecuteScriptCompletedHandler::create(Box::new(|_, _| {
                                            Ok(())
                                        })),
                                    )
                                };
                            }
                        }
                    }
                }
            }
        }
        for c in close {
            let _ = unsafe { c.Close() };
        }
        for (hwnd, c, w, h) in capture {
            start_capture(Rc::downgrade(&self.inner), hwnd, &c, w, h);
        }
        if need_create {
            with_env(&self.inner);
        }
    }

    /// When a page created while paused is due for its still (call `sync` then).
    pub fn next_prime(&self) -> Option<Instant> {
        self.inner
            .borrow()
            .views
            .iter()
            .filter_map(|v| v.prime)
            .min()
    }

    /// Frames captured for paused displays since the last call.
    pub fn take_stills(&mut self) -> Vec<Captured> {
        std::mem::take(&mut self.inner.borrow_mut().stills)
    }

    pub fn error(&self) -> Option<String> {
        self.inner.borrow().error.clone()
    }
}

impl Drop for WebContent {
    fn drop(&mut self) {
        for v in self.inner.borrow_mut().views.drain(..) {
            if let Some(c) = v.controller {
                let _ = unsafe { c.Close() };
            }
        }
        // Inner may still be referenced by an in-flight callback; it closes late arrivals.
        let me = std::mem::replace(
            &mut self.inner,
            Rc::new(RefCell::new(Inner {
                dir: PathBuf::new(),
                entry: String::new(),
                props: Value::Null,
                views: vec![],
                error: None,
                navigated: 0,
                stills: vec![],
            })),
        );
        drop(me);
        release_env_if_unused();
    }
}

impl Content for WebContent {
    fn describe(&self) -> String {
        let me = self.inner.borrow();
        let live = me.views.iter().filter(|v| v.controller.is_some()).count();
        format!(
            "web '{}' [WebView2 {}, {live}/{} view(s){}]",
            self.title,
            runtime_version().unwrap_or_else(|| "missing".into()),
            me.views.len(),
            me.error
                .as_ref()
                .map(|e| format!(", error: {e}"))
                .unwrap_or_default()
        )
    }
    fn issues(&self) -> Vec<String> {
        self.issues.clone()
    }
    fn update(&mut self, _gfx: &Gfx, _now: Instant) -> Result<bool, String> {
        Ok(false)
    }
    fn next_deadline(&self) -> Option<Instant> {
        None
    }
    fn draw(&mut self, _gfx: &Gfx, _t: &DrawTarget) {}
    fn set_playing(&mut self, _playing: bool, _now: Instant) {}
    fn web_ref(&self) -> bool {
        true
    }
    fn web(&mut self) -> Option<&mut WebContent> {
        Some(self)
    }
}

// ---------------------------------------------------------------------------------------

/// Memory of every process LiteWall started (the WebView2 browser and its children).
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcMem {
    pub processes: usize,
    /// What Task Manager's "Memory" column shows.
    pub private_ws: u64,
    pub commit: u64,
    pub working_set: u64,
}

/// Every process started (directly or not) by this one.
fn descendants() -> Vec<u32> {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return vec![];
        };
        let mut all = vec![];
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                all.push((e.th32ProcessID, e.th32ParentProcessID));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        let mut tree = vec![std::process::id()];
        let mut i = 0;
        while i < tree.len() {
            let p = tree[i];
            tree.extend(
                all.iter()
                    .filter(|(c, par)| *par == p && *c != p)
                    .map(|(c, _)| *c),
            );
            i += 1;
            if tree.len() > 256 {
                break;
            }
        }
        tree.remove(0);
        tree
    }
}

pub fn child_memory() -> ProcMem {
    let mut out = ProcMem::default();
    unsafe {
        for pid in descendants() {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                continue;
            };
            let mut pmc = PROCESS_MEMORY_COUNTERS_EX2 {
                cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
                ..Default::default()
            };
            if GetProcessMemoryInfo(
                h,
                &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                pmc.cb,
            )
            .is_ok()
            {
                out.processes += 1;
                out.private_ws += pmc.PrivateWorkingSetSize as u64;
                out.commit += pmc.PrivateUsage as u64;
                out.working_set += pmc.WorkingSetSize as u64;
            }
            let _ = CloseHandle(h);
        }
    }
    out
}

/// Move the WebView2 processes' cold pages out of RAM (to the standby list; they are
/// soft-faulted back if touched). Returns how many processes were trimmed.
pub fn trim_children() -> usize {
    let mut n = 0;
    for pid in descendants() {
        unsafe {
            let Ok(h) = OpenProcess(
                PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            ) else {
                continue;
            };
            if EmptyWorkingSet(h).is_ok() {
                n += 1;
            }
            let _ = CloseHandle(h);
        }
    }
    n
}

/// Per-process hard working-set cap for a RAM budget. Working set includes shared code pages
/// that Task Manager's "Memory" leaves out, so two capped processes (browser with in-process
/// GPU, renderer) plus the small helpers land under the budget. Below ~28 MB per process
/// heavy pages thrash on soft faults (measured), hence the floor.
pub fn hard_cap_mb(budget_mb: u32) -> u32 {
    (budget_mb * 3 / 5).max(28)
}

fn cap_process(pid: u32, cap_mb: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(
            PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) else {
            return false;
        };
        let ok = SetProcessWorkingSetSizeEx(
            h,
            1 << 20,
            (cap_mb as usize) << 20,
            QUOTA_LIMITS_HARDWS_MIN_DISABLE | QUOTA_LIMITS_HARDWS_MAX_ENABLE,
        )
        .is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

/// RAM budget enforcement for the web engine: OS-enforced hard working-set caps on every
/// WebView2 process, plus a trim when the measured total still exceeds the budget.
#[derive(Default)]
pub struct Trimmer {
    pub next_check: Option<Instant>,
    last_trim: Option<Instant>,
    capped: Vec<(u32, u32)>,
    /// Check fast until then: new processes appear and grow quickly while a page loads.
    fast_until: Option<Instant>,
    pub over_budget: u32,
    pub trims: u64,
}

pub const CHECK_VISIBLE: std::time::Duration = std::time::Duration::from_secs(2);
const MIN_TRIM_GAP: std::time::Duration = std::time::Duration::from_secs(5);

impl Trimmer {
    /// Something loaded, resumed or changed size: cap new processes as soon as they spawn.
    pub fn boost(&mut self, now: Instant) {
        self.fast_until = Some(now + std::time::Duration::from_secs(6));
        self.next_check = Some(now);
    }

    /// `own` is the daemon's private working set. Returns true if it trimmed.
    pub fn tick(&mut self, now: Instant, budget_mb: u32, own: u64, force: bool) -> bool {
        let fast = self.fast_until.is_some_and(|t| now < t);
        self.next_check = Some(
            now + if fast {
                std::time::Duration::from_millis(250)
            } else {
                CHECK_VISIBLE
            },
        );
        if budget_mb == 0 {
            return false;
        }
        let cap = hard_cap_mb(budget_mb);
        let pids = descendants();
        self.capped.retain(|(p, _)| pids.contains(p));
        for pid in pids {
            if !self.capped.iter().any(|&(p, c)| p == pid && c == cap) && cap_process(pid, cap) {
                self.capped.retain(|(p, _)| *p != pid);
                self.capped.push((pid, cap));
            }
        }
        let total = child_memory().private_ws + own;
        // Trim at 90% so growth between checks still lands under the budget.
        let over = total > ((budget_mb as u64) << 20) / 10 * 9;
        let due = self.last_trim.is_none_or(|t| now >= t + MIN_TRIM_GAP);
        if !(force || (over && due)) {
            return false;
        }
        if over {
            self.over_budget += 1;
        }
        trim_children();
        unsafe {
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
        self.last_trim = Some(now);
        self.trims += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn props_merge_preset_values() {
        let project = json!({"general":{"properties":{
            "speed":{"type":"slider","value":5,"text":"Speed"},
            "col":{"type":"color","value":"1 0 0"}}}});
        let mut o = Map::new();
        o.insert("speed".into(), json!(9));
        o.insert("col".into(), json!({"value":"0 1 0"}));
        let p = user_properties(&project, &o);
        assert_eq!(p["speed"]["value"], 9);
        assert_eq!(p["speed"]["text"], "Speed");
        assert_eq!(p["col"]["value"], "0 1 0");
    }

    #[test]
    fn decodes_utf16_sources() {
        let mut b = vec![0xFF, 0xFE];
        b.extend(
            "wallpaperRegisterAudioListener"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        );
        assert_eq!(decode_text(&b), "wallpaperRegisterAudioListener");
        assert_eq!(decode_text(b"plain"), "plain");
    }

    #[test]
    fn url_path_escapes() {
        assert_eq!(url_path("index.html"), "index.html");
        assert_eq!(url_path("sub dir\\a#b.html"), "sub%20dir/a%23b.html");
    }

    #[test]
    fn shim_embeds_config() {
        let s = shim_script(&json!({"a":{"value":1}}), 24);
        assert!(s.contains(r#""fps":24"#));
        assert!(s.contains("wallpaperPropertyListener"));
    }
}
