//! Attaching render windows behind the desktop icons (the "WorkerW" technique).
//!
//! Sending the undocumented 0x052C message to Progman makes Explorer create a WorkerW
//! window that sits between the wallpaper and the icon layer (SHELLDLL_DefView).
//!  * Windows 11 24H2+ (build >= 26002): that WorkerW is a *child of Progman*, z-ordered
//!    below SHELLDLL_DefView. We parent our windows into it.
//!  * Older builds: it is a separate top-level WorkerW right after the one hosting
//!    SHELLDLL_DefView (found via EnumWindows).

use crate::occlusion::Rect;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const SURFACE_CLASS: PCWSTR = w!("LiteWallSurface");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// 24H2+: WorkerW is a child of Progman.
    ProgmanChild,
    /// Classic: WorkerW is a top-level sibling behind the icon WorkerW.
    TopLevel,
    /// Could not split the desktop; drawing into Progman directly (icons may be hidden).
    ProgmanFallback,
}

pub struct DesktopParent {
    pub hwnd: HWND,
    pub layout: Layout,
}

unsafe extern "system" fn find_defview_host(h: HWND, lp: LPARAM) -> BOOL {
    let out = &mut *(lp.0 as *mut HWND);
    if let Ok(dv) = FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), PCWSTR::null()) {
        if !dv.is_invalid() {
            // The WorkerW we want is the next top-level WorkerW after this window.
            if let Ok(ww) = FindWindowExW(None, Some(h), w!("WorkerW"), PCWSTR::null()) {
                *out = ww;
            }
        }
    }
    BOOL(1)
}

pub fn find_parent() -> Result<DesktopParent, String> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null())
            .map_err(|e| format!("Progman not found (is Explorer running?): {e}"))?;
        let mut res = 0usize;
        // Ask Explorer to spawn the wallpaper WorkerW (both known wParam variants).
        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0xD),
            LPARAM(0x1),
            SMTO_NORMAL,
            1000,
            Some(&mut res),
        );
        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0),
            LPARAM(0),
            SMTO_NORMAL,
            1000,
            Some(&mut res),
        );

        if let Ok(ww) = FindWindowExW(Some(progman), None, w!("WorkerW"), PCWSTR::null()) {
            if !ww.is_invalid() {
                return Ok(DesktopParent {
                    hwnd: ww,
                    layout: Layout::ProgmanChild,
                });
            }
        }
        let mut ww = HWND::default();
        let _ = EnumWindows(
            Some(find_defview_host),
            LPARAM(&mut ww as *mut HWND as isize),
        );
        if !ww.is_invalid() {
            return Ok(DesktopParent {
                hwnd: ww,
                layout: Layout::TopLevel,
            });
        }
        crate::warn!("WorkerW not found; falling back to Progman");
        Ok(DesktopParent {
            hwnd: progman,
            layout: Layout::ProgmanFallback,
        })
    }
}

unsafe extern "system" fn surface_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(h, &mut ps);
            let _ = EndPaint(h, &ps);
            crate::daemon::request_redraw_all();
            LRESULT(0)
        }
        WM_NCHITTEST => LRESULT(-1), // HTTRANSPARENT: never steal desktop input
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

pub fn register_class() -> Result<(), String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(surface_proc),
            hInstance: hinst.into(),
            lpszClassName: SURFACE_CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            let e = GetLastError();
            if e != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassExW: {e:?}"));
            }
        }
    }
    Ok(())
}

/// Create a child surface window covering `screen` (virtual-screen pixels) inside `parent`.
pub fn create_surface(parent: &DesktopParent, screen: Rect) -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let mut pts = [
            POINT {
                x: screen.left,
                y: screen.top,
            },
            POINT {
                x: screen.right,
                y: screen.bottom,
            },
        ];
        MapWindowPoints(None, Some(parent.hwnd), &mut pts);
        let (x, y) = (pts[0].x, pts[0].y);
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            SURFACE_CLASS,
            w!("LiteWall"),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            x,
            y,
            screen.width(),
            screen.height(),
            Some(parent.hwnd),
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW(surface): {e}"))?;
        // Above any sibling wallpaper windows (e.g. another wallpaper app), still below icons.
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        Ok(hwnd)
    }
}

pub fn destroy_surface(h: HWND) {
    unsafe {
        let _ = DestroyWindow(h);
    }
}

/// Ask Explorer to repaint the plain wallpaper after our windows are gone.
pub fn refresh_desktop(parent: HWND) {
    unsafe {
        let _ = RedrawWindow(
            Some(parent),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
    }
}
