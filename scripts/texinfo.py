"""Dump a .tex header, image/mip sizes and sprite frames (read-only debug aid).

usage: python scripts/texinfo.py <workshop id> <materials/x.tex>
"""
import struct
import sys

sys.path.insert(0, __file__.replace("\\", "/").rsplit("/", 1)[0])
from welib import openpkg, pkgs, read_any  # noqa: E402


def cstr(b, o):
    e = b.index(b"\0", o)
    return b[o:e].decode(), e + 1


def main():
    want, name = sys.argv[1], sys.argv[2]
    for d, p in pkgs():
        if d != want:
            continue
        rd, e = openpkg(p)
        b = read_any(rd, e, name)
        o = 0
        v, o = cstr(b, o)
        i, o = cstr(b, o)
        fmt, flags, tw, th, iw, ih, _unk = struct.unpack_from("<7I", b, o)
        o += 28
        print(f"{v} {i} fmt={fmt} flags={flags} tex={tw}x{th} img={iw}x{ih}")
        cont, o = cstr(b, o)
        nimg = struct.unpack_from("<I", b, o)[0]
        o += 4
        imgfmt = None
        if cont in ("TEXB0003", "TEXB0004"):
            imgfmt = struct.unpack_from("<i", b, o)[0]
            o += 4
        if cont == "TEXB0004":
            o += 4
        print(f"container={cont} images={nimg} image_format={imgfmt}")
        for k in range(nimg):
            nm = struct.unpack_from("<I", b, o)[0]
            o += 4
            for m in range(nm):
                w, h = struct.unpack_from("<II", b, o)
                o += 8
                if cont != "TEXB0001":
                    comp, usz, csz = struct.unpack_from("<iii", b, o)
                    o += 12
                else:
                    csz = struct.unpack_from("<I", b, o)[0]
                    o += 4
                    comp = 0
                o += csz
                if m == 0:
                    print(f"  image {k}: mips={nm} mip0={w}x{h} compressed={comp}")
        if o < len(b):
            ts, o = cstr(b, o)
            n = struct.unpack_from("<i", b, o)[0]
            o += 4
            extra = ""
            if ts == "TEXS0003":
                sw, sh = struct.unpack_from("<ii", b, o)
                o += 8
                extra = f" sprite={sw}x{sh}"
            print(f"{ts} frames={n}{extra}")
            for k in range(min(n, 4)):
                img = struct.unpack_from("<i", b, o)[0]
                ft = struct.unpack_from("<f", b, o + 4)[0]
                vals = struct.unpack_from("<6i" if ts == "TEXS0001" else "<6f", b, o + 8)
                o += 32
                print(f"  frame {k}: image={img} t={ft:.3f} x,y,w,wy,hx,h={[round(x, 3) for x in vals]}")
        break


if __name__ == "__main__":
    main()
