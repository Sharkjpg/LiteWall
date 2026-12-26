//! The wallpaper browser as a GTK 4 window, laid out like the Win32 controller: a 5-wide
//! gallery of previews with compatibility dots and playlist numbers, Wallpaper Engine tag
//! search, the playlist editor below it and the settings panel on the right. All UI state
//! lives on the GTK main loop; worker threads (library scan, IPC requests, preview decoding)
//! report back over a channel.
use super::library;
use gtk4::{self as gtk, gdk, glib, pango, prelude::*};
use litewall::{
    compat::Grade,
    // `Config` supplies saved settings and playlists; `Playlist` is the type of each editor draft.
    config::{Config, Playlist},
    daemon,
    ipc,
    search::{self, Filter, Sort},
};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    rc::Rc,
    sync::mpsc::Sender,
    thread,
    time::{Duration, Instant},
};

const RATES: [u64; 8] = [0, 15, 24, 30, 48, 60, 90, 120];
const FITS: [&str; 3] = ["Cover", "Contain", "Stretch"];
const HELP: &str = "Select a wallpaper. Enter to apply  ·  type to search  ·  Esc to close";
/// The gallery is GRID tiles wide (and shows GRID rows at the default window size).
const GRID: u32 = 5;
const TILE_W: i32 = 164;
const TILE_H: i32 = 122;
const PHOTO_W: i32 = 148;
const PHOTO_H: i32 = 80;
/// Decoded gallery tiles kept in memory.
const TILE_CACHE: usize = 400;
const TIMES: [(u64, &str); 11] = [
    (5, "5 sec"),
    (15, "15 sec"),
    (30, "30 sec"),
    (60, "1 min"),
    (300, "5 min"),
    (600, "10 min"),
    (900, "15 min"),
    (1800, "30 min"),
    (3600, "1 hour"),
    (21600, "6 hours"),
    (86400, "1 day"),
];
const GRADES: [(Option<Grade>, &str); 5] = [
    (None, "Any compatibility"),
    (Some(Grade::Green), "Works (green)"),
    (Some(Grade::Yellow), "Works with issues"),
    (Some(Grade::Red), "Won't work (red)"),
    (Some(Grade::Unknown), "Not checked yet"),
];

