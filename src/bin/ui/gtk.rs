//! The wallpaper browser as a GTK 4 window: same controls and behaviour as the
//! Win32 controller. All UI state lives on the GTK main loop; worker threads
//! (library scan, IPC requests, preview decoding) report back over a channel.
use super::library;
use gtk4::{self as gtk, gdk, glib, pango, prelude::*};
use litewall::{compat::Grade, ipc};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::mpsc::Sender,
    thread,
    time::{Duration, Instant},
};

const RATES: [u64; 8] = [0, 15, 24, 30, 48, 60, 90, 120];
const FITS: [&str; 3] = ["Cover", "Contain", "Stretch"];
const HELP: &str = "Select a wallpaper. Enter to apply  ·  Esc to close";

fn dot_color(g: usize) -> &'static str {
    match g {
        0 => "#2ea043",
        1 => "#e8b600",
        2 => "#d73a49",
        _ => "#969696",
    }
}

enum Event {
    Library(Vec<library::Entry>),
    Preview(usize, Option<library::Thumb>),
    Reply(String, Result<Value, String>),
}

#[derive(Clone)]
struct Inbox(async_channel::Sender<Event>);
impl Inbox {
    fn post(&self, e: Event) {
        let _ = self.0.send_blocking(e);
    }
}

struct Ui {
    window: gtk::ApplicationWindow,
    stats: gtk::Label,
    model: gtk::StringList,
    selection: gtk::SingleSelection,
    compat: gtk::Label,
    preview: gtk::Picture,
    no_preview: gtk::Label,
    display: gtk::DropDown,
    displays: gtk::StringList,
    fit: gtk::DropDown,
    fps: gtk::DropDown,
    fps_model: gtk::StringList,
    current: gtk::Label,
    play: gtk::Button,
    clear: gtk::Button,
    auto: gtk::CheckButton,
    idle: gtk::DropDown,
    apply: gtk::Button,
    info: gtk::Label,
}

/// The grade dot of each bound row, by position, so a regrade can recolour them
/// (ListView does not rebind rows whose item is unchanged).
type Dots = Rc<RefCell<std::collections::HashMap<u32, glib::WeakRef<gtk::Label>>>>;

fn set_dot(dot: &gtk::Label, grade: usize) {
    dot.set_markup(&format!("<span foreground='{}'>●</span>", dot_color(grade)));
}

struct App {
    ui: Ui,
    dots: Dots,
    inbox: Inbox,
    previews: Sender<(usize, PathBuf)>,
    entries: Rc<RefCell<Vec<library::Entry>>>,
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
}

