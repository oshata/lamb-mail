#!/usr/bin/env python3
"""Generate packaging/icon.png — Lamb Mail.

A lamb leaping over a full moon. **Its body IS the letter**: the envelope is
the animal's torso, with a head, ears, legs and tail attached to it.

Original artwork, drawn procedurally. Per docs/00-overview.md §6 the project
ships no Apple-derived assets, so the icon is generated here rather than traced
from anything. Pure stdlib: no Pillow in the build base.

⚠ THE 16px VIEW IS THE DESIGN CONSTRAINT, NOT THE 256px ONE. A panel, a task
switcher and a notification all render this at 16-24px.

⚠⚠ **THAT CONSTRAINT IS WHY THE BODY IS THE ENVELOPE.** Earlier versions drew
a woolly lamb *carrying* a letter — three separate masses (moon, wool, paper)
competing for a 16x16 grid, where the paper either vanished into the wool or
fused with it. Merging two of the three is a design fix rather than a tuning
fix: what remains is a warm disc and one pale rectangle with a dark head, and
both survive scaling. No amount of nudging coordinates would have bought that.

What follows from it:
  - the envelope is outlined, because white paper crosses a pale moon;
  - the head, legs, ears and tail are dark, so the pale torso keeps a
    silhouette at every size;
  - the moon is FULL, not a crescent — a thin arc is the first thing to go.

Render a downsample and look at it before changing any number here.
"""
import struct
import sys
import zlib
from pathlib import Path

SIZE = 256
SS = 3  # supersampling grid per axis


# --- primitives -------------------------------------------------------------
#
# Each returns coverage in 0..1 for one pixel. All are supersampled: a hard
# edge at this size is visibly stepped once the icon is scaled anywhere.

def disc_cov(x, y, cx, cy, r):
    if (x + 1 < cx - r) or (x > cx + r) or (y + 1 < cy - r) or (y > cy + r):
        return 0.0
    r2 = r * r
    hit = 0
    for sy in range(SS):
        py = y + (sy + 0.5) / SS
        dy2 = (py - cy) ** 2
        for sx in range(SS):
            px = x + (sx + 0.5) / SS
            if (px - cx) ** 2 + dy2 <= r2:
                hit += 1
    return hit / (SS * SS)


def capsule_cov(x, y, x0, y0, x1, y1, r):
    """A thick line segment with round ends."""
    lo_x, hi_x = min(x0, x1) - r, max(x0, x1) + r
    lo_y, hi_y = min(y0, y1) - r, max(y0, y1) + r
    if (x + 1 < lo_x) or (x > hi_x) or (y + 1 < lo_y) or (y > hi_y):
        return 0.0
    dx, dy = x1 - x0, y1 - y0
    seg2 = dx * dx + dy * dy
    r2 = r * r
    hit = 0
    for sy in range(SS):
        py = y + (sy + 0.5) / SS
        for sx in range(SS):
            px = x + (sx + 0.5) / SS
            t = 0.0 if seg2 == 0 else ((px - x0) * dx + (py - y0) * dy) / seg2
            t = 0.0 if t < 0.0 else (1.0 if t > 1.0 else t)
            qx, qy = x0 + t * dx, y0 + t * dy
            if (px - qx) ** 2 + (py - qy) ** 2 <= r2:
                hit += 1
    return hit / (SS * SS)


def _unrot(px, py, cx, cy, sin_a, cos_a):
    """Inverse-rotate a sample point into a shape's own frame.

    ⚠ Coordinates are y-DOWN, so a POSITIVE angle turns clockwise on screen.
    The lamb's nose-up tilt is therefore negative, which reads backwards until
    you remember the axis points the other way.
    """
    dx, dy = px - cx, py - cy
    return cx + dx * cos_a + dy * sin_a, cy - dx * sin_a + dy * cos_a


def rot_rrect_cov(x, y, cx, cy, w, h, r, sin_a, cos_a):
    """A rounded rect centred at (cx, cy), rotated by the given angle."""
    reach = (w + h) / 2.0 + r
    if (x + 1 < cx - reach) or (x > cx + reach) or (y + 1 < cy - reach) or (y > cy + reach):
        return 0.0
    x0, y0, x1, y1 = cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0
    hit = 0
    for sy in range(SS):
        for sx in range(SS):
            px, py = _unrot(x + (sx + 0.5) / SS, y + (sy + 0.5) / SS,
                            cx, cy, sin_a, cos_a)
            if not (x0 <= px <= x1 and y0 <= py <= y1):
                continue
            qx = min(max(px, x0 + r), x1 - r)
            qy = min(max(py, y0 + r), y1 - r)
            if (px - qx) ** 2 + (py - qy) ** 2 <= r * r:
                hit += 1
    return hit / (SS * SS)


