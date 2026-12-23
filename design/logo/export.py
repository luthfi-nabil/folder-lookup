"""Makes every file in export/ from the SVG files beside this script.

Run:  python export.py           writes export/ and checks the result
      python export.py --check   only checks the files already in export/

Needs Python 3 and Pillow. It reads only what these SVG files use: <path> elements with a fill
colour and the commands M L H V A Z (either case). Anything else stops the script with an error.
"""
import io, math, re, struct, sys
from pathlib import Path
import xml.etree.ElementTree as ET
from PIL import Image

HERE = Path(__file__).resolve().parent
OUT = HERE / "export"
ROWS = 16  # scan lines per pixel row; coverage along a line is exact
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
PNG_SIZES = [32, 64, 128, 256, 512]


def arc(p, r, large, sweep, q):
    """Circular arc from p to q as points (SVG 1.1, F.6.5, for equal radii)."""
    dx, dy = (p[0] - q[0]) / 2, (p[1] - q[1]) / 2
    d2 = dx * dx + dy * dy
    r = max(r, math.sqrt(d2))
    k = math.sqrt(max(0, (r * r - d2) / d2)) * (-1 if large == sweep else 1)
    cx, cy = k * dy + (p[0] + q[0]) / 2, -k * dx + (p[1] + q[1]) / 2
    a = math.atan2(p[1] - cy, p[0] - cx)
    b = math.atan2(q[1] - cy, q[0] - cx)
    if sweep and b < a: b += 2 * math.pi
    if not sweep and b > a: b -= 2 * math.pi
    return [(cx + r * math.cos(a + (b - a) * i / 24), cy + r * math.sin(a + (b - a) * i / 24)) for i in range(1, 24)] + [q]


def outlines(d):
    tok = re.findall(r"[A-Za-z]|-?(?:\d+\.?\d*|\.\d+)", d)
    i, cmd, p, shapes = 0, None, (0.0, 0.0), []
    def num():
        nonlocal i
        i += 1
        return float(tok[i - 1])
    while i < len(tok):
        if tok[i].isalpha():
            cmd = tok[i]; i += 1
            if cmd in "zZ":
                p = shapes[-1][0]
                continue
        ox, oy = p if cmd.islower() else (0, 0)
        c = cmd.upper()
        if c == "M":
            p = (ox + num(), oy + num()); shapes.append([p]); cmd = "l" if cmd == "m" else "L"
        elif c == "L": p = (ox + num(), oy + num()); shapes[-1].append(p)
        elif c == "H": p = (ox + num(), p[1]); shapes[-1].append(p)
        elif c == "V": p = (p[0], oy + num()); shapes[-1].append(p)
        elif c == "A":
            rx, ry, _, large, sweep = (num() for _ in range(5))
            if rx != ry: raise ValueError("only circular arcs are supported")
            q = (ox + num(), oy + num()); shapes[-1] += arc(p, rx, large, sweep, q); p = q
        else: raise ValueError(f"path command {cmd} is not supported")
    return shapes


def load(name):
    root = ET.parse(HERE / name).getroot()
    paths = []
    for e in root:
        if not isinstance(e.tag, str): continue
        if not e.tag.endswith("}path"): raise ValueError(f"{name}: {e.tag} is not supported")
        paths.append((e.get("id"), e.get("fill"), outlines(e.get("d"))))
    return float(root.get("viewBox").split()[2]), paths


def coverage(shapes, k, px):
    """How much of each pixel the shapes cover, 0 to 255. Inner outlines are holes (even-odd)."""
    edges = []
    for s in shapes:
        for (x0, y0), (x1, y1) in zip(s, s[1:] + s[:1]):
            if y0 != y1: edges.append((x0 * k, y0 * k, x1 * k, y1 * k))
    out = bytearray()
    for row in range(px):
        acc = [0.0] * px
        for n in range(ROWS):
            y = row + (n + .5) / ROWS
            xs = sorted(x0 + (y - y0) * (x1 - x0) / (y1 - y0) for x0, y0, x1, y1 in edges if min(y0, y1) <= y < max(y0, y1))
            for a, b in zip(xs[::2], xs[1::2]):
                for i in range(max(0, int(a)), min(px, math.ceil(b))):
                    acc[i] += max(0, min(b, i + 1) - max(a, i))
        out += bytes(min(255, round(v * 255 / ROWS)) for v in acc)
    return Image.frombytes("L", (px, px), bytes(out))


def render(name, px, colours_from=None):
    """Draws one SVG at px by px, with the colours of another SVG if given."""
    grid, paths = load(name)
    fills = {i: f for i, f, _ in load(colours_from)[1]} if colours_from else {}
    img = Image.new("RGBA", (px, px))
    for pid, fill, shapes in paths:
        rgb = tuple(int(fills.get(pid, fill)[j:j + 2], 16) for j in (1, 3, 5))
        layer = Image.new("RGBA", (px, px), rgb + (0,))
        layer.putalpha(coverage(shapes, px / grid, px))
        img = Image.alpha_composite(img, layer)
    return img


