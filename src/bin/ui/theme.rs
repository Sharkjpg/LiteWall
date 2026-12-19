use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::{
    Graphics::Dwm::*,
    UI::Shell::{DefSubclassProc, SetWindowSubclass},
};

static DARK: AtomicBool = AtomicBool::new(false);
pub fn dark() -> bool {
    DARK.load(Ordering::Relaxed)
}
pub fn theme_path() -> PathBuf {
    litewall::config::config_path().with_extension("theme")
}
pub fn theme(h: HWND, on: bool) {
    DARK.store(on, Ordering::Relaxed);
    unsafe {
        let value = on as i32;
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &value as *const _ as _, 4);
        let _ = RedrawWindow(
            Some(h),
            None,
            None,
            RDW_ERASE | RDW_INVALIDATE | RDW_ALLCHILDREN,
        );
    }
}
pub const fn rgb(v: u32) -> COLORREF {
    COLORREF(v.swap_bytes() >> 8)
}
pub fn color(day: u32, night: u32) -> COLORREF {
    rgb(if dark() { night } else { day })
}
pub fn ink() -> COLORREF {
    color(0x22253e, 0xf1f2ff)
}
pub fn muted() -> COLORREF {
    color(0x586181, 0xb0b8d2)
}
pub fn accent() -> COLORREF {
    color(0x5944d5, 0xb6a8ff)
}
pub fn paper() -> COLORREF {
    color(0xf1f3fb, 0x121420)
}
pub fn panel() -> COLORREF {
    color(0xffffff, 0x1d2030)
}
pub fn solid() -> COLORREF {
    color(0x5944d5, 0x7054de)
}

pub unsafe fn rounded(dc: HDC, r: RECT, bg: COLORREF, radius: i32) {
    SetDCBrushColor(dc, bg);
    let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
    let pen = SelectObject(dc, GetStockObject(NULL_PEN));
    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(dc, pen);
    SelectObject(dc, brush);
}

pub unsafe fn style(h: HWND, id: i32) {
    if matches!(
        id,
        DISPLAY | FIT | IDLE | FPS | ORDER | EVERY | FKIND | FRATING | FRES | FTAG | FGRADE | FSORT
    ) {
        SendMessageW(
            h,
            CB_SETITEMHEIGHT,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(26)),
        );
        SendMessageW(h, CB_SETITEMHEIGHT, Some(WPARAM(0)), Some(LPARAM(26)));
    }
    let _ = SetWindowSubclass(h, Some(control_proc), 1, id as usize);
}

// Keep the native controls for accessible state, dropdown navigation and keyboard input.
unsafe extern "system" fn control_proc(
    h: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    id: usize,
) -> LRESULT {
    let id = id as i32;
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT | WM_PRINTCLIENT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = if msg == WM_PAINT {
                BeginPaint(h, &mut ps)
            } else {
                HDC(wp.0 as _)
            };
            let save = SaveDC(dc);
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            let font = SendMessageW(h, WM_GETFONT, None, None);
            SelectObject(dc, HGDIOBJ(font.0 as _));
            SetBkMode(dc, TRANSPARENT);
            let left = matches!(
                id,
                IDLE | ORDER | EVERY | FKIND | FRATING | FRES | FTAG | FGRADE | FSORT
            );
            let bg = if left { paper() } else { panel() };
            SetDCBrushColor(dc, bg);
            FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
            let enabled = IsWindowEnabled(h).as_bool();
            let focus = GetFocus() == h;
            let cy = r.bottom / 2;
            let mut text = [0u16; 180];
            let len = GetWindowTextW(h, &mut text) as usize;
            if matches!(id, WEB | AUTO | THEME | STARTUP) {
                let on = SendMessageW(h, BM_GETCHECK, None, None).0 == 1;
                let x = r.right - 42;
                if focus {
                    rounded(
                        dc,
                        RECT {
                            left: x - 2,
                            right: x + 42,
                            top: cy - 13,
                            bottom: cy + 13,
                        },
                        accent(),
                        26,
                    );
                }
                rounded(
                    dc,
                    RECT {
                        left: x,
                        right: x + 40,
                        top: cy - 11,
                        bottom: cy + 11,
                    },
                    if on {
                        solid()
                    } else {
                        color(0xb8bfd3, 0x505773)
                    },
                    22,
                );
                let k = x + if on { 21 } else { 3 };
                rounded(
                    dc,
                    RECT {
                        left: k,
                        right: k + 16,
                        top: cy - 8,
                        bottom: cy + 8,
                    },
                    rgb(0xffffff),
                    16,
                );
                r.right = x - 6;
            } else {
                rounded(
                    dc,
                    r,
                    if focus {
                        accent()
                    } else {
                        color(0xd9dcec, 0x3b415b)
                    },
                    13,
                );
                let _ = InflateRect(&mut r, -1, -1);
                rounded(
                    dc,
                    r,
                    if left {
                        panel()
                    } else {
                        color(0xf4f5fb, 0x292e43)
                    },
                    12,
                );
                let x = r.right - 17;
                let pen = CreatePen(PS_SOLID, 2, if enabled { accent() } else { muted() });
                let old = SelectObject(dc, pen.into());
                let _ = MoveToEx(dc, x - 4, cy - 2, None);
                let _ = LineTo(dc, x, cy + 2);
                let _ = LineTo(dc, x + 5, cy - 3);
                SelectObject(dc, old);
                let _ = DeleteObject(pen.into());
                r.left += 11;
                r.right -= 31;
            }
            SetTextColor(dc, if enabled { ink() } else { muted() });
            DrawTextW(
                dc,
                &mut text[..len],
                &mut r,
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            let _ = RestoreDC(dc, save);
            if msg == WM_PAINT {
                let _ = EndPaint(h, &ps);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    let result = DefSubclassProc(h, msg, wp, lp);
    if matches!(
        msg,
        WM_SETFOCUS
            | WM_KILLFOCUS
            | BM_SETCHECK
            | CB_SETCURSEL
            | WM_ENABLE
            | WM_LBUTTONUP
            | WM_KEYUP
            | CB_SHOWDROPDOWN
    ) {
        let _ = InvalidateRect(Some(h), None, false);
    }
    result
}
