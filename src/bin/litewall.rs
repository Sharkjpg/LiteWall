//! LiteWall command line client.

use litewall::ipc::start_daemon;
use serde_json::{json, Value};
use std::path::Path;

// The Windows help is also compiled into tests, so every platform can check the PowerShell script.
#[cfg(windows)]
const USAGE: &str = WINDOWS_USAGE;
#[cfg(any(windows, test))]
const WINDOWS_USAGE: &str = "LiteWall - native live wallpaper engine

USAGE:
  litewall set <monitor> <path|folder|workshop:ID> [--fit cover|contain|stretch]
  litewall clear <monitor>
  litewall playlist <monitor> <seconds> <wallpaper>... [--random] | playlist <monitor> stop
  litewall web [on|off]                        opt-in web wallpapers (WebView2); no arg = show
  litewall pause | resume | toggle
  litewall list                    monitors and their wallpapers
  litewall status [--json]         daemon state, memory, per-monitor playback
  litewall vram                    dedicated/shared GPU memory and what LiteWall allocations hold it
  litewall reload                  re-read config and rebuild surfaces
  litewall wallpaper-dir [auto|<folder>]   where wallpapers are read from; no arg = show
  litewall detect                  rescan drives for Steam libraries / the WE workshop folder
  litewall search [query] [--facets|--json]  find wallpapers by title and Wallpaper Engine tags
                                   e.g. type:video res:4k -rating:mature tag:anime
  litewall plasma [on|off]         KDE Plasma: widgets over the live wallpaper (off restores Plasma's)
  litewall start | stop            start / stop the background daemon
  litewall snapshot <monitor> <out.png>
  litewall presets [--type video|scene|web|application] [--json]   Wallpaper Engine presets
  litewall compat [--missing] [--background] [--json] [--until-done]   grade every wallpaper green/yellow/red
  litewall shaders                 compile every stock WE effect, report coverage
  litewall smoke [--count N | --all | --ids a,b] [--type video|scene|preset] [--settle SECS] [--out DIR]   headless preset smoke test
  litewall completions powershell  print PowerShell tab completion (Windows)

<monitor> = 1..N (left to right), primary, all, or DISPLAYn";
#[cfg(not(windows))]
const USAGE: &str = "LiteWall - native live wallpaper engine

USAGE:
  litewall set <monitor> <path|folder|workshop:ID> [--fit cover|contain|stretch]
  litewall random [monitor] [--type video|scene|web]   set a random green-graded wallpaper (default: all)
  litewall clear <monitor>
  litewall playlist <monitor> <seconds> <wallpaper>... [--random] | playlist <monitor> stop
  litewall pause | resume | toggle
  litewall list                    monitors and their wallpapers
  litewall status [--json]         daemon state, memory, per-monitor playback
  litewall vram                    dedicated/shared GPU memory and what LiteWall allocations hold it
  litewall reload                  re-read config and rebuild surfaces
  litewall wallpaper-dir [auto|<folder>]   where wallpapers are read from; no arg = show
  litewall detect                  rescan drives for Steam libraries / the WE workshop folder
  litewall search [query] [--facets|--json]  find wallpapers by title and Wallpaper Engine tags
                                   e.g. type:video res:4k -rating:mature tag:anime
  litewall plasma [on|off]         KDE Plasma: widgets over the live wallpaper (off restores Plasma's)
  litewall battery [on|off]        pause while on battery power; no arg = show
  litewall start | stop            start / stop the background daemon
  litewall snapshot <monitor> <out.png>
  litewall presets [--type video|scene|web|application] [--json]   Wallpaper Engine presets
  litewall compat [--missing] [--background] [--json] [--until-done]   grade every wallpaper green/yellow/red
  litewall shaders                 compile every stock WE effect, report coverage
  litewall smoke [--count N | --all | --ids a,b] [--type video|scene|preset] [--settle SECS] [--out DIR]   headless preset smoke test
  litewall completions powershell  print PowerShell tab completion (Windows)

<monitor> = 1..N (left to right), primary, all, or an output name (DP-1, HDMI-A-1, ...)";

/// PowerShell completion script, embedded so printing it needs no extra file.
const POWERSHELL_COMPLETIONS: &str = include_str!("../../dist/litewall.ps1");

/// Return the script for `litewall completions <shell>`; only `powershell` is supported.
fn parse_completions(words: &[String]) -> Result<&'static str, String> {
    match words {
        // The whole command must match, so flags and extra words are usage errors too.
        [cmd, shell] if cmd == "completions" && shell == "powershell" => Ok(POWERSHELL_COMPLETIONS),
        _ => Err("usage: litewall completions powershell".into()),
    }
}

fn send(req: Value, autostart: bool) -> Result<Value, String> {
    if autostart {
        start_daemon()?;
    }
    litewall::ipc::request(&req)
        .map_err(|_| "LiteWall daemon is not running (try `litewall start`)".to_string())
}

fn abs(p: &str) -> String {
    if p.starts_with("workshop:") {
        return p.to_string();
    }
    let path = Path::new(p);
    if path.is_absolute() {
        p.to_string()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path).to_string_lossy().into_owned())
            .unwrap_or_else(|_| p.to_string())
    }
}

fn print_resp(v: &Value) -> i32 {
    if let Some(m) = v.get("msg").and_then(|m| m.as_str()) {
        if v["ok"].as_bool() == Some(true) {
            println!("{m}");
        } else {
            eprintln!("error: {m}");
        }
    }
    if v["ok"].as_bool() == Some(true) {
        0
    } else {
        1
    }
}

