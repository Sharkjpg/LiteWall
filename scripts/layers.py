"""List a workshop scene's objects with model/material/texture info (read-only debug aid).

usage: python scripts/layers.py <workshop id>
"""
import json
import struct
import sys

sys.path.insert(0, __file__.replace("\\", "/").rsplit("/", 1)[0])
from welib import openpkg, pkgs, read_any, scene_json  # noqa: E402


def tex_info(b):
    if not b or not b.startswith(b"TEXV"):
        return "?"
    fmt, flags, tw, th, iw, ih = struct.unpack_from("<6I", b, 18)
    return f"fmt={fmt} flags={flags} {tw}x{th} img {iw}x{ih}"


def main():
    want = sys.argv[1]
    for d, p in pkgs():
        if d != want:
            continue
        rd, e = openpkg(p)
        sj = scene_json(rd, e)
        print("general:", {k: sj["general"].get(k) for k in ("orthogonalprojection", "clearcolor")})
        for o in sj["objects"]:
            img = o.get("image")
            line = f'{o.get("id"):>5} {str(o.get("name"))[:22]:<22} vis={json.dumps(o.get("visible", True))[:40]:<12} '
            if o.get("particle"):
                print(line + "particle " + o["particle"])
                continue
            if not img:
                print(line + "(" + ",".join(k for k in o if k not in ("id", "name")) + ")")
                continue
            line += f'cbm={o.get("colorBlendMode")} a={o.get("alpha")} size={o.get("size")} '
            mb = read_any(rd, e, img)
            if not mb:
                print(line + img + " MISSING")
                continue
            m = json.loads(mb.decode("utf-8-sig"))
            mat = m.get("material")
            mj = json.loads(read_any(rd, e, mat).decode("utf-8-sig")) if mat and read_any(rd, e, mat) else {}
            ps = (mj.get("passes") or [{}])[0]
            texs = ps.get("textures") or []
            ti = []
            for t in texs:
                if not t:
                    ti.append("-")
                    continue
                tb = read_any(rd, e, f"materials/{t}.tex")
                ti.append(f"{t}[{tex_info(tb)}]")
            fx = [x["file"].split("/")[-2] for x in o.get("effects", []) or []]
            print(line + f'{img.split("/")[-1]} shader={ps.get("shader")} blend={ps.get("blending")} combos={ps.get("combos")} tex={ti} fx={fx} puppet={m.get("puppet")} autosize={m.get("autosize")}')
        break


if __name__ == "__main__":
    main()
