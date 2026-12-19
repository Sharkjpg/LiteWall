//! KDE Plasma (Wayland) integration.
//!
//! KWin keeps wlr-layer-shell `background` surfaces in the same stacking layer as Plasma's own
//! desktop windows (the ones that draw Plasma's wallpaper, desktop widgets and icons). Those
//! windows are opaque, so either Plasma's wallpaper covers LiteWall or LiteWall covers the
//! widgets, and Plasma re-raises its desktop window when it is clicked or enters edit mode.
//!
//! So on Plasma, LiteWall becomes Plasma's wallpaper plugin instead of fighting it:
//!
//! * A tiny Plasma wallpaper plugin (`org.litewall.wallpaper`) is installed. It makes the
//!   desktop window see-through, so Plasma's widgets, icons and edit mode are drawn over
//!   LiteWall's surface below. On a monitor LiteWall isn't showing anything on (or when
//!   LiteWall isn't running) it shows the image that was Plasma's wallpaper before.
//!   The daemon marks the monitors it draws on with a file per output in
//!   `$XDG_RUNTIME_DIR/litewall/screens/`, which the plugin polls.
//! * Each Plasma desktop is switched to that plugin (the previous image is remembered;
//!   `litewall plasma off` puts it back).
//! * A KWin script keeps Plasma's desktop windows above LiteWall's surfaces on each output.
//!
//! Everything here is best effort: any failure is logged and LiteWall runs as before.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const PLUGIN_ID: &str = "org.litewall.wallpaper";
const SCRIPT_NAME: &str = "litewall-plasma-desktop-above";

const PLUGIN_METADATA: &str = r#"{
    "KPackageStructure": "Plasma/Wallpaper",
    "KPlugin": {
        "Description": "Shows the LiteWall live wallpaper behind Plasma's widgets",
        "Icon": "preferences-desktop-wallpaper",
        "Id": "org.litewall.wallpaper",
        "License": "MIT",
        "Name": "LiteWall",
        "Version": "1"
    },
    "X-Plasma-API-Minimum-Version": "6.0"
}
"#;

const PLUGIN_CONFIG: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<kcfg xmlns="http://www.kde.org/standards/kcfg/1.0"
      xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"
      xsi:schemaLocation="http://www.kde.org/standards/kcfg/1.0 http://www.kde.org/standards/kcfg/1.0/kcfg.xsd">
  <kcfgfile name=""/>
  <group name="General">
    <entry name="FallbackImage" type="String"><default></default></entry>
    <entry name="FallbackPlugin" type="String"><default>org.kde.image</default></entry>
  </group>
</kcfg>
"#;

const PLUGIN_QML: &str = r#"// LiteWall's Plasma wallpaper: a see-through desktop so LiteWall's live wallpaper, drawn
// below Plasma's desktop window, shows behind the widgets. Shows the previous wallpaper
// image on a monitor LiteWall isn't drawing on.
import QtQuick
import QtQuick.Window
import org.kde.plasma.plasmoid

