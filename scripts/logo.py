#!/usr/bin/env python3
"""Draws the boscaiolo logo, an isometric 16-bit pixel-art lumberjack.

The scene is modelled as voxels, projected 2:1 isometric (a voxel is 4 pixels
wide), rasterised face by face with a depth buffer, lit from the upper left,
then outlined. Output:
assets/logo.svg, assets/logo.png and assets/logo-preview.png.

No dependencies: run `python3 scripts/logo.py` from the repository root.
"""

import struct
import zlib
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "assets"
SCALE = 8
MARGIN = 2

# Material -> (top, left, right) tones: top lit, left in light, right in shade.
MATERIALS = {
    "grass": ((122, 190, 84), (86, 150, 60), (60, 112, 46)),
    "grass2": ((140, 204, 96), (96, 160, 66), (66, 120, 50)),
    "dirt": ((150, 102, 64), (122, 80, 50), (92, 58, 38)),
    "stump": ((226, 190, 132), (124, 82, 48), (92, 58, 34)),
    "ring": ((196, 152, 96), (124, 82, 48), (92, 58, 34)),
    "bark": ((132, 88, 52), (110, 70, 40), (80, 50, 30)),
    "boot": ((92, 62, 44), (70, 46, 32), (50, 32, 24)),
    "jeans": ((82, 120, 186), (60, 92, 152), (42, 66, 116)),
    "belt": ((112, 74, 44), (88, 56, 34), (64, 40, 26)),
    "buckle": ((250, 214, 96), (222, 176, 60), (176, 132, 40)),
    "red": ((232, 72, 72), (196, 44, 50), (148, 30, 38)),
    "black": ((70, 52, 58), (48, 34, 40), (32, 22, 28)),
    "skin": ((250, 212, 166), (236, 182, 132), (204, 146, 104)),
    "eye": ((36, 28, 34), (36, 28, 34), (36, 28, 34)),
    "nose": ((244, 190, 146), (226, 160, 116), (190, 128, 92)),
    "chip": ((236, 204, 150), (206, 168, 112), (166, 128, 80)),
    "beard": ((168, 104, 52), (136, 80, 38), (102, 58, 28)),
    "beanie": ((236, 76, 64), (200, 48, 44), (150, 32, 34)),
    "band": ((170, 40, 40), (138, 28, 32), (104, 20, 26)),
    "pompom": ((255, 255, 250), (230, 232, 236), (196, 200, 210)),
    "handle": ((214, 158, 92), (180, 124, 64), (138, 90, 44)),
    "steel": ((236, 242, 248), (196, 208, 220), (142, 156, 172)),
    "edge": ((255, 255, 255), (238, 244, 250), (210, 220, 232)),
}
OUTLINE = (30, 24, 34)


def build():
    v = {}

    def box(x0, x1, y0, y1, z0, z1, mat):
        for x in range(x0, x1 + 1):
            for y in range(y0, y1 + 1):
                for z in range(z0, z1 + 1):
                    v[(x, y, z)] = mat(x, y, z) if callable(mat) else mat

    # Ground: a grass slab over dirt, with a little texture on the grass.
    box(0, 13, 0, 13, 0, 1, "dirt")
    box(0, 13, 0, 13, 2, 2, lambda x, y, z: "grass2" if (x * 7 + y * 3) % 5 == 0 else "grass")

    # A tree stump in the left corner, rings on top.
    box(0, 3, 10, 13, 3, 6, "bark")
    rings = {(1, 11), (2, 11), (1, 12), (2, 12)}
    box(0, 3, 10, 13, 7, 7, lambda x, y, z: "ring" if (x, y) in rings else "stump")
    for x, y in [(4, 12), (5, 11), (3, 9), (6, 13)]:
        v[(x, y, 3)] = "chip"

    # Lumberjack, facing +y (towards the lit, left-hand faces).
    box(5, 6, 6, 9, 3, 4, "boot")
    box(9, 10, 6, 9, 3, 4, "boot")
    box(5, 6, 6, 8, 5, 9, "jeans")
    box(9, 10, 6, 8, 5, 9, "jeans")
    box(7, 8, 6, 8, 9, 9, "jeans")
    box(5, 10, 6, 8, 10, 10, "belt")
    box(7, 8, 8, 8, 10, 10, "buckle")

    def plaid(x, y, z):
        return "red" if (x + y + z) % 2 == 0 else "black"

    box(5, 10, 6, 8, 11, 16, plaid)
    box(4, 4, 6, 8, 11, 16, plaid)  # left arm
    box(11, 11, 6, 8, 12, 16, plaid)  # right arm, raised to the handle
    box(4, 4, 7, 8, 10, 10, "skin")  # left hand
    box(11, 11, 7, 8, 11, 11, "skin")  # right hand

    # Head, beard and beanie.
    box(5, 10, 6, 8, 17, 22, "skin")
    box(6, 6, 8, 8, 20, 20, "eye")
    box(9, 9, 8, 8, 20, 20, "eye")
    box(5, 10, 8, 9, 15, 18, "beard")
    box(6, 9, 9, 9, 14, 14, "beard")
    box(7, 8, 8, 8, 19, 19, "beard")  # moustache
    box(7, 8, 9, 9, 19, 19, "nose")
    box(5, 5, 6, 8, 18, 21, "beard")  # sideburns
    box(10, 10, 6, 8, 18, 21, "beard")
    box(4, 11, 5, 9, 23, 23, "band")  # folded brim, wider than the head
    box(5, 10, 6, 8, 24, 25, "beanie")
    box(6, 9, 6, 8, 26, 26, "beanie")
    box(7, 8, 7, 7, 27, 28, "pompom")

    # Axe in the right hand: handle up the side, blade towards the back.
    box(12, 12, 8, 8, 5, 24, "handle")
    box(12, 12, 5, 7, 20, 24, "steel")
    box(12, 12, 4, 4, 19, 25, "edge")
    box(12, 12, 9, 9, 21, 23, "steel")  # poll
    return v


