//! On-demand native controller. All UI state belongs to the main message loop;
//! no renderer resources, background service or persistent UI thread.
#![windows_subsystem = "windows"]
#[path = "ui/library.rs"]
mod library;
#[cfg(windows)]
#[path = "ui/startup.rs"]
mod startup;

#[cfg(windows)]
fn main() {
    app::main()
}

/// The same controller as GTK 4 window on Linux.
#[cfg(not(windows))]
#[path = "ui/gtk.rs"]
mod gtk_app;

#[cfg(not(windows))]
fn main() {
    gtk_app::main()
}

#[cfg(windows)]
mod app {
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
    const WEB: i32 = 116;
    const STARTUP: i32 = 117;
    const ROW: u32 = 22;
    const SS_RIGHT: u32 = 0x2;
    /// Grade of the selected entry, for colouring the compatibility line (UI thread only).
    static SELECTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(3);

    fn grade_color(g: usize, text: bool) -> COLORREF {
        let (r, gr, b) = match (g, text) {
            (0, false) => (46, 160, 67),
            (0, true) => (24, 120, 45),
            (1, false) => (232, 182, 0),
            (1, true) => (150, 105, 0),
            (2, false) => (215, 58, 73),
            (2, true) => (185, 30, 45),
            _ => (150, 150, 150),
        };
        COLORREF(r | (gr << 8) | (b << 16))
    }

