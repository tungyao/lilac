#!/usr/bin/env python3
"""Generate Lilac's Windows application icon (packaging/windows/lilac.ico).

Pure Python (stdlib only: zlib, struct, math, os) — no Pillow / ImageMagick needed.
Produces a multi-resolution .ico (16, 32, 48, 64, 128, 256 px):
  - <=128 px: 32-bit BGRA BMP DIB entries (max compatibility, incl. windres / llvm-rc)
  - 256 px : PNG-compressed entry (standard for Vista+ icons)

Artwork: white-purple rounded square with a bold white "L" and a small lilac blossom.
Re-run from the repo root:  python3 scripts/generate-icon.py
"""
import math
import os
import struct
import sys
import zlib

SIZES = [16, 24, 32, 48, 64, 128, 256]


def clamp(v, lo=0.0, hi=1.0):
    return lo if v < lo else hi if v > hi else v


def mix(a, b, t):
    return tuple(a[i] + (b[i] - a[i]) * t for i in range(3))


def smoothstep(e0, e1, x):
    t = clamp((x - e0) / (e1 - e0)) if e1 != e0 else (0.0 if x < e0 else 1.0)
    return t * t * (3.0 - 2.0 * t)


def sd_round_box(px, py, cx, cy, hx, hy, r):
    """Signed distance to a rounded rectangle (negative = inside)."""
    qx = abs(px - cx) - hx + r
    qy = abs(py - cy) - hy + r
    ax = max(qx, 0.0)
    ay = max(qy, 0.0)
    return math.hypot(ax, ay) + min(max(qx, qy), 0.0) - r


def sd_circle(px, py, cx, cy, r):
    return math.hypot(px - cx, py - cy) - r


def coverage(d):
    """Anti-aliased coverage from a distance in normalized units (1 unit = icon width)."""
    aa = 1.0 / 220.0
    return clamp(0.5 - d / aa)


def rgb(hex_int):
    return (((hex_int >> 16) & 0xFF) / 255.0, ((hex_int >> 8) & 0xFF) / 255.0, (hex_int & 0xFF) / 255.0)


TOP = rgb(0x8C6CFF)      # ring / light primary
BOT = rgb(0x5B38EB)      # primary hover
PETAL = rgb(0xFFFFFF)
PETAL_EDGE = rgb(0xEDE7FF)
CORE = rgb(0xB89EFF)
WHITE = rgb(0xFFFFFF)


def sample(x, y):
    """Return (r, g, b, a) floats in [0,1] for normalized point x,y in [0,1]."""
    # Background squircle: rounded square, slightly inset for a crisp edge.
    d_bg = sd_round_box(x, y, 0.5, 0.5, 0.47, 0.47, 0.22)
    a_bg = coverage(d_bg)
    if a_bg <= 0.0:
        return (0.0, 0.0, 0.0, 0.0)

    t = clamp((x * 0.55 + y * 0.45 - 0.12) / 0.78)
    col = mix(TOP, BOT, t)

    # Soft inner highlight at the top-left for a modern glossy feel.
    glow = clamp(1.0 - math.hypot(x - 0.28, y - 0.20) / 0.62) ** 2 * 0.18
    col = mix(col, (1.0, 1.0, 1.0), glow)

    # Subtle inner border (lighter ring just inside the rounded square).
    ring = coverage(abs(d_bg + 0.022) - 0.004) * 0.22
    col = mix(col, (1.0, 1.0, 1.0), ring)

    # Bold white "L".
    d_stem = sd_round_box(x, y, 0.335, 0.51, 0.070, 0.285, 0.035)
    d_foot = sd_round_box(x, y, 0.475, 0.735, 0.215, 0.062, 0.032)
    d_l = min(d_stem, d_foot)
    a_l = coverage(d_l)
    # Tiny soft drop shadow under the L.
    a_shadow = coverage(sd_round_box(x - 0.012, y - 0.016, 0.335, 0.51, 0.070, 0.285, 0.035)) * 0.18
    a_shadow = max(a_shadow, coverage(sd_round_box(x - 0.012, y - 0.016, 0.475, 0.735, 0.215, 0.062, 0.032)) * 0.18)
    col = mix(col, (0.20, 0.10, 0.55), a_shadow * (1.0 - a_l))
    col = mix(col, WHITE, a_l)

    # Lilac blossom (4 petals + core) tucked in the top-right.
    fx, fy = 0.665, 0.365
    d_petals = 1e9
    for ang in (45.0, 135.0, 225.0, 315.0):
        rad = math.radians(ang)
        px = fx + math.cos(rad) * 0.108
        py = fy + math.sin(rad) * 0.108
        d_petals = min(d_petals, sd_circle(x, y, px, py, 0.098))
    a_p = coverage(d_petals)
    # Petal shading: lighter edge.
    petal_col = mix(PETAL_EDGE, PETAL, clamp(0.65 - sd_circle(x, y, fx, fy, 0.16)))
    col = mix(col, petal_col, a_p)
    a_core = coverage(sd_circle(x, y, fx, fy, 0.064))
    col = mix(col, CORE, a_core)
    a_core_dot = coverage(sd_circle(x, y, fx, fy, 0.030))
    col = mix(col, WHITE, a_core_dot * 0.85)

    return (clamp(col[0]), clamp(col[1]), clamp(col[2]), a_bg)


