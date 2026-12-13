"""Run after cargo build --release on an interactive Windows desktop. Uses an isolated pipe and config."""

import ctypes as c
import json
import os
import subprocess as sp
import tempfile
import time
from ctypes import wintypes as w
from pathlib import Path

BIN = Path(__file__).resolve().parents[1] / "target/release"
u = c.windll.user32
send = u.SendMessageW
send.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
send.restype = c.c_ssize_t


def until(f, timeout=10):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        v = f()
        if v:
            return v
        time.sleep(0.005)
    raise AssertionError(f"timed out: {f}")


def cli(*args):
    return sp.check_output(
        [BIN / "litewall.exe", *args], env=env, timeout=20, encoding="utf8"
    )


def status():
    return json.loads(cli("status", "--json"))


def open_ui():
    global proc, win
    start = time.perf_counter()
    proc = sp.Popen([BIN / "litewall-ui.exe"], env=env)

    def window():
        h = u.FindWindowW("LiteWallUI", None)
        pid = w.DWORD()
        u.GetWindowThreadProcessId(h, c.byref(pid))
        return (
            h
            if pid.value == proc.pid
            and u.IsWindowVisible(h)
            and u.GetPropW(h, "LiteWallPainted")
            else None
        )

    win = until(window)
    print(
        "first paint observed ms",
        round(1000 * (time.perf_counter() - start), 1),
        "pid",
        proc.pid,
    )


def ctl(n):
    return u.GetDlgItem(win, n)


def click(n):
    send(ctl(n), 0xF5, 0, 0)


def select(n, i):
    assert send(ctl(n), 0x186 if n == 101 else 0x14E, i, 0) == i
    send(win, 0x111, n | 65536, ctl(n))


def item(i):
    buf = c.create_unicode_buffer(send(ctl(101), 0x18A, i, 0) + 1)
    send(ctl(101), 0x189, i, c.addressof(buf))
    return buf.value


def exited():
    assert proc is not None
    assert proc.wait(timeout=10) == 0 and not u.IsWindow(win)
    assert status()["pid"] == pid
    print("exit 0, renderer still", pid)


