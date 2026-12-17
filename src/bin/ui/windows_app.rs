use super::library;
use litewall::ipc;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Sender},
    thread,
    time::Instant,
};
use windows::{
    core::{w, Result, HSTRING},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_FOCUS, ODS_SELECTED},
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
};

const BACK: i32 = 130;
const FORWARD: i32 = 131;
const LIST: i32 = 101;
const DISPLAY: i32 = 102;
const FIT: i32 = 103;
const FPS: i32 = 104;
const APPLY: i32 = 105;
const PLAY: i32 = 106;
const AUTO: i32 = 107;
const IDLE: i32 = 108;
const INFO: i32 = 109;
const PREVIEW: i32 = 110;
const CURRENT: i32 = 111;
const TITLE: i32 = 112;
const CLEAR: i32 = 113;
const COMPAT: i32 = 114;
const STATS: i32 = 115;
const STARTUP: i32 = 140;
const WEB: i32 = 116;
#[path = "gallery.rs"]
mod gallery;
use gallery::*;
#[path = "theme.rs"]
mod theme;
use theme::*;
#[path = "playlist.rs"]
mod playlist;
use playlist::*;
const SS_RIGHT: u32 = 0x2;
/// Grade of the selected entry, for colouring the compatibility line (UI thread only).
static SELECTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(3);

const RATES: [u64; 8] = [0, 15, 24, 30, 48, 60, 90, 120];
const FITS: [&str; 3] = ["Cover", "Contain", "Stretch"];
const ACTION: u32 = WM_APP + 1;
const READY: u32 = WM_APP + 2;
const SS_BITMAP: u32 = 14;
const SS_CENTERIMAGE: u32 = 0x200;
const SS_NOPREFIX: u32 = 0x80;
const SS_PATHELLIPSIS: u32 = 0x8000;