fn print_status(v: &Value, full: bool) {
    if full {
        println!(
            "LiteWall pid {}  gpu: {}  {}  uptime {}s",
            v["pid"],
            v["gpu"].as_str().unwrap_or("?"),
            if v["paused"].as_bool() == Some(true) {
                "PAUSED"
            } else {
                "running"
            },
            v["uptime_s"]
        );
        println!(
            "memory: working set {:.1} MB, private {:.1} MB (peak WS {:.1} MB); decoders active: {}; occlusion check avg {}us",
            v["working_set_mb"].as_f64().unwrap_or(0.0), v["private_mb"].as_f64().unwrap_or(0.0),
            v["peak_working_set_mb"].as_f64().unwrap_or(0.0), v["decoders_active"], v["occlusion_avg_us"]
        );
        if let Some(w) = v["web"].as_object() {
            println!(
                "web: {} process(es), memory {:.1} MB (Task Manager), commit {:.1} MB",
                w["processes"],
                w["private_working_set_mb"].as_f64().unwrap_or(0.0),
                w["commit_mb"].as_f64().unwrap_or(0.0)
            );
        }
    }
    for m in v["monitors"].as_array().cloned().unwrap_or_default() {
        let size = &m["size"];
        println!(
            "{}: {:<9} {}x{} @{}Hz{}  {}",
            m["index"],
            m["device"].as_str().unwrap_or(""),
            size[0],
            size[1],
            m["refresh_hz"],
            if m["primary"].as_bool() == Some(true) {
                " (primary)"
            } else {
                ""
            },
            m["wallpaper"].as_str().unwrap_or("-")
        );
        if full {
            if let Some(c) = m["content"].as_str() {
                println!("     {c}");
            }
            let state = match (m["covered"].as_str(), m["playing"].as_bool()) {
                (Some(c), _) => format!("covered ({c}) - frozen"),
                (None, Some(true)) => "playing".into(),
                (None, Some(false)) => "paused".into(),
                _ => "idle".into(),
            };
            println!("     state: {state}, presents: {}", m["presents"]);
            if let Some(e) = m["error"].as_str() {
                println!("     ERROR: {e}");
            }
        }
    }
}