with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as d:
    root = Path(d)
    env = dict(
        os.environ,
        LITEWALL_CONFIG=str(root / "config.json"),
        LITEWALL_LOG=str(root / "test.log"),
        LITEWALL_PIPE=rf"\\.\pipe\lw-ui-{os.getpid()}",
    )
    (root / "config.json").write_text(json.dumps({"presets_dirs": [d], "fps_cap": 45}))
    proc = None
    try:
        daemon = sp.Popen(
            [BIN / "litewalld.exe", "--no-tray", "--ignore-occlusion"], env=env
        )
        until(lambda: c.windll.kernel32.WaitNamedPipeW(env["LITEWALL_PIPE"], 100))
        before = status()
        pid = before["pid"]
        print("renderer", pid, before["desktop_layout"])
        assert "fps_cap" in before, "no live scene FPS status"
        assert (BIN / "litewall-ui.exe").exists(), "no UI executable"
        open_ui()
        u.PostMessageW(win, 0x100, 27, 0)
        exited()
        from PIL import Image

        for name, color in [("A", "red"), ("B", "blue")]:
            Image.new("RGB", (1920, 1080), color).save(root / f"LW-Test-{name}.png")
        open_ui()
        until(lambda: send(ctl(101), 0x18B, 0, 0) >= 2 and u.IsWindowEnabled(ctl(105)))
        print("browser entries", send(ctl(101), 0x18B, 0, 0))
        select(102, 1)
        select(103, 1)
        select(104, 2)
        until(lambda: status()["fps_cap"] == 24)
        until(lambda: u.IsWindowEnabled(ctl(104)))
        select(104, 8)
        time.sleep(0.25)
        assert status()["fps_cap"] == 45, "custom scene FPS could not be restored"
        for expected in (True, False):
            until(lambda: u.IsWindowEnabled(ctl(106)))
            click(106)
            until(lambda expected=expected: status()["paused"] == expected)
        for name in "AB":
            until(lambda: u.IsWindowEnabled(ctl(105)))
            index = next(
                i
                for i in range(send(ctl(101), 0x18B, 0, 0))
                if f"LW-Test-{name}" in item(i)
            )
            select(101, index)
            until(lambda: send(ctl(110), 0x173, 0, 0))
            if name == "B":
                click(107)
            click(105)
            until(
                lambda name=name: (
                    status()["monitors"][0]["wallpaper"]
                    == str(root / f"LW-Test-{name}.png")
                )
            )
            if name == "B":
                exited()
            state = status()
            assert state["pid"] == pid and state["monitors"][0]["fit"] == "contain"
            assert all(not m["wallpaper"] for m in state["monitors"][1:])
            out = root / f"{name}.png"
            cli("snapshot", "1", str(out))
            with Image.open(out) as im:
                pixel = im.getpixel((im.width // 2, im.height // 2))[:3]
                print("snapshot", name, pixel)
                assert pixel == ((255, 0, 0) if name == "A" else (0, 0, 255))
        # Start a timed queue, then close the UI and verify the same renderer advances.
        open_ui()
        until(lambda: u.IsWindowEnabled(ctl(105)) and send(ctl(101), 0x18B, 0, 0) >= 2)
        assert send(ctl(129), 0xF0, 0, 0) == 1
        click(129)
        until(lambda: (root / "config.theme").read_text() == "light"
              if (root / "config.theme").exists() else False)
        def add_wallpapers(names):
            for name in names:
                index = next(
                    i for i in range(send(ctl(101), 0x18B, 0, 0))
                    if f"LW-Test-{name}" in item(i)
                )
                select(101, index)
                until(lambda: u.IsWindowEnabled(ctl(122)) and
                      u.GetWindowTextLengthW(ctl(122)) == len("+ Add selected"))
                click(122)
                until(lambda: u.GetWindowTextLengthW(ctl(122)) == len("Remove"))

        add_wallpapers("AB")
        until(lambda: u.IsWindowEnabled(ctl(126)))
        select(124, 0)
        click(107)
        click(126)
        exited()
        def first():
            return status()["monitors"][0]

        assert first()["playlist_active"] and first()["wallpaper"].endswith("LW-Test-A.png")
        assert not any(m["playlist_active"] for m in status()["monitors"][1:])
        until(lambda: first()["wallpaper"].endswith("LW-Test-B.png"), 9)
        print("ordered rotation with UI closed")
        open_ui()
        until(lambda: send(ctl(101), 0x18B, 0, 0) >= 2 and u.IsWindowEnabled(ctl(127)))
        assert send(ctl(129), 0xF0, 0, 0) == 0
        assert send(ctl(124), 0x147, 0, 0) == 0
        select(125, 1)
        assert send(ctl(125), 0x147, 0, 0) == 1
        click(126)
        until(lambda: json.loads((root / "config.json").read_text())["playlists"]
              [first()["device"]]["random"])
        until(lambda: first()["wallpaper"].endswith("LW-Test-B.png"), 9)
        if len(before["monitors"]) > 1:
            select(102, 2)
            until(lambda: not u.IsWindowEnabled(ctl(127)))
            add_wallpapers("BA")
            select(124, 1)
            click(126)
            until(lambda: status()["monitors"][1]["playlist_active"])
            assert first()["playlist_active"]
            assert status()["monitors"][1]["wallpaper"].endswith("LW-Test-B.png")
            until(lambda: u.IsWindowEnabled(ctl(127)))
            click(127)
            until(lambda: not status()["monitors"][1]["playlist_active"])
            assert first()["playlist_active"]
            until(lambda: u.IsWindowEnabled(ctl(102)))
            select(102, 1)
            until(lambda: u.IsWindowEnabled(ctl(127)))
            assert send(ctl(125), 0x147, 0, 0) == 1
            print("independent monitor playlists")
        click(127)
        until(lambda: not first()["playlist_active"])
        print("random rotation and stop")
        u.PostMessageW(win, 0x10, 0, 0)
        exited()
        open_ui()
        u.PostMessageW(win, 0x10, 0, 0)
        exited()
        env["LITEWALL_UI_IDLE"] = "2"
        open_ui()
        start = time.monotonic()
        exited()
        assert 1.7 < time.monotonic() - start < 4
        if os.getenv("LITEWALL_TEST_VIDEO"):
            del env["LITEWALL_UI_IDLE"]
            video = root / "LW-Test-video.mp4"
            sp.run(
                [
                    "ffmpeg",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=1280x720:rate=30",
                    "-t",
                    "20",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    video,
                ],
                check=True,
            )
            open_ui()
            until(lambda: u.IsWindowEnabled(ctl(105)))
            select(
                101,
                next(
                    i
                    for i in range(send(ctl(101), 0x18B, 0, 0))
                    if video.name in item(i)
                ),
            )
            click(107)
            click(105)
            exited()
            time.sleep(2)

            def metrics():
                script = r"""
                $p=Get-Process -Id PIDVALUE
                $samples=(Get-Counter -Counter '\GPU Process Memory(pid_PIDVALUE_*)\Dedicated Usage','\GPU Process Memory(pid_PIDVALUE_*)\Shared Usage' -ErrorAction Stop).CounterSamples
                [pscustomobject]@{Handles=$p.HandleCount;Threads=$p.Threads.Count;Private=$p.PrivateMemorySize64;WorkingSet=$p.WorkingSet64;Dedicated=($samples | Where-Object Path -like '*dedicated usage' | Measure-Object CookedValue -Sum).Sum;Shared=($samples | Where-Object Path -like '*shared usage' | Measure-Object CookedValue -Sum).Sum} | ConvertTo-Json -Compress
                """.replace("PIDVALUE", str(pid))
                return json.loads(
                    sp.check_output(["powershell", "-NoProfile", "-Command", script])
                )

            base = metrics()
            print("before", base)
            m = status()["monitors"][0]
            print(m["content"], m["presents"])
            assert m["playing"] and m["wallpaper"] == str(video)
            for _ in range(3):
                open_ui()
                until(lambda: u.IsWindowEnabled(ctl(105)))
                time.sleep(0.2)
                u.PostMessageW(win, 0x10, 0, 0)
                exited()
            time.sleep(1)
            after = metrics()
            print("after", after)
            current = status()["monitors"][0]
            print("presents", current["presents"])
            assert (
                current["playing"]
                and current["presents"] > m["presents"]
                and current["wallpaper"] == str(video)
            )
            print("delta", {k: after[k] - base[k] for k in base})
        print("PASS")
    finally:
        if proc and proc.poll() is None:
            proc.kill()
            proc.wait()
        cli("stop")
        time.sleep(0.6)
