#[cfg(windows)]
pub mod image;
#[cfg(windows)]
pub mod video;

#[cfg(target_os = "linux")]
#[path = "../linux/media/image.rs"]
pub mod image;
#[cfg(target_os = "linux")]
#[path = "../linux/media/mpv.rs"]
mod mpv;
#[cfg(target_os = "linux")]
#[path = "../linux/media/video.rs"]
pub mod video;
