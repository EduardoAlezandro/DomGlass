"""Draws the DomGlass icon: a D and a G in one letter (the D's stem and bowl, the G's opening and bar) on a pane of glass
that is breaking from the G's opening. Writes crates/domglass/assets/domglass.ico (16 to 256 px); build.rs embeds it.

    python rust/tools/icon-gen.py            # writes the .ico and a 512 px preview next to it (preview not committed)

Deterministic: a fixed seed, so the same script draws the same icon.
"""
import math
import random
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter

S = 1024  # drawing size; every size of the .ico is a resample of this
OUT = Path(__file__).resolve().parent.parent / "crates" / "domglass" / "assets"
SIZES = [16, 24, 32, 48, 64, 128, 256]


def solid(v):
    return Image.new("L", (S, S), v)


def rgba(r, g, b, a):
    return Image.merge("RGBA", tuple(solid(c) if isinstance(c, int) else c for c in (r, g, b, a)))


def rounded_mask(inset=0, radius=0.225):
    m = Image.new("L", (S, S), 0)
    ImageDraw.Draw(m).rounded_rectangle((inset, inset, S - 1 - inset, S - 1 - inset), int(S * radius) - inset, fill=255)
    return m


def pane():
    """The glass: deep blue going to ink, a soft shine on the top half and a lit rim."""
    t = Image.linear_gradient("L").resize((S, S))  # 0 at the top, 255 at the bottom
    top, bottom = (44, 70, 128), (12, 16, 40)
    chans = [t.point(lambda v, a=top[i], b=bottom[i]: a + (b - a) * v / 255) for i in range(3)]
    out = rgba(*chans, rounded_mask())
    shine = Image.new("L", (S, S), 0)
    ImageDraw.Draw(shine).ellipse((-S * 0.3, -S * 0.75, S * 1.3, S * 0.42), fill=44)
    shine = ImageChops.multiply(shine.filter(ImageFilter.GaussianBlur(S * 0.02)), rounded_mask())
    out = Image.alpha_composite(out, rgba(255, 255, 255, shine))
    rim = ImageChops.subtract(rounded_mask(), rounded_mask(inset=int(S * 0.012)))
    rim = ImageChops.multiply(rim, ImageChops.invert(t).point(lambda v: 70 + v * 0.6))  # brighter at the top
    return Image.alpha_composite(out, rgba(255, 255, 255, rim))


# the letter: stem on the left (D), the bowl on the right opening at the top right (G) with the G's bar coming in
CX, CY, R, W = S * 0.53, S * 0.5, S * 0.245, S * 0.105
STEM_X = S * 0.305
OPEN_FROM, OPEN_TO = -42.0, -8.0  # degrees (0 = right, clockwise on screen): the G's opening
IMPACT = (CX + R * 1.05 * math.cos(math.radians(-25)), CY + R * 1.05 * math.sin(math.radians(-25)))


def letter_mask():
    m = Image.new("L", (S, S), 0)
    d = ImageDraw.Draw(m)
    w = int(W)
    top, bot = CY - R, CY + R
    d.rectangle((STEM_X - W / 2, top - W / 2, STEM_X + W / 2, bot + W / 2), fill=255)  # stem
    d.rectangle((STEM_X, top - W / 2, CX, top + W / 2), fill=255)  # top bar
    d.rectangle((STEM_X, bot - W / 2, CX, bot + W / 2), fill=255)  # bottom bar
    g = W / 2
    outer = (CX - R - g, CY - R - g, CX + R + g, CY + R + g)
    inner = (CX - R + g, CY - R + g, CX + R - g, CY + R - g)
    ring = Image.new("L", (S, S), 0)
    rd = ImageDraw.Draw(ring)
    rd.pieslice(outer, OPEN_TO, 270, fill=255)  # bottom-right around to the top: the bowl, open between OPEN_FROM and OPEN_TO
    rd.pieslice(outer, 270, 360 + OPEN_FROM, fill=255)
    rd.ellipse(inner, fill=0)
    right = Image.new("L", (S, S), 0)
    ImageDraw.Draw(right).rectangle((CX, 0, S, S), fill=255)  # the curve is only the right half; the left is the bars
    m = ImageChops.lighter(m, ImageChops.multiply(ring, right))
    d = ImageDraw.Draw(m)
    d.rectangle((CX + R * 0.12, CY - W / 2, CX + R + g, CY + W / 2), fill=255)  # the G's bar
    for a in (OPEN_FROM, OPEN_TO):  # round ends where the bowl stops
        ex, ey = CX + R * math.cos(math.radians(a)), CY + R * math.sin(math.radians(a))
        d.ellipse((ex - g, ey - g, ex + g, ey + g), fill=255)
    return m