/// The Win32 controller's palette (see theme.rs), as CSS.
fn css(dark: bool) -> String {
    let c = |day: &'static str, night: &'static str| if dark { night } else { day };
    let (ink, muted, accent, paper, panel, solid) = (
        c("#22253e", "#f1f2ff"),
        c("#586181", "#b0b8d2"),
        c("#5944d5", "#b6a8ff"),
        c("#f1f3fb", "#121420"),
        c("#ffffff", "#1d2030"),
        c("#5944d5", "#7054de"),
    );
    let (button, hover, disabled, photo, border) = (
        c("#e5e4fc", "#323050"),
        c("#d6d3fb", "#3d3a63"),
        c("#e0e3ee", "#30344a"),
        c("#dfe4f5", "#292d42"),
        c("#d5d9ea", "#34384f"),
    );
    let (green, yellow, red) = (
        c("#057755", "#60e6b5"),
        c("#925200", "#ffce73"),
        c("#b22848", "#ff8797"),
    );
    format!(
        r#"
window.litewall {{ background: {paper}; color: {ink}; }}
.litewall .paper {{ background: {paper}; }}
.litewall .panel {{ background: {panel}; }}
.litewall label {{ color: {ink}; }}
.litewall .brand {{ color: {accent}; font-size: 21pt; font-weight: 700; }}
.litewall .heading {{ font-size: 14pt; font-weight: 600; }}
.litewall .title {{ font-size: 13pt; font-weight: 600; }}
.litewall label.muted, .litewall .muted label {{ color: {muted}; }}
.litewall label.g0 {{ color: {green}; }}
.litewall label.g1 {{ color: {yellow}; }}
.litewall label.g2 {{ color: {red}; }}
.litewall button.pill {{
  background: {button}; background-image: none; color: {accent}; border: none;
  box-shadow: none; border-radius: 14px; min-height: 30px; padding: 0 14px; font-weight: 600;
}}
.litewall button.pill label {{ color: {accent}; }}
.litewall button.pill:hover {{ background: {hover}; }}
.litewall button.pill:active {{ background: #332695; }}
.litewall button.pill:disabled {{ background: {disabled}; }}
.litewall button.pill:disabled label {{ color: {muted}; }}
.litewall button.primary {{ background: {solid}; }}
.litewall button.primary label {{ color: #ffffff; }}
.litewall button.primary:hover {{ background: #4a37c0; }}
.litewall button.big {{ min-height: 46px; border-radius: 16px; font-size: 13pt; }}
.litewall dropdown > button, .litewall entry {{
  background: {panel}; background-image: none; color: {ink}; border: 1px solid {border};
  border-radius: 9px; box-shadow: none; min-height: 28px; padding-top: 0; padding-bottom: 0;
}}
.litewall dropdown > button {{ padding-left: 8px; padding-right: 6px; }}
.litewall dropdown > button label, .litewall entry text {{ color: {ink}; }}
.litewall entry image {{ color: {muted}; }}
.litewall popover contents, .litewall popover arrow {{ background: {panel}; color: {ink}; }}
.litewall popover listview {{ background: {panel}; }}
.litewall popover listview > row:selected {{ background: {solid}; }}
.litewall popover listview > row:selected label {{ color: #ffffff; }}
.litewall checkbutton label {{ color: {ink}; }}
.litewall checkbutton check {{ border-color: {border}; background: {panel}; background-image: none; }}
.litewall checkbutton check:checked {{ background: {solid}; color: #ffffff; border-color: {solid}; }}
.litewall scrolledwindow, .litewall gridview {{ background: transparent; }}
.litewall gridview > child {{ padding: 0; margin: 0; background: transparent; border-radius: 10px; }}
.litewall gridview > child:focus-visible {{ outline: 2px solid {accent}; outline-offset: -2px; }}
.litewall .tile {{ background: {panel}; border-radius: 10px; margin: 4px; padding: 4px; }}
.litewall gridview > child:selected .tile {{ background: {solid}; }}
.litewall gridview > child:selected .tile label.name {{ color: #ffffff; }}
.litewall .photo {{ background: {photo}; border-radius: 6px; }}
.litewall .badge {{ background: {solid}; color: #ffffff; border-radius: 11px; padding: 1px 9px;
  margin: 5px; font-weight: 700; }}
.litewall .preview {{ background: {photo}; border-radius: 10px; }}
"#
    )
}

fn dot_color(g: usize) -> &'static str {
    match g {
        0 => "#10b981",
        1 => "#f3a516",
        2 => "#e84a65",
        _ => "#969cb4",
    }
}

fn theme_path() -> PathBuf {
    // Shared with the Windows UI.
    litewall::config::config_path().with_extension("theme")
}

/// Start the renderer at login: the XDG autostart entry `dist/linux/install.sh` installs.
mod autostart {
    use std::path::PathBuf;

    fn path() -> PathBuf {
        litewall::config::xdg_dir("XDG_CONFIG_HOME", ".config")
            .join("autostart")
            .join("litewalld.desktop")
    }

    pub fn enabled() -> bool {
        std::fs::read_to_string(path()).is_ok_and(|s| {
            !s.lines().any(|l| {
                let l = l.replace(' ', "").to_ascii_lowercase();
                l == "hidden=true" || l == "x-gnome-autostart-enabled=false"
            })
        })
    }

    pub fn set(on: bool) -> std::io::Result<()> {
        let p = path();
        if !on {
            return match std::fs::remove_file(&p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let exe = std::env::current_exe()?.with_file_name("litewalld");
        let exe = exe.to_string_lossy();
        let exec = if exe.contains([' ', '"', '\\']) {
            format!("\"{}\"", exe.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            exe.into_owned()
        };
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(
            &p,
            format!(
                "[Desktop Entry]\nType=Application\nName=LiteWall\nComment=Lightweight live wallpapers\n\
                 Exec={exec}\nIcon=preferences-desktop-wallpaper\nTerminal=false\nNoDisplay=true\n\
                 X-GNOME-Autostart-enabled=true\n"
            ),
        )
    }
}

enum Event {
    Library(Vec<library::Entry>),
    Tile(usize, Option<library::Thumb>),
    Preview(usize, Option<library::Thumb>),
    Reply(String, Result<Value, String>),
    /// Where wallpapers are read from; `true` when the user just changed it.
    Folder(Result<String, String>, bool),
    /// The requested `pause_on_battery` value and the reply to it.
    Battery(bool, Result<Value, String>),
}

#[derive(Clone)]
struct Inbox(async_channel::Sender<Event>);
impl Inbox {
    fn post(&self, e: Event) {
        let _ = self.0.send_blocking(e);
    }
}

fn texture(t: library::Thumb) -> gdk::Texture {
    let stride = t.width as usize * 4;
    gdk::MemoryTexture::new(
        t.width as i32,
        t.height as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(t.rgba),
        stride,
    )
    .upcast()
}

/// What the gallery tiles draw from. Shared with the list factory, which must not borrow
/// the whole app (it runs while the app changes the model).
#[derive(Default)]
struct Gallery {
    entries: Vec<library::Entry>,
    /// Gallery position -> entry index.
    view: Vec<usize>,
    /// Entry index -> decoded tile (`None`: there is no preview).
    tiles: HashMap<usize, Option<gdk::Texture>>,
    /// Entries already sent to the tile worker.
    asked: std::collections::HashSet<usize>,
    /// Playlist position of each spec in the edited playlist (shown as a badge).
    positions: HashMap<String, usize>,
    /// Bound tile widgets by entry index, to repaint them in place.
    bound: HashMap<usize, Vec<glib::WeakRef<gtk::Box>>>,
    loader: Option<Sender<(usize, PathBuf)>>,
}

struct TileParts {
    photo: gtk::Picture,
    none: gtk::Label,
    badge: gtk::Label,
    dot: gtk::Label,
    name: gtk::Label,
}

fn tile_widget() -> gtk::Box {
    let photo = gtk::Picture::new();
    photo.set_can_shrink(true);
    photo.set_keep_aspect_ratio(false);
    photo.set_size_request(PHOTO_W, PHOTO_H);
    photo.add_css_class("photo");
    let none = gtk::Label::new(Some("No preview"));
    none.add_css_class("muted");
    let badge = gtk::Label::new(None);
    badge.add_css_class("badge");
    badge.set_halign(gtk::Align::Start);
    badge.set_valign(gtk::Align::Start);
    let over = gtk::Overlay::new();
    over.set_child(Some(&photo));
    over.add_overlay(&none);
    over.add_overlay(&badge);
    let dot = gtk::Label::new(None);
    let name = gtk::Label::new(None);
    name.add_css_class("name");
    name.set_xalign(0.0);
    name.set_hexpand(true);
    name.set_ellipsize(pango::EllipsizeMode::End);
    name.set_max_width_chars(1);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.set_margin_start(4);
    row.set_margin_end(2);
    row.set_margin_top(3);
    row.append(&dot);
    row.append(&name);
    let tile = gtk::Box::new(gtk::Orientation::Vertical, 0);
    tile.add_css_class("tile");
    tile.set_size_request(TILE_W - 8, TILE_H - 8);
    tile.append(&over);
    tile.append(&row);
    tile
}

fn tile_parts(tile: &gtk::Box) -> Option<TileParts> {
    let over = tile.first_child().and_downcast::<gtk::Overlay>()?;
    let photo = over.child().and_downcast::<gtk::Picture>()?;
    let none = photo.next_sibling().and_downcast::<gtk::Label>()?;
    let badge = none.next_sibling().and_downcast::<gtk::Label>()?;
    let row = over.next_sibling().and_downcast::<gtk::Box>()?;
    let dot = row.first_child().and_downcast::<gtk::Label>()?;
    let name = dot.next_sibling().and_downcast::<gtk::Label>()?;
    Some(TileParts {
        photo,
        none,
        badge,
        dot,
        name,
    })
}

impl Gallery {
    /// Draw entry `i` into a tile, asking the worker for its preview when needed.
    fn paint(&mut self, tile: &gtk::Box, i: usize) {
        let Some(p) = tile_parts(tile) else {
            return;
        };
        let Some(e) = self.entries.get(i) else {
            p.name.set_text("");
            return;
        };
        p.name.set_text(&e.item.title);
        tile.set_tooltip_text(Some(&format!("{}\n{}", e.item.title, library::describe(e))));
        p.dot.set_markup(&format!(
            "<span foreground='{}'>●</span>",
            dot_color(e.grade() as usize)
        ));
        match self.positions.get(&e.spec) {
            Some(n) => {
                p.badge.set_text(&n.to_string());
                p.badge.set_visible(true);
            }
            None => p.badge.set_visible(false),
        }
        match self.tiles.get(&i) {
            Some(Some(tex)) => {
                p.photo.set_paintable(Some(tex));
                p.none.set_visible(false);
            }
            Some(None) => {
                p.photo.set_paintable(None::<&gdk::Paintable>);
                p.none.set_visible(true);
            }
            None => {
                p.photo.set_paintable(None::<&gdk::Paintable>);
                p.none.set_visible(false);
                match (&e.preview, &self.loader) {
                    (Some(path), Some(tx)) => {
                        if self.asked.insert(i) {
                            let _ = tx.send((i, path.clone()));
                        }
                    }
                    _ => {
                        self.tiles.insert(i, None);
                        p.none.set_visible(true);
                    }
                }
            }
        }
    }

    /// Repaint every bound tile of entry `i` (or all with `None`).
    fn repaint(&mut self, which: Option<usize>) {
        let keys: Vec<usize> = match which {
            Some(i) => vec![i],
            None => self.bound.keys().copied().collect(),
        };
        for i in keys {
            let tiles: Vec<gtk::Box> = self
                .bound
                .get(&i)
                .map(|v| v.iter().filter_map(|w| w.upgrade()).collect())
                .unwrap_or_default();
            for t in tiles {
                self.paint(&t, i);
            }
        }
    }

    fn store_tile(&mut self, i: usize, tex: Option<gdk::Texture>) {
        if self.tiles.len() >= TILE_CACHE {
            // Keep what is on screen, drop the rest.
            let keep: std::collections::HashSet<usize> = self.bound.keys().copied().collect();
            self.tiles.retain(|k, _| keep.contains(k));
            self.asked.retain(|k| keep.contains(k));
        }
        self.tiles.insert(i, tex);
    }
}

struct Ui {
    window: gtk::ApplicationWindow,
    stats: gtk::Label,
    search: gtk::SearchEntry,
    kind: gtk::DropDown,
    rating: gtk::DropDown,
    resolution: gtk::DropDown,
    tag: gtk::DropDown,
    grade: gtk::DropDown,
    sort: gtk::DropDown,
    model: gtk::StringList,
    selection: gtk::SingleSelection,
    scroll: gtk::ScrolledWindow,
    name: gtk::Label,
    preview: gtk::Picture,
    no_preview: gtk::Label,
    compat: gtk::Label,
    meta: gtk::Label,
    display: gtk::DropDown,
    displays: gtk::StringList,
    fit: gtk::DropDown,
    fps: gtk::DropDown,
    fps_model: gtk::StringList,
    auto: gtk::CheckButton,
    dark: gtk::CheckButton,
    startup: gtk::CheckButton,
    battery: gtk::CheckButton,
    folder: gtk::Label,
    browse: gtk::Button,
    detect: gtk::Button,
    current: gtk::Label,
    apply: gtk::Button,
    summary: gtk::Label,
    add: gtk::Button,
    reset: gtk::Button,
    order: gtk::DropDown,
    every: gtk::DropDown,
    start: gtk::Button,
    stop: gtk::Button,
    play: gtk::Button,
    clear: gtk::Button,
    idle: gtk::DropDown,
    info: gtk::Label,
}

/// The checkbox state and message after asking for `on`: anything but a confirmed
/// change reverts to the previous state, `!on`, and shows why.
fn battery_toggle(on: bool, reply: Result<Value, String>) -> (bool, String) {
    match reply {
        // Confirmed by the daemon, or saved directly: keep the requested state.
        Ok(v) if v["ok"] == true => (on, v["msg"].as_str().unwrap_or_default().to_owned()),
        // Refused, e.g. the save failed or the daemon is too old for the command.
        Ok(v) => (
            !on,
            v["msg"].as_str().unwrap_or("Command failed").to_owned(),
        ),
        // No confirmation from a daemon that may be running.
        Err(e) => (!on, e),
    }
}

/// The values behind each filter dropdown (index 0 = any).
#[derive(Default)]
struct FacetChoices {
    kind: Vec<Option<String>>,
    rating: Vec<Option<String>>,
    resolution: Vec<Option<String>>,
    tag: Vec<Option<String>>,
}

struct App {
    ui: Ui,
    gallery: Rc<RefCell<Gallery>>,
    inbox: Inbox,
    previews: Sender<(usize, PathBuf)>,
    css: gtk::CssProvider,
    choices: FacetChoices,
    /// Display sizes, for "Fits my displays".
    sizes: Vec<(u32, u32)>,
    drafts: BTreeMap<String, Playlist>,
    devices: Vec<String>,
    state: Value,
    busy: bool,
    rates: Vec<u64>,
    timeouts: Vec<u64>,
    last: Instant,
    cache_seen: Option<std::time::SystemTime>,
    checking: bool,
    checker: Option<std::process::Child>,
    /// Unchecked count when the current batch started (stops if a batch makes no progress).
    batch_from: usize,
    /// The open folder picker (a native dialog must be kept alive while shown).
    chooser: Option<gtk::FileChooserNative>,
}

fn models(labels: &[String]) -> gtk::StringList {
    gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>())
}

impl App {
    /// Entry index of the selected tile.
    fn selected(&self) -> Option<usize> {
        let pos = self.ui.selection.selected() as usize;
        self.gallery.borrow().view.get(pos).copied()
    }
    fn with_selected<R>(&self, f: impl FnOnce(&library::Entry) -> R) -> Option<R> {
        let i = self.selected()?;
        self.gallery.borrow().entries.get(i).map(f)
    }
    fn counts(&self) -> [usize; 4] {
        let mut c = [0; 4];
        for e in &self.gallery.borrow().entries {
            c[e.grade() as usize] += 1;
        }
        c
    }
    fn stats(&self) {
        let g = self.gallery.borrow();
        let (n, shown) = (g.entries.len(), g.view.len());
        drop(g);
        let pending = self.counts()[3];
        let mut s = if shown == n {
            format!("{n} wallpapers")
        } else {
            format!("{shown} of {n} wallpapers")
        };
        if pending > 0 {
            s.push_str(&format!("   /   {pending} pending"));
        }
        self.ui.stats.set_text(&s);
    }

    fn filter(&self) -> Filter {
        let pick = |dd: &gtk::DropDown, v: &[Option<String>]| {
            v.get(dd.selected() as usize).cloned().flatten()
        };
        Filter {
            text: self.ui.search.text().to_string(),
            kind: pick(&self.ui.kind, &self.choices.kind),
            rating: pick(&self.ui.rating, &self.choices.rating),
            resolution: pick(&self.ui.resolution, &self.choices.resolution),
            tag: pick(&self.ui.tag, &self.choices.tag),
            grade: GRADES
                .get(self.ui.grade.selected() as usize)
                .and_then(|g| g.0),
            sort: Sort::ALL
                .get(self.ui.sort.selected() as usize)
                .copied()
                .unwrap_or_default(),
        }
    }

    /// Rebuild the filter dropdowns from what the library holds, keeping the choices.
    fn fill_facets(&mut self) {
        let f = {
            let g = self.gallery.borrow();
            search::facets(g.entries.iter().map(|e| &e.meta))
        };
        let fill = |dd: &gtk::DropDown,
                    values: &mut Vec<Option<String>>,
                    any: &str,
                    extra: &[&str],
                    list: &[(String, usize)]| {
            let keep = values.get(dd.selected() as usize).cloned().flatten();
            *values = std::iter::once(None)
                .chain(extra.iter().map(|s| Some(s.to_string())))
                .chain(list.iter().map(|(k, _)| Some(k.clone())))
                .collect();
            let labels: Vec<String> = std::iter::once(any.to_string())
                .chain(extra.iter().map(|s| s.to_string()))
                .chain(list.iter().map(|(k, n)| format!("{k}  ({n})")))
                .collect();
            dd.set_model(Some(&models(&labels)));
            let pos = keep
                .and_then(|k| values.iter().position(|v| v.as_deref() == Some(k.as_str())))
                .unwrap_or(0);
            dd.set_selected(pos as u32);
        };
        fill(
            &self.ui.kind,
            &mut self.choices.kind,
            "All types",
            &[],
            &f.kinds,
        );
        fill(
            &self.ui.rating,
            &mut self.choices.rating,
            "Any age rating",
            &[],
            &f.ratings,
        );
        fill(
            &self.ui.resolution,
            &mut self.choices.resolution,
            "Any resolution",
            &[search::FITS_DISPLAYS],
            &f.resolutions,
        );
        fill(
            &self.ui.tag,
            &mut self.choices.tag,
            "All tags",
            &[],
            &f.tags,
        );
    }

    /// Show the wallpapers matching the search, keeping the selection when it still shows.
    fn refilter(&mut self) {
        let keep = self.selected();
        let view = {
            let g = self.gallery.borrow();
            library::view(&g.entries, &self.filter(), &self.sizes)
        };
        let labels: Vec<String> = view.iter().map(|i| i.to_string()).collect();
        self.gallery.borrow_mut().view = view;
        let old = self.ui.model.n_items();
        self.ui.model.splice(
            0,
            old,
            &labels.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let pos = {
            let g = self.gallery.borrow();
            keep.and_then(|k| g.view.iter().position(|v| *v == k))
        };
        if !labels.is_empty() {
            self.ui.selection.set_selected(pos.unwrap_or(0) as u32);
            if pos.is_none() {
                self.ui.scroll.vadjustment().set_value(0.0);
            }
        }
        self.stats();
        self.change();
        if labels.is_empty() {
            let any = !self.gallery.borrow().entries.is_empty();
            self.ui
                .name
                .set_text(if any { "No matches" } else { "No wallpapers" });
            if any {
                self.ui
                    .info
                    .set_text("Nothing matches the search. Clear it or pick other filters.");
            }
        }
    }

    fn page(&self, forward: bool) {
        let adj = self.ui.scroll.vadjustment();
        let step = ((adj.page_size() / TILE_H as f64).floor().max(1.0)) * TILE_H as f64;
        let row = |v: f64| (v / TILE_H as f64).round() * TILE_H as f64;
        let v = if forward {
            row(adj.value() + step)
        } else {
            row(adj.value() - step)
        };
        adj.set_value(v.clamp(adj.lower(), (adj.upper() - adj.page_size()).max(0.0)));
    }

    fn compat_line(&self) {
        let line = self.with_selected(|e| {
            let why = e.verdict.reasons.join("; ");
            let g = e.grade();
            let text = match g {
                Grade::Green => "Green: works fully in LiteWall.".to_string(),
                Grade::Yellow => format!("Yellow: works, with issues: {why}"),
                Grade::Red => format!("Red: won't work in LiteWall: {why}"),
                Grade::Unknown => String::new(),
            };
            (g, text, library::describe(e))
        });
        let (g, text, meta) = line.unwrap_or((Grade::Unknown, String::new(), String::new()));
        let text = match g {
            Grade::Unknown if self.selected().is_some() && self.checking => format!(
                "Checking compatibility in the background… {} left",
                self.counts()[3]
            ),
            Grade::Unknown if self.selected().is_some() => "Not checked yet.".into(),
            _ => text,
        };
        for c in ["g0", "g1", "g2"] {
            self.ui.compat.remove_css_class(c);
        }
        if g != Grade::Unknown {
            self.ui.compat.add_css_class(&format!("g{}", g as usize));
        }
        self.ui.compat.set_text(&text);
        self.ui.meta.set_text(&meta);
    }

    /// Pick up grades written by the background check.
    fn poll_grades(&mut self) {
        // Look at the process first: once it has exited, the cache read below is final.
        let exited = self
            .checker
            .as_mut()
            .is_none_or(|c| c.try_wait().map_or(true, |s| s.is_some()));
        let stamp = library::cache_stamp();
        let fresh = stamp != self.cache_seen;
        self.cache_seen = stamp;
        if (fresh || exited) && library::regrade(&mut self.gallery.borrow_mut().entries, !exited) {
            if self.filter().grade.is_some() {
                self.refilter();
            } else {
                self.gallery.borrow_mut().repaint(None);
                self.stats();
                self.compat_line();
                self.buttons();
            }
        }
        let left = self.counts()[3];
        if left == 0 {
            self.checking = false;
            return;
        }
        if exited {
            if left >= self.batch_from {
                // The last batch graded nothing: stop rather than loop.
                self.checking = false;
                self.compat_line();
                return;
            }
            self.start_batch(left);
        }
    }
    fn start_batch(&mut self, left: usize) {
        if self
            .checker
            .as_mut()
            .is_some_and(|p| matches!(p.try_wait(), Ok(None)))
        {
            return;
        }
        self.batch_from = left;
        self.checker = library::check_in_background();
        self.checking = self.checker.is_some();
    }

    fn buttons(&self) {
        self.editor_buttons();
        let online = self.state["ok"] == true;
        let red = self.with_selected(|e| e.grade() == Grade::Red);
        self.ui
            .apply
            .set_sensitive(!self.busy && red == Some(false));
        self.ui.play.set_sensitive(!self.busy && online);
        self.ui.clear.set_sensitive(!self.busy && online);
        self.ui
            .fps
            .set_sensitive(!self.busy && self.state["fps_cap"].is_number());
        self.ui.browse.set_sensitive(!self.busy);
        self.ui.detect.set_sensitive(!self.busy);
        // One request at a time: a click while busy would be dropped, leaving the box wrong.
        self.ui.battery.set_sensitive(!self.busy);
    }

    // ---- playlist editor (same rules as the Win32 one in playlist.rs) ----

    fn init_editor(&mut self) {
        if let Some(first) = self.devices.get(1).and_then(|d| self.drafts.get(d)) {
            if self
                .devices
                .iter()
                .skip(1)
                .all(|d| self.drafts.get(d) == Some(first))
            {
                self.drafts.insert("all".into(), first.clone());
            }
        }
        self.show_editor();
    }

    fn show_editor(&mut self) {
        let device = self.device().to_owned();
        let p = self.drafts.entry(device).or_default().clone();
        self.ui
            .every
            .set_selected(TIMES.iter().position(|v| v.0 == p.seconds).unwrap_or(4) as u32);
        self.ui.order.set_selected(p.random as u32);
        {
            let mut g = self.gallery.borrow_mut();
            g.positions = p
                .items
                .iter()
                .enumerate()
                .map(|(i, s)| (s.clone(), i + 1))
                .collect();
            g.repaint(None);
        }
        self.editor_buttons();
    }

    fn playlist_active(&self) -> bool {
        self.state["monitors"].as_array().is_some_and(|ms| {
            ms.iter().any(|m| {
                (self.device() == "all" || m["device"] == self.device())
                    && m["playlist_active"] == true
            })
        })
    }

    fn editor_buttons(&self) {
        let Some(p) = self.drafts.get(self.device()) else {
            return;
        };
        let active = self.playlist_active();
        let count = p.items.len();
        self.ui.summary.set_text(&format!(
            "Playlist   /   {count} {}{}",
            if count == 1 { "item" } else { "items" },
            if active { "    ·    Active" } else { "" }
        ));
        let selected = self.with_selected(|e| (e.spec.clone(), e.grade()));
        let included = selected.as_ref().is_some_and(|(s, _)| p.items.contains(s));
        self.ui
            .add
            .set_label(if included { "Remove" } else { "+ Add selected" });
        self.ui.start.set_label(if active {
            "Restart playlist"
        } else {
            "Start playlist"
        });
        self.ui.add.set_sensitive(
            !self.busy
                && selected
                    .as_ref()
                    .is_some_and(|(_, g)| included || *g != Grade::Red),
        );
        self.ui.reset.set_sensitive(!self.busy && count > 0);
        self.ui.start.set_sensitive(!self.busy && count >= 2);
        self.ui.stop.set_sensitive(!self.busy && active);
        for w in [&self.ui.every, &self.ui.order, &self.ui.display] {
            w.set_sensitive(!self.busy);
        }
    }

    fn edit(&mut self, what: &str) {
        let device = self.device().to_owned();
        let selected = self.with_selected(|e| e.spec.clone());
        let every = TIMES.get(self.ui.every.selected() as usize).map(|t| t.0);
        let random = self.ui.order.selected() == 1;
        let p = self.drafts.entry(device).or_default();
        match what {
            "add" => {
                if let Some(s) = selected {
                    if let Some(i) = p.items.iter().position(|item| item == &s) {
                        p.items.remove(i);
                    } else {
                        p.items.push(s);
                    }
                }
            }
            "reset" => p.items.clear(),
            "order" => p.random = random,
            "every" => {
                if let Some(seconds) = every {
                    p.seconds = seconds;
                }
            }
            _ => return,
        }
        self.ui.info.set_text(if p.items.len() < 2 {
            "Add at least two wallpapers. Numbers show playback order."
        } else {
            "Start or restart the playlist to save these changes."
        });
        self.show_editor();
    }

    fn fit_name(&self) -> &'static str {
        FITS.get(self.ui.fit.selected() as usize)
            .copied()
            .unwrap_or("Cover")
    }

    fn start_playlist(&mut self) {
        let req = json!({
            "cmd": "playlist",
            "monitor": self.device(),
            "playlist": self.drafts.get(self.device()),
            "fit": self.fit_name(),
        });
        self.request(req);
    }

    // ---- renderer ----

    /// Use `dir` as the wallpaper folder, or auto-detect it (`None`), then rescan the library.
    fn set_folder(&mut self, dir: Option<PathBuf>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.buttons();
        self.ui.info.set_text(if dir.is_some() {
            "Updating the wallpaper folder…"
        } else {
            "Searching Steam libraries on all drives for Wallpaper Engine wallpapers…"
        });
        let inbox = self.inbox.clone();
        thread::spawn(move || {
            let result = litewall::we::steam::apply_wallpaper_dir(dir.as_deref());
            let ok = result.is_ok();
            inbox.post(Event::Folder(result, true));
            if ok {
                inbox.post(Event::Library(library::scan()));
            }
        });
    }
    fn request(&mut self, req: Value) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.buttons();
        self.ui.info.set_text("Working…");
        let inbox = self.inbox.clone();
        thread::spawn(move || {
            let cmd = req["cmd"].as_str().unwrap_or_default();
            let result = (|| {
                if matches!(cmd, "set" | "playlist") {
                    ipc::start_daemon()?;
                }
                let send =
                    |r: &Value| ipc::request(r).map_err(|e| format!("Renderer unavailable: {e}"));
                let reply = send(&req)?;
                if reply["ok"] != true {
                    if cmd == "playlist"
                        && reply["msg"]
                            .as_str()
                            .is_some_and(|s| s.contains("unknown command"))
                    {
                        return Err("This LiteWall renderer is too old for playlists: quit it from its tray menu, then start the playlist again.".to_owned());
                    }
                    return Err(reply["msg"].as_str().unwrap_or("Command failed").to_owned());
                }
                if cmd == "status" {
                    Ok(reply)
                } else {
                    send(&json!({"cmd":"status"}))
                }
            })();
            inbox.post(Event::Reply(cmd.to_owned(), result));
        });
    }
    /// Sends the battery setting from a worker thread, so a slow daemon cannot freeze the window.
    fn set_battery(&mut self, on: bool) {
        // Disables the controls until `Event::Battery` arrives.
        self.busy = true;
        self.buttons();
        self.ui.info.set_text("Working…");
        let inbox = self.inbox.clone();
        thread::spawn(move || {
            let sent = ipc::request(&json!({"cmd":"battery","on":on}));
            // Same rule as the CLI: edit the config file only if no daemon runs.
            let edit = || daemon::set_battery(&mut Config::load(), on, Config::save);
            inbox.post(Event::Battery(on, daemon::battery_reply(sent, edit)));
        });
    }
    fn device(&self) -> &str {
        self.devices
            .get(self.ui.display.selected() as usize)
            .map(String::as_str)
            .unwrap_or("all")
    }
    fn current(&self, reset_fit: bool) {
        let m = self.state["monitors"]
            .as_array()
            .and_then(|a| a.iter().find(|m| m["device"] == self.device()));
        if let Some(m) = m {
            let path = m["wallpaper"].as_str();
            let title = path.and_then(|p| {
                let g = self.gallery.borrow();
                g.entries
                    .iter()
                    .find(|e| e.spec == p)
                    .map(|e| e.item.title.clone())
            });
            self.ui.current.set_text(&if m["playlist_active"] == true {
                if self.state["paused"] == true {
                    "Playlist paused".to_string()
                } else {
                    format!(
                        "Playing from playlist{}",
                        title.map(|t| format!(":  {t}")).unwrap_or_default()
                    )
                }
            } else {
                format!(
                    "Current:  {}",
                    title.as_deref().or(path).unwrap_or("desktop wallpaper")
                )
            });
            if reset_fit {
                self.ui.fit.set_selected(
                    FITS.iter()
                        .position(|s| s.eq_ignore_ascii_case(m["fit"].as_str().unwrap_or("")))
                        .unwrap_or(0) as u32,
                );
            }
        } else {
            self.ui.current.set_text("Changes apply to all displays.")
        }
    }
    /// The display list comes from the desktop at start; if that failed, from the daemon.
    fn fill_displays(&mut self) {
        if self.devices.len() > 1 {
            return;
        }
        let Some(mons) = self.state["monitors"].as_array() else {
            return;
        };
        for m in mons {
            let Some(name) = m["device"].as_str() else {
                continue;
            };
            let primary = m["primary"] == true;
            self.ui.displays.append(&format!(
                "{name}{}",
                if primary { "   ·   Primary" } else { "" }
            ));
            self.devices.push(name.to_owned());
            if let Some([w, h]) = m["size"]
                .as_array()
                .map(|a| [a[0].as_u64().unwrap_or(0), a[1].as_u64().unwrap_or(0)])
            {
                self.sizes.push((w as u32, h as u32));
            }
        }
        if self.devices.len() > 1 {
            self.ui.display.set_selected(1);
        }
    }
    fn status(&mut self, cmd: &str, state: Value) {
        self.state = state;
        self.fill_displays();
        if cmd == "playlist" && self.device() == "all" {
            if let Some(p) = self.drafts.get("all").cloned() {
                for d in self.devices.iter().skip(1) {
                    self.drafts.insert(d.clone(), p.clone());
                }
            }
        }
        self.ui.play.set_label(if self.state["paused"] == true {
            "Resume"
        } else {
            "Pause"
        });
        if let Some(rate) = self.state["fps_cap"].as_u64() {
            let index = self
                .rates
                .iter()
                .position(|r| *r == rate)
                .unwrap_or_else(|| {
                    self.rates.push(rate);
                    self.ui.fps_model.append(&rate.to_string());
                    self.rates.len() - 1
                });
            self.ui.fps.set_selected(index as u32);
        }
        self.current(cmd == "status");
        self.ui.info.set_text(match cmd {
            "playlist" if self.state["paused"] == true => {
                "Playlist saved. Choose Resume to start rotating wallpapers."
            }
            "playlist" => "Playlist started. You can close LiteWall and playback will continue.",
            "stop_playlist" => "Playlist stopped. Your saved list is available to restart.",
            "set" => "Wallpaper applied.",
            "clear" => "Wallpaper cleared.",
            "scene_fps" => "Scene FPS updated for all displays. Video uses its native timing.",
            _ => HELP,
        });
    }
    fn change(&self) {
        let sel = self.selected();
        let (title, preview) = sel
            .and_then(|i| {
                let g = self.gallery.borrow();
                g.entries
                    .get(i)
                    .map(|e| (e.item.title.clone(), e.preview.clone()))
            })
            .unwrap_or_else(|| ("Wallpaper".into(), None));
        self.ui.name.set_text(&title);
        self.ui.name.set_tooltip_text(Some(&title));
        // Show the gallery tile at once; the full preview replaces it when decoded.
        let quick = sel.and_then(|i| self.gallery.borrow().tiles.get(&i).cloned().flatten());
        self.ui.preview.set_paintable(quick.as_ref());
        self.ui
            .no_preview
            .set_visible(sel.is_some() && preview.is_none());
        if let (Some(i), Some(path)) = (sel, preview) {
            let _ = self.previews.send((i, path));
        }
        self.compat_line();
        self.buttons();
    }
    fn show_preview(&self, i: usize, thumb: Option<library::Thumb>) {
        if Some(i) != self.selected() {
            return;
        }
        match thumb {
            Some(t) => {
                self.ui.preview.set_paintable(Some(&texture(t)));
                self.ui.no_preview.set_visible(false);
            }
            None => {
                if self.ui.preview.paintable().is_none() {
                    self.ui.no_preview.set_visible(true);
                }
            }
        }
    }
    fn event(&mut self, event: Event) {
        match event {
            Event::Library(entries) => {
                {
                    let mut g = self.gallery.borrow_mut();
                    // Indices change with a rescan: forget decoded tiles.
                    g.tiles.clear();
                    g.asked.clear();
                    g.entries = entries;
                }
                self.fill_facets();
                self.cache_seen = library::cache_stamp();
                let left = self.counts()[3];
                if left > 0 {
                    self.start_batch(left);
                }
                self.refilter();
                self.show_editor();
                self.current(false);
                if self.gallery.borrow().entries.is_empty() {
                    self.ui.current.set_text(
                        "No wallpapers found. Choose the wallpaper folder, or add media to ~/.local/share/litewall/presets.",
                    );
                }
            }
            Event::Tile(i, t) => {
                let mut g = self.gallery.borrow_mut();
                g.store_tile(i, t.map(texture));
                g.repaint(Some(i));
                drop(g);
                if Some(i) == self.selected() && self.ui.preview.paintable().is_none() {
                    self.change();
                }
            }
            Event::Preview(i, t) => self.show_preview(i, t),
            Event::Folder(result, changed) => {
                if changed {
                    self.busy = false;
                }
                match result {
                    Ok(text) => {
                        let mut lines = text.lines();
                        self.ui.folder.set_text(lines.next().unwrap_or_default());
                        self.ui.folder.set_tooltip_text(Some(&text));
                        if changed {
                            let dirs: Vec<&str> = lines.collect();
                            self.ui.info.set_text(&if dirs.is_empty() {
                                "Wallpaper folder updated.".to_string()
                            } else {
                                format!("Wallpapers from: {}", dirs.join("  ·  "))
                            });
                        }
                    }
                    Err(e) => self.ui.info.set_text(&e),
                }
                self.buttons();
            }
            // Battery reply: free the controls, then show the confirmed checkbox value and its message.
            Event::Battery(on, reply) => {
                self.busy = false;
                let (checked, message) = battery_toggle(on, reply);
                // The app is borrowed here, so the toggled handler skips: a revert sends nothing.
                self.ui.battery.set_active(checked);
                self.ui.info.set_text(&message);
                self.buttons();
            }
            Event::Reply(cmd, result) => {
                self.busy = false;
                match result {
                    Ok(v) => {
                        if matches!(cmd.as_str(), "set" | "playlist") && self.ui.auto.is_active() {
                            self.ui.window.close();
                            return;
                        }
                        self.status(&cmd, v);
                    }
                    Err(_) if cmd == "status" => self
                        .ui
                        .info
                        .set_text("Renderer offline. Apply a wallpaper to start LiteWall."),
                    Err(e) => self.ui.info.set_text(&e),
                }
                self.buttons();
            }
        }
    }
    fn apply(&mut self) {
        let Some((spec, grade, why)) =
            self.with_selected(|e| (e.spec.clone(), e.grade(), e.verdict.reasons.join("; ")))
        else {
            return;
        };
        if grade == Grade::Red {
            self.ui
                .info
                .set_text(&format!("Can't apply this one: {why}"));
            return;
        }
        let req = json!({
            "cmd": "set",
            "monitor": self.device(),
            "path": spec,
            "fit": self.fit_name(),
        });
        self.request(req);
    }
    fn set_theme(&self, dark: bool) {
        self.css.load_from_data(&css(dark));
        if let Some(s) = gtk::Settings::default() {
            s.set_gtk_application_prefer_dark_theme(dark);
        }
    }
}

fn label(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    l
}

fn muted(text: &str) -> gtk::Label {
    let l = label(text);
    l.add_css_class("muted");
    l
}

fn dropdown(model: &gtk::StringList) -> gtk::DropDown {
    gtk::DropDown::new(Some(model.clone()), None::<gtk::Expression>)
}

fn pill(text: &str) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.add_css_class("pill");
    b
}

fn row(spacing: i32, children: &[&gtk::Widget]) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
    for c in children {
        b.append(*c);
    }
    b
}

fn spacer() -> gtk::Box {
    let s = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    s.set_hexpand(true);
    s
}

fn build(gapp: &gtk::Application) {
    let window = gtk::ApplicationWindow::builder()
        .application(gapp)
        .title(concat!("LiteWall v", env!("CARGO_PKG_VERSION")))
        .default_width(TILE_W * GRID as i32 + 30 + 340)
        .default_height(GRID as i32 * TILE_H + 300)
        .build();
    window.add_css_class("litewall");
    let night = std::fs::read_to_string(theme_path()).map_or(true, |s| s.trim() == "dark");
    let css_provider = gtk::CssProvider::new();
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css_provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    // ---- left: header, search, gallery, playlist editor, actions ----
    let brand = label("LiteWall");
    brand.add_css_class("brand");
    let version = muted(concat!("v", env!("CARGO_PKG_VERSION")));
    version.add_css_class("version");
    version.set_valign(gtk::Align::End);
    version.set_margin_bottom(6);
    version.set_tooltip_text(Some(concat!("LiteWall ", env!("CARGO_PKG_VERSION"))));
    let library_label = label("Library");
    library_label.add_css_class("heading");
    library_label.set_valign(gtk::Align::End);
    library_label.set_margin_bottom(4);
    let stats = muted("");
    stats.set_xalign(1.0);
    stats.set_hexpand(true);
    let prev = pill("Prev");
    let next = pill("Next");
    for b in [&prev, &next] {
        b.set_valign(gtk::Align::Center);
    }
    let head = row(
        14,
        &[
            brand.upcast_ref(),
            version.upcast_ref(),
            library_label.upcast_ref(),
            stats.upcast_ref(),
            prev.upcast_ref(),
            next.upcast_ref(),
        ],
    );

    let search = gtk::SearchEntry::new();
    search.set_hexpand(true);
    search.set_placeholder_text(Some(
        "Search title or tags   (type:video  res:4k  -tag:anime)",
    ));
    search.set_tooltip_text(Some(
        "Words match the title and Wallpaper Engine tags. Filters: type:  tag:  rating:  \
         res: (4k, 1440p, ultrawide, portrait, dynamic, 1920x1080)  grade:  id:\n\
         Put - in front to exclude, \"quotes\" for phrases.",
    ));
    let kind = dropdown(&gtk::StringList::new(&["All types"]));
    let rating = dropdown(&gtk::StringList::new(&["Any age rating"]));
    let resolution = dropdown(&gtk::StringList::new(&["Any resolution"]));
    let tag = dropdown(&gtk::StringList::new(&["All tags"]));
    let grade = dropdown(&models(
        &GRADES.iter().map(|g| g.1.to_string()).collect::<Vec<_>>(),
    ));
    let sort = dropdown(&models(
        &Sort::ALL
            .iter()
            .map(|s| format!("Sort: {}", s.label()))
            .collect::<Vec<_>>(),
    ));
    kind.set_tooltip_text(Some("Wallpaper Engine type"));
    rating.set_tooltip_text(Some("Wallpaper Engine age rating"));
    resolution.set_tooltip_text(Some(
        "Wallpaper Engine resolution tag (from the scene or video itself)",
    ));
    tag.set_tooltip_text(Some("Wallpaper Engine genre tag"));
    grade.set_tooltip_text(Some("LiteWall compatibility grade"));
    let search_row = row(
        6,
        &[
            search.upcast_ref(),
            kind.upcast_ref(),
            rating.upcast_ref(),
            resolution.upcast_ref(),
        ],
    );
    let filter_row = row(
        6,
        &[
            tag.upcast_ref(),
            grade.upcast_ref(),
            spacer().upcast_ref(),
            sort.upcast_ref(),
        ],
    );

    let gallery: Rc<RefCell<Gallery>> = Rc::default();
    let model = gtk::StringList::new(&[]);
    let selection = gtk::SingleSelection::new(Some(model.clone()));
    selection.set_autoselect(true);
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        item.set_child(Some(&tile_widget()));
    });
    let entry_of = |item: &gtk::ListItem| {
        item.item()
            .and_downcast::<gtk::StringObject>()
            .and_then(|o| o.string().parse::<usize>().ok())
    };
    let g = gallery.clone();
    factory.connect_bind(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let (Some(tile), Some(i)) = (item.child().and_downcast::<gtk::Box>(), entry_of(item))
        else {
            return;
        };
        if let Ok(mut g) = g.try_borrow_mut() {
            g.bound.entry(i).or_default().push(tile.downgrade());
            g.paint(&tile, i);
        }
    });
    let g = gallery.clone();
    factory.connect_unbind(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let (Some(tile), Some(i)) = (item.child().and_downcast::<gtk::Box>(), entry_of(item))
        else {
            return;
        };
        if let Ok(mut g) = g.try_borrow_mut() {
            if let Some(v) = g.bound.get_mut(&i) {
                v.retain(|w| w.upgrade().is_some_and(|t| t != tile));
                if v.is_empty() {
                    g.bound.remove(&i);
                }
            }
        }
    });
    let grid = gtk::GridView::new(Some(selection.clone()), Some(factory));
    grid.set_min_columns(GRID);
    grid.set_max_columns(GRID);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&grid)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_width(TILE_W * GRID as i32)
        .min_content_height(TILE_H * 3)
        .build();

    let summary = label("Playlist");
    summary.add_css_class("title");
    summary.set_hexpand(true);
    let add = pill("+ Add selected");
    let reset = pill("Reset");
    let order = dropdown(&gtk::StringList::new(&["In order", "Random"]));
    let every = dropdown(&models(
        &TIMES.iter().map(|t| t.1.to_string()).collect::<Vec<_>>(),
    ));
    every.set_tooltip_text(Some("Change wallpaper every"));
    let start = pill("Start playlist");
    start.add_css_class("primary");
    start.set_hexpand(true);
    let stop = pill("Stop");
    let play = pill("Pause");
    let clear = pill("Clear");
    clear.set_tooltip_text(Some(
        "Remove LiteWall's wallpaper from the selected display",
    ));
    let idle_secs = std::env::var("LITEWALL_UI_IDLE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60u64);
    let mut timeouts = vec![0, 30, 60, 300];
    if !timeouts.contains(&idle_secs) {
        timeouts.push(idle_secs)
    }
    let idle = dropdown(&models(
        &timeouts
            .iter()
            .map(|t| {
                if *t == 0 {
                    "Off".into()
                } else {
                    format!("{t} sec")
                }
            })
            .collect::<Vec<_>>(),
    ));
    idle.set_selected(timeouts.iter().position(|t| *t == idle_secs).unwrap_or(2) as u32);
    let info = muted("Connecting…");
    info.set_wrap(true);
    info.set_lines(2);
    info.set_ellipsize(pango::EllipsizeMode::End);
    info.set_size_request(-1, 40);
    info.set_valign(gtk::Align::Start);

    let left = gtk::Box::new(gtk::Orientation::Vertical, 8);
    left.add_css_class("paper");
    left.set_margin_start(15);
    left.set_margin_end(15);
    left.set_margin_top(12);
    left.set_margin_bottom(12);
    left.append(&head);
    left.append(&search_row);
    left.append(&filter_row);
    left.append(&scroll);
    left.append(&row(
        8,
        &[summary.upcast_ref(), add.upcast_ref(), reset.upcast_ref()],
    ));
    left.append(&row(
        8,
        &[
            order.upcast_ref(),
            every.upcast_ref(),
            start.upcast_ref(),
            stop.upcast_ref(),
        ],
    ));
    left.append(&row(
        8,
        &[
            play.upcast_ref(),
            clear.upcast_ref(),
            spacer().upcast_ref(),
            muted("Close when idle").upcast_ref(),
            idle.upcast_ref(),
        ],
    ));
    left.append(&info);

    // ---- right: the selected wallpaper and settings ----
    let name = label("Loading library…");
    name.add_css_class("heading");
    name.set_ellipsize(pango::EllipsizeMode::End);
    name.set_max_width_chars(1);
    name.set_hexpand(true);
    let preview = gtk::Picture::new();
    preview.set_can_shrink(true);
    preview.set_size_request(284, 200);
    preview.add_css_class("preview");
    let no_preview = muted("No preview");
    no_preview.set_xalign(0.5);
    no_preview.set_visible(false);
    let frame = gtk::Overlay::new();
    frame.set_child(Some(&preview));
    frame.add_overlay(&no_preview);
    let compat = label("");
    compat.set_wrap(true);
    compat.set_lines(3);
    compat.set_ellipsize(pango::EllipsizeMode::End);
    compat.set_size_request(284, -1);
    compat.set_max_width_chars(1);
    let meta = muted("");
    meta.set_wrap(true);
    meta.set_lines(2);
    meta.set_ellipsize(pango::EllipsizeMode::End);
    meta.set_max_width_chars(1);
    let displays = gtk::StringList::new(&["All displays"]);
    let display = dropdown(&displays);
    let fit = dropdown(&gtk::StringList::new(&FITS));
    let fps_model = models(
        &RATES
            .iter()
            .map(|r| {
                if *r == 0 {
                    "Default".into()
                } else {
                    r.to_string()
                }
            })
            .collect::<Vec<_>>(),
    );
    let fps = dropdown(&fps_model);
    let fit_col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    fit_col.append(&muted("Fit"));
    fit_col.append(&fit);
    fit_col.set_hexpand(true);
    let fps_col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    fps_col.append(&muted("Scene FPS"));
    fps_col.append(&fps);
    fps_col.set_hexpand(true);
    fit_col.set_homogeneous(false);
    let fit_row = row(12, &[fit_col.upcast_ref(), fps_col.upcast_ref()]);
    fit_row.set_homogeneous(true);
    let auto = gtk::CheckButton::with_label("Close after applying");
    let dark = gtk::CheckButton::with_label("Dark mode");
    dark.set_active(night);
    let startup = gtk::CheckButton::with_label("Start at login");
    startup.set_active(autostart::enabled());
    startup.set_tooltip_text(Some(
        "Start LiteWall's renderer when you log in (~/.config/autostart/litewalld.desktop)",
    ));
    // Set before its handler is connected, so showing the saved value sends nothing.
    let battery = gtk::CheckButton::with_label("Pause on battery");
    battery.set_active(Config::load().pause_on_battery);
    let folder = label("Looking for wallpapers…");
    folder.set_ellipsize(pango::EllipsizeMode::End);
    folder.set_max_width_chars(1);
    folder.set_hexpand(true);
    let browse = pill("Browse…");
    browse.set_tooltip_text(Some(
        "Choose the Wallpaper Engine workshop folder (steamapps/workshop/content/431960), \
         its Steam library, or any folder of wallpapers",
    ));
    let detect = pill("Auto-detect");
    detect.set_tooltip_text(Some(
        "Search every Steam library on all drives for the Wallpaper Engine workshop folder",
    ));
    let folder_buttons = row(10, &[browse.upcast_ref(), detect.upcast_ref()]);
    folder_buttons.set_homogeneous(true);
    let current = label("");
    current.set_ellipsize(pango::EllipsizeMode::Middle);
    current.set_max_width_chars(1);
    let apply = pill("Apply wallpaper");
    apply.add_css_class("primary");
    apply.add_css_class("big");

    let right = gtk::Box::new(gtk::Orientation::Vertical, 6);
    right.add_css_class("panel");
    right.set_size_request(332, -1);
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 6);
    inner.set_margin_start(24);
    inner.set_margin_end(24);
    inner.set_margin_top(16);
    inner.set_margin_bottom(16);
    inner.set_vexpand(true);
    inner.append(&name);
    inner.append(&frame);
    inner.append(&compat);
    inner.append(&meta);
    let gap = |h| {
        let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
        b.set_size_request(-1, h);
        b
    };
    inner.append(&gap(4));
    inner.append(&muted("Display"));
    inner.append(&display);
    inner.append(&fit_row);
    inner.append(&gap(4));
    inner.append(&auto);
    inner.append(&dark);
    inner.append(&startup);
    inner.append(&battery);
    inner.append(&gap(6));
    inner.append(&muted("Wallpaper folder"));
    inner.append(&folder);
    inner.append(&folder_buttons);
    let fill = gtk::Box::new(gtk::Orientation::Vertical, 0);
    fill.set_vexpand(true);
    inner.append(&fill);
    inner.append(&current);
    inner.append(&apply);
    right.append(&inner);

    let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    root.append(&left);
    root.append(&right);
    window.set_child(Some(&root));

    // Displays: ask the desktop directly; the daemon's status fills in if this fails.
    let mut devices = vec!["all".to_owned()];
    let mut sizes = Vec::new();
    if let Ok(mut desktop) = litewall::desktop::Desktop::connect() {
        for m in desktop.monitors() {
            displays.append(&format!(
                "{}{}",
                m.short_name(),
                if m.primary { "   ·   Primary" } else { "" }
            ));
            devices.push(m.short_name().to_owned());
            sizes.push((m.rect.width().max(1) as u32, m.rect.height().max(1) as u32));
        }
    }
    display.set_selected(u32::from(devices.len() > 1));

    let (tx, rx) = async_channel::unbounded();
    let inbox = Inbox(tx);
    let scan = inbox.clone();
    thread::spawn(move || {
        scan.post(Event::Library(library::scan()));
        let cfg = litewall::config::Config::load();
        scan.post(Event::Folder(
            Ok(litewall::we::steam::describe_location(&cfg)),
            false,
        ));
    });
    let preview_inbox = inbox.clone();
    let previews = library::previews(move |i, t| preview_inbox.post(Event::Preview(i, t)));
    // Tiles at the screen's pixel density.
    let scale = gdk::Display::default()
        .map(|d| {
            let ms = d.monitors();
            (0..ms.n_items())
                .filter_map(|i| ms.item(i).and_downcast::<gdk::Monitor>())
                .map(|m| m.scale_factor())
                .max()
                .unwrap_or(1)
        })
        .unwrap_or(1)
        .clamp(1, 3) as u32;
    let tile_inbox = inbox.clone();
    gallery.borrow_mut().loader = Some(library::tiles(
        PHOTO_W as u32 * scale,
        PHOTO_H as u32 * scale,
        move |i, t| tile_inbox.post(Event::Tile(i, t)),
    ));

    let app = Rc::new(RefCell::new(App {
        ui: Ui {
            window: window.clone(),
            stats,
            search: search.clone(),
            kind: kind.clone(),
            rating: rating.clone(),
            resolution: resolution.clone(),
            tag: tag.clone(),
            grade: grade.clone(),
            sort: sort.clone(),
            model,
            selection: selection.clone(),
            scroll: scroll.clone(),
            name,
            preview,
            no_preview,
            compat,
            meta,
            display: display.clone(),
            displays,
            fit,
            fps: fps.clone(),
            fps_model,
            auto,
            dark: dark.clone(),
            startup: startup.clone(),
            battery: battery.clone(),
            folder,
            browse: browse.clone(),
            detect: detect.clone(),
            current,
            apply: apply.clone(),
            summary,
            add: add.clone(),
            reset: reset.clone(),
            order: order.clone(),
            every: every.clone(),
            start: start.clone(),
            stop: stop.clone(),
            play: play.clone(),
            clear: clear.clone(),
            idle: idle.clone(),
            info,
        },
        gallery,
        inbox,
        previews,
        css: css_provider,
        choices: FacetChoices::default(),
        sizes,
        drafts: litewall::config::Config::load().playlists,
        devices,
        state: Value::Null,
        busy: false,
        rates: RATES.to_vec(),
        timeouts,
        last: Instant::now(),
        cache_seen: None,
        checking: false,
        checker: None,
        batch_from: usize::MAX,
        chooser: None,
    }));
    {
        let mut a = app.borrow_mut();
        a.set_theme(night);
        a.init_editor();
        a.buttons();
    }

    // Handlers. A handler that finds the app borrowed is reacting to our own
    // programmatic change, so it skips.
    let on = |f: fn(&mut App)| {
        let app = app.clone();
        move || {
            if let Ok(mut a) = app.try_borrow_mut() {
                a.last = Instant::now();
                f(&mut a)
            }
        }
    };
    let f = on(|a| a.change());
    selection.connect_selected_notify(move |_| f());
    let f = on(|a| {
        a.current(true);
        a.show_editor();
    });
    display.connect_selected_notify(move |_| f());
    let f = on(|a| {
        if let Some(rate) = a.rates.get(a.ui.fps.selected() as usize).copied() {
            a.request(json!({"cmd":"scene_fps","fps_cap":rate}))
        }
    });
    fps.connect_selected_notify(move |_| f());
    let f = on(|a| a.refilter());
    search.connect_search_changed(move |_| f());
    for dd in [&kind, &rating, &resolution, &tag, &grade, &sort] {
        let f = on(|a| a.refilter());
        dd.connect_selected_notify(move |_| f());
    }
    let f = on(|a| a.page(false));
    prev.connect_clicked(move |_| f());
    let f = on(|a| a.page(true));
    next.connect_clicked(move |_| f());
    let f = on(|a| a.request(json!({"cmd":"toggle"})));
    play.connect_clicked(move |_| f());
    let f = on(|a| {
        let m = a.device().to_owned();
        a.request(json!({"cmd":"clear","monitor":m}))
    });
    clear.connect_clicked(move |_| f());
    let f = on(App::apply);
    apply.connect_clicked(move |_| f());
    let f = on(App::apply);
    grid.connect_activate(move |_, _| f());
    let f = on(|a| a.edit("add"));
    add.connect_clicked(move |_| f());
    let f = on(|a| a.edit("reset"));
    reset.connect_clicked(move |_| f());
    let f = on(|a| a.edit("order"));
    order.connect_selected_notify(move |_| f());
    let f = on(|a| a.edit("every"));
    every.connect_selected_notify(move |_| f());
    let f = on(App::start_playlist);
    start.connect_clicked(move |_| f());
    let f = on(|a| {
        let m = a.device().to_owned();
        a.request(json!({"cmd":"stop_playlist","monitor":m}))
    });
    stop.connect_clicked(move |_| f());
    let f = on(|_| {});
    idle.connect_selected_notify(move |_| f());
    let f = on(|a| a.set_folder(None));
    detect.connect_clicked(move |_| f());
    let a = app.clone();
    browse.connect_clicked(move |_| browse_folder(&a));
    let f = on(|a| {
        let on = a.ui.dark.is_active();
        a.set_theme(on);
        let path = theme_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(path, if on { "dark" } else { "light" }) {
            a.ui.info
                .set_text(&format!("Could not save the theme: {e}"));
        }
    });
    dark.connect_toggled(move |_| f());
    let f = on(|a| {
        let on = a.ui.startup.is_active();
        match autostart::set(on) {
            Ok(()) => a.ui.info.set_text(if on {
                "LiteWall will start when you log in."
            } else {
                "LiteWall won't start at login."
            }),
            Err(e) => {
                a.ui.startup.set_active(!on);
                a.ui.info
                    .set_text(&format!("Can't change the login setting: {e}"));
            }
        }
    });
    startup.connect_toggled(move |_| f());
    // A click sends the new value; `set_battery` disables the box until the answer arrives.
    let f = on(|a| a.set_battery(a.ui.battery.is_active()));
    battery.connect_toggled(move |_| f());

    // Typing anywhere searches; Esc clears the search, then closes; Ctrl+F focuses it.
    search.set_key_capture_widget(Some(&window));
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let a = app.clone();
    let w = window.clone();
    let s = search.clone();
    keys.connect_key_pressed(move |_, key, _, mods| {
        if let Ok(mut a) = a.try_borrow_mut() {
            a.last = Instant::now();
        }
        if key == gdk::Key::Escape {
            if !s.text().is_empty() {
                s.set_text("");
            } else {
                w.close();
            }
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::f && mods.contains(gdk::ModifierType::CONTROL_MASK) {
            s.grab_focus();
            return glib::Propagation::Stop;
        }
        if matches!(key, gdk::Key::Page_Down | gdk::Key::Page_Up) {
            if let Ok(a) = a.try_borrow() {
                a.page(key == gdk::Key::Page_Down);
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(keys);
    // Enter in the search box applies the selected wallpaper.
    let f = on(App::apply);
    search.connect_activate(move |_| f());
    let clicks = gtk::GestureClick::new();
    clicks.set_button(0);
    clicks.set_propagation_phase(gtk::PropagationPhase::Capture);
    let a = app.clone();
    clicks.connect_pressed(move |_, _, _, _| {
        if let Ok(mut a) = a.try_borrow_mut() {
            a.last = Instant::now();
        }
    });
    window.add_controller(clicks);
    let motion = gtk::EventControllerMotion::new();
    let a = app.clone();
    motion.connect_motion(move |_, _, _| {
        if let Ok(mut a) = a.try_borrow_mut() {
            a.last = Instant::now();
        }
    });
    window.add_controller(motion);

    // Worker results.
    let a = app.clone();
    glib::MainContext::default().spawn_local(async move {
        while let Ok(e) = rx.recv().await {
            a.borrow_mut().event(e);
        }
    });

    // Background grading and the idle timeout.
    let a = app.clone();
    let w = window.clone();
    glib::timeout_add_local(Duration::from_millis(500), move || {
        let Ok(mut a) = a.try_borrow_mut() else {
            return glib::ControlFlow::Continue;
        };
        if a.checking {
            a.poll_grades();
        }
        let secs = a
            .timeouts
            .get(a.ui.idle.selected() as usize)
            .copied()
            .unwrap_or(0);
        if secs != 0 && a.last.elapsed().as_secs() >= secs {
            w.close();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });

    app.borrow_mut().request(json!({"cmd":"status"}));
    window.present();
    grid.grab_focus();
}

/// Pick the wallpaper folder with the desktop's folder chooser (a portal under Flatpak).
fn browse_folder(app: &Rc<RefCell<App>>) {
    let Ok(mut a) = app.try_borrow_mut() else {
        return;
    };
    a.last = Instant::now();
    if a.busy || a.chooser.is_some() {
        return;
    }
    let dialog = gtk::FileChooserNative::new(
        Some("Select the wallpaper folder"),
        Some(&a.ui.window),
        gtk::FileChooserAction::SelectFolder,
        Some("Select"),
        Some("Cancel"),
    );
    dialog.set_modal(true);
    let cfg = litewall::config::Config::load();
    let start = cfg
        .wallpaper_dir
        .clone()
        .filter(|d| d.is_dir())
        .or_else(|| {
            litewall::we::steam::discover(&cfg)
                .workshop_dirs
                .into_iter()
                .next()
        });
    if let Some(dir) = start {
        let _ = dialog.set_current_folder(Some(&gtk::gio::File::for_path(dir)));
    }
    let weak = Rc::downgrade(app);
    dialog.connect_response(move |d, response| {
        let path = (response == gtk::ResponseType::Accept)
            .then(|| d.file().and_then(|f| f.path()))
            .flatten();
        d.destroy();
        let Some(app) = weak.upgrade() else {
            return;
        };
        let Ok(mut a) = app.try_borrow_mut() else {
            return;
        };
        a.chooser = None;
        a.last = Instant::now();
        if let Some(path) = path {
            a.set_folder(Some(path));
        }
    });
    dialog.show();
    a.chooser = Some(dialog);
}

pub fn main() {
    let gapp = gtk::Application::builder()
        .application_id("io.github.sharkjpg.LiteWall")
        .build();
    gapp.connect_activate(|gapp| {
        // A second launch focuses the open window instead of opening another.
        if let Some(w) = gapp.active_window() {
            w.present();
            return;
        }
        build(gapp)
    });
    gapp.run_with_args::<&str>(&[]);
}

// Tests for the "Pause on battery" checkbox decision; no display is needed.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // A confirmed request keeps the requested state, switching on or off.
    fn battery_toggle_on_and_off() {
        for on in [true, false] {
            let reply = Ok(json!({"ok":true,"msg":"done"}));
            assert_eq!(battery_toggle(on, reply), (on, "done".into()));
        }
    }

    #[test]
    // A request the daemon did not confirm restores the previous state and shows the error.
    fn battery_toggle_daemon_error_reverts() {
        let reply = Err("timed out".into());
        assert_eq!(battery_toggle(false, reply), (true, "timed out".into()));
    }

    #[test]
    // The real failed-save reply also restores the previous state.
    fn battery_toggle_save_error_reverts() {
        let full = |_: &Config| Err(std::io::Error::other("full"));
        let reply = daemon::set_battery(&mut Config::default(), true, full);
        let want = (false, "save config: full".into());
        assert_eq!(battery_toggle(true, Ok(reply)), want);
    }
}