unsafe extern "system" fn wnd(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            let _ = DestroyWindow(h);
        }
        WM_DESTROY => PostQuitMessage(0),
        // Defer notifications so SendMessage reentrancy cannot alias App.
        WM_COMMAND => {
            // A later fit selection can arrive before the deferred display action.
            let arg = if wp.0 as i32 == DISPLAY | ((CBN_SELCHANGE as i32) << 16) {
                LPARAM(Window(h).index(FIT) as isize)
            } else {
                lp
            };
            let _ = PostMessageW(Some(h), ACTION, wp, arg);
        }
        WM_MEASUREITEM if wp.0 == LIST as usize => {
            (*(lp.0 as *mut MEASUREITEMSTRUCT)).itemHeight = ROW;
            return LRESULT(1);
        }
        WM_MEASUREITEM => {
            (*(lp.0 as *mut MEASUREITEMSTRUCT)).itemHeight = 26;
            return LRESULT(1);
        }
        WM_DRAWITEM => {
            draw(&*(lp.0 as *const DRAWITEMSTRUCT));
            return LRESULT(1);
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => {
            let dc = HDC(wp.0 as _);
            let child = HWND(lp.0 as _);
            let id = GetDlgCtrlID(child);
            let left = matches!(
                id,
                LIST | STATS | TITLE | INFO | PLAY | CLEAR | 120 | 121 | SUMMARY
            );
            let bg = if left { paper() } else { panel() };
            SetBkColor(dc, bg);
            SetDCBrushColor(dc, bg);
            SetTextColor(
                dc,
                match id {
                    COMPAT => {
                        grade_color(SELECTED.load(std::sync::atomic::Ordering::Relaxed), true)
                    }
                    TITLE => accent(),
                    NAME | CURRENT | AUTO | WEB | STARTUP | SUMMARY => ink(),
                    _ => muted(),
                },
            );
            return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
        }
        WM_ERASEBKGND => {
            let dc = HDC(wp.0 as _);
            let mut client = RECT::default();
            let _ = GetClientRect(h, &mut client);
            SetDCBrushColor(dc, paper());
            FillRect(
                dc,
                &RECT {
                    right: PANEL_X,
                    ..client
                },
                HBRUSH(GetStockObject(DC_BRUSH).0),
            );
            SetDCBrushColor(dc, panel());
            FillRect(
                dc,
                &RECT {
                    left: PANEL_X,
                    ..client
                },
                HBRUSH(GetStockObject(DC_BRUSH).0),
            );
            return LRESULT(1);
        }
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

#[derive(Clone, Copy)]
struct Window(HWND);
impl Window {
    fn ctl(self, id: i32) -> HWND {
        unsafe { GetDlgItem(Some(self.0), id).unwrap_or_default() }
    }
    fn msg(self, id: i32, m: u32, w: usize, l: isize) -> isize {
        unsafe { SendMessageW(self.ctl(id), m, Some(WPARAM(w)), Some(LPARAM(l))).0 }
    }
    fn text(self, id: i32, s: &str) {
        unsafe {
            let _ = SetWindowTextW(self.ctl(id), &HSTRING::from(s));
        }
    }
    fn enable(self, id: i32, on: bool) {
        unsafe {
            let _ = EnableWindow(self.ctl(id), on);
        }
    }
    fn add(self, id: i32, s: &str) {
        let s = HSTRING::from(s);
        self.msg(
            id,
            if id == LIST {
                LB_ADDSTRING
            } else {
                CB_ADDSTRING
            },
            0,
            s.as_ptr() as isize,
        );
    }
    fn index(self, id: i32) -> usize {
        self.msg(
            id,
            if id == LIST {
                LB_GETCURSEL
            } else {
                CB_GETCURSEL
            },
            0,
            0,
        ) as usize
    }
    fn select(self, id: i32, i: usize) {
        self.msg(
            id,
            if id == LIST {
                LB_SETCURSEL
            } else {
                CB_SETCURSEL
            },
            i,
            0,
        );
    }
    unsafe fn layout(self) -> Result<()> {
        let font = |size: i32, weight: i32| {
            CreateFontW(
                -size,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            )
        };
        let normal = font(15, 400);
        let bold = font(19, 600);
        let brand = font(28, 700);
        let control = |id, class: &str, s: &str, x, y, w, h, flags: u32| -> Result<()> {
            let style = WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE(flags)
                | if class != "STATIC" {
                    WS_TABSTOP
                } else {
                    WINDOW_STYLE(0)
                };
            let child = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                &HSTRING::from(class),
                &HSTRING::from(s),
                style,
                x,
                y,
                w,
                h,
                Some(self.0),
                Some(HMENU(id as usize as _)),
                None,
                None,
            )?;
            SendMessageW(
                child,
                WM_SETFONT,
                Some(WPARAM(
                    if id == TITLE {
                        brand
                    } else if matches!(id, NAME | APPLY | 120 | SUMMARY) {
                        bold
                    } else {
                        normal
                    }
                    .0 as usize,
                )),
                None,
            );
            if class == "COMBOBOX" || matches!(id, WEB | AUTO | THEME | STARTUP) {
                theme::style(child, id);
            }
            Ok(())
        };
        let label = |s: &str, x, y, width| control(0, "STATIC", s, x, y, width, 23, SS_NOPREFIX);
        let combo = |id, x, y, width| {
            control(
                id,
                "COMBOBOX",
                "",
                x,
                y,
                width,
                260,
                (CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32 | WS_VSCROLL.0,
            )
        };

        // Gallery size, the list's right edge, the right-hand column and the area below.
        let (gw, gh) = (WIDTH * GRID as i32, ROW as i32 * GRID as i32);
        let (end, rx, by) = (15 + gw, PANEL_X + 24, 65 + gh);
        control(TITLE, "STATIC", "LiteWall", 20, 15, 120, 40, 0)?;
        control(120, "STATIC", "Library", 150, 23, 94, 28, 0)?;
        control(
            STATS,
            "STATIC",
            "",
            end - 369,
            26,
            236,
            23,
            SS_NOPREFIX | SS_RIGHT,
        )?;
        control(
            LIST,
            "LISTBOX",
            "",
            15,
            65,
            gw,
            gh,
            (LBS_MULTICOLUMN
                | LBS_NOTIFY
                | LBS_OWNERDRAWFIXED
                | LBS_HASSTRINGS
                | LBS_NOINTEGRALHEIGHT) as u32,
        )?;
        self.msg(LIST, LB_SETCOLUMNWIDTH, WIDTH as usize, 0);

        let button = |id, s: &str, x, y, width| {
            control(id, "BUTTON", s, x, y, width, 36, BS_OWNERDRAW as u32)
        };
        button(BACK, "Prev", end - 119, 17, 55)?;
        button(FORWARD, "Next", end - 57, 17, 55)?;
        control(
            SUMMARY,
            "STATIC",
            "Playlist",
            20,
            by + 34,
            326,
            27,
            SS_NOPREFIX,
        )?;
        button(ADD, "+ Add selected", 352, by + 28, 146)?;
        button(RESET, "Reset", 508, by + 28, 87)?;
        combo(ORDER, 20, by + 74, 148)?;
        combo(EVERY, 178, by + 74, 125)?;
        button(START, "Start playlist", 315, by + 73, 183)?;
        button(STOP, "Stop", 508, by + 73, 87)?;
        button(PLAY, "Pause", 20, by + 125, 98)?;
        button(CLEAR, "Clear", 128, by + 125, 90)?;
        control(121, "STATIC", "Close when idle", 348, by + 133, 123, 23, 0)?;
        combo(IDLE, 476, by + 126, 119)?;
        control(
            INFO,
            "STATIC",
            "Connecting...",
            20,
            by + 174,
            gw - 7,
            43,
            SS_NOPREFIX,
        )?;
        control(
            CURRENT,
            "STATIC",
            "",
            rx,
            by + 130,
            284,
            22,
            SS_NOPREFIX | SS_PATHELLIPSIS,
        )?;
        control(
            NAME,
            "STATIC",
            "Loading library...",
            rx,
            22,
            284,
            29,
            SS_NOPREFIX | 0x4000,
        )?;
        control(
            PREVIEW,
            "STATIC",
            "",
            rx,
            59,
            284,
            224,
            SS_BITMAP | SS_CENTERIMAGE,
        )?;
        control(COMPAT, "STATIC", "", rx, 291, 284, 64, SS_NOPREFIX)?;
        label("Display", rx, 358, 280)?;
        combo(DISPLAY, rx, 380, 284)?;
        label("Fit", rx, 421, 134)?;
        label("Scene FPS", rx + 150, 421, 134)?;
        combo(FIT, rx, 443, 134)?;
        combo(FPS, rx + 150, 443, 134)?;
        control(
            WEB,
            "BUTTON",
            "Enable web wallpapers",
            rx,
            478,
            284,
            27,
            BS_AUTOCHECKBOX as u32,
        )?;
        control(
            AUTO,
            "BUTTON",
            "Close after applying",
            rx,
            506,
            284,
            27,
            BS_AUTOCHECKBOX as u32,
        )?;
        control(
            APPLY,
            "BUTTON",
            "Apply wallpaper",
            rx,
            by + 159,
            284,
            52,
            BS_OWNERDRAW as u32,
        )?;
        control(
            THEME,
            "BUTTON",
            "Dark mode",
            rx,
            534,
            284,
            27,
            BS_AUTOCHECKBOX as u32,
        )?;
        control(
            STARTUP,
            "BUTTON",
            "Start with Windows",
            rx,
            562,
            284,
            27,
            BS_AUTOCHECKBOX as u32,
        )?;
        match super::startup::enabled() {
            Ok(on) => {
                self.msg(STARTUP, BM_SETCHECK, on as usize, 0);
            }
            Err(_) => {
                self.enable(STARTUP, false);
                self.text(STARTUP, "Startup unavailable");
            }
        }
        for s in FITS {
            self.add(FIT, s)
        }
        self.select(FIT, 0);
        if litewall::config::Config::load().web_wallpapers {
            self.msg(WEB, BM_SETCHECK, 1, 0);
        }
        for rate in RATES {
            self.add(
                FPS,
                &if rate == 0 {
                    "Default".into()
                } else {
                    rate.to_string()
                },
            )
        }
        self.select(FPS, 0);
        let _ = ShowWindow(self.ctl(PREVIEW), SW_HIDE);
        for id in [PLAY, APPLY, CLEAR, FPS, ADD, RESET, START, STOP] {
            self.enable(id, false)
        }
        Ok(())
    }
}

enum Event {
    Library(Vec<library::Entry>),
    Bitmap(usize, isize),
    Loaded(usize, isize),
    Reply(String, std::result::Result<Value, String>),
    Web(bool, std::result::Result<(), String>),
}
#[derive(Clone)]
struct Inbox {
    tx: Sender<Event>,
    hwnd: isize,
}
impl Inbox {
    fn post(&self, e: Event) {
        if self.tx.send(e).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd as _)), READY, WPARAM(0), LPARAM(0));
            }
        }
    }
}

