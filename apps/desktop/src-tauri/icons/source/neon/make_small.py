#!/usr/bin/env python3
"""Make the derived Neon C sources.

    python3 make_small.py [variant-c-1024.png] [variant-c-small-1024.png] [variant-c-notification-1024.png]

- variant-c-small-1024.png (16-32 px icons): keeps the raised تمّ glyph, its
  dots and shadda, the tile rim and the dark background exactly as rendered,
  and repaints the rest of the tile face in its own colour without the
  circuit lines, which turn to noise at small sizes.
- variant-c-notification-1024.png (Android status bar): the glyph's
  silhouette, white on transparency, with the meem's counter left open.

The glyph is found by its bright neon outline (orange and cyan), filled in.
Needs Pillow, numpy and scipy (regenerate.sh's venv plus `pip install scipy`).
"""

import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageFilter
from scipy import ndimage as nd

HERE = Path(__file__).resolve().parent
src = Path(sys.argv[1]) if len(sys.argv) > 1 else HERE / "variant-c-1024.png"
dst = Path(sys.argv[2]) if len(sys.argv) > 2 else HERE / "variant-c-small-1024.png"
notif_dst = Path(sys.argv[3]) if len(sys.argv) > 3 else HERE / "variant-c-notification-1024.png"

im = Image.open(src).convert("RGB")
a = np.asarray(im, np.float32)
r, g, b = a[..., 0], a[..., 1], a[..., 2]
lum = a.mean(-1)
h, w = lum.shape

# The face: inside the rim, where the dark groove (lum < 12) ends. Scan in
# from each edge along the middle row and column.
def face_edge(line, reverse):
    seq = line[::-1] if reverse else line
    i = int(np.argmax(seq > 30))          # outer edge of the rim
    i += int(np.argmax(seq[i:] < 12))     # groove inside the rim
    i += int(np.argmax(seq[i:] > 12))     # face starts
    return len(seq) - 1 - i if reverse else i

left, right = face_edge(lum[h // 2], False), face_edge(lum[h // 2], True)
top, bottom = face_edge(lum[:, w // 2], False), face_edge(lum[:, w // 2], True)
inset = 3
face = np.zeros((h, w), bool)
face[top + inset : bottom - inset + 1, left + inset : right - inset + 1] = True
# Round the face's corners like the tile (radius ~150 px at 1024).
rad = 150
yy, xx = np.mgrid[0:h, 0:w]
for cx, cy in ((left + rad, top + rad), (right - rad, top + rad), (left + rad, bottom - rad), (right - rad, bottom - rad)):
    corner = ((xx - cx) * np.sign(cx - w / 2) > 0) & ((yy - cy) * np.sign(cy - h / 2) > 0)
    face &= ~(corner & ((xx - cx) ** 2 + (yy - cy) ** 2 > (rad - inset) ** 2))

# Glyph: bright neon outlines, closed and filled, largest pieces only.
neon = (((r > 170) & (r - b > 70)) | ((b > 170) & (g > 140) & (b - r > 60))) & face
filled = nd.binary_fill_holes(nd.binary_closing(neon, iterations=4))
lab, n = nd.label(filled)
sizes = nd.sum(filled, lab, range(1, n + 1))
glyph = np.isin(lab, [i + 1 for i, s in enumerate(sizes) if s > 3000])

# Notification silhouette: the filled glyph with the meem's counter cut back
# out. Gaps enclosed by the orange outline are counters when they hold almost
# no cyan (the stroke bodies carry the cyan core line) and lie inside the main
# stroke, which keeps the shadda and the dots solid.
orange = ((r > 170) & (r - b > 70)) & face
cyan = ((b > 170) & (g > 140) & (b - r > 60)) & face
outline = nd.binary_closing(orange, iterations=3)
gaps, gap_n = nd.label(nd.binary_fill_holes(outline) & ~outline)
main = lab == int(np.argmax(sizes)) + 1
counter = np.zeros_like(glyph)
for i in range(1, gap_n + 1):
    m = gaps == i
    area = m.sum()
    if area > 2000 and (m & cyan).sum() < 0.05 * area and (m & main).sum() == area:
        counter |= m
silhouette = glyph & ~counter
notif = Image.new("LA", im.size, (255, 0))
notif.putalpha(Image.fromarray((silhouette * 255).astype(np.uint8)))
notif.save(notif_dst, optimize=True)
# Take in the extruded side walls and the soft shadow just outside the outline.
glyph = nd.binary_dilation(glyph, iterations=14)
matte = np.asarray(Image.fromarray((glyph * 255).astype(np.uint8)).filter(ImageFilter.GaussianBlur(4)), np.float32) / 255

# Plain face: thin lines removed (min filter), then the lighting kept as a soft blur.
plain = im.filter(ImageFilter.MinFilter(9)).filter(ImageFilter.GaussianBlur(40))
p = np.asarray(plain, np.float32)
fm = np.asarray(Image.fromarray((face * 255).astype(np.uint8)).filter(ImageFilter.GaussianBlur(2)), np.float32) / 255
k = (fm * (1 - matte))[..., None]
out = a * (1 - k) + p * k
Image.fromarray(np.clip(out + 0.5, 0, 255).astype(np.uint8)).save(dst, optimize=True)
print(f"face {left},{top}..{right},{bottom}; glyph pieces {int((sizes > 3000).sum())}; wrote {dst.name}")
