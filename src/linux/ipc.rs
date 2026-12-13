//! CLI <-> daemon IPC over a Unix socket (Linux build). Same protocol as Windows: one JSON
//! request line, one JSON response line.
//!
//! Socket: `$LITEWALL_PIPE`, else `$XDG_RUNTIME_DIR/litewall.sock` (falling back to
//! `/tmp/litewall-<uid>.sock` when there is no runtime directory).

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn daemon_exe() -> PathBuf {
    let me = std::env::current_exe().unwrap();
    me.with_file_name("litewalld")
}

fn ping() -> bool {
    request(&json!({"cmd": "ping"})).is_ok()
}

pub fn start_daemon() -> Result<(), String> {
    if ping() {
        return Ok(());
    }
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(daemon_exe());
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // Own session: the daemon must outlive the terminal that started it.
        .process_group(0);
    cmd.spawn()
        .map_err(|e| format!("cannot start {}: {e}", daemon_exe().display()))?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
        if ping() {
            return Ok(());
        }
    }
    Err(format!(
        "daemon did not come up; see {}",
        crate::config::log_path().display()
    ))
}

pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("LITEWALL_PIPE") {
        return PathBuf::from(p);
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join("litewall.sock"),
        _ => PathBuf::from(format!("/tmp/litewall-{}.sock", unsafe { libc_getuid() })),
    }
}

/// Kept for parity with the Windows API (used in messages).
pub fn pipe_name() -> String {
    socket_path().display().to_string()
}

extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

/// Client side: send a request, return the parsed response. Err if the daemon isn't running.
pub fn request(req: &Value) -> std::io::Result<Value> {
    let mut s = UnixStream::connect(socket_path())?;
    s.set_read_timeout(Some(Duration::from_secs(60)))?;
    let mut line = serde_json::to_string(req).unwrap();
    line.push('\n');
    s.write_all(line.as_bytes())?;
    s.flush()?;
    let mut r = BufReader::new(s);
    let mut resp = String::new();
    r.read_line(&mut resp)?;
    serde_json::from_str(&resp).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Bind the daemon's socket. Fails if another daemon answers on it (single instance); a stale
/// socket file from a crashed daemon is replaced.
pub fn bind() -> std::io::Result<UnixListener> {
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "another litewalld is running",
        ));
    }
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path)?;
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    Ok(l)
}

/// Server side: spawn a thread that accepts connections forever and answers with `handler`.
pub fn serve<F>(listener: UnixListener, handler: F) -> std::io::Result<()>
where
    F: Fn(Value) -> Value + Send + 'static,
{
    std::thread::Builder::new()
        .name("litewall-ipc".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut s) = conn else { continue };
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let mut line = String::new();
                {
                    let mut r = BufReader::new(&s).take(1 << 20);
                    if r.read_line(&mut line).is_err() {
                        continue;
                    }
                }
                let resp = match serde_json::from_str::<Value>(&line) {
                    Ok(req) => handler(req),
                    Err(e) => json!({"ok": false, "msg": format!("bad request: {e}")}),
                };
                let mut out = serde_json::to_vec(&resp).unwrap();
                out.push(b'\n');
                let _ = s.write_all(&out);
            }
        })?;
    Ok(())
}

use std::io::Read as _;