WallpaperItem {
    id: root

    // Filled in by LiteWall when it installs the plugin.
    readonly property string markerDir: "__MARKERS__"
    readonly property string frameDir: "__FRAMES__"
    readonly property string marker: root.Screen.name
        ? "file://" + markerDir + "/" + root.Screen.name + ".png" : ""
    readonly property string frameUrl: root.Screen.name
        ? "file://" + frameDir + "/" + root.Screen.name + ".jpg" : ""
    // Edit mode shrinks the desktop and paints it over LiteWall's surface: LiteWall then
    // writes a few frames a second, shown here double-buffered (no flicker on reload).
    property int front: 0
    property bool showFrames: false
    readonly property bool live: probe.status === Image.Ready

    function clearWindow() {
        const w = root.Window.window;
        if (w && w.color.a !== 0) {
            w.color = "transparent";
        }
    }
    Component.onCompleted: clearWindow()
    Window.onWindowChanged: clearWindow()

    // Is LiteWall drawing on this monitor? Polls a marker file the daemon keeps up to date.
    Image {
        id: probe
        visible: false
        cache: false
        asynchronous: false
        source: root.marker
    }
    Timer {
        interval: 2000
        running: true
        repeat: true
        onTriggered: {
            root.clearWindow();
            probe.source = "";
            probe.source = root.marker;
        }
    }

    Timer {
        interval: 400
        running: root.frameUrl !== ""
        repeat: true
        onTriggered: {
            const back = root.front === 0 ? frame1 : frame0;
            back.source = "";
            back.source = root.frameUrl;
        }
    }
    Image {
        id: frame0
        anchors.fill: parent
        fillMode: Image.PreserveAspectCrop
        cache: false
        asynchronous: true
        visible: root.showFrames && root.front === 0
        onStatusChanged: {
            if (status === Image.Ready) { root.front = 0; root.showFrames = true; }
            else if (status === Image.Error) root.showFrames = false;
        }
    }
    Image {
        id: frame1
        anchors.fill: parent
        fillMode: Image.PreserveAspectCrop
        cache: false
        asynchronous: true
        visible: root.showFrames && root.front === 1
        onStatusChanged: {
            if (status === Image.Ready) { root.front = 1; root.showFrames = true; }
            else if (status === Image.Error) root.showFrames = false;
        }
    }

    Rectangle {
        anchors.fill: parent
        visible: !root.live
        color: "black"
        Image {
            anchors.fill: parent
            fillMode: Image.PreserveAspectCrop
            asynchronous: true
            sourceSize.width: width
            sourceSize.height: height
            source: root.live ? "" : (root.configuration.FallbackImage || "")
        }
    }
}
"#;

/// The KWin script (KWin 6 scripting API): keep Plasma's desktop windows above LiteWall's
/// surfaces on the same output. `__PID__` is the daemon's pid.
const KWIN_SCRIPT: &str = r#"// Loaded by LiteWall: keep Plasma's (see-through) desktop windows, with their widgets,
// above LiteWall's wallpaper surfaces.
const LW_PID = __PID__;
let busy = false;
let recent = [];
function sameOutput(a, b) {
    return !!a.output && !!b.output && a.output.name === b.output.name;
}
function fix() {
    if (busy) return;
    // Never fight another script in a tight loop: at most 20 fixes per 2 s.
    const now = Date.now();
    recent = recent.filter(t => now - t < 2000);
    if (recent.length >= 20) return;
    busy = true;
    try {
        const order = workspace.stackingOrder;
        const raise = [];
        for (let i = 0; i < order.length; i++) {
            const d = order[i];
            if (!d.desktopWindow || d.pid === LW_PID) continue;
            for (let j = i + 1; j < order.length; j++) {
                const w = order[j];
                if (w.pid === LW_PID && sameOutput(w, d)) {
                    raise.push(d);
                    break;
                }
            }
        }
        if (raise.length > 0) {
            recent.push(now);
            for (const d of raise) workspace.raiseWindow(d);
        }
    } finally {
        busy = false;
    }
}
// KWin 6 has no workspace-wide stacking signal for scripts; every window reports its own
// stacking position changes. Watch Plasma's desktop windows and our own surfaces.
function watch(w) {
    if (w.desktopWindow || w.pid === LW_PID) {
        w.stackingOrderChanged.connect(fix);
        w.outputChanged.connect(fix);
    }
}
workspace.stackingOrder.forEach(watch);
workspace.windowAdded.connect(function (w) { watch(w); fix(); });
workspace.windowActivated.connect(fix);
fix();
"#;

