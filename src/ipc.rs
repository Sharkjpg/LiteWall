//! CLI <-> daemon IPC over a local named pipe. One JSON request line, one JSON response line.

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};

use serde_json::json;
use std::time::{Duration, Instant};

fn daemon_exe() -> std::path::PathBuf {
    let me = std::env::current_exe().unwrap();
    me.with_file_name("litewalld.exe")
}

fn ping() -> bool {
    crate::ipc::request(&json!({"cmd": "ping"})).is_ok()
}

pub fn start_daemon() -> Result<(), String> {
    if ping() {
        return Ok(());
    }
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    std::process::Command::new(daemon_exe())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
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

pub fn pipe_name() -> String {
    std::env::var("LITEWALL_PIPE").unwrap_or_else(|_| r"\\.\pipe\litewall".to_string())
}

/// Client side: send a request, return the parsed response. Err if the daemon isn't running.
pub fn request(req: &Value) -> std::io::Result<Value> {
    let name = pipe_name();
    let mut last_err = None;
    for _ in 0..20 {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&name)
        {
            Ok(mut f) => {
                let mut line = serde_json::to_string(req).unwrap();
                line.push('\n');
                f.write_all(line.as_bytes())?;
                f.flush()?;
                let mut r = BufReader::new(f);
                let mut resp = String::new();
                r.read_line(&mut resp)?;
                return serde_json::from_str(&resp)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e));
            }
            Err(e) => {
                // ERROR_PIPE_BUSY (231): another client is mid-request; ERROR_FILE_NOT_FOUND (2)
                // can happen in the instant between two server instances. Retry briefly.
                if e.raw_os_error() == Some(231)
                    || (e.raw_os_error() == Some(2) && last_err.is_none())
                {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    last_err = Some(e);
                    continue;
                }
                return Err(e);
            }
        }
    }
    Err(last_err.unwrap())
}

/// Server side: spawn a thread that accepts connections forever and answers with `handler`.
#[cfg(windows)]
pub fn serve<F>(handler: F) -> std::io::Result<()>
where
    F: Fn(Value) -> Value + Send + 'static,
{
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{
        FlushFileBuffers, ReadFile, WriteFile, PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Pipes::*;

    let name = HSTRING::from(pipe_name());
    let create = move || unsafe {
        CreateNamedPipeW(
            &name,
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            None,
        )
    };
    let first = create();
    if first == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let first = first.0 as isize;
    std::thread::Builder::new()
        .name("litewall-ipc".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut next = windows::Win32::Foundation::HANDLE(first as *mut _);
            loop {
                let h = next;
                if h == INVALID_HANDLE_VALUE {
                    crate::error!("CreateNamedPipe failed: {:?}", unsafe { GetLastError() });
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    next = create();
                    continue;
                }
                let connected = unsafe { ConnectNamedPipe(h, None) }.is_ok()
                    || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
                // Have the next instance listening before we answer, so clients never see
                // "pipe not found" between requests.
                next = create();
                if connected {
                    let mut buf = Vec::with_capacity(1024);
                    let mut chunk = [0u8; 1024];
                    loop {
                        let mut n = 0u32;
                        if unsafe { ReadFile(h, Some(&mut chunk), Some(&mut n), None) }.is_err()
                            || n == 0
                        {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n as usize]);
                        if buf.contains(&b'\n') || buf.len() > 1 << 20 {
                            break;
                        }
                    }
                    let resp = match serde_json::from_slice::<Value>(
                        buf.split(|&b| b == b'\n').next().unwrap_or(&[]),
                    ) {
                        Ok(req) => handler(req),
                        Err(e) => {
                            serde_json::json!({"ok": false, "msg": format!("bad request: {e}")})
                        }
                    };
                    let mut out = serde_json::to_vec(&resp).unwrap();
                    out.push(b'\n');
                    let mut w = 0u32;
                    unsafe {
                        let _ = WriteFile(h, Some(&out), Some(&mut w), None);
                        let _ = FlushFileBuffers(h);
                        let _ = DisconnectNamedPipe(h);
                    }
                }
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        })?;
    Ok(())
}
