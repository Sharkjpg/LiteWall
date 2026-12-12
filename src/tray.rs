//! System tray icon + hidden control window (also receives display / session / explorer
//! restart notifications and IPC wake-ups).

use std::cell::RefCell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_TRAY: u32 = WM_APP + 1;
pub const WM_IPC: u32 = WM_APP + 2;
const ID_PAUSE: usize = 100;
const ID_RELOAD: usize = 101;
const ID_QUIT: usize = 102;
const ID_OPEN_LOG: usize = 103;
const ID_OPEN_UI: usize = 104;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    TogglePause,
    Reload,
    Quit,
    OpenLog,
    OpenUi,
    DisplayChanged,
    ExplorerRestarted,
    SessionLock(bool),
    Ipc,
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static TASKBAR_CREATED: RefCell<u32> = const { RefCell::new(0) };
    static PAUSED_LABEL: RefCell<bool> = const { RefCell::new(false) };
}

pub fn drain_events() -> Vec<Event> {
    EVENTS.with(|e| std::mem::take(&mut *e.borrow_mut()))
}

fn push(ev: Event) {
    EVENTS.with(|e| e.borrow_mut().push(ev));
}

pub fn set_paused_label(p: bool) {
    PAUSED_LABEL.with(|l| *l.borrow_mut() = p);
}

unsafe fn show_menu(h: HWND) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let paused = PAUSED_LABEL.with(|l| *l.borrow());
    let _ = AppendMenuW(menu, MF_STRING, ID_OPEN_UI, w!("Open wallpaper browser"));
    let _ = SetMenuDefaultItem(menu, ID_OPEN_UI as u32, 0);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        ID_PAUSE,
        if paused { w!("Resume") } else { w!("Pause") },
    );
    let _ = AppendMenuW(menu, MF_STRING, ID_RELOAD, w!("Reload"));
    let _ = AppendMenuW(menu, MF_STRING, ID_OPEN_LOG, w!("Open log"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Quit LiteWall"));
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(h);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        Some(0),
        h,
        None,
    );
    let _ = PostMessageW(Some(h), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
    match cmd.0 as usize {
        ID_PAUSE => push(Event::TogglePause),
        ID_RELOAD => push(Event::Reload),
        ID_QUIT => push(Event::Quit),
        ID_OPEN_LOG => push(Event::OpenLog),
        ID_OPEN_UI => push(Event::OpenUi),
        _ => {}
    }
}

unsafe extern "system" fn tray_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let tb = TASKBAR_CREATED.with(|t| *t.borrow());
    if msg == tb && tb != 0 {
        push(Event::ExplorerRestarted);
        return LRESULT(0);
    }
    match msg {
        WM_TRAY => {
            match (lp.0 as u32) & 0xffff {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(h),
                WM_LBUTTONDBLCLK => push(Event::TogglePause),
                _ => {}
            }
            LRESULT(0)
        }
        WM_IPC => {
            push(Event::Ipc);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            push(Event::DisplayChanged);
            LRESULT(0)
        }
        WM_SETTINGCHANGE if wp.0 == SPI_SETWORKAREA.0 as usize => {
            push(Event::DisplayChanged);
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE => {
            match wp.0 as u32 {
                WTS_SESSION_LOCK => push(Event::SessionLock(true)),
                WTS_SESSION_UNLOCK => push(Event::SessionLock(false)),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            push(Event::Quit);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// Bring the wallpaper browser forward, or start it from next to this executable.
pub fn open_ui() -> Result<(), String> {
    unsafe {
        if let Ok(h) = FindWindowW(w!("LiteWallUI"), PCWSTR::null()) {
            if !h.is_invalid() {
                if IsIconic(h).as_bool() {
                    let _ = ShowWindow(h, SW_RESTORE);
                }
                let _ = SetForegroundWindow(h);
                return Ok(());
            }
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let exe = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("litewall-ui.exe");
    std::process::Command::new(&exe)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))
}

/// Generate a small 32x32 icon at runtime (no resource files needed).
unsafe fn make_icon() -> HICON {
    const S: i32 = 32;
    let mut color = vec![0u32; (S * S) as usize];
    for y in 0..S {
        for x in 0..S {
            let (fx, fy) = (x as f32 - 15.5, y as f32 - 15.5);
            let r = (fx * fx + fy * fy).sqrt();
            let a: u32 = if r < 14.5 {
                255
            } else if r < 15.5 {
                128
            } else {
                0
            };
            // Teal disc with a lighter "horizon" band.
            let band = y > 14 && y < 20;
            let (rr, gg, bb) = if band {
                (120u32, 230u32, 210u32)
            } else {
                (20u32, 150 + (y as u32 * 2), 160u32)
            };
            color[(y * S + x) as usize] =
                (a << 24) | ((rr * a / 255) << 16) | ((gg * a / 255) << 8) | (bb * a / 255);
        }
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: S,
            biHeight: -S,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(hbm) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        return LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
    };
    std::ptr::copy_nonoverlapping(color.as_ptr(), bits as *mut u32, color.len());
    let mask = CreateBitmap(S, S, 1, 1, None);
    let ii = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: hbm,
    };
    let icon = CreateIconIndirect(&ii)
        .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());
    let _ = DeleteObject(hbm.into());
    let _ = DeleteObject(mask.into());
    icon
}

pub struct Tray {
    pub hwnd: HWND,
    nid: NOTIFYICONDATAW,
    icon_added: bool,
}

impl Tray {
    pub fn create(show_icon: bool) -> Result<Tray, String> {
        unsafe {
            let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(tray_proc),
                hInstance: hinst.into(),
                lpszClassName: w!("LiteWallTray"),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            TASKBAR_CREATED
                .with(|t| *t.borrow_mut() = RegisterWindowMessageW(w!("TaskbarCreated")));
            // A real (hidden) top-level window: message-only windows miss broadcasts like
            // TaskbarCreated and WM_DISPLAYCHANGE.
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("LiteWallTray"),
                w!("LiteWall"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW(tray): {e}"))?;
            let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                uCallbackMessage: WM_TRAY,
                hIcon: make_icon(),
                ..Default::default()
            };
            let tip: Vec<u16> = "LiteWall".encode_utf16().collect();
            nid.szTip[..tip.len()].copy_from_slice(&tip);
            let mut t = Tray {
                hwnd,
                nid,
                icon_added: false,
            };
            if show_icon {
                t.add_icon();
            }
            Ok(t)
        }
    }

    pub fn add_icon(&mut self) {
        unsafe {
            self.icon_added = Shell_NotifyIconW(NIM_ADD, &self.nid).as_bool();
        }
    }

    pub fn set_tip(&mut self, s: &str) {
        let tip: Vec<u16> = s.encode_utf16().take(127).collect();
        self.nid.szTip = [0; 128];
        self.nid.szTip[..tip.len()].copy_from_slice(&tip);
        if self.icon_added {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &self.nid);
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            if self.icon_added {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.nid);
            }
            let _ = WTSUnRegisterSessionNotification(self.hwnd);
            let _ = DestroyIcon(self.nid.hIcon);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
