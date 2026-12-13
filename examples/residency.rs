//! Windows only: measures dedicated GPU memory through Windows performance counters.
#![cfg_attr(not(windows), allow(unused))]
#[cfg(not(windows))]
fn main() {
    eprintln!("residency: Windows only");
}
#[cfg(windows)]
mod win {
    use litewall::{content::Content, gfx::Gfx, media::video::*};
    use std::{path::Path, process::Command, time::Instant};
    fn measure(label: &str) {
        let script = format!(
            r#"((Get-Counter "\GPU Process Memory(pid_{}_*)\Dedicated Usage" -ErrorAction Stop).CounterSamples | Measure-Object CookedValue -Sum).Sum/1MB"#,
            std::process::id()
        );
        let result = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .unwrap();
        println!(
            "{label}: {} {}",
            String::from_utf8_lossy(&result.stdout).trim(),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    pub fn main() {
        use windows::Win32::System::Com::*;
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let gfx = Gfx::new().unwrap();
        let mgr = DeviceManager::new(&gfx).unwrap();
        measure("device");
        let mut player =
            VideoPlayer::open(&mgr, Path::new("bench/media/h264_1440p60.mp4")).unwrap();
        measure("open");
        player.update(&gfx, Instant::now()).unwrap();
        measure("decoded without swapchain");
        player.set_playing(false, Instant::now());
        player.trim();
        gfx.trim();
        measure("trimmed");
        drop(player);
        drop(mgr);
        gfx.trim();
        measure("manager gone");
        drop(gfx);
        measure("device gone");
        unsafe { CoUninitialize() };
    }
}
#[cfg(windows)]
fn main() {
    win::main()
}