/// Plasma script: switch every desktop to LiteWall's wallpaper plugin, remembering the
/// previous image. Prints the number of desktops switched.
const SWITCH_SCRIPT: &str = r#"
var n = 0;
desktops().forEach(function (d) {
    if (d.wallpaperPlugin !== "__PLUGIN__") {
        var prev = d.wallpaperPlugin;
        var img = "";
        if (prev === "org.kde.image") {
            d.currentConfigGroup = ["Wallpaper", "org.kde.image", "General"];
            img = d.readConfig("Image", "");
        }
        // Switch first: settings written before the plugin is loaded don't reach it until
        // Plasma restarts.
        d.wallpaperPlugin = "__PLUGIN__";
        d.currentConfigGroup = ["Wallpaper", "__PLUGIN__", "General"];
        d.writeConfig("FallbackPlugin", prev);
        d.writeConfig("FallbackImage", img);
        n++;
    }
});
print(n);
"#;

/// Plasma script: put the previous wallpaper back on every desktop using LiteWall's plugin.
const RESTORE_SCRIPT: &str = r#"
var n = 0;
desktops().forEach(function (d) {
    if (d.wallpaperPlugin !== "__PLUGIN__") return;
    d.currentConfigGroup = ["Wallpaper", "__PLUGIN__", "General"];
    var prev = d.readConfig("FallbackPlugin", "org.kde.image") || "org.kde.image";
    var img = d.readConfig("FallbackImage", "");
    if (prev === "__PLUGIN__") prev = "org.kde.image";
    d.wallpaperPlugin = prev;
    if (prev === "org.kde.image" && img !== "") {
        d.currentConfigGroup = ["Wallpaper", "org.kde.image", "General"];
        d.writeConfig("Image", img);
    }
    n++;
});
print(n);
"#;

/// Whether the session looks like KDE Plasma (KWin).
pub fn is_kde() -> bool {
    [
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
    ]
    .iter()
    .filter_map(std::env::var_os)
    .any(|v| {
        let v = v.to_string_lossy().to_ascii_lowercase();
        v.contains("kde") || v.contains("plasma")
    })
}

/// Where the per-output "LiteWall is drawing here" markers live.
pub fn marker_dir() -> PathBuf {
    crate::config::xdg_dir("XDG_RUNTIME_DIR", ".cache")
        .join("litewall")
        .join("screens")
}

/// Where edit-mode preview frames go (one JPEG per output).
pub fn frame_dir() -> PathBuf {
    crate::config::xdg_dir("XDG_RUNTIME_DIR", ".cache")
        .join("litewall")
        .join("frames")
}

static EDIT_MODE: AtomicBool = AtomicBool::new(false);
static FRAMES_BUSY: AtomicBool = AtomicBool::new(false);

/// Whether Plasma is in edit mode (its desktop then covers LiteWall's surfaces).
pub fn edit_mode() -> bool {
    EDIT_MODE.load(Ordering::Relaxed)
}