def cracks(rng):
    """Radial cracks from the impact (a jagged walk each) and broken rings around it. Returns (line mask, shard polygons)."""
    m = Image.new("L", (S, S), 0)
    d = ImageDraw.Draw(m)
    ix, iy = IMPACT
    spokes = []
    n, steps = 9, 7
    for k in range(n):
        ang = (k / n) * math.tau + rng.uniform(-0.25, 0.25)
        seg = S * rng.uniform(0.24, 0.5) / steps
        pts = [(ix, iy)]
        x, y, a = ix, iy, ang
        for _ in range(steps):
            a += rng.uniform(-0.22, 0.22)
            x, y = x + math.cos(a) * seg, y + math.sin(a) * seg
            pts.append((x, y))
        spokes.append(pts)
        for i in range(steps):
            d.line((pts[i], pts[i + 1]), fill=235, width=max(2, int(S * 0.008 * (1 - i / steps) + 2)))
    for depth in (2, 4):  # rings: chords joining neighbouring spokes
        for k in range(n):
            if rng.random() < 0.75:
                a, b = spokes[k][depth], spokes[(k + 1) % n][depth + rng.choice((-1, 0, 1))]
                d.line((a, b), fill=200, width=max(2, int(S * 0.004)))
    r = S * 0.02
    d.ellipse((ix - r, iy - r, ix + r, iy + r), fill=255)  # the impact
    shards = []
    for k in (0, 1, 7):  # cells between two spokes near the impact, thrown outward
        a, b = spokes[k], spokes[(k + 1) % n]
        poly = [a[1], a[3], b[3], b[1]]
        mx, my = sum(p[0] for p in poly) / 4 - ix, sum(p[1] for p in poly) / 4 - iy
        dist = math.hypot(mx, my) or 1
        shards.append([(p[0] + mx / dist * S * 0.035, p[1] + my / dist * S * 0.035) for p in poly])
    return m.filter(ImageFilter.GaussianBlur(0.8)), shards


def compose():
    rng = random.Random(20261218)
    img = pane()
    crack, shards = cracks(rng)
    crack = ImageChops.multiply(crack, rounded_mask())
    img = Image.alpha_composite(img, rgba(255, 255, 255, crack.point(lambda v: v * 0.6)))
    lm = letter_mask()
    t = Image.linear_gradient("L").resize((S, S))
    img = Image.alpha_composite(img, rgba(120, 190, 255, lm.filter(ImageFilter.GaussianBlur(S * 0.03)).point(lambda v: v * 0.55)))
    img = Image.alpha_composite(img, rgba(t.point(lambda v: 255 - v * 0.3), t.point(lambda v: 255 - v * 0.14), 255, lm))
    img = Image.alpha_composite(img, rgba(60, 90, 150, ImageChops.multiply(crack, lm).point(lambda v: v * 0.8)))  # cracks across the letter
    ix, iy = IMPACT
    holes = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    hd = ImageDraw.Draw(holes)
    for poly in shards:
        hd.polygon([((p[0] - ix) * 0.9 + ix, (p[1] - iy) * 0.9 + iy) for p in poly], fill=(4, 6, 16, 150))
    img = Image.alpha_composite(img, holes)
    sh = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    sd = ImageDraw.Draw(sh)
    for poly in shards:
        sd.polygon(poly, fill=(170, 205, 255, 120), outline=(255, 255, 255, 235), width=int(S * 0.006))
    return Image.alpha_composite(img, sh)


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    big = compose()
    frames = []
    for s in SIZES:
        im = big.resize((s, s), Image.LANCZOS)
        if s <= 32:  # small sizes: a touch sharper so the letter reads
            im = im.filter(ImageFilter.UnsharpMask(radius=0.6, percent=80, threshold=0))
        frames.append(im)
    ico = OUT / "domglass.ico"
    frames[-1].save(ico, format="ICO", sizes=[(s, s) for s in SIZES], append_images=frames[:-1])
    big.resize((512, 512), Image.LANCZOS).save(OUT / "domglass-preview.png")
    print(f"{ico} ({ico.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