fn run(args: &[String]) -> Result<i32, String> {
    let flag = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let has = |name: &str| args.iter().any(|a| a == name);
    let pos: Vec<&String> = {
        let mut v = Vec::new();
        let mut skip = false;
        for a in args.iter().skip(1) {
            if skip {
                skip = false;
                continue;
            }
            if a == "--fit"
                || a == "--type"
                || a == "--count"
                || a == "--out"
                || a == "--ids"
                || a == "--settle"
            {
                skip = true;
                continue;
            }
            if a.starts_with("--") {
                continue;
            }
            v.push(a);
        }
        v
    };
    let Some(cmd) = pos.first().map(|s| s.as_str()) else {
        println!("{USAGE}");
        return Ok(0);
    };
    match cmd {
        // Only prints text: no daemon start and no IPC. Raw arguments, because `pos` drops flags.
        "completions" => {
            print!("{}", parse_completions(&args[1..])?);
            Ok(0)
        }
        "set" => {
            if pos.len() < 3 {
                return Err(
                    "usage: litewall set <monitor> <path> [--fit cover|contain|stretch]".into(),
                );
            }
            let mut req = json!({"cmd": "set", "monitor": pos[1], "path": abs(pos[2])});
            if let Some(f) = flag("--fit") {
                req["fit"] = json!(f);
            }
            Ok(print_resp(&send(req, true)?))
        }
        "clear" => {
            // Validate before IPC using raw arguments because pos strips flags and their values.
            let monitor = parse_clear(&args[1..])?;
            Ok(print_resp(&send(
                json!({"cmd": "clear", "monitor": monitor}),
                false,
            )?))
        }
        #[cfg(target_os = "linux")]
        "random" => {
            // Raw arguments, so flags and extra words fail before any IPC.
            let (sel, kind) = parse_random(&args[1..])?;
            let cfg = litewall::config::Config::load();
            let cache = litewall::compat::Cache::load();
            // Same items and cached grades as `compat --json`; nothing is graded here.
            let library: Vec<Value> = (litewall::compat::items(&cfg).iter())
                .map(|i| json!({"title": i.title, "type": i.kind, "spec": i.spec, "grade": cache.verdict(i).grade.as_str()}))
                .collect();
            let seed = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos());
            // With nothing to pick this fails here, before the daemon is started or asked anything.
            let library = random_pool(library, kind, cfg.web_wallpapers)?;
            // Autostart as `set` does. Match like `resolve_selector`; `set` rejects bad ones.
            let status = send(json!({"cmd": "status"}), true)?;
            let monitors = status["monitors"].as_array().into_iter().flatten();
            let (n, name) = (sel.parse().ok(), sel.trim_start_matches(r"\\.\"));
            let shown: Vec<&str> = (monitors.enumerate())
                .filter(|(i, m)| {
                    sel == "*"
                        || sel.eq_ignore_ascii_case("all")
                        || n == Some(i + 1)
                        || sel.eq_ignore_ascii_case("primary") && m["primary"] == true
                        || name.eq_ignore_ascii_case(m["device"].as_str().unwrap_or(""))
                })
                .map(|(_, m)| m["wallpaper"].as_str().unwrap_or(""))
                .collect();
            // `random_pool` left something to pick, so this error is only a safeguard.
            let hit =
                pick_random(&library, cfg.web_wallpapers, &shown, seed).ok_or("nothing to pick")?;
            let title = hit["title"].as_str().unwrap_or("?");
            let spec = hit["spec"].as_str().unwrap_or("");
            // Every target already shows it (the only candidate): leave the desktop alone.
            if !shown.is_empty() && shown.iter().all(|s| same_wallpaper(s, spec)) {
                // Say which kind is meant: other types may well have more green entries.
                let kind = kind.map_or(String::new(), |k| format!("{k} "));
                println!("keeping {title}: it is the only green {kind}wallpaper");
                return Ok(0);
            }
            let set = json!({"cmd": "set", "monitor": sel, "path": spec});
            let code = print_resp(&send(set, true)?);
            if code == 0 {
                println!("{title}");
            }
            Ok(code)
        }
        "playlist" => {
            // litewall playlist <monitor> stop
            // litewall playlist <monitor> <seconds> <wallpaper> <wallpaper>... [--random] [--fit F]
            let monitor = pos.get(1).map(|s| s.as_str()).unwrap_or("all");
            if pos.get(2).map(|s| s.as_str()) == Some("stop") {
                return Ok(print_resp(&send(
                    json!({"cmd": "stop_playlist", "monitor": monitor}),
                    false,
                )?));
            }
            let seconds: u64 = pos
                .get(2)
                .and_then(|s| s.parse().ok())
                .ok_or("usage: litewall playlist <monitor> <seconds> <wallpaper>... | stop")?;
            let items: Vec<String> = pos[3.min(pos.len())..]
                .iter()
                .map(|p| {
                    let p = std::path::Path::new(p.as_str());
                    std::path::absolute(p)
                        .unwrap_or_else(|_| p.to_path_buf())
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            let playlist = litewall::config::Playlist {
                items,
                seconds,
                random: has("--random"),
                active: true,
            };
            Ok(print_resp(&send(
                json!({"cmd": "playlist", "monitor": monitor, "playlist": playlist,
                       "fit": flag("--fit").unwrap_or_else(|| "cover".into())}),
                true,
            )?))
        }
        "pause" | "resume" | "toggle" | "reload" => {
            Ok(print_resp(&send(json!({"cmd": cmd}), cmd == "resume")?))
        }
        "stop" | "quit" => match litewall::ipc::request(&json!({"cmd": "quit"})) {
            Ok(v) => Ok(print_resp(&v)),
            Err(_) => {
                println!("daemon not running");
                Ok(0)
            }
        },
        #[cfg(not(windows))]
        "web" => Err(litewall::web::UNSUPPORTED.into()),
        #[cfg(windows)]
        "web" => {
            let on = match pos.get(1).map(|s| s.as_str()) {
                Some("on") => true,
                Some("off") => false,
                _ => {
                    let cfg = litewall::config::Config::load();
                    println!(
                        "web wallpapers: {} (WebView2 runtime: {})",
                        if cfg.web_wallpapers { "on" } else { "off" },
                        litewall::web::runtime_version().unwrap_or_else(|| "not installed".into())
                    );
                    return Ok(0);
                }
            };
            match litewall::ipc::request(&json!({"cmd": "web", "on": on})) {
                Ok(v) => Ok(print_resp(&v)),
                Err(_) => {
                    let mut cfg = litewall::config::Config::load();
                    cfg.web_wallpapers = on;
                    cfg.save().map_err(|e| format!("save config: {e}"))?;
                    println!("web wallpapers {}", if on { "on" } else { "off" });
                    Ok(0)
                }
            }
        }
        "wallpaper-dir" | "folder" => {
            use litewall::we::steam;
            match pos.get(1).map(|s| s.as_str()) {
                None => {
                    let cfg = litewall::config::Config::load();
                    println!("{}", steam::describe_location(&cfg).replace('\n', "\n  "));
                    Ok(0)
                }
                Some("auto") => {
                    println!(
                        "{}",
                        steam::apply_wallpaper_dir(None)?.replace('\n', "\n  ")
                    );
                    Ok(0)
                }
                Some(p) => {
                    let p = std::path::PathBuf::from(abs(p));
                    if !p.is_dir() {
                        return Err(format!("{} is not a folder", p.display()));
                    }
                    println!(
                        "{}",
                        steam::apply_wallpaper_dir(Some(&p))?.replace('\n', "\n  ")
                    );
                    Ok(0)
                }
            }
        }
        #[cfg(target_os = "linux")]
        "plasma" => {
            // KDE Plasma: draw behind Plasma's see-through desktop so widgets stay on top.
            let on = match pos.get(1).map(|s| s.as_str()) {
                Some("on") => true,
                Some("off") => false,
                _ => {
                    let cfg = litewall::config::Config::load();
                    println!(
                        "Plasma integration: {}",
                        if cfg.plasma_integration { "on" } else { "off" }
                    );
                    return Ok(0);
                }
            };
            let mut cfg = litewall::config::Config::load();
            cfg.plasma_integration = on;
            cfg.save().map_err(|e| format!("save config: {e}"))?;
            if !on {
                match litewall::desktop::plasma::restore_plasma_wallpaper() {
                    Ok(n) => println!("Restored Plasma's previous wallpaper on {n} desktop(s)."),
                    Err(e) => eprintln!("Couldn't restore Plasma's wallpaper: {e}"),
                }
            }
            // The daemon sets the integration up when it starts: restart it if running.
            if litewall::ipc::request(&json!({"cmd": "quit"})).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(800));
                litewall::ipc::start_daemon()?;
            }
            println!("Plasma integration {}", if on { "on" } else { "off" });
            Ok(0)
        }
        // Battery pausing exists only in the Linux daemon, so Windows gets a clear error.
        #[cfg(windows)]
        "battery" => Err("litewall battery is Linux-only".into()),
        #[cfg(target_os = "linux")]
        "battery" => {
            use litewall::{config::Config, daemon};
            // The raw arguments, because `pos` hides unknown `--flags`.
            let Some(on) = parse_battery(&args[2..])? else {
                let (set, now) = (Config::load().pause_on_battery, daemon::on_battery_now());
                let set = if set { "on" } else { "off" };
                let now = if now { "yes" } else { "no" };
                println!("pause on battery: {set} (on battery now: {now})");
                return Ok(0);
            };
            // Ask a running daemon first: it keeps its own config copy and applies the change live.
            let sent = litewall::ipc::request(&json!({"cmd": "battery", "on": on}));
            let edit = || daemon::set_battery(&mut Config::load(), on, Config::save);
            Ok(print_resp(&daemon::battery_reply(sent, edit)?))
        }
        "detect" => {
            use litewall::we::steam;
            let t = std::time::Instant::now();
            let scanned = steam::rescan();
            let listed = steam::listed_libraries();
            println!("Steam libraries ({:.1}s scan):", t.elapsed().as_secs_f64());
            for l in steam::steam_libraries() {
                let ws = steam::workshop_dir_of(&l);
                let n = steam::count_projects(&ws);
                println!(
                    "  {}  [{}]{}",
                    l.display(),
                    match (listed.contains(&l), scanned.contains(&l)) {
                        (true, true) => "listed+scanned",
                        (true, false) => "listed by Steam",
                        _ => "found by scan",
                    },
                    if ws.is_dir() {
                        format!("  -> Wallpaper Engine workshop: {n} wallpapers")
                    } else {
                        String::new()
                    }
                );
            }
            let cfg = litewall::config::Config::load();
            println!(
                "In use: {}",
                steam::describe_location(&cfg).replace('\n', "\n  ")
            );
            Ok(0)
        }
        "start" => {
            start_daemon()?;
            println!("LiteWall daemon running");
            Ok(0)
        }
        "list" | "status" => {
            let v = send(json!({"cmd": "status"}), false)?;
            if has("--json") {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
            } else {
                print_status(&v, cmd == "status");
            }
            Ok(0)
        }
        "snapshot" => {
            if pos.len() < 3 {
                return Err("usage: litewall snapshot <monitor> <out.png>".into());
            }
            Ok(print_resp(&send(
                json!({"cmd": "snapshot", "monitor": pos[1], "out": abs(pos[2])}),
                false,
            )?))
        }
        "vram" => {
            let v = send(json!({"cmd": "vram"}), false)?;
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            Ok(0)
        }
        "occlusion" => {
            let v = send(json!({"cmd": "occlusion"}), false)?;
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            Ok(0)
        }
        "smoke" => {
            use litewall::we::project::PresetType;
            let types: Vec<PresetType> = match flag("--type").as_deref() {
                Some("video") => vec![PresetType::Video],
                Some("scene") => vec![PresetType::Scene],
                Some("preset") => vec![PresetType::Preset],
                _ => vec![PresetType::Video, PresetType::Scene, PresetType::Preset],
            };
            let opts = litewall::smoke::SmokeOpts {
                count: flag("--count").and_then(|c| c.parse().ok()).unwrap_or(10),
                settle: flag("--settle").and_then(|c| c.parse().ok()).unwrap_or(0.5),
                ids: flag("--ids")
                    .map(|s| {
                        s.split(',')
                            .map(|x| x.trim().to_string())
                            .filter(|x| !x.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
                all: has("--all"),
                out: flag("--out")
                    .map(Into::into)
                    .unwrap_or_else(litewall::smoke::out_dir_default),
                types,
            };
            #[cfg(windows)]
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                );
            }
            let r = litewall::smoke::run(&opts)?;
            println!(
                "smoke: tested {} of {} indexed presets: ok={} errors={} panics={}  report: {}",
                r["tested"],
                r["presets_indexed"],
                r["ok"],
                r["errors"],
                r["panics"],
                opts.out.join("report.json").display()
            );
            Ok(if r["panics"].as_u64() == Some(0) {
                0
            } else {
                1
            })
        }
        "shaders" => {
            let cfg = litewall::config::Config::load();
            let d = litewall::we::steam::discover(&cfg);
            let assets = d.assets_dir().ok_or("Wallpaper Engine assets/ not found")?;
            let gfx = litewall::gfx::Gfx::new()?;
            let r = litewall::we::effects::coverage(&gfx, &assets);
            let ok = r.iter().filter(|(_, x)| x.is_ok()).count();
            for (n, x) in &r {
                match x {
                    Ok(p) => println!("ok    {n:<22} {p} pass(es)"),
                    Err(e) => println!("SKIP  {n:<22} {}", e.chars().take(150).collect::<String>()),
                }
            }
            println!("shader coverage: {ok}/{} stock effects compile", r.len());
            Ok(0)
        }
        "compat" if has("--until-done") => {
            // Runs short background batches, each in a fresh process, until every
            // wallpaper is graded. Outlives the UI so closing it never loses progress.
            // A second supervisor waits for the first, then finds little or nothing left.
            let _guard = lock("LiteWallCompatSupervisor", true)?;
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut left = litewall::compat::pending();
            while left > 0 {
                let mut cmd = std::process::Command::new(&exe);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    cmd.creation_flags(CREATE_NO_WINDOW);
                }
                cmd.args(["compat", "--missing", "--background", "--wait"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map_err(|e| e.to_string())?;
                let now = litewall::compat::pending();
                if now >= left {
                    break; // no progress: stop rather than loop
                }
                left = now;
            }
            Ok(0)
        }
        "search" => {
            // Search the library with Wallpaper Engine's tags (see `litewall::search`).
            let query = pos[1..]
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let cfg = litewall::config::Config::load();
            let items = litewall::compat::items(&cfg);
            let metas = litewall::search::metas(&items);
            let cache = litewall::compat::Cache::load();
            let grades: Vec<_> = items.iter().map(|i| cache.verdict(i).grade).collect();
            if has("--facets") {
                let f = litewall::search::facets(metas.iter());
                for (name, list) in [
                    ("Type", &f.kinds),
                    ("Age rating", &f.ratings),
                    ("Resolution", &f.resolutions),
                    ("Tags", &f.tags),
                ] {
                    let parts: Vec<String> =
                        list.iter().map(|(k, n)| format!("{k} ({n})")).collect();
                    println!("{name}: {}", parts.join(", "));
                }
                return Ok(0);
            }
            let cands: Vec<litewall::search::Candidate> = items
                .iter()
                .zip(&metas)
                .zip(&grades)
                .map(|((i, m), g)| litewall::search::Candidate {
                    title: &i.title,
                    meta: m,
                    grade: *g,
                })
                .collect();
            let filter = litewall::search::Filter {
                text: query,
                ..Default::default()
            };
            let mut hits = filter.apply(&cands, &[]);
            hits.sort_by_cached_key(|&i| items[i].title.to_lowercase());
            for &i in &hits {
                let m = &metas[i];
                if has("--json") {
                    println!(
                        "{}",
                        json!({"title": items[i].title, "spec": items[i].spec, "type": m.kind,
                               "rating": m.rating, "resolution": m.resolution(), "size": m.size,
                               "tags": m.tags, "grade": grades[i].as_str()})
                    );
                } else {
                    println!(
                        "{:<7} {:<11} {:<26} {:<44} {}",
                        grades[i].as_str(),
                        m.kind,
                        m.resolution(),
                        items[i].title.chars().take(44).collect::<String>(),
                        m.tags.join(", ")
                    );
                }
            }
            eprintln!("{} of {} wallpapers", hits.len(), items.len());
            Ok(0)
        }
        "compat" => {
            let background = has("--background");
            // One check at a time; the UI may ask again while one is running.
            let _guard = match lock("LiteWallCompatCheck", has("--wait")) {
                Ok(g) => g,
                Err(_) if background => return Ok(0),
                Err(e) => return Err(e),
            };
            compat_setup(background);
            let quiet = background || has("--json");
            let r =
                litewall::compat::check(has("--missing"), background.then_some(25), |item, v| {
                    if !quiet {
                        println!(
                            "{:<7} {:<48} {}",
                            v.grade.as_str(),
                            item.title.chars().take(48).collect::<String>(),
                            v.summary()
                        );
                    }
                })?;
            if has("--json") {
                let cache = litewall::compat::Cache::load();
                let cfg = litewall::config::Config::load();
                let all: Vec<Value> = litewall::compat::items(&cfg)
                    .iter()
                    .map(|i| {
                        let v = cache.verdict(i);
                        json!({"title": i.title, "type": i.kind, "spec": i.spec, "grade": v.grade.as_str(), "reasons": v.reasons})
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&all).unwrap());
            } else if !background {
                println!(
                    "compat: checked {}  green={} yellow={} red={}  cache: {}",
                    r.checked,
                    r.counts[0],
                    r.counts[1],
                    r.counts[2],
                    litewall::compat::cache_path().display()
                );
            }
            Ok(0)
        }
        "presets" => litewall::we::cli_presets(flag("--type").as_deref(), has("--json")),
        "help" | "-h" | "--help" => {
            println!("{USAGE}");
            Ok(0)
        }
        other => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    }
}

/// `litewall random [monitor] [--type T]`: the trimmed selector ("all" by default) and the type.
#[cfg(target_os = "linux")]
// Parses by hand so that `--type` is accepted on either side of the monitor.
fn parse_random(words: &[String]) -> Result<(&str, Option<&str>), String> {
    // One usage line for every mistake, so a bad `--type` always names the three values.
    let usage = || "usage: litewall random [monitor] [--type video|scene|web]".to_string();
    let mut rest = words.iter().map(String::as_str);
    if rest.next() != Some("random") {
        return Err(usage());
    }
    let (mut sel, mut kind) = (None, None);
    // Walk the words one at a time, because `--type` also consumes the word after it.
    while let Some(word) = rest.next() {
        // A first `--type` takes the next word, which must be one of the three values.
        if word == "--type" && kind.is_none() {
            let value = rest
                .next()
                .filter(|v| matches!(*v, "video" | "scene" | "web"));
            kind = Some(value.ok_or_else(usage)?);
        // Otherwise only one monitor word is left; blanks, flags and repeats fail.
        } else if sel.is_none() && !word.trim().is_empty() && !word.starts_with('-') {
            sel = Some(word.trim());
        } else {
            return Err(usage());
        }
    }
    Ok((sel.unwrap_or("all"), kind))
}

/// The entries of the asked type (all without one); fails when none of them can be picked.
#[cfg(target_os = "linux")]
// Filters before the pick, so the random choice can only land on the asked type.
fn random_pool(mut list: Vec<Value>, kind: Option<&str>, web: bool) -> Result<Vec<Value>, String> {
    // Web stays opt-in. `web on` is Windows only so far, so the hint must say that too.
    if kind == Some("web") && !web {
        return Err(
            "web wallpapers are off; run `litewall web on` (not yet supported on Linux)".into(),
        );
    }
    // `type` is the value `compat --json` reports.
    if let Some(k) = kind {
        list.retain(|c| c["type"] == k);
    }
    // Ask the picker itself, so "nothing to pick" means the same as for the real pick.
    if pick_random(&list, web, &[], 0).is_none() {
        let kind = kind.map_or(String::new(), |k| format!("{k} "));
        return Err(format!(
            "no green-graded {kind}wallpaper available; run `litewall compat`"
        ));
    }
    Ok(list)
}

/// Whether an assigned path or `workshop:ID` is `spec`, by whole path parts (3 is not 13).
#[cfg(target_os = "linux")]
fn same_wallpaper(assigned: &str, spec: &str) -> bool {
    let tail = assigned.strip_prefix("workshop:").unwrap_or(assigned);
    // Every path ends with the empty one, so a monitor showing nothing needs the first test.
    !tail.is_empty() && Path::new(spec).ends_with(tail)
}

/// Pick a green (web only if `web`) entry by `seed`, avoiding those shown `now` if possible.
#[cfg(target_os = "linux")]
fn pick_random<'a>(list: &'a [Value], web: bool, now: &[&str], seed: u128) -> Option<&'a Value> {
    let mut pool: Vec<&Value> = (list.iter())
        .filter(|c| c["grade"] == "green" && (web || c["type"] != "web"))
        .collect();
    let shown = |c: &Value| {
        let spec = c["spec"].as_str().unwrap_or("");
        now.iter().any(|s| same_wallpaper(s, spec))
    };
    if pool.iter().any(|c| !shown(c)) {
        pool.retain(|c| !shown(c));
    }
    (seed.checked_rem(pool.len() as u128)).map(|i| pool[i as usize])
}

/// Require an explicit target for clear. The daemon resolves monitor names and indices.
fn parse_clear(words: &[String]) -> Result<&str, String> {
    // Matching the entire command also rejects flags before clear.
    if let [cmd, selector] = words {
        let monitor = selector.trim();
        // Reject blank targets and options even when surrounded by whitespace.
        if cmd == "clear" && !monitor.is_empty() && !monitor.starts_with('-') {
            return Ok(monitor);
        }
    }
    Err("usage: litewall clear <monitor>".into())
}

/// The arguments after `litewall battery`: on/off, `None` to show the state, else a usage error.
#[cfg(target_os = "linux")]
fn parse_battery(words: &[String]) -> Result<Option<bool>, String> {
    match words {
        [] => Ok(None),
        [w] if w == "on" => Ok(Some(true)),
        [w] if w == "off" => Ok(Some(false)),
        // Also an explicit "" and extra words, so a typo never changes the setting.
        _ => Err("usage: litewall battery [on|off]".into()),
    }
}

/// Named single-instance lock; `wait` blocks until the holder exits instead of failing.
#[cfg(windows)]
fn lock(name: &str, wait: bool) -> Result<impl Drop, String> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        CreateMutexW, ReleaseMutex, WaitForSingleObject, INFINITE,
    };
    struct Guard(HANDLE);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }
    let h = unsafe { CreateMutexW(None, false, &HSTRING::from(format!(r"Local\{name}"))) }
        .map_err(|e| e.to_string())?;
    let r = unsafe { WaitForSingleObject(h, if wait { INFINITE } else { 0 }) };
    if r != WAIT_OBJECT_0 && r != WAIT_ABANDONED {
        unsafe {
            let _ = CloseHandle(h);
        }
        return Err("a compatibility check is already running".into());
    }
    Ok(Guard(h))
}

