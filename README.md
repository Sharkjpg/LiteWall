# LiteWall

Ultra-lightweight native live wallpaper engine for Windows 11 — a near-zero-overhead
replacement for Wallpaper Engine's video/image wallpapers, written in Rust on raw
Win32 + Direct3D 11 + Media Foundation. No Electron or CEF. Web wallpapers are an
opt-in that borrows the WebView2 runtime already built into Windows 11.

* **Per-monitor D3D11 swapchains** parented behind the desktop icons (WorkerW; handles
  the Windows 11 24H2+ layout where WorkerW is a child of Progman).
* **Hardware-only video**: Media Foundation Source Reader with a DXGI device manager
  (DXVA/D3D11). Every decoded frame must be a GPU (DXGI) buffer — if Windows falls back
  to a software decoder LiteWall refuses the file and says so instead of burning CPU.
  Tested: H.264 (.mp4), VP9 (.webm), HEVC (.mkv) on an RX 9070 XT.
* **Images**: PNG/JPG/BMP (mip-mapped), animated GIF / WebP (frames live on the GPU).
* **Aggressive occlusion pausing**: maximized, fullscreen, or tiled windows covering a
  monitor (>= 97% union incl. taskbar) freeze that monitor: no Present, decoder paused,
  released after 5 s. Detected via WinEvent hooks + a 250 ms backstop poll.
  Session lock pauses everything.
