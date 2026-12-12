# LiteWall

Ultra-lightweight native live wallpaper engine for Windows 11 — a near-zero-overhead
replacement for Wallpaper Engine's video/image wallpapers, written in Rust on raw
Win32 + Direct3D 11 + Media Foundation. No Electron, no CEF, no WebView2.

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

## Download

Grab `LiteWall-vX.Y.Z-win64.zip` from the GitHub Releases page, unzip anywhere, quit Wallpaper
Engine, and run e.g. `litewall set all workshop:<id>` (see `QUICKSTART.txt` inside the zip;
`litewall presets` lists every Wallpaper Engine preset found on this PC).

## Build

```
cargo build --release
```

Produces `target\release\litewall.exe` (CLI) and `target\release\litewalld.exe` (daemon,
no console window). Keep them in the same folder.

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
```

`<monitor>` is `1..N` (left to right), `primary`, `all`, or `DISPLAYn`. `set` starts the
daemon if needed. Config: `%APPDATA%\LiteWall\config.json`; log:
`%LOCALAPPDATA%\LiteWall\litewall.log`. Monitors without a LiteWall wallpaper keep showing
the normal Windows wallpaper.

Environment overrides (for tests / side-by-side instances): `LITEWALL_CONFIG`,
`LITEWALL_LOG`, `LITEWALL_PIPE`.

## Verify

```
cargo test --release                                          # unit tests
powershell -ExecutionPolicy Bypass -File bench\bench.ps1      # 60 s 1440p60 resource benchmark
powershell -ExecutionPolicy Bypass -File tests\occlusion_live.ps1   # live occlusion pause/resume
```

The benchmark fails if average CPU exceeds 2% of the machine or private memory climbs
monotonically; results are written to `bench\results\`.
