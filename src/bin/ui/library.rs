//! Only metadata crosses the library scan. Windows owns the disk cache and
//! extracts thumbnails in a surrogate, never decoding wallpaper pixels here.
use litewall::{
    config::Config,
    media::{image::is_image_path, video::is_video_path},
    we::{
        project::{Index, Support},
        steam,
    },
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
}

pub fn scan() -> Vec<Entry> {
    let cfg = Config::load();
    let discovery = steam::discover(&cfg);
    let mut entries = Vec::new();
    for p in Index::build(&discovery).presets {
        if matches!(p.support(), Support::No(_)) {
            continue;
        }
        let preview = p.preview.clone().or_else(|| {
            p.entry_path()
                .filter(|p| is_image_path(p) || is_video_path(p))
        });
        entries.push(Entry {
            label: format!("{}   ·   {}", p.title, p.kind.as_str()),
            spec: p.dir.to_string_lossy().into_owned(),
            preview,
        });
    }
    let mut files: Vec<_> = discovery
        .local_dirs
        .iter()
        .filter_map(|p| std::fs::read_dir(p).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    files.extend(cfg.monitors.values().map(|a| PathBuf::from(&a.path)));
    for path in files {
        if !(is_image_path(&path) || is_video_path(&path)) || !path.is_file() {
            continue;
        }
        let Ok(path) = std::path::absolute(path) else {
            continue;
        };
        entries.push(Entry {
            label: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            spec: path.to_string_lossy().into_owned(),
            preview: Some(path),
        });
    }
    entries.sort_by_cached_key(|e| (e.label.to_lowercase(), e.spec.to_lowercase()));
    entries.dedup_by(|a, b| a.spec.eq_ignore_ascii_case(&b.spec));
    entries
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