#[cfg(not(windows))]
fn lock(name: &str, wait: bool) -> Result<impl Drop, String> {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn flock(fd: i32, op: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    /// The lock lasts as long as the file stays open.
    struct Guard(#[allow(dead_code)] std::fs::File);
    impl Drop for Guard {
        fn drop(&mut self) {}
    }
    let path =
        std::path::PathBuf::from(litewall::ipc::pipe_name()).with_extension(format!("{name}.lock"));
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let op = if wait { LOCK_EX } else { LOCK_EX | LOCK_NB };
    if unsafe { flock(f.as_raw_fd(), op) } != 0 {
        return Err("a compatibility check is already running".into());
    }
    Ok(Guard(f))
}

/// `background` lowers this process's priority so checks never compete with the desktop.
fn compat_setup(background: bool) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS,
        };
        if background {
            let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        }
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        );
    }
    #[cfg(not(windows))]
    if background {
        extern "C" {
            fn nice(inc: i32) -> i32;
        }
        unsafe {
            nice(10);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match run(&args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    }
}

// Exercise only the parser so even explicit all-monitor selectors cannot reach a daemon.
#[cfg(test)]
mod clear_tests {
    use super::parse_clear;

    // Keep both all-monitor spellings and platform-specific output names intact.
    #[test]
    // Verify that clear returns the single explicit selector unchanged.
    fn accepts_explicit_monitor() {
        for target in ["all", "*", "primary", "1", "DISPLAY2", "DP-1"] {
            assert_eq!(parse_clear(&["clear".into(), target.into()]), Ok(target));
        }
    }

    // Include options that the shared positional parser would silently discard.
    #[test]
    // Require a usage error for bare clear, blank targets, extra arguments, or flags.
    fn rejects_missing_blank_extra_and_flag_arguments() {
        for command in [
            "clear",
            "clear ",
            "clear \t",
            "clear all 2",
            "clear -h",
            "clear --help",
            "clear all --json",
            "clear --fit cover primary",
            "--json clear all",
        ] {
            // Split on literal spaces to preserve empty and tab-only arguments.
            let words: Vec<String> = command.split(' ').map(String::from).collect();
            assert_eq!(
                parse_clear(&words).unwrap_err(),
                "usage: litewall clear <monitor>"
            );
        }
    }
}

// Tests for the `battery` command's arguments and its fallback without a daemon.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use litewall::daemon::battery_reply;

    #[test]
    // No argument, on and off are valid; "", flags and extra words are usage errors.
    fn battery_cmd_no_argument_on_off_and_bad_argument() {
        assert_eq!(parse_battery(&[]), Ok(None));
        assert_eq!(parse_battery(&["on".into()]), Ok(Some(true)));
        assert_eq!(parse_battery(&["off".into()]), Ok(Some(false)));
        // Split at spaces, so the last two are two arguments each.
        for bad in ["maybe", "", "--on", "on off", "on "] {
            let words: Vec<String> = bad.split(' ').map(String::from).collect();
            assert!(parse_battery(&words).unwrap_err().starts_with("usage:"));
        }
    }

    #[test]
    // The config file is edited directly only when certainly no daemon is running.
    fn battery_cmd_fallback_needs_an_absent_daemon() {
        use std::io::ErrorKind::*;
        for absent in [NotFound, ConnectionRefused] {
            assert_eq!(battery_reply(Err(absent.into()), || json!(1)), Ok(json!(1)));
        }
        // A daemon may be alive in these cases: expect an error and no call to the edit closure.
        for unclear in [WouldBlock, InvalidData, BrokenPipe, PermissionDenied] {
            assert!(battery_reply(Err(unclear.into()), || panic!("wrote config")).is_err());
        }
    }

    #[test]
    // Only green entries, no web while it is off, never the current one if another exists.
    fn random_picks_only_allowed_entries() {
        let list = [
            json!({"grade": "yellow", "type": "video", "spec": "/w/1"}),
            json!({"grade": "green", "type": "web", "spec": "/w/2"}),
            json!({"grade": "green", "type": "video", "spec": "/w/3"}),
            json!({"grade": "green", "type": "scene", "spec": "/w/4"}),
        ];
        let pick = |list, web, now, seed| pick_random(list, web, &[now], seed);
        // The shown entry is skipped however it is spelled: path, trailing slash or `workshop:ID`.
        for (seed, now) in [(0, "/w/3"), (1, "/w/3/"), (2, "workshop:3")] {
            assert_eq!(pick(&list[..], false, now, seed).unwrap()["spec"], "/w/4");
        }
        assert_eq!(pick(&list[..], true, "", 0).unwrap()["spec"], "/w/2");
        // A single candidate is returned even while shown; no candidate is an error.
        assert_eq!(pick(&list[2..3], false, "/w/3", 5).unwrap()["spec"], "/w/3");
        assert!(pick(&list[..2], false, "", 5).is_none() && pick(&[], true, "", 0).is_none());
    }

    #[test]
    // One optional monitor; flags, blanks and extra words are usage errors.
    fn random_rejects_extra_and_flag_arguments() {
        let words = |line: &str| line.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(parse_random(&words("random")).is_ok());
        for bad in ["random ", "random -h", "random 1 2", "--json random"] {
            assert!(parse_random(&words(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    // Each type keeps only its own green entries; `web` needs the opt-in.
    fn random_type_filters_pool_and_names_it_when_empty() {
        let item = |kind: &str| json!({"grade": "green", "type": kind, "spec": kind});
        let list = vec![item("video"), item("scene"), item("web")];
        for kind in ["video", "scene", "web"] {
            let pool = random_pool(list.clone(), Some(kind), true).unwrap();
            assert_eq!(pool, [item(kind)]);
        }
        // The error names the missing type; the web hint wins while the opt-in is off.
        let error = random_pool(vec![item("video")], Some("scene"), false).unwrap_err();
        assert!(error.contains("green-graded scene wallpaper"), "{error}");
        let error = random_pool(list, Some("web"), false).unwrap_err();
        assert!(error.contains("`litewall web on`"), "{error}");
    }

    #[test]
    // `--type` may come before or after the monitor; missing, unknown or repeated values fail.
    fn random_type_parses_both_orders_and_rejects_bad_values() {
        let words = |line: &str| line.split(' ').map(String::from).collect::<Vec<_>>();
        for line in ["random 2 --type web", "random --type web 2"] {
            assert_eq!(parse_random(&words(line)), Ok(("2", Some("web"))));
        }
        // Each tail breaks one rule: no value, unknown value, repeated flag, number as the type.
        for bad in [
            "--type",
            "--type gif",
            "--type video --type scene",
            "--type 2",
        ] {
            let error = parse_random(&words(&format!("random {bad}"))).unwrap_err();
            assert!(error.contains("video|scene|web"), "{error}");
        }
    }

    #[test]
    // Each shell must offer exactly the commands in the Linux help, plus `help` itself.
    fn completions_cover_commands() {
        use std::collections::BTreeSet;
        // "  litewall a <x> | b   text" gives a and b; words starting with "-" are flags.
        let mut commands: BTreeSet<&str> = (USAGE.lines())
            .filter_map(|l| l.strip_prefix("  litewall "))
            .flat_map(|l| l.split("  ").next().unwrap().split(" | "))
            .filter_map(|part| part.split(' ').next().filter(|w| !w.starts_with('-')))
            .collect();
        // The help text has no line for `help` itself, but the completions offer it, so add it here.
        commands.insert("help");
        let fish = include_str!("../../dist/linux/completions/litewall.fish");
        let bash = include_str!("../../dist/linux/completions/litewall.bash");
        let zsh = include_str!("../../dist/linux/completions/_litewall");
        // Only the text between these marks is offered as a command, not comments or arguments.
        for (file, open, close) in [
            (fish, "\nset -l commands ", '\n'),
            (bash, "\n    *:1) words=\"", '"'),
            (zsh, "\n_arguments -C '1:command:(", ')'),
        ] {
            // Cut out the words between the marks; a missing opening mark fails the test and names it.
            let (_, rest) = file.split_once(open).expect(open);
            let list = rest.split(close).next().unwrap();
            let offered: BTreeSet<&str> = list.split_whitespace().collect();
            assert_eq!(offered, commands, "after {open}");
        }
    }
}

// Tests for the `completions` command and the PowerShell script, run on every platform.
#[cfg(test)]
mod completions_tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    // Only `completions powershell` returns the script; missing, unknown or extra words fail.
    fn completions_parser_accepts_only_powershell() {
        let parse = |line: &str| {
            let words: Vec<String> = line.split(' ').map(String::from).collect();
            parse_completions(&words)
        };
        assert_eq!(parse("completions powershell"), Ok(POWERSHELL_COMPLETIONS));
        // Every other shape must return the usage line, never the script.
        for bad in [
            "completions",
            "completions fish",
            "completions ",
            "completions powershell extra",
            "completions powershell --json",
            "--json completions powershell",
        ] {
            assert!(parse(bad).unwrap_err().starts_with("usage:"), "{bad}");
        }
    }

    #[test]
    // The script must offer exactly the commands that the Windows build accepts.
    fn completions_powershell_cover_windows_commands() {
        // Same reading of the help lines as the Linux shell test.
        let mut commands: BTreeSet<&str> = (WINDOWS_USAGE.lines())
            .filter_map(|l| l.strip_prefix("  litewall "))
            .flat_map(|l| l.split("  ").next().unwrap().split(" | "))
            .filter_map(|part| part.split(' ').next().filter(|w| !w.starts_with('-')))
            .collect();
        // `help` has no help line. `plasma` has one, but its match arm is compiled only on Linux.
        commands.insert("help");
        commands.remove("plasma");
        // Read only the quoted command list, not the rest of the script.
        let (_, rest) = POWERSHELL_COMPLETIONS
            .split_once("$commands = -split '")
            .expect("command list");
        let list = rest.split('\'').next().unwrap();
        assert_eq!(list.split_whitespace().collect::<BTreeSet<_>>(), commands);
    }

    #[test]
    // Flags and fixed option values in the Windows help must also be offered by the script.
    fn completions_powershell_cover_help_flags_and_values() {
        // Join alternative flags first, so that only " | " between two commands splits a help line.
        let usage = WINDOWS_USAGE.replace(" | --", "|--");
        // One help line can hold two forms; its description starts after two spaces.
        let forms = (usage.lines())
            .filter_map(|l| l.strip_prefix("  litewall "))
            .flat_map(|l| l.split("  ").next().unwrap().split(" | "));
        for form in forms {
            let command = form.split(' ').next().unwrap();
            // The script's `$flags` entry for this command looks like `name = '--a --b'`.
            let flags = (POWERSHELL_COMPLETIONS.lines())
                .filter_map(|l| l.trim().split_once('='))
                .find(|(name, _)| name.trim_end() == command)
                .map_or("", |(_, list)| list.trim().trim_matches('\''));
            // Every flag written in this help form must be in that entry.
            for word in form.split([' ', '[', ']', '|']) {
                if word.starts_with("--") {
                    assert!(flags.split(' ').any(|f| f == word), "{command} {word}");
                }
            }
            // `[--fit a|b]` and `[--type a|b]` list the fixed values of an option.
            for option in ["--fit", "--type"] {
                // Forms without this option have no values to check.
                let Some((_, rest)) = form.split_once(&format!("[{option} ")) else {
                    continue;
                };
                let values = rest.split(']').next().unwrap().replace('|', " ");
                // One script line must name the option and the command and offer exactly these values.
                let found = POWERSHELL_COMPLETIONS.lines().any(|l| {
                    l.contains(&format!("'{option}'"))
                        && l.contains(&format!("'{command}'"))
                        && l.contains(&format!("-split '{values}'"))
                });
                assert!(found, "{command} {option} {values}");
            }
        }
    }
}