* **Seamless looping**, same wallpaper on several monitors shares one decoder.
* **Tray icon** (pause/resume, reload, open log, quit) and a fast **CLI** over a named pipe.
* **Wallpaper Engine presets**: see the stage notes in `HANDOFF.md`.
* **Compatibility grades**: every wallpaper is tagged green (works fully), yellow (works,
  with listed differences) or red (won't run), in the browser and via `litewall compat`.
  Grades are cached in `compat.json` next to `config.json` and reused on every launch; a
  wallpaper is re-checked only when its files change, and the whole library once after
  LiteWall's version changes.
* **Opt-in web wallpapers** (`litewall web on`, or the checkbox in the browser): see below.

## Web wallpapers (opt-in)

Off by default. When on, `"type": "web"` wallpapers run in Microsoft Edge WebView2 (preinstalled
on Windows 11), with these limits to keep the cost low:

* **RAM budget, 50 MB by default** (`"web_memory_mb"` in config.json; `0` = unlimited). It covers
  LiteWall plus all of its WebView2 processes, as Task Manager's "Memory" column counts them.
  Windows enforces it with hard working-set caps on the WebView2 processes, plus a trim when
  the total still goes over. Only one renderer is used: cross-site iframes share it, and
  networking and the GPU run inside the browser process. Pages whose working memory is
  larger than the budget cost more CPU (Windows keeps paging them back in); raise
  `web_memory_mb` for those.
* **30 fps cap** for `requestAnimationFrame` (or the display's own FPS cap). Pages that animate
  with timers keep their own speed.
* **Covered or paused** displays hide and suspend their page: 0% CPU and GPU, and memory is
  trimmed to a few MB. A manual Pause keeps a still of the page on the desktop, the same way
  paused videos do.
* The Wallpaper Engine web API is shimmed: pages receive their properties (including property
  presets) through `wallpaperPropertyListener`. Audio visualisers get no audio, mouse input
  isn't forwarded, and user-chosen files and folders aren't supported. These show up as
  yellow grades.
* Pages run sandboxed. They have network access (some fetch weather/maps), but popups,
  downloads and permission prompts are blocked. The profile lives in
  `%LOCALAPPDATA%\LiteWall\WebView2`.

## Linux

Since v0.5.0 the daemon, the CLI and the `litewall-ui` browser also run on Linux. Same features and commands, with these Linux equivalents:

* **Drawing**: OpenGL 3.3 core over EGL instead of Direct3D 11. Wallpaper Engine scene
  shaders are translated to GLSL. Software OpenGL (llvmpipe) is refused unless
  `LITEWALL_ALLOW_SOFTWARE=1`.
* **Video**: libmpv with hardware decoding (VA-API or NVDEC via mpv's `auto-safe` list, override
  with `LITEWALL_HWDEC`). As on Windows, a file that would only decode on the CPU is refused
  unless `LITEWALL_ALLOW_SOFTWARE=1`.
* **Desktop**: on X11, one `_NET_WM_WINDOW_TYPE_DESKTOP` window per monitor (XRandR),
  click-through. On Wayland, a wlr-layer-shell background surface per output (sway,
  Hyprland, river, Wayfire, labwc, niri). GNOME on Wayland has no layer-shell and is not
  supported. On KDE Plasma, LiteWall installs a small Plasma wallpaper plugin ("LiteWall") and
  switches Plasma's desktops to it: Plasma's desktop becomes see-through, so desktop widgets
  and icons sit on top of the live wallpaper, and edit mode shows live previews. Monitors
  without a LiteWall wallpaper (or LiteWall not running) show your previous Plasma wallpaper.
  Plasma restarts once (a second) when the plugin is first installed or updated.
  `litewall plasma off` restores Plasma's own wallpaper; `litewall plasma on` re-enables.
* **Pausing**: X11 uses the EWMH stacking list (maximized, fullscreen and covering windows,
  current workspace only). Wayland uses wlr-foreign-toplevel, which only reports the
  focused maximized/fullscreen window. No session-lock pause and no cursor parallax on
  Wayland. Web wallpapers are not available on Linux.
* **Pause on battery** (opt-in, Linux only): set `"pause_on_battery": true` in
  `~/.config/litewall/config.json` (default `false`), then run `litewall reload`. Wallpapers
  pause while a system battery is discharging with no mains or USB power, and resume when
  plugged in; a manual pause stays. `litewall resume` does not override it. A wallpaper that
  is not on screen yet plays until its first frame is drawn. Windows ignores the setting.
  Or run `litewall battery on|off`: it applies at once, and no argument shows the state.
  The **Pause on battery** checkbox in `litewall-ui` shows and switches the same setting.
* **Browser**: `litewall-ui` is a GTK 4 window laid out like the Win32 one: the 5-wide
  gallery with compatibility dots and playlist numbers, search and tag filters, the
  playlist editor, preview, display, fit, scene FPS, pause, clear, close after applying,
  idle timeout, dark mode (shares the Windows theme setting) and **Start at login** (the
  XDG autostart entry). Typing anywhere searches. Video previews come from the Workshop
  preview or the freedesktop thumbnail cache; the web wallpaper checkbox is left out.
  `--no-default-features` builds without GTK.
* **Playlists** work as on Windows (see below), also from the CLI:
  `litewall playlist <display> <seconds> <wallpaper>... [--random]`, `litewall playlist <display> stop`.
* **Control**: the CLI talks to the daemon over `$XDG_RUNTIME_DIR/litewall.sock`; tray
  icon via StatusNotifierItem. Settings in `~/.config/litewall`, log in
  `~/.local/state/litewall`, local presets in `~/.local/share/litewall/presets`, Wallpaper
  Engine content from the Steam library (native, Flatpak or Snap Steam).

Build with `cargo build --release` (needs `libgtk-4-dev` for the browser), or run
`scripts/package-linux.sh` for a tarball (with `install.sh`) and a `.deb`. Runtime needs
EGL, libwayland-client/egl, libX11/Xrandr/Xfixes, GTK 4 for the browser and, for video,
libmpv. See
`dist/linux/QUICKSTART.txt`.

## Download

Grab `LiteWall-vX.Y.Z-win64.zip` from the GitHub Releases page, unzip anywhere, quit Wallpaper
Engine, and run e.g. `litewall set all workshop:<id>` (see `QUICKSTART.txt` inside the zip;
`litewall presets` lists every Wallpaper Engine preset found on this PC).

On Linux, grab `LiteWall-vX.Y.Z-linux-x86_64.tar.gz` and run `./install.sh`, or install
`litewall_X.Y.Z_amd64.deb` (Debian/Ubuntu). See `QUICKSTART.txt` inside.

## Build

```
cargo build --release
```

Keep all three binaries in `target/release` together: `litewall-ui.exe` (native controller),
`litewall.exe` (CLI), and `litewalld.exe` (renderer).

## Desktop controller

Start with Windows launches litewalld.exe at sign-in for your account. The change takes effect immediately without Apply. Remove any old LiteWall Startup folder shortcut to avoid duplicate launches. If you move the folder, enable startup again from the new location.

Double-click `litewall-ui.exe`. Browse with the arrows or type a title prefix. Tab to the
display and fit selectors. Press Enter in the list, double-click, or click Apply. The first
Apply starts the daemon if necessary. Clear restores the Windows wallpaper on the selected
display(s). Pause/Resume and Scene FPS affect all displays immediately; the default scene
rate is 30. Video and image animations retain their own timing. There is no audio output.

Put loose media or project folders in `%APPDATA%\LiteWall\presets` or a `presets_dirs`
folder in `config.json`. Reopen to rescan. Installed Workshop and Wallpaper Engine projects
are discovered automatically. The native gallery requests still thumbnails from the
Windows Shell for the 25 visible tiles and the selected preview. Scrolling releases
offscreen tiles. Unchecked wallpapers are graded by a low-priority background process
that finishes on its own after the window closes, so a check is never repeated.

Dark mode is on by default. The switch saves your choice next to the config file.
Use Prev, Next, or the mouse wheel over the grid to browse 25 wallpapers (a 5 x 5 grid) at a time.

### Search

The box above the gallery searches titles and Wallpaper Engine's own tags; the lists next
to it filter by **type** (Scene, Video, Web, Application, Preset), **age rating** (Everyone,
Questionable, Mature), **resolution** (Wallpaper Engine's resolution tags such as
"1920 x 1080", "Ultrawide 3440 x 1440", "Portrait 1080 x 1920" or "Dynamic resolution",
plus **Fits my displays**), **genre tag** (Anime, Landscape, Sci-Fi, ..., Audio responsive)
and **compatibility grade**, and sort by name, newest, resolution or grade. project.json
doesn't record a resolution, so it is read from the scene's projection size or the video
header and cached in `library-meta.json` next to the config.

The search text takes words (all must match), `-word` to exclude, "quoted phrases" and
`key:value` filters: `type:video`, `tag:anime`, `rating:everyone`, `res:4k` (also `1440p`,
`ultrawide`, `portrait`, `dynamic`, `3440x1440`), `grade:green`, `id:<workshop id>`.
`litewall search <query>` runs the same search from a terminal (`--facets` lists every
tag with its count).

### Playlists

Choose a display, select a tile and click **+ Add selected**. Add at least two different
wallpapers. Badges show the order. Remove and re-add a tile to move it to the end.
Pick **In order** or **Random** and an interval from 5 seconds to 1 day. **Start playlist**
saves the queue for that display and starts with the first tile. **All displays** copies the
queue and settings to every connected display. Each monitor then rotates independently.
Random mode avoids consecutive repeats when another wallpaper is available.

Use **Restart playlist** to save edits. **Reset** empties the editor. **Stop** keeps the
current wallpaper and saved queue. Applying a single wallpaper or clearing a display
stops its rotation. Unsaved edits are discarded when the window closes.

The renderer schedules rotations on its existing timer. It defers changes on covered
displays and while paused or locked. Overdue displays advance once when visible again.
The queue persists across restarts without a config write on every transition.

### Closing the controller

Esc, Close, and Close after applying exit the controller and leave the renderer running.
Idle defaults to 60 seconds; change it for this session or set `LITEWALL_UI_IDLE` in seconds
(0 disables). No controller process, tray icon, or polling task remains. The renderer's
existing tray and named pipe are independent.

`python tests/ui_live.py` exercises the release binaries with a temporary config, log and pipe
on an interactive Windows desktop (requires Pillow; temporarily displays test wallpapers).
Set `LITEWALL_TEST_VIDEO=1` for the FFmpeg H.264 and Windows GPU counter checks.

## Use

```
litewall set <monitor> <file|preset folder|workshop:ID> [--fit cover|contain|stretch]
litewall clear <monitor>
litewall pause | resume | toggle
litewall list | status [--json]
litewall reload | start | stop
litewall snapshot <monitor> out.png     # renders that monitor's wallpaper to a PNG
litewall presets [--type scene|video]   # Wallpaper Engine presets found on this PC
litewall occlusion                      # coverage diagnostics per monitor
litewall wallpaper-dir [auto|<folder>]  # where wallpapers are read from (no arg = show)
litewall detect                         # rescan all drives for Steam libraries
```

**Wallpaper folder.** By default LiteWall auto-detects Wallpaper Engine's workshop folder
(`steamapps/workshop/content/431960`) in every Steam library: the ones Steam lists
(registry / default install + `libraryfolders.vdf`) plus any found by scanning each local
drive (Windows) or mounted disk and the home folder (Linux) up to three folders deep, which
also finds libraries on a dual-boot drive or from another Steam install. The scan takes a few
seconds and is cached for a day in `steam-libraries.json` next to config.json. To use one
folder instead, pick it in the browser's *Wallpaper folder* section (**Browse...**; the
workshop folder, its Steam library or any folder of wallpaper projects all work) or run
`litewall wallpaper-dir <folder>`; **Auto-detect** / `litewall wallpaper-dir auto` goes back to
auto-detection and rescans. Stored as `wallpaper_dir` in config.json.

`<monitor>` is `1..N` (left to right), `primary`, `all`, or `DISPLAYn`. `set` starts the
daemon if needed. Config: `%APPDATA%\LiteWall\config.json`; log:
`%LOCALAPPDATA%\LiteWall\litewall.log`. Monitors without a LiteWall wallpaper keep showing
the normal Windows wallpaper.

Environment overrides (for tests / side-by-side instances): `LITEWALL_CONFIG`,
`LITEWALL_LOG`, `LITEWALL_PIPE`.

### PowerShell tab completion (Windows)

Add this line to your PowerShell profile (the file named by `$PROFILE`), then open a new window:

```powershell
litewall completions powershell | Out-String | Invoke-Expression
```

The folder containing `litewall.exe` must be on your `PATH`. The command only prints the script, so
the daemon does not need to be running.

## Verify

```
cargo test --release                                          # unit tests
powershell -ExecutionPolicy Bypass -File bench\bench.ps1      # 60 s 1440p60 resource benchmark
powershell -ExecutionPolicy Bypass -File tests\occlusion_live.ps1   # live occlusion pause/resume
```

The benchmark fails if average CPU exceeds 2% of the machine or private memory climbs
monotonically; results are written to `bench\results\`.