def rrect_cov(x, y, x0, y0, x1, y1, r):
    if (x + 1 < x0) or (x > x1) or (y + 1 < y0) or (y > y1):
        return 0.0
    hit = 0
    for sy in range(SS):
        py = y + (sy + 0.5) / SS
        for sx in range(SS):
            px = x + (sx + 0.5) / SS
            if not (x0 <= px <= x1 and y0 <= py <= y1):
                continue
            cx = min(max(px, x0 + r), x1 - r)
            cy = min(max(py, y0 + r), y1 - r)
            if (px - cx) ** 2 + (py - cy) ** 2 <= r * r:
                hit += 1
    return hit / (SS * SS)


def squircle_cov(x, y, size, radius, inset):
    return rrect_cov(x, y, inset, inset, size - inset, size - inset, radius)


def blend(dst, src, a):
    if a <= 0.0:
        return dst
    if a >= 1.0:
        return src
    return tuple(int(round(d * (1 - a) + s * a)) for d, s in zip(dst, src))


# --- palette ----------------------------------------------------------------

SKY_TOP = (0x4E, 0x42, 0xA6)     # indigo night rather than the UI accent —
SKY_BOT = (0x16, 0x11, 0x3C)     # a bedtime-rhyme sky, and it makes pale wool
                                 # and a warm moon both read without outlines
MOON_COLOUR = (0xFF, 0xE3, 0xA8)
MOON_EDGE = (0xEF, 0xC4, 0x72)
WOOL = (0xFF, 0xFB, 0xF0)
WOOL_SHADE = (0xD5, 0xC9, 0xB4)
FACE = (0x2B, 0x22, 0x38)        # dark plum, not neutral black: it belongs to
                                 # the sky family and still carries the
                                 # silhouette at 16px
PAPER = (0xFF, 0xFF, 0xFF)
CREASE = (0xB9, 0xA8, 0xD2)
LETTER_EDGE = (0x2B, 0x22, 0x38)


# --- composition ------------------------------------------------------------
#
# Coordinates are in the 256 grid. The lamb travels left-to-right and its arc
# sits ABOVE the moon's cut edge, so the two masses never merge into one blob.

# ⚠ A FULL moon, not a crescent. A solid disc is the strongest shape there is
# at 16px; a thin arc is the first thing to go when it is scaled.
MOON = (84.0, 194.0, 52.0)                # cx, cy, r

# The lamb is drawn level and then rotated as one rigid body about PIVOT, so
# the leap can be re-angled by changing one number. ⚠ y is DOWN: nose-up is a
# NEGATIVE angle.
PIVOT = (150.0, 106.0)
TILT = -0.28                              # radians, ~16 degrees nose-up

# ⚠⚠ THE TORSO IS THE ENVELOPE. Not a lamb holding a letter — the letter is
# the animal. Its proportions are an envelope's, not a sheep's, and that is the
# point: at 16px this is the one pale mass, and it still reads as post.
BODY = (146.0, 106.0, 106.0, 72.0)        # cx, cy, w, h (pre-rotation)
BODY_R = 12.0
BODY_OUTLINE = 3.5                        # it crosses a pale moon; it needs one
FLAP_DROP = 32.0                          # how far the flap V dips

# ⚠ A dark face under a pale FLEECE, which is what makes this a lamb rather
# than an envelope with legs. The fleece is the same white as the torso, so the
# two read as one animal; the dark face is what separates the head from it.
HEAD = (214.0, 100.0, 25.0)
# ⚠ THERE IS NO FLEECE TUFT, and two attempts at one are why. A white disc on
# the brow sits beside the white eye and the pair read as one googly cartoon
# eye; moved clear of the head it reads as a floating ball. The head is a plain
# dark mass with an ear — an animal silhouette that survives to 16px — and the
# lamb's character is carried by the torso, which is the whole idea.
EAR = (233.0, 85.0, 9.0)
EYE = (223.0, 101.0, 4.5)
TAIL = (98.0, 84.0, 76.0, 66.0)           # a dark flick, behind the torso
TAIL_R = 6.5

# ⚠ Legs reach FORE and AFT, not down. A leaping animal with vertical legs
# reads as a standing animal that happens to be in the air.
LEGS = [
    (114.0, 138.0, 78.0, 166.0),
    (130.0, 142.0, 102.0, 186.0),
    (168.0, 142.0, 198.0, 174.0),
    (184.0, 134.0, 220.0, 156.0),
]
LEG_R = 9.5


def _rot_pt(px, py, cx, cy, sin_a, cos_a):
    """Forward-rotate a point about a pivot (y-down)."""
    dx, dy = px - cx, py - cy
    return cx + dx * cos_a - dy * sin_a, cy + dx * sin_a + dy * cos_a


