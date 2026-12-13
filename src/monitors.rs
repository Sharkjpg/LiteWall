//! Monitor enumeration (mixed resolution / refresh rate / orientation aware).

use crate::occlusion::Rect;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// GDI device name, e.g. `\\.\DISPLAY2`. Stable key used in the config file.
    pub device: String,
    pub rect: Rect,
    pub work: Rect,
    pub primary: bool,
    pub refresh_hz: u32,
    pub hmonitor: isize,
}

impl Monitor {
    /// Short name without the `\\.\` prefix.
    pub fn short_name(&self) -> &str {
        self.device.trim_start_matches(r"\\.\")
    }
}

/// Resolve a user-supplied monitor selector against the (sorted) monitor list.
/// Accepts 1-based index, `primary`, `all`, or a device name (`DISPLAY2` / `\\.\DISPLAY2`).
pub fn resolve_selector(monitors: &[Monitor], sel: &str) -> Result<Vec<usize>, String> {
    let s = sel.trim();
    if s.eq_ignore_ascii_case("all") || s == "*" {
        return Ok((0..monitors.len()).collect());
    }
    if s.eq_ignore_ascii_case("primary") {
        return monitors
            .iter()
            .position(|m| m.primary)
            .map(|i| vec![i])
            .ok_or_else(|| "no primary monitor".into());
    }
    if let Ok(n) = s.parse::<usize>() {
        if n >= 1 && n <= monitors.len() {
            return Ok(vec![n - 1]);
        }
        return Err(format!(
            "monitor index {n} out of range 1..={}",
            monitors.len()
        ));
    }
    let want = s.trim_start_matches(r"\\.\").to_ascii_uppercase();
    monitors
        .iter()
        .position(|m| m.short_name().eq_ignore_ascii_case(&want))
        .map(|i| vec![i])
        .ok_or_else(|| {
            format!(
                "unknown monitor '{s}' (use 1..={}, primary, all, or {NAME_HINT})",
                monitors.len()
            )
        })
}

#[cfg(windows)]
const NAME_HINT: &str = "DISPLAYn";
#[cfg(not(windows))]
const NAME_HINT: &str = "an output name";

/// Sort left-to-right, then top-to-bottom, so indices match physical layout.
pub fn sort_monitors(m: &mut [Monitor]) {
    m.sort_by_key(|m| (m.rect.left, m.rect.top));
}

#[cfg(windows)]
pub fn enumerate() -> Vec<Monitor> {
    use windows::core::{BOOL, PCWSTR};
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::*;

    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<Monitor>);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            let len = mi
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(mi.szDevice.len());
            let device = String::from_utf16_lossy(&mi.szDevice[..len]);
            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let refresh = if EnumDisplaySettingsW(
                PCWSTR(mi.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
            )
            .as_bool()
            {
                dm.dmDisplayFrequency
            } else {
                60
            };
            let r = mi.monitorInfo.rcMonitor;
            let w = mi.monitorInfo.rcWork;
            out.push(Monitor {
                device,
                rect: Rect::new(r.left, r.top, r.right, r.bottom),
                work: Rect::new(w.left, w.top, w.right, w.bottom),
                primary: mi.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
                refresh_hz: refresh.max(1),
                hmonitor: h.0 as isize,
            });
        }
        BOOL(1)
    }
    let mut v: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    sort_monitors(&mut v);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    fn m(dev: &str, l: i32, primary: bool) -> Monitor {
        Monitor {
            device: format!(r"\\.\{dev}"),
            rect: Rect::new(l, 0, l + 100, 100),
            work: Rect::new(l, 0, l + 100, 90),
            primary,
            refresh_hz: 60,
            hmonitor: 0,
        }
    }
    #[test]
    fn selectors() {
        let mut v = vec![
            m("DISPLAY2", 0, true),
            m("DISPLAY1", -1920, false),
            m("DISPLAY3", 2560, false),
        ];
        sort_monitors(&mut v);
        assert_eq!(v[0].short_name(), "DISPLAY1");
        assert_eq!(resolve_selector(&v, "1").unwrap(), vec![0]);
        assert_eq!(resolve_selector(&v, "primary").unwrap(), vec![1]);
        assert_eq!(resolve_selector(&v, "display3").unwrap(), vec![2]);
        assert_eq!(resolve_selector(&v, r"\\.\DISPLAY3").unwrap(), vec![2]);
        assert_eq!(resolve_selector(&v, "all").unwrap(), vec![0, 1, 2]);
        assert!(resolve_selector(&v, "4").is_err());
        assert!(resolve_selector(&v, "0").is_err());
        assert!(resolve_selector(&v, "bogus").is_err());
    }
}