def render(size):
    """Render size x size RGBA bytes (top-down) using 3x3 supersampling."""
    ss = 3 if size <= 128 else 2
    n = ss * ss
    rows = []
    for py in range(size):
        row = bytearray(size * 4)
        for px in range(size):
            r = g = b = a = 0.0
            for sy in range(ss):
                y = (py + (sy + 0.5) / ss) / size
                for sx in range(ss):
                    x = (px + (sx + 0.5) / ss) / size
                    cr, cg, cb, ca = sample(x, y)
                    r += cr * ca
                    g += cg * ca
                    b += cb * ca
                    a += ca
            alpha = a / n
            if alpha > 1e-6:
                r = r / a
                g = g / a
                b = b / a
            else:
                r = g = b = 0.0
            o = px * 4
            row[o] = int(round(clamp(r) * 255))
            row[o + 1] = int(round(clamp(g) * 255))
            row[o + 2] = int(round(clamp(b) * 255))
            row[o + 3] = int(round(clamp(alpha) * 255))
        rows.append(bytes(row))
    return b"".join(rows)


def png_encode(size, rgba):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    raw = bytearray()
    stride = size * 4
    for y in range(size):
        raw.append(0)  # filter type None
        raw += rgba[y * stride:(y + 1) * stride]
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def bmp_dib(size, rgba):
    """32-bit BGRA DIB with AND mask, as stored inside .ico entries (height doubled)."""
    header = struct.pack(
        "<IIIHHIIIIII",
        40,               # biSize
        size,             # biWidth
        size * 2,         # biHeight (XOR + AND masks)
        1,                # biPlanes
        32,               # biBitCount
        0,                # BI_RGB
        size * size * 4,  # biSizeImage
        0, 0, 0, 0,
    )
    xor = bytearray()
    # BMP scanlines are bottom-up.
    for y in range(size - 1, -1, -1):
        for x in range(size):
            o = (y * size + x) * 4
            r, g, b, a = rgba[o], rgba[o + 1], rgba[o + 2], rgba[o + 3]
            xor += bytes((b, g, r, a))
    # 1-bpp AND mask (rows padded to 32 bits), bottom-up; 0 = opaque.
    row_bytes = ((size + 31) // 32) * 4
    and_mask = bytearray()
    for y in range(size - 1, -1, -1):
        line = bytearray(row_bytes)
        for x in range(size):
            a = rgba[(y * size + x) * 4 + 3]
            if a < 128:
                line[x // 8] |= 0x80 >> (x % 8)
        and_mask += line
    return header + bytes(xor) + bytes(and_mask)


def build_ico(out_path):
    entries = []
    blobs = []
    for size in SIZES:
        rgba = render(size)
        blob = png_encode(size, rgba) if size >= 256 else bmp_dib(size, rgba)
        entries.append((size, blob))
        blobs.append(blob)
        print(f"  rendered {size}x{size} ({len(blob)} bytes)", file=sys.stderr)
    out = bytearray()
    out += struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    for (size, blob) in entries:
        w = 0 if size >= 256 else size
        h = 0 if size >= 256 else size
        out += struct.pack("<BBBBHHII", w, h, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
    for blob in blobs:
        out += blob
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(out)
    print(f"wrote {out_path} ({len(out)} bytes)", file=sys.stderr)


def write_preview_png(out_path, size=256):
    rgba = render(size)
    with open(out_path, "wb") as f:
        f.write(png_encode(size, rgba))
    print(f"wrote {out_path}", file=sys.stderr)


if __name__ == "__main__":
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    ico = os.path.join(root, "packaging", "windows", "lilac.ico")
    build_ico(ico)
    if "--preview" in sys.argv:
        write_preview_png(os.path.join(root, "packaging", "windows", "lilac-256.png"), 256)