struct App {
    drafts: Drafts,
    w: Window,
    inbox: Inbox,
    tiles: Sender<(usize, PathBuf)>,
    loading: Option<usize>,
    previews: Sender<(usize, PathBuf)>,
    entries: Vec<library::Entry>,
    devices: Vec<String>,
    state: Value,
    busy: bool,
    rates: Vec<u64>,
    timeouts: Vec<u64>,
    last: Instant,
    cache_seen: Option<std::time::SystemTime>,
    checking: bool,
    checker: Option<std::process::Child>,
    /// Unchecked count when the current batch started (stops if a batch makes no progress).
    batch_from: usize,
}
impl App {
    fn selected(&self) -> Option<&library::Entry> {
        self.entries.get(self.w.index(LIST))
    }
    fn counts(&self) -> [usize; 4] {
        let mut c = [0; 4];
        for e in &self.entries {
            c[e.grade() as usize] += 1;
        }
        c
    }
    fn stats(&self) {
        let [_, _, _, pending] = self.counts();
        let n = self.entries.len();
        self.w.text(
            STATS,
            &if pending > 0 {
                format!("{n} wallpapers   /   {pending} pending")
            } else {
                format!("{n} wallpapers")
            },
        );
    }
    fn page(&self, forward: bool) {
        let top = self.w.msg(LIST, LB_GETTOPINDEX, 0, 0).max(0) as usize;
        let last = self.entries.len().div_ceil(GRID).saturating_sub(GRID) * GRID;
        let next = if forward {
            (top + GRID * GRID).min(last)
        } else {
            top.saturating_sub(GRID * GRID)
        };
        self.w.msg(LIST, LB_SETTOPINDEX, next, 0);
    }
    fn compat_line(&self) {
        use litewall::compat::Grade;
        let (grade, text) = match self.selected() {
            None => (3, String::new()),
            Some(e) => {
                let why = e.verdict.reasons.join("; ");
                let text = match e.grade() {
                    Grade::Green => "Green: works fully in LiteWall.".to_string(),
                    Grade::Yellow => format!("Yellow: works, with issues: {why}"),
                    Grade::Red => format!("Red: won't work in LiteWall: {why}"),
                    Grade::Unknown if self.checking => format!(
                        "Checking compatibility in the background… {} left",
                        self.counts()[3]
                    ),
                    Grade::Unknown => "Not checked yet.".to_string(),
                };
                (e.grade() as usize, text)
            }
        };
        SELECTED.store(grade, std::sync::atomic::Ordering::Relaxed);
        self.w.text(COMPAT, &text);
    }
    /// Pick up grades written by the background check.
    fn poll_grades(&mut self) {
        // Look at the process first: once it has exited, the cache read below is final.
        let exited = self
            .checker
            .as_mut()
            .is_none_or(|c| c.try_wait().map_or(true, |s| s.is_some()));
        let stamp = library::cache_stamp();
        let fresh = stamp != self.cache_seen;
        self.cache_seen = stamp;
        if (fresh || exited) && library::regrade(&mut self.entries, !exited) {
            for (i, e) in self.entries.iter().enumerate() {
                self.w.msg(LIST, LB_SETITEMDATA, i, e.grade() as isize);
            }
            unsafe {
                let _ = InvalidateRect(Some(self.w.ctl(LIST)), None, false);
            }
            self.stats();
            self.compat_line();
            self.buttons();
        }
        let left = self.counts()[3];
        if left == 0 {
            self.checking = false;
            return;
        }
        if exited {
            if left >= self.batch_from {
                // The last batch graded nothing: stop rather than loop.
                self.checking = false;
                self.compat_line();
                return;
            }
            self.start_batch(left);
        }
    }
    fn arm_timer(&self) {
        let secs = self.timeouts.get(self.w.index(IDLE)).copied().unwrap_or(0);
        unsafe {
            let _ = KillTimer(Some(self.w.0), 1);
            let ms = if self.checking {
                500
            } else if secs == 0 {
                return;
            } else {
                std::time::Duration::from_secs(secs)
                    .saturating_sub(self.last.elapsed())
                    .as_millis()
                    .clamp(1, 0x7fffffff) as u32
            };
            SetTimer(Some(self.w.0), 1, ms, None);
        }
    }
    fn start_batch(&mut self, left: usize) {
        if self
            .checker
            .as_mut()
            .is_some_and(|p| matches!(p.try_wait(), Ok(None)))
        {
            return;
        }
        self.batch_from = left;
        self.checker = library::check_in_background();
        self.checking = self.checker.is_some();
        self.arm_timer();
    }
    fn buttons(&self) {
        self.editor_buttons();
        let online = self.state["ok"] == true;
        let red = self
            .selected()
            .is_some_and(|e| e.grade() == litewall::compat::Grade::Red);
        self.w.enable(
            APPLY,
            !self.busy && self.w.index(LIST) < self.entries.len() && !red,
        );
        self.w.enable(PLAY, !self.busy && online);
        self.w.enable(CLEAR, !self.busy && online);
        self.w
            .enable(FPS, !self.busy && self.state["fps_cap"].is_number());
    }
    fn request(&mut self, req: Value) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.buttons();
        self.w.text(INFO, "Working…");
        let inbox = self.inbox.clone();
        thread::spawn(move || {
            let cmd = req["cmd"].as_str().unwrap_or_default();
            let result = (|| {
                if matches!(cmd, "set" | "playlist") {
                    ipc::start_daemon()?;
                }
                let send =
                    |r: &Value| ipc::request(r).map_err(|e| format!("Renderer unavailable: {e}"));
                let reply = send(&req)?;
                if reply["ok"] != true {
                    if cmd == "playlist"
                        && reply["msg"]
                            .as_str()
                            .is_some_and(|s| s.contains("unknown command"))
                    {
                        return Err("Exit the old LiteWall renderer from its tray menu, then start the playlist again.".to_owned());
                    }
                    return Err(reply["msg"].as_str().unwrap_or("Command failed").to_owned());
                }
                if cmd == "status" {
                    Ok(reply)
                } else {
                    send(&json!({"cmd":"status"}))
                }
            })();
            inbox.post(Event::Reply(cmd.to_owned(), result));
        });
    }
    fn device(&self) -> &str {
        self.devices
            .get(self.w.index(DISPLAY))
            .map(String::as_str)
            .unwrap_or("all")
    }
    fn current(&self, reset_fit: bool) {
        let m = self.state["monitors"]
            .as_array()
            .and_then(|a| a.iter().find(|m| m["device"] == self.device()));
        if let Some(m) = m {
            self.w.text(
                CURRENT,
                &format!(
                    "Current:  {}",
                    m["wallpaper"].as_str().unwrap_or("Windows wallpaper")
                ),
            );
            if m["playlist_active"] == true {
                self.w.text(
                    CURRENT,
                    if self.state["paused"] == true {
                        "Playlist paused"
                    } else {
                        "Playing from playlist"
                    },
                );
            }
            if reset_fit {
                self.w.select(
                    FIT,
                    FITS.iter()
                        .position(|s| s.eq_ignore_ascii_case(m["fit"].as_str().unwrap_or("")))
                        .unwrap_or(0),
                );
            }
        } else {
            self.w.text(CURRENT, "Changes apply to all displays.")
        }
    }
    fn status(&mut self, cmd: &str, state: Value) {
        self.state = state;
        if cmd == "playlist" && self.device() == "all" {
            if let Some(p) = self.drafts.get("all").cloned() {
                for d in self.devices.iter().skip(1) {
                    self.drafts.insert(d.clone(), p.clone());
                }
            }
        }
        self.w.text(
            PLAY,
            if self.state["paused"] == true {
                "Resume"
            } else {
                "Pause"
            },
        );
        if let Some(rate) = self.state["fps_cap"].as_u64() {
            let index = self
                .rates
                .iter()
                .position(|r| *r == rate)
                .unwrap_or_else(|| {
                    self.rates.push(rate);
                    self.w.add(FPS, &rate.to_string());
                    self.rates.len() - 1
                });
            self.w.select(FPS, index);
        }
        self.current(cmd == "status");
        self.w.text(
            INFO,
            match cmd {
                "playlist" if self.state["paused"] == true => {
                    "Playlist saved. Choose Resume to start rotating wallpapers."
                }
                "playlist" => {
                    "Playlist started. You can close LiteWall and playback will continue."
                }
                "stop_playlist" => "Playlist stopped. Your saved list is available to restart.",
                "set" => "Wallpaper applied.",
                "clear" => "Wallpaper cleared.",
                "scene_fps" => "Scene FPS updated for all displays. Video uses its native timing.",
                _ => "Select a wallpaper. Enter to apply  ·  Esc to close",
            },
        );
    }
    fn load_visible(&mut self) {
        if self.loading.is_some() {
            return;
        }
        let first = self.w.msg(LIST, LB_GETTOPINDEX, 0, 0) as usize;
        let range = first..(first + GRID * GRID).min(self.entries.len());
        TILES.with_borrow_mut(|cache| cache.retain(|i, _| range.contains(i)));
        for i in range {
            if TILES.with_borrow(|c| c.contains_key(&i)) {
                continue;
            }
            if let Some(path) = self.entries[i].preview.clone() {
                if self.tiles.send((i, path)).is_ok() {
                    self.loading = Some(i);
                    return;
                }
            }
            self.tile(i, 0);
        }
    }
    fn tile(&self, i: usize, h: isize) {
        TILES.with_borrow_mut(|c| c.insert(i, Tile(h)));
        unsafe {
            let mut r = RECT::default();
            if self
                .w
                .msg(LIST, LB_GETITEMRECT, i, &mut r as *mut _ as isize)
                == 0
            {
                let _ = InvalidateRect(Some(self.w.ctl(LIST)), Some(&r), false);
            }
        }
    }
    fn change(&self) {
        let i = self.w.index(LIST);
        self.w.text(
            NAME,
            self.entries.get(i).map_or("Wallpaper", |e| &e.item.title),
        );
        self.bitmap(i, 0);
        if let Some(path) = self.entries.get(i).and_then(|e| e.preview.clone()) {
            let _ = self.previews.send((i, path));
        }
        self.compat_line();
        self.buttons();
    }
    fn bitmap(&self, i: usize, handle: isize) {
        let old = if i == self.w.index(LIST) {
            let old = self
                .w
                .msg(PREVIEW, STM_SETIMAGE, IMAGE_BITMAP.0 as usize, handle);
            unsafe {
                let _ = ShowWindow(
                    self.w.ctl(PREVIEW),
                    if handle == 0 { SW_HIDE } else { SW_SHOWNA },
                );
            }
            old
        } else {
            handle
        };
        if old != 0 {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(old as _));
            }
        }
    }
    fn event(&mut self, event: Event) {
        match event {
            Event::Library(entries) => {
                let keep = (!self.entries.is_empty()).then(|| self.w.index(LIST));
                TILES.with_borrow_mut(|c| c.clear());
                if self.loading.is_some() {
                    self.loading = Some(usize::MAX);
                }
                self.entries = entries;
                self.w.msg(LIST, WM_SETREDRAW, 0, 0);
                self.w.msg(LIST, LB_RESETCONTENT, 0, 0);
                for (i, e) in self.entries.iter().enumerate() {
                    self.w.add(LIST, &e.label);
                    self.w.msg(LIST, LB_SETITEMDATA, i, e.grade() as isize);
                }
                self.w.msg(LIST, WM_SETREDRAW, 1, 0);
                unsafe {
                    let _ = InvalidateRect(Some(self.w.ctl(LIST)), None, true);
                }
                self.cache_seen = library::cache_stamp();
                let left = self.counts()[3];
                if left > 0 {
                    self.start_batch(left);
                }
                self.stats();
                self.show_editor();
                if self.entries.is_empty() {
                    self.w.text(NAME, "No wallpapers");
                    self.w.text(
                        CURRENT,
                        "Add media to %APPDATA%\\LiteWall\\presets and reopen.",
                    );
                } else {
                    self.w
                        .select(LIST, keep.unwrap_or(0).min(self.entries.len() - 1));
                    self.change();
                }
            }
            Event::Web(on, result) => {
                let cfg = litewall::config::Config::load();
                self.w.msg(WEB, BM_SETCHECK, cfg.web_wallpapers as usize, 0);
                self.w.text(
                    INFO,
                    &match result {
                        Ok(()) if on => format!(
                            "Web wallpapers on. They run in Microsoft Edge WebView2, capped at {} MB of RAM.",
                            cfg.web_memory_mb
                        ),
                        Ok(()) => "Web wallpapers off.".to_string(),
                        Err(e) => e,
                    },
                );
            }
            Event::Loaded(i, h) => {
                if self.loading.take() == Some(i) {
                    self.tile(i, h)
                } else {
                    drop(Tile(h))
                }
                self.load_visible();
            }
            Event::Bitmap(i, h) => self.bitmap(i, h),
            Event::Reply(cmd, result) => {
                self.busy = false;
                match result {
                    Ok(v) => {
                        if matches!(cmd.as_str(), "set" | "playlist")
                            && self.w.msg(AUTO, BM_GETCHECK, 0, 0) == 1
                        {
                            unsafe {
                                let _ = DestroyWindow(self.w.0);
                            }
                            return;
                        }
                        self.status(&cmd, v);
                    }
                    Err(_) if cmd == "status" => self.w.text(
                        INFO,
                        "Renderer offline. Apply a wallpaper to start LiteWall.",
                    ),
                    Err(e) => self.w.text(INFO, &e),
                }
                self.buttons();
            }
        }
    }
    fn action(&mut self, id: i32, code: u32) {
        let w = self.w;
        match (id, code) {
            (LIST, LBN_SELCHANGE) => self.change(),
            (BACK|FORWARD,0)=>self.page(id==FORWARD),
            (ADD|RESET,0)|(EVERY|ORDER,CBN_SELCHANGE)=>self.edit(id),
            (START,0)=>self.request(json!({"cmd":"playlist","monitor":self.device(),"playlist":self.drafts.get(self.device()),"fit":FITS.get(w.index(FIT)).unwrap_or(&"Cover")})),
            (STOP,0)=>self.request(json!({"cmd":"stop_playlist","monitor":self.device()})),
            (THEME,0)=>{
                let on=w.msg(THEME,BM_GETCHECK,0,0)==1;
                theme::theme(w.0,on);
                let path=theme_path();
                if let Some(dir)=path.parent(){let _=std::fs::create_dir_all(dir);}
                if let Err(e)=std::fs::write(path,if on{"dark"}else{"light"}){w.text(INFO,&format!("Could not save theme: {e}"));}
            }
            (DISPLAY,CBN_SELENDOK)|(FIT|IDLE|FPS|ORDER|EVERY,CBN_SELENDOK)=>{
                unsafe{let _=InvalidateRect(Some(w.ctl(id)),None,false);}
            }

            (FPS, CBN_SELCHANGE) => {
                if let Some(rate) = self.rates.get(w.index(FPS)) {
                    self.request(json!({"cmd":"scene_fps","fps_cap":rate}))
                }
            }
                (STARTUP, 0) => {
                    let on = w.msg(STARTUP, BM_GETCHECK, 0, 0) == 1;
                    if let Err(e) = super::startup::set(on) {
                        w.msg(STARTUP, BM_SETCHECK, !on as usize, 0);
                        w.text(INFO, &format!("Cannot change Windows startup: {e}"));
                    }
                }
            (WEB, 0) => {
                let on = w.msg(WEB, BM_GETCHECK, 0, 0) == 1;
                w.text(INFO, "Updating web wallpapers…");
                let inbox = self.inbox.clone();
                thread::spawn(move || {
                    let result = match ipc::request(&json!({"cmd":"web","on":on})) {
                        Ok(v) if v["ok"] == true => Ok(()),
                        Ok(v) => Err(v["msg"].as_str().unwrap_or("Command failed").to_owned()),
                        // Renderer offline: just record the choice.
                        Err(_) => {
                            let mut cfg = litewall::config::Config::load();
                            cfg.web_wallpapers = on;
                            cfg.save()
                                .map_err(|e| format!("Couldn't save the setting: {e}"))
                        }
                    };
                    inbox.post(Event::Web(on, result));
                    inbox.post(Event::Library(library::scan()));
                });
            }
            (PLAY, 0) => self.request(json!({"cmd":"toggle"})),
            (CLEAR, 0) => self.request(json!({"cmd":"clear","monitor":self.device()})),
            (APPLY, 0) | (LIST, LBN_DBLCLK) => {
                if let Some(e) = self
                    .entries
                    .get(w.index(LIST))
                    .filter(|e| e.grade() == litewall::compat::Grade::Red)
                {
                    let why = e.verdict.reasons.join("; ");
                    w.text(INFO, &format!("Can't apply this one: {why}"));
                } else if let Some(e) = self.entries.get(w.index(LIST)) {
                    self.request(json!({"cmd":"set","monitor":self.device(),"path":e.spec,"fit":FITS.get(w.index(FIT)).unwrap_or(&"Cover")}));
                }
            }
            (2, 0) => unsafe {
                let _ = DestroyWindow(w.0);
            },
            _ => {}
        }
    }
}