impl App {
    fn index(&self) -> usize {
        self.ui.selection.selected() as usize
    }
    fn grade_of(&self, i: usize) -> Option<Grade> {
        self.entries.borrow().get(i).map(|e| e.grade())
    }
    fn counts(&self) -> [usize; 4] {
        let mut c = [0; 4];
        for e in self.entries.borrow().iter() {
            c[e.grade() as usize] += 1;
        }
        c
    }
    fn stats(&self) {
        let [g, y, r, u] = self.counts();
        let s = if u > 0 {
            format!("{g} green  ·  {y} yellow  ·  {r} red")
        } else {
            format!(
                "{}  ·  {g} green  ·  {y} yellow  ·  {r} red",
                self.entries.borrow().len()
            )
        };
        self.ui.stats.set_text(&s);
    }
    fn compat_line(&self) {
        let entries = self.entries.borrow();
        let (class, text) = match entries.get(self.index()) {
            None => (None, String::new()),
            Some(e) => {
                let why = e.verdict.reasons.join("; ");
                match e.grade() {
                    Grade::Green => (Some("success"), "Green: works fully in LiteWall.".into()),
                    Grade::Yellow => (
                        Some("warning"),
                        format!("Yellow: works, with issues: {why}"),
                    ),
                    Grade::Red => (Some("error"), format!("Red: won't work in LiteWall: {why}")),
                    Grade::Unknown if self.checking => (
                        None,
                        format!(
                            "Checking compatibility in the background… {} left",
                            entries
                                .iter()
                                .filter(|e| e.grade() == Grade::Unknown)
                                .count()
                        ),
                    ),
                    Grade::Unknown => (None, "Not checked yet.".into()),
                }
            }
        };
        for c in ["success", "warning", "error"] {
            self.ui.compat.remove_css_class(c);
        }
        if let Some(c) = class {
            self.ui.compat.add_css_class(c);
        }
        self.ui.compat.set_text(&text);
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
        if (fresh || exited) && library::regrade(&mut self.entries.borrow_mut(), !exited) {
            let entries = self.entries.borrow();
            for (pos, dot) in self.dots.borrow().iter() {
                if let (Some(dot), Some(e)) = (dot.upgrade(), entries.get(*pos as usize)) {
                    set_dot(&dot, e.grade() as usize);
                }
            }
            drop(entries);
            self.stats();
            self.compat_line();
            self.buttons();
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
        self.batch_from = left;
        self.checker = library::check_in_background();
        self.checking = self.checker.is_some();
    }
    fn buttons(&self) {
        let online = self.state["ok"] == true;
        let n = self.entries.borrow().len();
        let red = self.grade_of(self.index()) == Some(Grade::Red);
        self.ui
            .apply
            .set_sensitive(!self.busy && self.index() < n && !red);
        self.ui.play.set_sensitive(!self.busy && online);
        self.ui.clear.set_sensitive(!self.busy && online);
        self.ui
            .fps
            .set_sensitive(!self.busy && self.state["fps_cap"].is_number());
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
                if cmd == "set" {
                    ipc::start_daemon()?;
                }
                let send =
                    |r: &Value| ipc::request(r).map_err(|e| format!("Renderer unavailable: {e}"));
                let reply = send(&req)?;
                if reply["ok"] != true {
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
            self.ui.current.set_text(&format!(
                "Current:  {}",
                m["wallpaper"].as_str().unwrap_or("none")
            ));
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
        }
        if self.devices.len() > 1 {
            self.ui.display.set_selected(1);
        }
    }
    fn status(&mut self, cmd: &str, state: Value) {
        self.state = state;
        self.fill_displays();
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
            "set" => "Wallpaper applied.",
            "clear" => "Wallpaper cleared.",
            "scene_fps" => "Scene FPS updated for all displays. Video uses its native timing.",
            _ => HELP,
        });
    }
    fn change(&self) {
        let i = self.index();
        self.show_preview(i, None, false);
        if let Some(path) = self.entries.borrow().get(i).and_then(|e| e.preview.clone()) {
            let _ = self.previews.send((i, path));
        }
        self.compat_line();
        self.buttons();
    }
    /// `done`: the worker has answered, so no picture means there is none to show.
    fn show_preview(&self, i: usize, thumb: Option<library::Thumb>, done: bool) {
        if i != self.index() {
            return;
        }
        match thumb {
            Some(t) => {
                let stride = t.width as usize * 4;
                let tex = gdk::MemoryTexture::new(
                    t.width as i32,
                    t.height as i32,
                    gdk::MemoryFormat::R8g8b8a8,
                    &glib::Bytes::from_owned(t.rgba),
                    stride,
                );
                self.ui.preview.set_paintable(Some(&tex));
                self.ui.no_preview.set_visible(false);
            }
            None => {
                self.ui.preview.set_paintable(None::<&gdk::Paintable>);
                let none = self
                    .entries
                    .borrow()
                    .get(i)
                    .is_some_and(|e| e.preview.is_none());
                self.ui.no_preview.set_visible(done || none);
            }
        }
    }
    fn event(&mut self, event: Event) {
        match event {
            Event::Library(entries) => {
                let keep = (!self.entries.borrow().is_empty()).then(|| self.index());
                let labels: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
                let old = self.ui.model.n_items();
                *self.entries.borrow_mut() = Vec::new();
                self.ui.model.splice(0, old, &labels);
                *self.entries.borrow_mut() = entries;
                let n = self.ui.model.n_items();
                self.ui.model.items_changed(0, n, n);
                self.cache_seen = library::cache_stamp();
                let left = self.counts()[3];
                if left > 0 {
                    self.start_batch(left);
                }
                self.stats();
                if n == 0 {
                    self.ui
                        .current
                        .set_text("Add media to ~/.local/share/litewall/presets and reopen.");
                } else {
                    let i = keep.unwrap_or(0).min(n as usize - 1) as u32;
                    self.ui.selection.set_selected(i);
                    // GTK 4.0 has no ListView::scroll_to; the selected row is the
                    // first one on a fresh list, and a rescan keeps the view.
                    self.change();
                }
            }
            Event::Preview(i, t) => self.show_preview(i, t, true),
            Event::Reply(cmd, result) => {
                self.busy = false;
                match result {
                    Ok(v) => {
                        if cmd == "set" && self.ui.auto.is_active() {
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
        let i = self.index();
        let entries = self.entries.borrow();
        let Some(e) = entries.get(i) else {
            return;
        };
        if e.grade() == Grade::Red {
            let why = e.verdict.reasons.join("; ");
            self.ui
                .info
                .set_text(&format!("Can't apply this one: {why}"));
            return;
        }
        let req = json!({
            "cmd": "set",
            "monitor": self.device(),
            "path": e.spec,
            "fit": FITS.get(self.ui.fit.selected() as usize).unwrap_or(&"Cover"),
        });
        drop(entries);
        self.request(req);
    }
}

fn label(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    l
}

fn dropdown(model: &gtk::StringList) -> gtk::DropDown {
    gtk::DropDown::new(Some(model.clone()), None::<gtk::Expression>)
}

fn build(gapp: &gtk::Application) {
    let window = gtk::ApplicationWindow::builder()
        .application(gapp)
        .title("LiteWall")
        .default_width(722)
        .default_height(600)
        .build();

    // Left: title, list, compatibility line.
    let title = gtk::Label::new(None);
    title.set_markup("<span size='x-large' weight='bold'>Wallpapers</span>");
    title.set_xalign(0.0);
    let stats = gtk::Label::new(None);
    stats.set_xalign(1.0);
    stats.set_hexpand(true);
    stats.add_css_class("dim-label");
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    head.append(&title);
    head.append(&stats);

    let entries: Rc<RefCell<Vec<library::Entry>>> = Rc::default();
    let model = gtk::StringList::new(&[]);
    let selection = gtk::SingleSelection::new(Some(model.clone()));
    selection.set_autoselect(true);
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_margin_start(6);
        row.set_margin_end(4);
        row.set_margin_top(2);
        row.set_margin_bottom(2);
        let dot = gtk::Label::new(None);
        let text = gtk::Label::new(None);
        text.set_xalign(0.0);
        text.set_ellipsize(pango::EllipsizeMode::End);
        text.set_hexpand(true);
        row.append(&dot);
        row.append(&text);
        item.set_child(Some(&row));
    });
    let dots: Dots = Rc::default();
    let rows = entries.clone();
    let bound = dots.clone();
    factory.connect_unbind(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        bound.borrow_mut().remove(&item.position());
    });
    let bound = dots.clone();
    factory.connect_bind(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let Some(row) = item.child().and_downcast::<gtk::Box>() else {
            return;
        };
        let dot = row.first_child().and_downcast::<gtk::Label>().unwrap();
        let text = dot.next_sibling().and_downcast::<gtk::Label>().unwrap();
        let s = item
            .item()
            .and_downcast::<gtk::StringObject>()
            .map(|o| o.string().to_string())
            .unwrap_or_default();
        text.set_text(&s);
        let g = rows
            .try_borrow()
            .ok()
            .and_then(|r| r.get(item.position() as usize).map(|e| e.grade() as usize))
            .unwrap_or(3);
        set_dot(&dot, g);
        bound.borrow_mut().insert(item.position(), dot.downgrade());
    });
    let list = gtk::ListView::new(Some(selection.clone()), Some(factory));
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_width(410)
        .min_content_height(308)
        .build();
    scroll.add_css_class("frame");
    let compat = gtk::Label::new(None);
    compat.set_xalign(0.0);
    compat.set_yalign(0.0);
    compat.set_wrap(true);
    compat.set_lines(3);
    compat.set_ellipsize(pango::EllipsizeMode::End);
    compat.set_size_request(410, 56);
    let left = gtk::Box::new(gtk::Orientation::Vertical, 8);
    left.set_hexpand(true);
    left.append(&head);
    left.append(&scroll);
    left.append(&compat);

    // Right: preview, display, fit, scene FPS.
    let preview = gtk::Picture::new();
    preview.set_can_shrink(true);
    preview.set_size_request(232, 196);
    let no_preview = label("No preview");
    no_preview.set_xalign(0.5);
    no_preview.add_css_class("dim-label");
    no_preview.set_visible(false);
    let frame = gtk::Overlay::new();
    frame.set_child(Some(&preview));
    frame.add_overlay(&no_preview);
    let displays = gtk::StringList::new(&["All displays"]);
    let display = dropdown(&displays);
    let fit = dropdown(&gtk::StringList::new(&FITS));
    let fps_labels: Vec<String> = RATES
        .iter()
        .map(|r| {
            if *r == 0 {
                "Default".into()
            } else {
                r.to_string()
            }
        })
        .collect();
    let fps_model =
        gtk::StringList::new(&fps_labels.iter().map(String::as_str).collect::<Vec<_>>());
    let fps = dropdown(&fps_model);
    let fit_col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    fit_col.append(&label("Fit"));
    fit_col.append(&fit);
    fit_col.set_hexpand(true);
    let fps_col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    fps_col.append(&label("Scene FPS"));
    fps_col.append(&fps);
    fps_col.set_hexpand(true);
    let fit_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    fit_row.append(&fit_col);
    fit_row.append(&fps_col);
    let right = gtk::Box::new(gtk::Orientation::Vertical, 6);
    right.set_size_request(232, -1);
    right.append(&label("Preview"));
    right.append(&frame);
    let gap = gtk::Box::new(gtk::Orientation::Vertical, 0);
    gap.set_vexpand(true);
    right.append(&gap);
    right.append(&label("Display"));
    right.append(&display);
    right.append(&fit_row);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 22);
    top.set_vexpand(true);
    top.append(&left);
    top.append(&right);

    // Bottom: current wallpaper, actions, status line.
    let current = label("");
    current.set_ellipsize(pango::EllipsizeMode::Middle);
    let play = gtk::Button::with_label("Pause");
    let clear = gtk::Button::with_label("Clear");
    let auto = gtk::CheckButton::with_label("Auto-close on apply");
    let idle_secs = std::env::var("LITEWALL_UI_IDLE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60u64);
    let mut timeouts = vec![0, 30, 60, 300];
    if !timeouts.contains(&idle_secs) {
        timeouts.push(idle_secs)
    }
    let idle_labels: Vec<String> = timeouts
        .iter()
        .map(|t| {
            if *t == 0 {
                "Off".into()
            } else {
                format!("{t} sec")
            }
        })
        .collect();
    let idle = dropdown(&gtk::StringList::new(
        &idle_labels.iter().map(String::as_str).collect::<Vec<_>>(),
    ));
    idle.set_selected(timeouts.iter().position(|t| *t == idle_secs).unwrap_or(2) as u32);
    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("suggested-action");
    apply.set_size_request(114, -1);
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.append(&play);
    actions.append(&clear);
    actions.append(&auto);
    actions.append(&spacer);
    actions.append(&label("Idle"));
    actions.append(&idle);
    actions.append(&apply);
    let info = label("Connecting…");
    info.set_wrap(true);
    info.add_css_class("dim-label");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_start(20);
    root.set_margin_end(20);
    root.set_margin_top(14);
    root.set_margin_bottom(16);
    root.append(&top);
    root.append(&current);
    root.append(&actions);
    root.append(&info);
    window.set_child(Some(&root));
    window.set_default_widget(Some(&apply));

    // Displays: ask the desktop directly; the daemon's status fills in if this fails.
    let mut devices = vec!["all".to_owned()];
    if let Ok(mut desktop) = litewall::desktop::Desktop::connect() {
        for m in desktop.monitors() {
            displays.append(&format!(
                "{}{}",
                m.short_name(),
                if m.primary { "   ·   Primary" } else { "" }
            ));
            devices.push(m.short_name().to_owned());
        }
    }
    display.set_selected(u32::from(devices.len() > 1));

    let (tx, rx) = async_channel::unbounded();
    let inbox = Inbox(tx);
    let scan = inbox.clone();
    thread::spawn(move || scan.post(Event::Library(library::scan())));
    let preview_inbox = inbox.clone();
    let previews = library::previews(move |i, t| preview_inbox.post(Event::Preview(i, t)));

    let app = Rc::new(RefCell::new(App {
        ui: Ui {
            window: window.clone(),
            stats,
            model,
            selection: selection.clone(),
            compat,
            preview,
            no_preview,
            display: display.clone(),
            displays,
            fit,
            fps: fps.clone(),
            fps_model,
            current,
            play: play.clone(),
            clear: clear.clone(),
            auto,
            idle: idle.clone(),
            apply: apply.clone(),
            info,
        },
        dots,
        inbox,
        previews,
        entries,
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
    }));
    app.borrow().buttons();

    // Handlers. A handler that finds the app borrowed is reacting to our own
    // programmatic change (Win32 sends no notification for those), so it skips.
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
    let f = on(|a| a.current(true));
    display.connect_selected_notify(move |_| f());
    let f = on(|a| {
        if let Some(rate) = a.rates.get(a.ui.fps.selected() as usize).copied() {
            a.request(json!({"cmd":"scene_fps","fps_cap":rate}))
        }
    });
    fps.connect_selected_notify(move |_| f());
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
    list.connect_activate(move |_, _| f());
    let f = on(|_| {});
    idle.connect_selected_notify(move |_| f());

    // Esc closes; any key, click or pointer movement counts as activity.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let a = app.clone();
    let w = window.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        if let Ok(mut a) = a.try_borrow_mut() {
            a.last = Instant::now();
        }
        if key == gdk::Key::Escape {
            w.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(keys);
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
    list.grab_focus();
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
