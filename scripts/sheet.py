"""Contact sheet: render | preview pairs for the given ids.

usage: python scripts/sheet.py <render-dir> <out.png> id1 id2 ...
"""
import sys

from PIL import Image, ImageDraw

sys.path.insert(0, __file__.rsplit("\\", 1)[0].rsplit("/", 1)[0])
from fidelity import preview_for  # noqa: E402

W, H = 400, 225


def tile(path):
    try:
        im = Image.open(path)
        im.seek(0)
        im = im.convert("RGB")
    except Exception:
        return Image.new("RGB", (W, H), (255, 0, 255))
    im.thumbnail((W, H))
    t = Image.new("RGB", (W, H))
    t.paste(im, ((W - im.size[0]) // 2, (H - im.size[1]) // 2))
    return t


def main():
    d, out, ids = sys.argv[1], sys.argv[2], sys.argv[3:]
    sheet = Image.new("RGB", (W * 2, H * len(ids)))
    dr = ImageDraw.Draw(sheet)
    for i, pid in enumerate(ids):
        sheet.paste(tile(f"{d}/{pid}.png"), (0, i * H))
        pv = preview_for(pid)
        sheet.paste(tile(pv) if pv else Image.new("RGB", (W, H)), (W, i * H))
        dr.text((4, i * H + 4), f"{i + 1}: {pid}", fill=(255, 255, 0))
    sheet.save(out)


if __name__ == "__main__":
    main()
