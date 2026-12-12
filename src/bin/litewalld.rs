//! LiteWall daemon (GUI subsystem: no console window).
#![windows_subsystem = "windows"]

use litewall::daemon::{Daemon, Options};
use windows::core::HSTRING;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn main() {
    litewall::log::init();
    let args: Vec<String> = std::env::args().collect();
    let no_tray = args.iter().any(|a| a == "--no-tray");
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // Never compete with games for CPU time.
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        let name = HSTRING::from(format!(
            "Local\\LiteWall-{}",
            litewall::ipc::pipe_name().replace('\\', "_")
        ));
        let _mutex = CreateMutexW(None, true, &name);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            litewall::log::warn("another litewalld instance is already running; exiting");
            return;
        }
        std::mem::forget(_mutex);
    }
    let opts = Options {
        tray: !no_tray,
        ignore_occlusion: args.iter().any(|a| a == "--ignore-occlusion"),
    };
    let mut restarts = 0;
    loop {
        match Daemon::new(&opts) {
            Ok(mut d) => {
                let restart = d.run();
                drop(d);
                if !restart {
                    break;
                }
                restarts += 1;
                if restarts > 5 {
                    litewall::log::error("too many renderer restarts; giving up");
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            Err(e) => {
                litewall::log::error(&format!("daemon init failed: {e}"));
                std::process::exit(1);
            }
        }
    }
}
