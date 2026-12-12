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

// A flip-model HWND cannot reliably mix DXGI and GDI. Paint a separate sibling
// until the first successful Present on the new device. All access is on the UI thread.
struct Bitmap {
    width: i32,
    height: i32,
    bytes: Vec<u8>,
    painted: bool,
}
thread_local! {
    static STILLS: std::cell::RefCell<std::collections::HashMap<isize, Bitmap>> = Default::default();
}
pub struct Still {
    hwnd: HWND,
}
impl Still {
    pub fn new(parent: &DesktopParent, rect: Rect, mut rgba: Vec<u8>) -> Result<Self, String> {
        let (w, h) = (rect.width(), rect.height());
        if w <= 0 || h <= 0 || rgba.len() != w as usize * h as usize * 4 {
            return Err("invalid still extent".into());
        }
        for p in rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        let hwnd = create_surface(parent, rect)?;
        STILLS.with(|s| {
            s.borrow_mut().insert(
                hwnd.0 as isize,
                Bitmap {
                    width: w,
                    height: h,
                    bytes: rgba,
                    painted: false,
                },
            )
        });
        let still = Self { hwnd };
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
            if !UpdateWindow(hwnd).as_bool()
                || !STILLS.with(|s| s.borrow()[&(hwnd.0 as isize)].painted)
            {
                return Err("paint paused wallpaper".into());
            }
        }
        Ok(still)
    }
    pub fn pixels(&self) -> Option<(u32, u32, Vec<u8>)> {
        STILLS.with(|s| {
            let all = s.borrow();
            let image = all.get(&(self.hwnd.0 as isize))?;
            let mut rgba = image.bytes.clone();
            for p in rgba.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
            }
            Some((image.width as u32, image.height as u32, rgba))
        })
    }
}
impl Drop for Still {
    fn drop(&mut self) {
        STILLS.with(|s| s.borrow_mut().remove(&(self.hwnd.0 as isize)));
        destroy_surface(self.hwnd);
    }
}
unsafe extern "system" fn surface_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let painted = STILLS.with(|stills| {
                let mut stills = stills.borrow_mut();
                let Some(Bitmap {
                    width,
                    height,
                    bytes,
                    painted,
                }) = stills.get_mut(&(h.0 as isize))
                else {
                    return false;
                };
                let mut info = BITMAPINFO::default();
                info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                info.bmiHeader.biWidth = *width;
                info.bmiHeader.biHeight = -*height;
                info.bmiHeader.biPlanes = 1;
                info.bmiHeader.biBitCount = 32;
                *painted = SetDIBitsToDevice(
                    dc,
                    0,
                    0,
                    *width as u32,
                    *height as u32,
                    0,
                    0,
                    0,
                    *height as u32,
                    bytes.as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                ) > 0;
                true
            });
            let _ = EndPaint(h, &ps);
            if !painted {
                crate::daemon::request_redraw_all();
            }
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
