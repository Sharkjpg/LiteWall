//! LiteWall: ultra-lightweight native live wallpaper engine for Windows 11.
#![cfg(windows)]
#![allow(clippy::too_many_arguments)]

#[macro_use]
pub mod log;
pub mod compat;
pub mod config;
pub mod content;
pub mod daemon;
pub mod desktop;
pub mod gfx;
pub mod ipc;
pub mod loader;
pub mod media;
pub mod monitors;
pub mod occlusion;
pub mod smoke;
pub mod tray;
pub mod we;
pub mod web;