/// Save preview frames (RGBA) for Plasma's edit mode, scaled down and encoded on a worker
/// thread so the render loop never waits. Skipped while the previous batch is still busy.
pub fn write_frames(frames: Vec<(String, u32, u32, Vec<u8>)>) {
    if frames.is_empty() || FRAMES_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("plasma-frames".into())
        .spawn(move || {
            let dir = frame_dir();
            let _ = std::fs::create_dir_all(&dir);
            for (name, w, h, px) in frames {
                if name.is_empty() || name.contains('/') {
                    continue;
                }
                let Some(img) = image::RgbaImage::from_raw(w, h, px) else {
                    continue;
                };
                let scale = (960.0 / w.max(1) as f32).min(1.0);
                let (tw, th) = (
                    ((w as f32 * scale) as u32).max(1),
                    ((h as f32 * scale) as u32).max(1),
                );
                let small =
                    image::imageops::resize(&img, tw, th, image::imageops::FilterType::Triangle);
                let rgb = image::DynamicImage::ImageRgba8(small).to_rgb8();
                let tmp = dir.join(format!(".{name}.jpg.tmp"));
                let ok = std::fs::File::create(&tmp)
                    .map(std::io::BufWriter::new)
                    .ok()
                    .and_then(|mut f| {
                        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 80)
                            .encode_image(&rgb)
                            .ok()
                    })
                    .is_some();
                if ok {
                    let _ = std::fs::rename(&tmp, dir.join(format!("{name}.jpg")));
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
            FRAMES_BUSY.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        FRAMES_BUSY.store(false, Ordering::Release);
    }
}

/// Edit mode ended: drop the preview frames (the plugin goes see-through again).
pub fn clear_frames() {
    let _ = std::fs::remove_dir_all(frame_dir());
}

/// Smallest valid PNG (1x1, transparent): the plugin only checks that it loads.
const MARKER_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0B, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x60, 0x00, 0x02, 0x00,
    0x00, 0x05, 0x00, 0x01, 0x7A, 0x5E, 0xAB, 0x3F, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44,
    0xAE, 0x42, 0x60, 0x82,
];

/// Set while this process runs the integration (only the daemon does).
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Record which outputs LiteWall is drawing on (no-op unless this process runs the
/// integration). Recreates the folder if something removed it.
pub fn publish(outputs: &[(String, bool)]) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let dir = marker_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    for (name, live) in outputs {
        if name.is_empty() || name.contains('/') {
            continue;
        }
        let f = dir.join(format!("{name}.png"));
        if *live {
            if !f.is_file() {
                let _ = std::fs::write(&f, MARKER_PNG);
            }
        } else {
            let _ = std::fs::remove_file(&f);
        }
    }
}

fn plugin_dir() -> PathBuf {
    crate::config::xdg_dir("XDG_DATA_HOME", ".local/share")
        .join("plasma")
        .join("wallpapers")
        .join(PLUGIN_ID)
}

/// Write the plugin files; `true` if anything changed (Plasma must reload to see it).
fn install_plugin() -> Result<bool, String> {
    let dir = plugin_dir();
    let mut changed = false;
    let clean = |p: PathBuf| p.to_string_lossy().replace(['"', '\\'], "");
    let qml = PLUGIN_QML
        .replace("__MARKERS__", &clean(marker_dir()))
        .replace("__FRAMES__", &clean(frame_dir()));
    for (rel, body) in [
        ("metadata.json", PLUGIN_METADATA),
        ("contents/ui/main.qml", qml.as_str()),
        ("contents/config/main.xml", PLUGIN_CONFIG),
    ] {
        let p = dir.join(rel);
        if std::fs::read_to_string(&p).ok().as_deref() == Some(body) {
            continue;
        }
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(&p, body).map_err(|e| format!("{}: {e}", p.display()))?;
        changed = true;
    }
    Ok(changed)
}

fn plasma_eval(conn: &zbus::blocking::Connection, script: &str) -> Result<String, String> {
    let p = zbus::blocking::Proxy::new(
        conn,
        "org.kde.plasmashell",
        "/PlasmaShell",
        "org.kde.PlasmaShell",
    )
    .map_err(|e| e.to_string())?;
    p.call("evaluateScript", &(script,))
        .map_err(|e| format!("plasmashell: {e}"))
}

fn plasma_running(conn: &zbus::blocking::Connection) -> bool {
    let Ok(name) = zbus::names::BusName::try_from("org.kde.plasmashell") else {
        return false;
    };
    zbus::blocking::fdo::DBusProxy::new(conn)
        .ok()
        .and_then(|d| d.name_has_owner(name).ok())
        .unwrap_or(false)
}

/// Wait up to `limit` for plasmashell to own its D-Bus name.
fn wait_for_plasma(conn: &zbus::blocking::Connection, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    loop {
        if plasma_running(conn) {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Restart plasmashell (its desktop, panels and widgets come straight back).
fn restart_plasma(conn: &zbus::blocking::Connection) -> Result<(), String> {
    crate::info!("Plasma: restarting plasmashell to load the LiteWall wallpaper plugin");
    let ok = std::process::Command::new("systemctl")
        .args(["--user", "restart", "plasma-plasmashell.service"])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        // Not started by systemd: ask it to quit and start it again ourselves.
        let _ = std::process::Command::new("kquitapp6")
            .arg("plasmashell")
            .status();
        std::thread::sleep(Duration::from_secs(1));
        std::process::Command::new("kstart")
            .arg("plasmashell")
            .spawn()
            .map_err(|e| format!("start plasmashell: {e}"))?;
    }
    std::thread::sleep(Duration::from_secs(1));
    if wait_for_plasma(conn, Duration::from_secs(30)) {
        // Give it a moment to create the desktops before scripting them.
        std::thread::sleep(Duration::from_secs(2));
        Ok(())
    } else {
        Err("plasmashell did not come back".into())
    }
}

fn switch_desktops(conn: &zbus::blocking::Connection) -> Result<u32, String> {
    let script = SWITCH_SCRIPT.replace("__PLUGIN__", PLUGIN_ID);
    let out = plasma_eval(conn, &script)?;
    Ok(out.trim().parse().unwrap_or(0))
}

/// Put Plasma's previous wallpaper back (`litewall plasma off`). Returns desktops changed.
pub fn restore_plasma_wallpaper() -> Result<u32, String> {
    let conn = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
    if !plasma_running(&conn) {
        return Err("plasmashell is not running".into());
    }
    let out = plasma_eval(&conn, &RESTORE_SCRIPT.replace("__PLUGIN__", PLUGIN_ID))?;
    Ok(out.trim().parse().unwrap_or(0))
}

fn scripting(conn: &zbus::blocking::Connection) -> zbus::Result<zbus::blocking::Proxy<'static>> {
    zbus::blocking::Proxy::new(conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting")
}

fn setup_plasma(conn: &zbus::blocking::Connection) -> Result<(), String> {
    let changed = install_plugin()?;
    if !wait_for_plasma(conn, Duration::from_secs(120)) {
        return Err("plasmashell is not running".into());
    }
    let n = switch_desktops(conn)?;
    // Plasma only lists wallpaper plugins at startup, and a desktop window can only become
    // see-through if the plugin is active when Plasma creates it: restart plasmashell once
    // after installing/updating the plugin or switching desktops to it.
    if changed || n > 0 {
        restart_plasma(conn)?;
    }
    crate::info!(
        "Plasma: LiteWall shows behind Plasma's widgets{}",
        if n > 0 {
            format!(" ({n} desktop(s) switched to the LiteWall wallpaper plugin)")
        } else {
            String::new()
        }
    );
    Ok(())
}

/// The running integration; the KWin script and markers are removed on drop. Plasma keeps
/// using the plugin, which then shows the previous image until LiteWall runs again.
pub struct PlasmaIntegration {
    conn: zbus::blocking::Connection,
    script_path: PathBuf,
    stop: Arc<AtomicBool>,
}

impl PlasmaIntegration {
    /// Start on KDE Plasma unless turned off; `None` elsewhere or on error.
    pub fn start(enabled: bool) -> Option<PlasmaIntegration> {
        if !enabled || std::env::var_os("LITEWALL_NO_PLASMA").is_some() || !is_kde() {
            return None;
        }
        match Self::try_start() {
            Ok(p) => Some(p),
            Err(e) => {
                crate::warn!(
                    "Plasma integration unavailable ({e}); Plasma's desktop may cover the wallpaper"
                );
                None
            }
        }
    }

    fn try_start() -> Result<PlasmaIntegration, String> {
        let conn = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
        let dir = marker_dir();
        // Stale markers from a crashed daemon would hide Plasma's fallback image.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let script_path = dir
            .parent()
            .unwrap_or(&dir)
            .join(format!("kwin-{}.js", std::process::id()));
        let p = PlasmaIntegration {
            conn,
            script_path,
            stop: Arc::new(AtomicBool::new(false)),
        };
        p.load_kwin_script()?;
        ACTIVE.store(true, Ordering::Relaxed);
        // Plasma may still be starting at login: finish in the background, then follow
        // Plasma's edit mode (cheap D-Bus property read a few times a second).
        let conn = p.conn.clone();
        let stop = p.stop.clone();
        std::thread::Builder::new()
            .name("plasma".into())
            .spawn(move || {
                if let Err(e) = setup_plasma(&conn) {
                    crate::warn!("Plasma wallpaper plugin: {e}");
                }
                watch_edit_mode(&conn, &stop);
            })
            .map_err(|e| e.to_string())?;
        Ok(p)
    }

    fn load_kwin_script(&self) -> Result<(), String> {
        std::fs::write(
            &self.script_path,
            KWIN_SCRIPT.replace("__PID__", &std::process::id().to_string()),
        )
        .map_err(|e| format!("{}: {e}", self.script_path.display()))?;
        let s = scripting(&self.conn).map_err(|e| e.to_string())?;
        // Scripts left by a daemon that crashed (or by older LiteWall versions).
        for old in [SCRIPT_NAME, "litewall-keep-above-plasma-desktop"] {
            let _ = s.call::<_, _, bool>("unloadScript", &(old,));
        }
        let id: i32 = s
            .call(
                "loadScript",
                &(self.script_path.to_string_lossy().as_ref(), SCRIPT_NAME),
            )
            .map_err(|e| format!("KWin loadScript: {e}"))?;
        if id < 0 {
            return Err("KWin refused the script".into());
        }
        // KWin 6 exposes each script at /Scripting/Script<id>; start() runs any not yet running.
        let run = zbus::blocking::Proxy::new(
            &self.conn,
            "org.kde.KWin",
            format!("/Scripting/Script{id}"),
            "org.kde.kwin.Script",
        )
        .and_then(|p| p.call::<_, _, ()>("run", &()));
        if run.is_err() {
            s.call::<_, _, ()>("start", &())
                .map_err(|e| format!("KWin start: {e}"))?;
        }
        // A script that throws while starting is unloaded again by KWin.
        std::thread::sleep(Duration::from_millis(100));
        let loaded: bool = s
            .call("isScriptLoaded", &(SCRIPT_NAME,))
            .map_err(|e| format!("KWin isScriptLoaded: {e}"))?;
        if loaded {
            Ok(())
        } else {
            Err("the KWin script failed to start (see the KWin log)".into())
        }
    }
}

fn watch_edit_mode(conn: &zbus::blocking::Connection, stop: &AtomicBool) {
    let shell = |c| {
        zbus::blocking::Proxy::new(
            c,
            "org.kde.plasmashell",
            "/PlasmaShell",
            "org.kde.PlasmaShell",
        )
    };
    while !stop.load(Ordering::Relaxed) {
        // Re-create the proxy each time: plasmashell may restart and property values are
        // cached per proxy.
        let on = shell(conn)
            .ok()
            .and_then(|p| p.get_property::<bool>("editMode").ok())
            .unwrap_or(false);
        if on != EDIT_MODE.swap(on, Ordering::Relaxed) {
            crate::info!("Plasma edit mode {}", if on { "on" } else { "off" });
            crate::daemon::wake();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    EDIT_MODE.store(false, Ordering::Relaxed);
}

impl Drop for PlasmaIntegration {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Relaxed);
        self.stop.store(true, Ordering::Relaxed);
        clear_frames();
        if let Ok(s) = scripting(&self.conn) {
            let _ = s.call::<_, _, bool>("unloadScript", &(SCRIPT_NAME,));
        }
        let _ = std::fs::remove_file(&self.script_path);
        // No markers: Plasma shows the previous image on every monitor until we're back.
        let _ = std::fs::remove_dir_all(marker_dir());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_png_is_a_valid_image() {
        let img = image::load_from_memory(MARKER_PNG).unwrap();
        assert_eq!((img.width(), img.height()), (1, 1));
    }

    #[test]
    fn plugin_metadata_is_valid_json() {
        let v: serde_json::Value = serde_json::from_str(PLUGIN_METADATA).unwrap();
        assert_eq!(v["KPlugin"]["Id"], PLUGIN_ID);
    }
}
