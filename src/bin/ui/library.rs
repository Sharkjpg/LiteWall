//! Only metadata crosses the library scan. Windows owns the disk cache and
//! extracts thumbnails in a surrogate, never decoding wallpaper pixels here.
//! On Linux previews come from the freedesktop thumbnail cache, or are
//! decoded and shrunk on a worker thread (images only).
use litewall::{
    compat::{self, Cache, Grade, Item, Verdict},
    config::Config,
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Sender},
    thread,
};
#[cfg(windows)]
use windows::{
    core::HSTRING,
    Win32::{System::Com::*, UI::Shell::*},
};

pub struct Entry {
    pub label: String,
    pub spec: String,
    pub preview: Option<PathBuf>,
    pub item: Item,
    pub verdict: Verdict,
}

impl Entry {
    pub fn grade(&self) -> Grade {
        self.verdict.grade
    }
}

pub fn scan() -> Vec<Entry> {
    let cfg = Config::load();
    let cache = Cache::load();
    let mut entries: Vec<Entry> = compat::items(&cfg)
        .into_iter()
        .map(|item| Entry {
            label: if item.kind == "file" {
                item.title.clone()
            } else {
                format!("{}   ·   {}", item.title, item.kind)
            },
            spec: item.spec.clone(),
            preview: item.preview.clone(),
            // A check from an earlier window may still be running; the checker settles these.
            verdict: cache.verdict_during(&item, true),
            item,
        })
        .collect();
    entries.sort_by_cached_key(|e| (e.label.to_lowercase(), e.spec.to_lowercase()));
    entries.dedup_by(|a, b| a.spec.eq_ignore_ascii_case(&b.spec));
    entries
}

/// Re-read cached grades (written incrementally by a background `litewall compat`).
/// `checking`: the checker is still running, so a probe in progress is not a crash yet.
pub fn regrade(entries: &mut [Entry], checking: bool) -> bool {
    let cache = Cache::load();
    let mut changed = false;
    for e in entries {
        let v = cache.verdict_during(&e.item, checking);
        if v != e.verdict {
            e.verdict = v;
            changed = true;
        }
    }
    changed
}

/// Grade every unchecked item in a hidden low-priority process that keeps going after
/// the UI closes (it runs short batches itself).
pub fn check_in_background() -> Option<std::process::Child> {
    let exe = std::env::current_exe().ok()?;
    let mut cmd = std::process::Command::new(exe.with_file_name(if cfg!(windows) {
        "litewall.exe"
    } else {
        "litewall"
    }));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args(["compat", "--until-done"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()
}

pub fn cache_stamp() -> Option<std::time::SystemTime> {
    std::fs::metadata(compat::cache_path())
        .ok()?
        .modified()
        .ok()
}

#[cfg(windows)]
unsafe fn thumbnail(cache: &IThumbnailCache, path: &Path) -> Option<isize> {
    let file: IShellItem =
        SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
    let mut shared = None;
    cache
        .GetThumbnail(
            &file,
            224,
            WTS_SCALETOREQUESTEDSIZE | WTS_REQUIRESURROGATE,
            Some(&mut shared),
            None,
            None,
        )
        .ok()?;
    Some(shared?.Detach().ok()?.0 as isize)
}

#[cfg(windows)]
pub fn previews(notify: impl Fn(usize, isize) + Send + 'static) -> Sender<(usize, PathBuf)> {
    let (tx, rx) = mpsc::channel::<(usize, PathBuf)>();
    thread::spawn(move || unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return;
        }
        if let Ok(cache) =
            CoCreateInstance::<_, IThumbnailCache>(&LocalThumbnailCache, None, CLSCTX_INPROC_SERVER)
        {
            while let Ok(first) = rx.recv() {
                let (id, path) = rx.try_iter().last().unwrap_or(first);
                notify(id, thumbnail(&cache, &path).unwrap_or_default());
            }
        }
        CoUninitialize();
    });
    tx
}

/// A decoded preview, RGBA8, at most `THUMB_W` x `THUMB_H`.
#[cfg(not(windows))]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[cfg(not(windows))]
pub const THUMB_W: u32 = 232;
#[cfg(not(windows))]
pub const THUMB_H: u32 = 196;

/// Where the freedesktop thumbnail spec keeps a file's thumbnail, if a file
/// manager already made one (this is how videos get a preview).
#[cfg(not(windows))]
fn cached_thumbnail(path: &Path) -> Option<PathBuf> {
    let abs = std::fs::canonicalize(path).ok()?;
    let mut uri = String::from("file://");
    for b in abs.as_os_str().as_encoded_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                uri.push(*b as char)
            }
            _ => uri.push_str(&format!("%{b:02X}")),
        }
    }
    let name = format!("{:x}.png", md5::compute(uri.as_bytes()));
    let base = litewall::config::xdg_dir("XDG_CACHE_HOME", ".cache").join("thumbnails");
    ["x-large", "large", "normal"]
        .iter()
        .map(|size| base.join(size).join(&name))
        .find(|p| p.is_file())
}

#[cfg(not(windows))]
fn thumbnail(path: &Path) -> Option<Thumb> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let source = if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
    ) {
        path.to_path_buf()
    } else {
        cached_thumbnail(path)?
    };
    let mut reader = image::ImageReader::open(&source)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let img = reader.decode().ok()?.thumbnail(THUMB_W, THUMB_H).to_rgba8();
    Some(Thumb {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    })
}

/// Decode previews on one worker thread; only the newest request is served.
#[cfg(not(windows))]
pub fn previews(
    notify: impl Fn(usize, Option<Thumb>) + Send + 'static,
) -> Sender<(usize, PathBuf)> {
    let (tx, rx) = mpsc::channel::<(usize, PathBuf)>();
    thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let (id, path) = rx.try_iter().last().unwrap_or(first);
            notify(id, thumbnail(&path));
        }
    });
    tx
}