def darker(c, f):
    return tuple(int(v * f) for v in c)


def render(voxels):
    """Rasterises the visible voxel faces with a depth buffer.

    Projection: X = 2(x - y), Y = (x + y) - 2z, so the eye looks along
    -(1, 1, 1) and depth = x + y + z grows towards it.
    """
    zbuf = {}

    def plot(X, Y, depth, color):
        cur = zbuf.get((X, Y))
        if cur is None or depth > cur[0]:
            zbuf[(X, Y)] = (depth, color)

    def face(corners, solve, color):
        xs = [2 * (a - b) for a, b, _ in corners]
        ys = [a + b - 2 * c for a, b, c in corners]
        for X in range(int(min(xs)) - 1, int(max(xs)) + 1):
            for Y in range(int(min(ys)) - 1, int(max(ys)) + 1):
                hit = solve(X + 0.5, Y + 0.5)
                if hit is not None:
                    plot(X, Y, hit, color)

    for (x, y, z), mat in voxels.items():
        top, left, right = MATERIALS[mat]
        if (x, y, z + 1) not in voxels:
            def solve_top(X, Y, x=x, y=y, z=z):
                d = X / 2 - (x - y)  # u - v
                s_ = Y - (x + y) + 2 * (z + 1)  # u + v
                u, w = (s_ + d) / 2, (s_ - d) / 2
                if 0 <= u < 1 and 0 <= w < 1:
                    return x + y + z + 1 + u + w
                return None

            face([(x, y, z + 1), (x + 1, y + 1, z + 1), (x + 1, y, z + 1), (x, y + 1, z + 1)],
                 solve_top, top)
        if (x, y + 1, z) not in voxels:
            def solve_left(X, Y, x=x, y=y, z=z):
                u = X / 2 - (x - y - 1)
                w = (x + u + y + 1 - Y) / 2 - z
                if 0 <= u < 1 and 0 <= w < 1:
                    return x + u + y + 1 + z + w
                return None

            face([(x, y + 1, z), (x + 1, y + 1, z + 1), (x, y + 1, z + 1), (x + 1, y + 1, z)],
                 solve_left, left)
        if (x + 1, y, z) not in voxels:
            def solve_right(X, Y, x=x, y=y, z=z):
                v_ = (x + 1 - y) - X / 2
                w = (x + 1 + y + v_ - Y) / 2 - z
                if 0 <= v_ < 1 and 0 <= w < 1:
                    return x + 1 + y + v_ + z + w
                return None

            face([(x + 1, y, z), (x + 1, y + 1, z + 1), (x + 1, y, z + 1), (x + 1, y + 1, z)],
                 solve_right, right)

    # Selective outline: darken pixels just behind a closer surface, then a
    # dark line around the whole silhouette.
    px = {}
    for (X, Y), (depth, color) in zbuf.items():
        behind = any(
            (n := zbuf.get((X + dx, Y + dy))) is not None and n[0] - depth > 1.6
            for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1))
        )
        px[(X, Y)] = darker(color, 0.62) if behind else color
    for (X, Y) in list(zbuf):
        for dx, dy in ((1, 0), (-1, 0), (0, 1), (0, -1)):
            if (X + dx, Y + dy) not in zbuf:
                px[(X + dx, Y + dy)] = OUTLINE
    # Shift to a square canvas with a margin.
    xs = [x for x, _ in px]
    ys = [y for _, y in px]
    w, h = max(xs) - min(xs) + 1, max(ys) - min(ys) + 1
    side = max(w, h) + 2 * MARGIN
    ox = min(xs) - (side - w) // 2
    oy = min(ys) - (side - h) // 2
    return {(x - ox, y - oy): c for (x, y), c in px.items()}, side


def write_svg(px, side, path):
    rects = []
    for y in range(side):
        x = 0
        while x < side:
            c = px.get((x, y))
            if c is None:
                x += 1
                continue
            run = 1
            while px.get((x + run, y)) == c:
                run += 1
            rects.append(
                f'<rect x="{x}" y="{y}" width="{run}" height="1" fill="#%02x%02x%02x"/>' % c
            )
            x += run
    path.write_text(
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {side} {side}" '
        f'width="256" height="256" shape-rendering="crispEdges">'
        "<title>boscaiolo</title>" + "".join(rects) + "</svg>\n"
    )


def write_png(px, side, path, scale, background=None):
    size = side * scale
    raw = bytearray()
    for y in range(size):
        raw.append(0)
        for x in range(size):
            c = px.get((x // scale, y // scale))
            if c is not None:
                raw.extend((*c, 255))
            elif background is not None:
                raw.extend((*background, 255))
            else:
                raw.extend((0, 0, 0, 0))

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def main():
    OUT.mkdir(exist_ok=True)
    px, side = render(build())
    write_svg(px, side, OUT / "logo.svg")
    write_png(px, side, OUT / "logo.png", SCALE)
    write_png(px, side, OUT / "logo-preview.png", SCALE, background=(32, 36, 44))


if __name__ == "__main__":
    main()