def build():
    import math
    sin_a, cos_a = math.sin(TILT), math.cos(TILT)
    pvx, pvy = PIVOT

    # ⚠ The lamb is transformed ONCE, here, rather than inside the pixel loop.
    # Discs stay discs and capsules stay capsules under rotation, so only the
    # centres and endpoints move — doing it per pixel would be 65,536 times the
    # arithmetic for the same answer.
    bcx, bcy = _rot_pt(BODY[0], BODY[1], pvx, pvy, sin_a, cos_a)
    bw, bh = BODY[2], BODY[3]
    legs = [(*_rot_pt(x0, y0, pvx, pvy, sin_a, cos_a),
             *_rot_pt(x1, y1, pvx, pvy, sin_a, cos_a))
            for (x0, y0, x1, y1) in LEGS]
    tail = (*_rot_pt(TAIL[0], TAIL[1], pvx, pvy, sin_a, cos_a),
            *_rot_pt(TAIL[2], TAIL[3], pvx, pvy, sin_a, cos_a))
    head = (*_rot_pt(HEAD[0], HEAD[1], pvx, pvy, sin_a, cos_a), HEAD[2])
    ear = (*_rot_pt(EAR[0], EAR[1], pvx, pvy, sin_a, cos_a), EAR[2])
    eye = (*_rot_pt(EYE[0], EYE[1], pvx, pvy, sin_a, cos_a), EYE[2])

    rows = []
    for y in range(SIZE):
        row = bytearray()
        t = y / (SIZE - 1)
        sky = tuple(int(round(SKY_TOP[i] + (SKY_BOT[i] - SKY_TOP[i]) * t))
                    for i in range(3))
        for x in range(SIZE):
            cov = squircle_cov(x, y, SIZE, 56.0, 6.0)
            if cov <= 0.0:
                row += bytes((0, 0, 0, 0))
                continue

            px = sky

            # Moon, behind everything.
            m = disc_cov(x, y, *MOON)
            if m > 0.0:
                px = blend(px, MOON_COLOUR, m)
                rim = max(0.0, m - disc_cov(x, y, MOON[0], MOON[1], MOON[2] - 5.0))
                px = blend(px, MOON_EDGE, rim * 0.5)

            # Legs and tail go under the torso.
            limb = 0.0
            for (x0, y0, x1, y1) in legs:
                limb = max(limb, capsule_cov(x, y, x0, y0, x1, y1, LEG_R))
            limb = max(limb, capsule_cov(x, y, *tail, TAIL_R))
            if limb > 0.0:
                px = blend(px, FACE, limb)

            # Ear behind the head.
            e = disc_cov(x, y, *ear)
            if e > 0.0:
                px = blend(px, FACE, e)

            # ⚠ THE TORSO — an outlined envelope. The outline is not styling:
            # white paper crosses a pale moon here, and without it the two
            # merge at exactly the sizes this icon has to survive.
            o = BODY_OUTLINE
            outline = rot_rrect_cov(x, y, bcx, bcy, bw + 2 * o, bh + 2 * o,
                                    BODY_R + o, sin_a, cos_a)
            if outline > 0.0:
                px = blend(px, LETTER_EDGE, outline)
            b = rot_rrect_cov(x, y, bcx, bcy, bw, bh, BODY_R, sin_a, cos_a)
            if b > 0.0:
                px = blend(px, PAPER, b)
                # The flap, drawn in the torso's own frame so it tilts with it.
                ux, uy = _unrot(x + 0.5, y + 0.5, bcx, bcy, sin_a, cos_a)
                span = bw / 2.0
                edge = (bcy - bh / 2.0) + FLAP_DROP * (1.0 - abs(ux - bcx) / span)
                d = edge - uy
                if 0.0 <= d <= 3.0:
                    px = blend(px, LETTER_EDGE, min(1.0, 3.0 - d) * b)
                elif d > 3.0:
                    px = blend(px, CREASE, 0.30 * b)

            # Head last, so it sits over the torso's front edge.
            h = disc_cov(x, y, *head)
            if h > 0.0:
                px = blend(px, FACE, h)
            if h > 0.0:
                ey = disc_cov(x, y, *eye)
                if ey > 0.0:
                    px = blend(px, PAPER, ey)

            row += bytes(px) + bytes((int(round(255 * cov)),))
        rows.append(bytes(row))
    return b"".join(b"\x00" + r for r in rows)


def chunk(tag, data):
    return (struct.pack(">I", len(data)) + tag + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF))


def main():
    out = Path(sys.argv[1] if len(sys.argv) > 1 else "packaging/icon.png")
    png = (b"\x89PNG\r\n\x1a\n"
           + chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0))
           + chunk(b"IDAT", zlib.compress(build(), 9))
           + chunk(b"IEND", b""))
    out.write_bytes(png)
    print(f"{out} — {len(png)} bytes, {SIZE}x{SIZE} RGBA")


if __name__ == "__main__":
    main()