    unsafe fn draw_item(d: &DRAWITEMSTRUCT) {
        if d.itemID == u32::MAX {
            return;
        }
        let selected = d.itemState.0 & ODS_SELECTED.0 != 0;
        let mut rc = d.rcItem;
        FillRect(
            d.hDC,
            &rc,
            GetSysColorBrush(if selected {
                COLOR_HIGHLIGHT
            } else {
                COLOR_WINDOW
            }),
        );
        // Grade dot.
        let dot = CreateSolidBrush(grade_color(d.itemData, false));
        let old_brush = SelectObject(d.hDC, dot.into());
        let pen = SelectObject(d.hDC, GetStockObject(NULL_PEN));
        let cy = (rc.top + rc.bottom) / 2;
        let _ = Ellipse(d.hDC, rc.left + 7, cy - 5, rc.left + 18, cy + 6);
        SelectObject(d.hDC, pen);
        SelectObject(d.hDC, old_brush);
        let _ = DeleteObject(dot.into());
        // Label.
        let len = SendMessageW(
            d.hwndItem,
            LB_GETTEXTLEN,
            Some(WPARAM(d.itemID as usize)),
            None,
        )
        .0;
        if len > 0 {
            let mut buf = vec![0u16; len as usize + 1];
            SendMessageW(
                d.hwndItem,
                LB_GETTEXT,
                Some(WPARAM(d.itemID as usize)),
                Some(LPARAM(buf.as_mut_ptr() as isize)),
            );
            buf.truncate(len as usize);
            SetBkMode(d.hDC, TRANSPARENT);
            SetTextColor(
                d.hDC,
                COLORREF(GetSysColor(if selected {
                    COLOR_HIGHLIGHTTEXT
                } else {
                    COLOR_WINDOWTEXT
                })),
            );
            rc.left += 25;
            rc.right -= 4;
            DrawTextW(
                d.hDC,
                &mut buf,
                &mut rc,
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
        if d.itemState.0 & ODS_FOCUS.0 != 0 {
            let _ = DrawFocusRect(d.hDC, &d.rcItem);
        }
    }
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
                let _ = PostMessageW(Some(h), ACTION, wp, lp);
            }
            WM_MEASUREITEM if wp.0 == LIST as usize => {
                (*(lp.0 as *mut MEASUREITEMSTRUCT)).itemHeight = ROW;
                return LRESULT(1);
            }
            WM_DRAWITEM if wp.0 == LIST as usize => {
                draw_item(&*(lp.0 as *const DRAWITEMSTRUCT));
                return LRESULT(1);
            }
            WM_CTLCOLORSTATIC
                if GetDlgItem(Some(h), COMPAT).is_ok_and(|c| c.0 == lp.0 as *mut _) =>
            {
                let dc = HDC(wp.0 as _);
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(
                    dc,
                    grade_color(SELECTED.load(std::sync::atomic::Ordering::Relaxed), true),
                );
                return LRESULT(GetSysColorBrush(COLOR_BTNFACE).0 as isize);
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
            let normal = font(16, 400);
            let bold = font(21, 600);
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
                    Some(WPARAM(if id == TITLE { bold } else { normal }.0 as usize)),
                    None,
                );
                Ok(())
            };
            let label =
                |s: &str, x, y, width| control(0, "STATIC", s, x, y, width, 23, SS_NOPREFIX);
            let combo = |id, x, y, width| {
                control(
                    id,
                    "COMBOBOX",
                    "",
                    x,
                    y,
                    width,
                    260,
                    CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0,
                )
            };
            control(TITLE, "STATIC", "Wallpapers", 20, 15, 125, 32, 0)?;
            control(
                STATS,
                "STATIC",
                "",
                145,
                25,
                285,
                20,
                SS_NOPREFIX | SS_RIGHT,
            )?;
            control(
                LIST,
                "LISTBOX",
                "",
                20,
                56,
                410,
                308,
                WS_BORDER.0
                    | WS_VSCROLL.0
                    | LBS_NOTIFY as u32
                    | LBS_OWNERDRAWFIXED as u32
                    | LBS_HASSTRINGS as u32
                    | LBS_NOINTEGRALHEIGHT as u32,
            )?;
            control(COMPAT, "STATIC", "", 20, 368, 410, 64, SS_NOPREFIX)?;
            label("Preview", 452, 22, 232)?;
            control(
                PREVIEW,
                "STATIC",
                "",
                452,
                56,
                232,
                196,
                SS_BITMAP | SS_CENTERIMAGE,
            )?;
            control(
                WEB,
                "BUTTON",
                "Web wallpapers (opt-in)",
                452,
                258,
                232,
                26,
                BS_AUTOCHECKBOX as u32,
            )?;
            label("Display", 452, 293, 230)?;
            combo(DISPLAY, 452, 316, 232)?;
            label("Fit", 452, 361, 107)?;
            combo(FIT, 452, 385, 110)?;
            label("Scene FPS", 574, 361, 112)?;
            combo(FPS, 574, 385, 110)?;
            control(
                CURRENT,
                "STATIC",
                "",
                20,
                437,
                410,
                23,
                SS_NOPREFIX | SS_PATHELLIPSIS,
            )?;
            control(
                STARTUP,
                "BUTTON",
                "Start with Windows",
                452,
                434,
                232,
                26,
                BS_AUTOCHECKBOX as u32,
            )?;
            control(PLAY, "BUTTON", "Pause", 20, 477, 100, 35, 0)?;
            control(CLEAR, "BUTTON", "Clear", 128, 477, 90, 35, 0)?;
            control(
                AUTO,
                "BUTTON",
                "Auto-close on apply",
                237,
                478,
                172,
                32,
                BS_AUTOCHECKBOX as u32,
            )?;
            label("Idle", 414, 484, 35)?;
            combo(IDLE, 450, 481, 105)?;
            control(
                APPLY,
                "BUTTON",
                "Apply",
                570,
                476,
                114,
                37,
                BS_DEFPUSHBUTTON as u32,
            )?;
            control(INFO, "STATIC", "Connecting…", 20, 531, 664, 42, SS_NOPREFIX)?;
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
            for id in [PLAY, APPLY, CLEAR, FPS] {
                self.enable(id, false)
            }
            Ok(())
        }
    }

    enum Event {
        Library(Vec<library::Entry>),
        Bitmap(usize, isize),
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
        w: Window,
        inbox: Inbox,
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
            let [g, y, r, u] = self.counts();
            let s = if u > 0 {
                format!("{g} green  ·  {y} yellow  ·  {r} red")
            } else {
                format!(
                    "{}  ·  {g} green  ·  {y} yellow  ·  {r} red",
                    self.entries.len()
                )
            };
            self.w.text(STATS, &s);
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
            let stamp = library::cache_stamp();
            let fresh = stamp != self.cache_seen;
            self.cache_seen = stamp;
            if fresh && library::regrade(&mut self.entries) {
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
            let exited = self
                .checker
                .as_mut()
                .is_none_or(|c| c.try_wait().map_or(true, |s| s.is_some()));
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
        fn start_batch(&mut self, left: usize) {
            self.batch_from = left;
            self.checker = library::check_in_background();
            self.checking = self.checker.is_some();
        }
        fn buttons(&self) {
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
                    if cmd == "set" {
                        ipc::start_daemon()?;
                    }
                    let send = |r: &Value| {
                        ipc::request(r).map_err(|e| format!("Renderer unavailable: {e}"))
                    };
                    let reply = send(&req)?;
                    if reply["ok"] != true {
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
                    "set" => "Wallpaper applied.",
                    "clear" => "Wallpaper cleared.",
                    "scene_fps" => {
                        "Scene FPS updated for all displays. Video uses its native timing."
                    }
                    _ => "Select a wallpaper. Enter to apply  ·  Esc to close",
                },
            );
        }
        fn change(&self) {
            let i = self.w.index(LIST);
            self.bitmap(i, 0);
            if let Some(path) = self.entries.get(i).and_then(|e| e.preview.clone()) {
                let _ = self.previews.send((i, path));
            }
            self.compat_line();
            self.buttons();
        }
        fn bitmap(&self, i: usize, handle: isize) {
            let old = if i == self.w.index(LIST) {
                self.w
                    .msg(PREVIEW, STM_SETIMAGE, IMAGE_BITMAP.0 as usize, handle)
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
                    self.entries = entries;
                    self.w.msg(LIST, WM_SETREDRAW, 0, 0);
                    self.w.msg(LIST, LB_RESETCONTENT, 0, 0);
                    for (i, e) in self.entries.iter().enumerate() {
                        self.w.add(LIST, &e.label);
                        self.w.msg(LIST, LB_SETITEMDATA, i, e.grade() as isize);
                    }
                    self.w.msg(LIST, WM_SETREDRAW, 1, 0);
                    self.cache_seen = library::cache_stamp();
                    let left = self.counts()[3];
                    if left > 0 {
                        self.start_batch(left);
                    }
                    self.stats();
                    if self.entries.is_empty() {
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
                Event::Bitmap(i, h) => self.bitmap(i, h),
                Event::Reply(cmd, result) => {
                    self.busy = false;
                    match result {
                        Ok(v) => {
                            if cmd == "set" && self.w.msg(AUTO, BM_GETCHECK, 0, 0) == 1 {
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
                (DISPLAY, CBN_SELCHANGE) => self.current(true),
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
            WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            722,
            618,
            None,
            None,
            Some(instance),
            None,
        )?;
        let w = Window(h);
        w.layout()?;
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
        let mut app = App {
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
        app.request(json!({"cmd":"status"}));
        SetTimer(Some(h), 1, 500, None);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            if (WM_KEYFIRST..=WM_KEYLAST).contains(&m.message)
                || (WM_MOUSEFIRST..=WM_MOUSELAST).contains(&m.message)
                || m.message == ACTION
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
                ACTION if m.hwnd == h => {
                    app.action((m.wParam.0 & 65535) as i32, (m.wParam.0 >> 16) as u32)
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
                }
                _ => {
                    if !IsDialogMessageW(h, &m).as_bool() {
                        let _ = TranslateMessage(&m);
                        DispatchMessageW(&m);
                    }
                }
            }
        }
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
} // mod app
