"""Generates assets/wally.ico: dark squircle with an abstract "W" monogram and a coral dot.
Pure Python (no dependencies). Run: python tools/gen_icon.py
"""
import math
import os
import struct
import zlib

SIZES = [16, 24, 32, 48, 64, 128, 256]
SS = 4  # supersampling per axis


def lerp(a, b, t):
    return a + (b - a) * t


def mix(c1, c2, t):
    t = max(0.0, min(1.0, t))
    return tuple(lerp(c1[i], c2[i], t) for i in range(3))


def squircle_alpha(x, y):
    n, r = 5.0, 0.96
    return (abs(x) ** n + abs(y) ** n) <= r ** n


RED = (232, 72, 85)
NAVY_T = (30, 36, 64)
NAVY_B = (12, 15, 30)
STROKE = 0.125
# a geometric "W": two joined V strokes
PTS = [(-0.62, -0.42), (-0.31, 0.42), (0.0, -0.14), (0.31, 0.42), (0.62, -0.42)]
DOT = (0.0, -0.14)


def seg_dist(px, py, a, b):
    ax, ay = a
    bx, by = b
    dx, dy = bx - ax, by - ay
    t = max(0.0, min(1.0, ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)))
    return math.hypot(px - (ax + t * dx), py - (ay + t * dy))


def w_dist(x, y):
    return min(seg_dist(x, y, PTS[i], PTS[i + 1]) for i in range(len(PTS) - 1))


def sample(x, y):
    """Colour at normalised coords (-1..1, y down)."""
    if not squircle_alpha(x, y):
        return (0, 0, 0, 0)
    col = mix(NAVY_T, NAVY_B, (x + y + 2) / 4)
    # faint glow behind the mark
    col = mix(col, (60, 70, 130), max(0.0, 1 - math.hypot(x, y * 1.2) / 0.9) ** 2 * 0.35)
    if w_dist(x - 0.035, y - 0.05) < STROKE / 2:
        col = mix(col, (0, 0, 0), 0.40)                 # soft shadow
    if w_dist(x, y) < STROKE / 2:
        col = mix((236, 240, 250), (150, 165, 215), (y + 0.5) / 1.0)   # light slate gradient
    d = math.hypot(x - DOT[0], y - DOT[1])
    if d < 0.105:
        col = RED
    elif d < 0.15 and w_dist(x, y) < STROKE / 2:
        col = mix(col, NAVY_B, 0.6)                     # thin gap around the dot
    return (col[0], col[1], col[2], 255)


def render(size):
    px = []
    for j in range(size):
        row = []
        for i in range(size):
            r = g = b = a = 0.0
            for sj in range(SS):
                for si in range(SS):
                    x = ((i + (si + 0.5) / SS) / size) * 2 - 1
                    y = ((j + (sj + 0.5) / SS) / size) * 2 - 1
                    c = sample(x, y)
                    # premultiplied accumulation
                    r += c[0] * c[3]
                    g += c[1] * c[3]
                    b += c[2] * c[3]
                    a += c[3]
            n = SS * SS
            if a > 0:
                row.append((int(r / a), int(g / a), int(b / a), int(a / n)))
            else:
                row.append((0, 0, 0, 0))
        px.append(row)
    return px


def png(size, px):
    raw = bytearray()
    for row in px:
        raw.append(0)
        for (r, g, b, a) in row:
            raw += bytes((r, g, b, a))

    def chunk(tag, data):
        c = struct.pack(">I", len(data)) + tag + data
        return c + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def main():
    images = [(s, png(s, render(s))) for s in SIZES]
    out = bytearray(struct.pack("<HHH", 0, 1, len(images)))
    offset = 6 + 16 * len(images)
    for s, data in images:
        w = 0 if s >= 256 else s
        out += struct.pack("<BBBBHHII", w, w, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    for _, data in images:
        out += data
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    os.makedirs(os.path.join(root, "assets"), exist_ok=True)
    path = os.path.join(root, "assets", "wally.ico")
    with open(path, "wb") as f:
        f.write(out)
    # also a PNG preview for quick inspection
    with open(os.path.join(root, "assets", "wally-256.png"), "wb") as f:
        f.write(images[-1][1])
    print("wrote", path, len(out), "bytes")


if __name__ == "__main__":
    main()
