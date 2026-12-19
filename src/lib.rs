//! LiteWall: ultra-lightweight native live wallpaper engine.
//!
//! Windows 11: Win32 + Direct3D 11 + Media Foundation (+ WebView2).
//! Linux: X11 / Wayland (wlr-layer-shell) + OpenGL 3.3 via EGL + libmpv. The Linux
//! platform modules live under `src/linux/` and keep the module names and public APIs of their
//! Windows counterparts, so the platform-neutral modules below compile unchanged on both.
#![cfg(any(windows, target_os = "linux"))]
#![allow(clippy::too_many_arguments)]

#[macro_use]
pub mod log;
pub mod compat;
pub mod config;
pub mod content;
pub mod loader;
pub mod media;
pub mod monitors;
pub mod occlusion;
pub mod search;
pub mod smoke;
pub mod vram;
pub mod we;

#[cfg(windows)]
pub mod daemon;
#[cfg(windows)]
pub mod desktop;
#[cfg(windows)]
pub mod gfx;
#[cfg(windows)]
pub mod ipc;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod web;

#[cfg(target_os = "linux")]
#[path = "linux/daemon.rs"]
pub mod daemon;
#[cfg(target_os = "linux")]
#[path = "linux/desktop/mod.rs"]
pub mod desktop;
#[cfg(target_os = "linux")]
#[path = "linux/gfx/mod.rs"]
pub mod gfx;
#[cfg(target_os = "linux")]
#[path = "linux/ipc.rs"]
pub mod ipc;
#[cfg(target_os = "linux")]
#[path = "linux/tray.rs"]
pub mod tray;
#[cfg(target_os = "linux")]
#[path = "linux/web.rs"]
pub mod web;
