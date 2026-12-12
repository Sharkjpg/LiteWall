"""Small read-only helpers for poking at Wallpaper Engine workshop data from Python.

    import sys; sys.path.insert(0, r"G:/Software/AIware/LiteWall/scripts"); from welib import *
"""
import json
import os
import struct

LIBS = [r"D:\Steam Library", r"G:\SteamLibrary"]
ASSETS = r"D:\Steam Library\steamapps\common\wallpaper_engine\assets"


def workshop_dirs():
    for lib in LIBS:
        root = os.path.join(lib, r"steamapps\workshop\content\431960")
        if os.path.isdir(root):
            for d in os.listdir(root):
                full = os.path.join(root, d)
                if os.path.isdir(full):
                    yield d, full


def pkgs():
    """Yield (workshop id, path) for every .pkg file."""
    for d, full in workshop_dirs():
        for fn in os.listdir(full):
            if fn.endswith(".pkg"):
                yield d, os.path.join(full, fn)


def openpkg(path):
    """Return (read(name) -> bytes, entries dict)."""
    f = open(path, "rb").read()
    o = 0

    def u32():
        nonlocal o
        v = struct.unpack_from("<I", f, o)[0]
        o += 4
        return v

    n = u32()
    o += n
    cnt = u32()
    e = {}
    for _ in range(cnt):
        n = u32()
        nm = f[o:o + n].decode("utf-8", "replace")
        o += n
        off = u32()
        sz = u32()
        e[nm] = (off, sz)
    base = o
    return (lambda nm: f[base + e[nm][0]:base + e[nm][0] + e[nm][1]]), e


def read_any(rd, e, name):
    """Read from the package, falling back to the WE assets folder."""
    if name in e:
        return rd(name)
    p = os.path.join(ASSETS, name)
    if os.path.exists(p):
        return open(p, "rb").read()
    return None


def scene_json(rd, e):
    names = [n for n in e if n.endswith(".json") and "/" not in n and "scene" in n]
    return json.loads(rd(names[0]).decode("utf-8-sig")) if names else None
