"""Score LiteWall smoke renders against Wallpaper Engine preview images.

usage: python scripts/fidelity.py <smoke-report-dir> [out.json]

For every rendered preset (<dir>/<id>.png) find its preview (preview.jpg/gif/png), centre-crop both
to the same aspect, downscale to 64x36 and compute:
  * mae   — mean absolute error per channel (0..255), on a 64x36 thumbnail
  * luma  — mean brightness difference (render - preview)
  * corr  — Pearson correlation of the 64x36 luma images (structure match, -1..1)
Previews are a single frame captured by the author (often mid-animation, sometimes edited), so
this is a triage tool, not a pass/fail oracle.
"""
import json
import os
import sys

from PIL import Image

LIBS = [r"D:\Steam Library", r"G:\SteamLibrary"]
DEFAULTS = r"D:\Steam Library\steamapps\common\wallpaper_engine\projects\defaultprojects"


def preview_for(pid):
    dirs = [os.path.join(l, r"steamapps\workshop\content\431960", pid) for l in LIBS] + [os.path.join(DEFAULTS, pid)]
    for d in dirs:
        pj = os.path.join(d, "project.json")
        if os.path.exists(pj):
            try:
                name = json.load(open(pj, encoding="utf-8-sig")).get("preview")
            except Exception:
                name = None
            for n in [name, "preview.jpg", "preview.gif", "preview.png"]:
                if n and os.path.exists(os.path.join(d, n)):
                    return os.path.join(d, n)
    return None


def crop_to(img, aspect):
    w, h = img.size
    if w / h > aspect:
        nw = int(h * aspect)
        x = (w - nw) // 2
        return img.crop((x, 0, x + nw, h))
    nh = int(w / aspect)
    y = (h - nh) // 2
    return img.crop((0, y, w, y + nh))


def thumb(img, aspect):
    return crop_to(img.convert("RGB"), aspect).resize((64, 36), Image.BILINEAR)


def score(render_path, preview_path):
    r = Image.open(render_path)
    p = Image.open(preview_path)
    p.seek(0)
    aspect = min(r.size[0] / r.size[1], p.size[0] / p.size[1])
    a = list(thumb(r, aspect).getdata())
    b = list(thumb(p, aspect).getdata())
    mae = sum(abs(x[i] - y[i]) for x, y in zip(a, b) for i in range(3)) / (len(a) * 3)
    la = [0.299 * x[0] + 0.587 * x[1] + 0.114 * x[2] for x in a]
    lb = [0.299 * x[0] + 0.587 * x[1] + 0.114 * x[2] for x in b]
    ma, mb = sum(la) / len(la), sum(lb) / len(lb)
    cov = sum((x - ma) * (y - mb) for x, y in zip(la, lb))
    va = sum((x - ma) ** 2 for x in la) ** 0.5
    vb = sum((y - mb) ** 2 for y in lb) ** 0.5
    corr = cov / (va * vb) if va > 1e-6 and vb > 1e-6 else 0.0
    return round(mae, 1), round(ma - mb, 1), round(corr, 3)


def main():
    d = sys.argv[1]
    rep = json.load(open(os.path.join(d, "report.json"), encoding="utf-8"))
    rows = []
    for x in rep["results"]:
        if x["status"] != "ok" or x["type"] != "scene":
            continue
        png = os.path.join(d, x["id"] + ".png")
        pv = preview_for(x["id"])
        if not pv or not os.path.exists(png):
            continue
        try:
            mae, luma, corr = score(png, pv)
        except Exception as e:  # unreadable preview
            continue
        rows.append({"id": x["id"], "title": x["title"], "mae": mae, "luma": luma, "corr": corr, "preview": pv})
    rows.sort(key=lambda r: (r["corr"], -r["mae"]))
    n = len(rows)
    good = sum(1 for r in rows if r["corr"] >= 0.7 and r["mae"] <= 30)
    summary = {
        "scenes_scored": n,
        "close_match(corr>=0.7 & mae<=30)": good,
        "median_corr": sorted(r["corr"] for r in rows)[n // 2] if n else None,
        "median_mae": sorted(r["mae"] for r in rows)[n // 2] if n else None,
    }
    print(json.dumps(summary))
    for r in rows[:30]:
        print(f'{r["corr"]:6.3f} {r["mae"]:5.1f} {r["luma"]:6.1f}  {r["id"]:<12} {r["title"][:50]}')
    if len(sys.argv) > 2:
        json.dump({"summary": summary, "rows": rows}, open(sys.argv[2], "w", encoding="utf-8"), indent=1, ensure_ascii=False)


if __name__ == "__main__":
    main()