def drawing(px):
    """The small sizes have their own drawings, so that every edge falls on a whole pixel."""
    return {16: "logo-small.svg", 32: "logo-small.svg", 20: "logo-small-20.svg", 40: "logo-small-20.svg",
            24: "logo-small-24.svg"}.get(px, "logo-dark.svg")


def png(img):
    f = io.BytesIO(); img.save(f, "PNG", optimize=True); return f.getvalue()


def dib(img):
    """32-bit bitmap as stored in an .ico: bottom row first, BGRA, then the 1-bit mask."""
    n = img.width
    r, g, b, a = img.transpose(Image.FLIP_TOP_BOTTOM).split()
    mask = a.point(lambda v: 0 if v else 255).convert("1", dither=Image.NONE).tobytes()
    w = (n + 7) // 8
    rows = b"".join(mask[i * w:(i + 1) * w].ljust((n + 31) // 32 * 4, b"\0") for i in range(n))
    return struct.pack("<IiiHHIIiiII", 40, n, n * 2, 1, 32, 0, 0, 0, 0, 0, 0) + Image.merge("RGBA", (b, g, r, a)).tobytes() + rows


def ico(images):
    """Bitmaps up to 128 px for older readers, PNG for 256 px, as Windows expects."""
    data = [png(i) if i.width == 256 else dib(i) for i in images]
    at, head = 6 + 16 * len(data), struct.pack("<HHH", 0, 1, len(data))
    for i, d in zip(images, data):
        head += struct.pack("<BBBBHHII", i.width % 256, i.width % 256, 0, 0, 1, 32, len(d), at); at += len(d)
    return head + b"".join(data)


def export():
    OUT.mkdir(exist_ok=True)
    (OUT / "folder-lookup.ico").write_bytes(ico([render(drawing(n), n) for n in ICO_SIZES]))
    for n in PNG_SIZES:
        src = drawing(n)
        (OUT / f"logo-{n}.png").write_bytes(png(render("logo.svg" if src == "logo-dark.svg" else src, n, "logo.svg")))
    (OUT / "logo-dark-256.png").write_bytes(png(render("logo-dark.svg", 256)))
    (OUT / "window-64.rgba").write_bytes(render("logo-dark.svg", 64).tobytes())


def contrast(a, b):
    def lum(h):
        v = [int(h[i:i + 2], 16) / 255 for i in (1, 3, 5)]
        v = [c / 12.92 if c <= .03928 else ((c + .055) / 1.055) ** 2.4 for c in v]
        return .2126 * v[0] + .7152 * v[1] + .0722 * v[2]
    x, y = sorted((lum(a), lum(b)), reverse=True)
    return (x + .05) / (y + .05)


def check():
    for f in sorted(HERE.glob("logo*.svg")):
        t = f.read_text(encoding="utf-8")
        assert not re.search(r"<(text|image|use|style|script|font|linearGradient)\b|href|url\(|data:", t), f.name
        load(f.name)
    ic = Image.open(OUT / "folder-lookup.ico")
    assert sorted(ic.ico.sizes()) == [(n, n) for n in ICO_SIZES], ic.ico.sizes()
    for n in ICO_SIZES:
        got = ic.ico.getimage((n, n)).convert("RGBA")
        assert got.tobytes() == render(drawing(n), n).tobytes(), f"ico {n}: differs from its SVG"
        assert got.getpixel((0, 0))[3] == 0, f"ico {n}: corner is not transparent"
    for n in PNG_SIZES: assert Image.open(OUT / f"logo-{n}.png").size == (n, n)
    assert Image.open(OUT / "logo-dark-256.png").size == (256, 256)
    assert (OUT / "window-64.rgba").stat().st_size == 64 * 64 * 4
    print("files: ok")
    for name, grounds in {"logo.svg": ["#edf1f4", "#ffffff"], "logo-dark.svg": ["#101c22", "#17262e", "#0c3b49", "#071b22", "#edf1f4", "#ffffff"],
                          "logo-mono.svg": ["#edf1f4", "#ffffff"], "logo-mono-dark.svg": ["#101c22", "#17262e"]}.items():
        fill = load(name)[1][0][1]
        r = {g: contrast(fill, g) for g in grounds}
        print(f"{name}: folder {fill} on " + ", ".join(f"{g} {v:.1f}:1" for g, v in r.items()))
        assert min(r.values()) >= 3, name


if __name__ == "__main__":
    if "--check" not in sys.argv: export()
    check()
