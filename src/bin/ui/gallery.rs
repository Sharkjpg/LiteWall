use super::*;
use std::{cell::RefCell, collections::HashMap};

pub const LOAD: u32 = WM_APP + 3;
pub const NAME: i32 = 117;
/// The library shows a GRID x GRID page of tiles.
pub const GRID: usize = 5;
pub const WIDTH: i32 = 164;
pub const ROW: u32 = 116;
/// Where the right-hand settings panel starts (the gallery is 15px in from the left).
pub const PANEL_X: i32 = 15 + WIDTH * GRID as i32 + 23;
pub fn grade_color(g: usize, text: bool) -> COLORREF {
    if text && dark() {
        return rgb(match g {
            0 => 0x60e6b5,
            1 => 0xffce73,
            2 => 0xff8797,
            _ => 0xb0b8d2,
        });
    }
    match g {
        0 => rgb(if text { 0x057755 } else { 0x10b981 }),
        1 => rgb(if text { 0x925200 } else { 0xf3a516 }),
        2 => rgb(if text { 0xb22848 } else { 0xe84a65 }),
        _ => muted(),
    }
}

pub struct Tile(pub isize);
impl Drop for Tile {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 as _));
            }
        }
    }
}
// WM_DRAWITEM is synchronous. Keep only paint data here, never borrow App from wnd.
thread_local! {pub static TILES:RefCell<HashMap<usize,Tile>>=RefCell::new(HashMap::new());}

unsafe fn fill(dc: HDC, r: RECT, c: COLORREF) {
    SetDCBrushColor(dc, c);
    FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
}
pub unsafe fn draw(d: &DRAWITEMSTRUCT) {
    let dc = d.hDC;
    let mut r = d.rcItem;
    SetBkMode(dc, TRANSPARENT);
    let selected = d.itemState.0 & ODS_SELECTED.0 != 0;
    let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
    if matches!(
        d.CtlID as i32,
        DISPLAY | FIT | FPS | IDLE | EVERY | ORDER | FKIND | FRATING | FRES | FTAG | FGRADE | FSORT
    ) {
        fill(dc, r, if selected { solid() } else { panel() });
        if d.itemID != u32::MAX {
            let idx = Some(WPARAM(d.itemID as usize));
            let len = SendMessageW(d.hwndItem, CB_GETLBTEXTLEN, idx, None).0;
            if len > 0 {
                let mut buf = vec![0u16; len as usize + 1];
                SendMessageW(
                    d.hwndItem,
                    CB_GETLBTEXT,
                    idx,
                    Some(LPARAM(buf.as_mut_ptr() as isize)),
                );
                r.left += 10;
                SetTextColor(dc, if selected { rgb(0xffffff) } else { ink() });
                DrawTextW(dc, &mut buf[..len as usize], &mut r, flags);
            }
        }
        return;
    }
    if d.CtlID != LIST as u32 {
        let primary = matches!(d.CtlID as i32, APPLY | START);
        let disabled = !IsWindowEnabled(d.hwndItem).as_bool();
        let bg = if disabled {
            color(0xe0e3ee, 0x30344a)
        } else if selected {
            rgb(0x332695)
        } else if primary {
            solid()
        } else {
            color(0xe5e4fc, 0x323050)
        };
        fill(
            dc,
            r,
            if matches!(d.CtlID as i32, APPLY | BROWSE | DETECT) {
                panel()
            } else {
                paper()
            },
        );
        rounded(dc, r, bg, 14);
        SetTextColor(
            dc,
            if disabled {
                muted()
            } else if primary || selected {
                rgb(0xffffff)
            } else {
                accent()
            },
        );
        let mut buf = [0; 64];
        let n = GetWindowTextW(d.hwndItem, &mut buf);
        DrawTextW(dc, &mut buf[..n as usize], &mut r, flags | DT_CENTER);
    } else {
        if d.itemID == u32::MAX {
            return;
        }
        let i = d.itemID as usize;
        fill(dc, r, paper());
        r.left += 5;
        r.right -= 5;
        r.top += 5;
        r.bottom -= 5;
        fill(dc, r, if selected { solid() } else { panel() });
        let x = r.left + 4;
        let y = r.top + 4;
        let (w, h) = (r.right - x - 4, ROW as i32 - 48);
        let photo = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        fill(dc, photo, color(0xdfe4f5, 0x292d42));
        TILES.with_borrow(|cache| match cache.get(&i) {
            None => {
                let _ = PostMessageW(GetParent(d.hwndItem).ok(), LOAD, WPARAM(i), LPARAM(0));
            }
            Some(Tile(0)) => {
                SetTextColor(dc, muted());
                DrawTextW(
                    dc,
                    &mut "No preview".encode_utf16().collect::<Vec<_>>(),
                    &mut photo.clone(),
                    flags | DT_CENTER,
                );
            }
            Some(tile) => {
                let image = HGDIOBJ(tile.0 as _);
                let mut bm = BITMAP::default();
                GetObjectW(
                    image,
                    std::mem::size_of::<BITMAP>() as i32,
                    Some(&mut bm as *mut _ as _),
                );
                if bm.bmWidth <= 0 || bm.bmHeight <= 0 {
                    return;
                }
                let sw = bm.bmWidth.min(bm.bmHeight * w / h).max(1);
                let sh = bm.bmHeight.min(bm.bmWidth * h / w).max(1);
                let src = CreateCompatibleDC(Some(dc));
                let old = SelectObject(src, image);
                SetStretchBltMode(dc, HALFTONE);
                let _ = SetBrushOrgEx(dc, 0, 0, None);
                let _ = StretchBlt(
                    dc,
                    x,
                    y,
                    w,
                    h,
                    Some(src),
                    (bm.bmWidth - sw) / 2,
                    (bm.bmHeight - sh) / 2,
                    sw,
                    sh,
                    SRCCOPY,
                );
                SelectObject(src, old);
                let _ = DeleteDC(src);
            }
        });
        POSITIONS.with_borrow(|positions| {
            if let Some(pos) = positions.get(&i) {
                let mut badge = RECT {
                    left: x + 5,
                    top: y + 5,
                    right: x + 40,
                    bottom: y + 29,
                };
                rounded(dc, badge, solid(), 12);
                SetTextColor(dc, rgb(0xffffff));
                DrawTextW(
                    dc,
                    &mut pos.to_string().encode_utf16().collect::<Vec<_>>(),
                    &mut badge,
                    flags | DT_CENTER,
                );
            }
        });
        r.top = y + h;
        let cy = (r.bottom + r.top) / 2;
        SetDCBrushColor(dc, grade_color(d.itemData, false));
        let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        let pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let _ = Ellipse(dc, x + 6, cy - 5, x + 17, cy + 6);
        SelectObject(dc, pen);
        SelectObject(dc, brush);
        let list = Window(GetParent(d.hwndItem).unwrap_or_default());
        let len = list.msg(LIST, LB_GETTEXTLEN, i, 0);
        if len > 0 {
            let mut buf = vec![0; len as usize + 1];
            list.msg(LIST, LB_GETTEXT, i, buf.as_mut_ptr() as isize);
            r.left = x + 24;
            r.right -= 7;
            SetTextColor(dc, if selected { rgb(0xffffff) } else { ink() });
            DrawTextW(dc, &mut buf[..len as usize], &mut r, flags);
        }
    }
    if d.itemState.0 & ODS_FOCUS.0 != 0 {
        let _ = DrawFocusRect(dc, &d.rcItem);
    }
}

thread_local! {pub static POSITIONS:RefCell<HashMap<usize,usize>>=RefCell::new(HashMap::new());}
