//! Only metadata crosses the library scan. Windows owns the disk cache and
//! extracts thumbnails in a surrogate, never decoding wallpaper pixels here.
use litewall::{
    compat::{self, Cache, Grade, Item, Verdict},
    config::Config,
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Sender},
    thread,
};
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
            verdict: cache.verdict(&item),
            item,
        })
        .collect();
    entries.sort_by_cached_key(|e| (e.label.to_lowercase(), e.spec.to_lowercase()));
    entries.dedup_by(|a, b| a.spec.eq_ignore_ascii_case(&b.spec));
    entries
}

/// Re-read cached grades (written incrementally by a background `litewall compat`).
pub fn regrade(entries: &mut [Entry]) -> bool {
    let cache = Cache::load();
    let mut changed = false;
    for e in entries {
        let v = cache.verdict(&e.item);
        if v != e.verdict {
            e.verdict = v;
            changed = true;
        }
    }
    changed
}

/// Grade the next batch of unchecked items in a hidden low-priority process.
pub fn check_in_background() -> Option<std::process::Child> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe().ok()?;
    std::process::Command::new(exe.with_file_name("litewall.exe"))
        .args(["compat", "--missing", "--background"])
        .creation_flags(CREATE_NO_WINDOW)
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
