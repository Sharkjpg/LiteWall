//! Tiny append-only logger (no dependencies). Daemon has no console, so everything goes
//! to %LOCALAPPDATA%\LiteWall\litewall.log (and stderr when attached).

use std::io::Write;
use std::sync::Mutex;

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

pub fn init() {
    let p = crate::config::log_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    // Keep the log bounded: rotate at 2 MB.
    if std::fs::metadata(&p)
        .map(|m| m.len() > 2 << 20)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(&p, p.with_extension("log.old"));
    }
    if let Ok(f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    {
        *LOG.lock().unwrap() = Some(f);
    }
}

fn stamp() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let s = d.as_secs();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        (s / 3600) % 24,
        (s / 60) % 60,
        s % 60,
        d.subsec_millis()
    )
}

pub fn write(level: &str, msg: &str) {
    let line = format!("{} [{level}] {msg}\n", stamp());
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }
    let _ = std::io::stderr().write_all(line.as_bytes());
}

pub fn info(msg: &str) {
    write("INFO", msg)
}
pub fn warn(msg: &str) {
    write("WARN", msg)
}
pub fn error(msg: &str) {
    write("ERROR", msg)
}

#[macro_export]
macro_rules! info { ($($t:tt)*) => { $crate::log::info(&format!($($t)*)) } }
#[macro_export]
macro_rules! warn { ($($t:tt)*) => { $crate::log::warn(&format!($($t)*)) } }
#[macro_export]
macro_rules! error { ($($t:tt)*) => { $crate::log::error(&format!($($t)*)) } }