unsafe fn run() -> Result<()> {
    let class = w!("LiteWallUI");
    let instance = GetModuleHandleW(None)?.into();
    let wc = WNDCLASSW {
        hInstance: instance,
        lpszClassName: class,
        lpfnWndProc: Some(wnd),
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
        ..Default::default()
    };
    RegisterClassW(&wc);
    let h = CreateWindowExW(
        WS_EX_CONTROLPARENT,
        class,
        w!("LiteWall"),
        WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        // Fits the GRID x GRID gallery (see Window::layout).
        PANEL_X + 24 + 284 + 42,
        65 + ROW as i32 * GRID as i32 + 269,
        None,
        None,
        Some(instance),
        None,
    )?;
    let w = Window(h);
    w.layout()?;
    let night = std::fs::read_to_string(theme_path()).map_or(true, |s| s == "dark");
    w.msg(THEME, BM_SETCHECK, night as usize, 0);
    theme::theme(h, night);
    let mut devices = vec!["all".to_owned()];
    w.add(DISPLAY, "All displays");
    for m in litewall::monitors::enumerate() {
        w.add(
            DISPLAY,
            &format!(
                "{}{}",
                m.short_name(),
                if m.primary { "   ·   Primary" } else { "" }
            ),
        );
        devices.push(m.short_name().to_owned());
    }
    w.select(DISPLAY, usize::from(devices.len() > 1));
    let idle = std::env::var("LITEWALL_UI_IDLE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60u64);
    let mut timeouts = vec![0, 30, 60, 300];
    if !timeouts.contains(&idle) {
        timeouts.push(idle)
    }
    for t in &timeouts {
        w.add(
            IDLE,
            &if *t == 0 {
                "Off".into()
            } else {
                format!("{t} sec")
            },
        );
    }
    w.select(IDLE, timeouts.iter().position(|t| *t == idle).unwrap_or(2));
    let _ = ShowWindow(h, SW_SHOW);
    let _ = SetFocus(Some(w.ctl(LIST)));
    let _ = RedrawWindow(
        Some(h),
        None,
        None,
        RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW,
    );
    let _ = SetPropW(h, w!("LiteWallPainted"), Some(HANDLE(1usize as _)));
    let (tx, rx) = mpsc::channel();
    let inbox = Inbox {
        tx,
        hwnd: h.0 as isize,
    };
    let scan = inbox.clone();
    thread::spawn(move || scan.post(Event::Library(library::scan())));
    let preview = inbox.clone();
    let previews = library::previews(move |i, h| preview.post(Event::Bitmap(i, h)));
    let gallery = inbox.clone();
    let tiles = library::previews(move |i, h| gallery.post(Event::Loaded(i, h)));
    let mut app = App {
        drafts: litewall::config::Config::load().playlists,
        tiles,
        loading: None,
        w,
        inbox,
        previews,
        devices,
        state: Value::Null,
        entries: vec![],
        busy: false,
        rates: RATES.to_vec(),
        timeouts,
        last: Instant::now(),
        cache_seen: None,
        checking: false,
        checker: None,
        batch_from: usize::MAX,
    };
    app.init_editor();
    app.request(json!({"cmd":"status"}));
    app.arm_timer();
    let mut m = MSG::default();
    while GetMessageW(&mut m, None, 0, 0).0 > 0 {
        if (WM_KEYFIRST..=WM_KEYLAST).contains(&m.message)
            || (WM_MOUSEFIRST..=WM_MOUSELAST).contains(&m.message)
            || (m.message == ACTION && m.wParam.0 >> 16 <= 1)
        {
            app.last = Instant::now();
        }
        match m.message {
            WM_KEYDOWN if m.wParam.0 == VK_ESCAPE.0 as usize => {
                DestroyWindow(h)?;
                break;
            }
            WM_KEYDOWN
                if m.wParam.0 == VK_RETURN.0 as usize
                    && (m.hwnd == w.ctl(LIST) || m.hwnd == w.ctl(APPLY)) =>
            {
                app.action(APPLY, 0)
            }
            WM_MOUSEWHEEL if m.hwnd == w.ctl(LIST) => app.page(((m.wParam.0 >> 16) as i16) < 0),
            LOAD if m.hwnd == h => app.load_visible(),
            ACTION if m.hwnd == h => {
                let id = (m.wParam.0 & 65535) as i32;
                let code = (m.wParam.0 >> 16) as u32;
                match (id, code) {
                    (DISPLAY, CBN_SELCHANGE) => {
                        app.current(w.index(FIT) == m.lParam.0 as usize);
                        app.show_editor();
                    }
                    (IDLE, CBN_SELCHANGE) => app.arm_timer(),
                    _ => app.action(id, code),
                }
            }
            READY if m.hwnd == h => {
                if let Ok(e) = rx.try_recv() {
                    app.event(e)
                }
            }
            WM_TIMER if m.hwnd == h => {
                if app.checking {
                    app.poll_grades();
                }
                let secs = app.timeouts.get(w.index(IDLE)).copied().unwrap_or(0);
                if secs != 0 && app.last.elapsed().as_secs() >= secs {
                    DestroyWindow(h)?;
                    break;
                }
                app.arm_timer();
            }
            _ => {
                if !IsDialogMessageW(h, &m).as_bool() {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
    }
    // A running compatibility check is left to finish on its own: killing it would
    // lose the batch and mark the wallpaper being probed as a crash.
    drop(app.checker.take());
    Ok(())
}
pub fn main() {
    unsafe {
        if let Err(e) = run() {
            MessageBoxW(
                None,
                &HSTRING::from(e.to_string()),
                w!("LiteWall"),
                MB_ICONERROR,
            );
        }
    }
}
