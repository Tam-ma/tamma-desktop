#!/usr/bin/env python3
"""Regenerate every Tamma app icon from two square source PNGs.

    master  the full icon art: a rounded tile on a dark background (or on
            transparency), used at 48 px and above
    glyph   the same tile, simplified for 16-32 px (tray, menu bar, the small
            ico and icns entries), in the same framing as the master

Defaults: neon/variant-c-1024.png, neon/variant-c-small-1024.png and
neon/variant-c-notification-1024.png (the glyph silhouette for the Android
status bar).

The tile is found in the master and cut out with an anti-aliased rounded-rect
edge; that one outline is applied to both inputs. Then, keeping file names:
    apps/desktop/src-tauri/icons/   app-icon.png, 32x32.png, 128x128.png,
                                    128x128@2x.png, icon.png, icon.ico, icon.icns
    apps/ios/Assets.xcassets/AppIcon.appiconset/Tamma.png
    apps/android/app/src/main/res/drawable-*dpi/ic_launcher_background.png
                                    and ic_stat_tamma.png (notification icon)

Usage (see README.md; regenerate.sh sets up Pillow for you):
    python3 regenerate.py [--master PATH] [--glyph PATH] [--notification PATH]

Needs Pillow and numpy, `pnpm install` in the repo (for `tauri icon`), and
macOS `iconutil` for the icns. It never writes its inputs, so a rerun with the
same inputs reproduces the icons exactly.
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[4]
DESKTOP_ICONS = REPO / "apps/desktop/src-tauri/icons"
IOS_ICON = REPO / "apps/ios/Assets.xcassets/AppIcon.appiconset/Tamma.png"
ANDROID_RES = REPO / "apps/android/app/src/main/res"

SOURCE_PX = 1024
GLYPH_BELOW = 48  # sizes below this use the simplified glyph
SS = 4  # supersampling for masks
EDGE_INSET = 2.0  # px (at 1024) cut inside the tile's edge so no background fringe survives


@dataclass(frozen=True)
class Tile:
    box: tuple[float, float, float, float]  # left, top, right, bottom (exclusive), at SOURCE_PX
    radii: tuple[float, float, float, float]  # top-left, top-right, bottom-right, bottom-left
    face: tuple[int, int, int, int]  # inner face inside the rim: left, top, right, bottom (exclusive)


def load(path: Path) -> Image.Image:
    with Image.open(path) as src:
        w, h = src.size
        if w != h:
            sys.exit(f"{path} must be square, got {w}x{h}")
        im = src.convert("RGBA")
    if im.size != (SOURCE_PX, SOURCE_PX):
        im = im.resize((SOURCE_PX, SOURCE_PX), Image.LANCZOS)
    # A fresh image carries no metadata (a PNG tRNS colour would leak alpha).
    clean = Image.new("RGBA", im.size)
    clean.paste(im)
    return clean


def find_tile(im: Image.Image) -> Tile:
    """Fit a rounded rect (one radius per corner) to the tile.

    The tile is what differs from the background: alpha where the art has
    transparency, otherwise luminance above the dark backdrop.
    """
    a = np.asarray(im, np.float32)
    alpha = a[..., 3]
    if alpha.min() < 250:
        solid = alpha > 127
    else:
        lum = a[..., :3].mean(-1)
        backdrop = np.median(np.concatenate([lum[:8].ravel(), lum[-8:].ravel(), lum[:, :8].ravel(), lum[:, -8:].ravel()]))
        solid = lum > backdrop + 18
    n = SOURCE_PX
    band = slice(int(n * 0.3), int(n * 0.7))

    def extent(lines) -> tuple[float, float]:
        firsts, lasts = [], []
        for line in lines:
            idx = np.flatnonzero(line)
            if idx.size:
                firsts.append(idx[0])
                lasts.append(idx[-1] + 1)
        if not firsts:
            sys.exit("no tile found in the master")
        return float(np.median(firsts)), float(np.median(lasts))

    left, right = extent(solid[band])
    top, bottom = extent(solid[:, band].T)

    max_r = min(right - left, bottom - top) / 2
    span = int(max_r)

    def edge_insets(rows: np.ndarray) -> np.ndarray:
        """Per line: how far in from the box edge the tile starts (NaN: no tile)."""
        out = np.full(len(rows), np.nan)
        for i, line in enumerate(rows):
            idx = np.flatnonzero(line[:span])
            if idx.size:
                out[i] = idx[0]
        return out

    def radius(flip_x: bool, flip_y: bool) -> tuple[float, float]:
        """Fit one corner's radius to the tile's outline near that corner.

        Both the rows and the columns of the corner give the inset of the
        edge from the box; a quarter circle of radius r predicts
        r - sqrt(r² - (r - d)²) at distance d from the corner. Each line's
        error is capped, so a dim stretch of rim can't drag the fit off.
        """
        box = solid[int(top) : int(bottom), int(left) : int(right)]
        if flip_x:
            box = box[:, ::-1]
        if flip_y:
            box = box[::-1]
        measured = np.concatenate([edge_insets(box[:span]), edge_insets(box[:, :span].T)])
        d = np.concatenate([np.arange(span), np.arange(span)]) + 0.5
        ok = ~np.isnan(measured)
        best = (np.inf, 0.0)
        for r in np.arange(0, max_r, 1.0):
            dd = np.minimum(d, r)
            pred = r - np.sqrt(np.maximum(r * r - (r - dd) ** 2, 0))
            err = float(np.mean(np.minimum(np.abs(pred[ok] - measured[ok]), 20.0)))
            if err < best[0]:
                best = (err, float(r))
        return best[1], best[0]

    fits = [radius(False, False), radius(True, False), radius(True, True), radius(False, True)]
    worst = max(err for _, err in fits)
    if worst > 6:
        sys.exit(f"the tile outline is not a clean rounded rect (corner fit off by {worst:.1f} px); give a master with a transparent background")
    radii = tuple(r for r, _ in fits)
    return Tile((left, top, right, bottom), radii, find_face(a[..., :3].mean(-1), (left, top, right, bottom)))


def find_face(lum: np.ndarray, box) -> tuple[int, int, int, int]:
    """The tile face inside the rim: past the rim and its dark groove.

    Falls back to the whole tile when there is no rim and groove.
    """
    left, top, right, bottom = (int(round(v)) for v in box)
    mid_y, mid_x = (top + bottom) // 2, (left + right) // 2

    def inward(seq: np.ndarray) -> int:
        limit = len(seq) // 6  # a rim is thin; anything deeper is not one
        groove = np.flatnonzero(seq[:limit] < 12)
        if not groove.size:
            return 0
        after = np.flatnonzero(seq[groove[0] : limit] > 12)
        return int(groove[0] + after[0]) if after.size else 0

    row, col = lum[mid_y, left:right], lum[top:bottom, mid_x]
    insets = [inward(row), inward(col), inward(row[::-1]), inward(col[::-1])]
    if min(insets) == 0 or max(insets) - min(insets) > 12:
        # No consistent rim and groove: assume a thin rim all round.
        insets = [round(0.035 * min(right - left, bottom - top))] * 4
    return (left + insets[0], top + insets[1], right - insets[2], bottom - insets[3])


def rounded_mask(size: int, box, radii, scale: float, inset: float) -> Image.Image:
    """Anti-aliased rounded rect, per-corner radii, drawn at SS× and reduced."""
    big = Image.new("L", (size * SS, size * SS), 0)
    d = ImageDraw.Draw(big)
    k = scale * SS
    l, t, r, b = ((v + s * inset) * k for v, s in zip(box, (1, 1, -1, -1)))
    rr = [max(0.0, (rad - inset)) * k for rad in radii]
    d.rectangle((l, t, r - 1, b - 1), fill=255)
    for (cx, cy, sx, sy), rad in zip(((l, t, 1, 1), (r, t, -1, 1), (r, b, -1, -1), (l, b, 1, -1)), rr):
        if rad <= 0:
            continue
        # Clear the corner square, then draw the quarter circle back in.
        x0, x1 = sorted((cx, cx + sx * rad))
        y0, y1 = sorted((cy, cy + sy * rad))
        d.rectangle((x0, y0, x1 - 1, y1 - 1), fill=0)
        ex, ey = cx + sx * rad, cy + sy * rad
        d.ellipse((ex - rad, ey - rad, ex + rad - 1, ey + rad - 1), fill=255)
    return big.resize((size, size), Image.LANCZOS)


def cutout(im: Image.Image, tile: Tile) -> Image.Image:
    """The tile alone on transparency, centred in a square canvas."""
    mask = rounded_mask(SOURCE_PX, tile.box, tile.radii, 1.0, EDGE_INSET)
    rgba = im.copy()
    rgba.putalpha(Image.fromarray(np.minimum(np.asarray(mask), np.asarray(im.getchannel("A")))))
    l, t, r, b = tile.box
    side = max(r - l, b - t)
    cx, cy = (l + r) / 2, (t + b) / 2
    box = tuple(int(round(v)) for v in (cx - side / 2, cy - side / 2, cx + side / 2, cy + side / 2))
    out = Image.new("RGBA", (box[2] - box[0], box[3] - box[1]), (0, 0, 0, 0))
    out.paste(rgba.crop(box), (0, 0))
    # Outside the image or the mask is fully transparent; zero its colour too.
    arr = np.asarray(out).copy()
    arr[arr[..., 3] == 0] = 0
    return Image.fromarray(arr)


def face_square(im: Image.Image, tile: Tile) -> Image.Image:
    """Opaque, full-bleed square of the tile face (the rim and corners excluded)."""
    l, t, r, b = tile.face
    side = min(r - l, b - t)
    cx, cy = (l + r) // 2, (t + b) // 2
    box = (cx - side // 2, cy - side // 2, cx - side // 2 + side, cy - side // 2 + side)
    face = im.convert("RGB").crop(box)
    # The face's own rounded corners show rim; fill them with the face's colour.
    rim_r = max(0.0, min(tile.radii) - (tile.face[0] - tile.box[0]))
    inner = rounded_mask(side, (0, 0, side, side), (rim_r,) * 4, 1.0, 2.0)
    fill = Image.new("RGB", face.size, tuple(int(v) for v in np.median(np.asarray(face).reshape(-1, 3), 0)))
    return Image.composite(face, fill, inner)


def resized(art: Image.Image, size: int) -> Image.Image:
    out = art.resize((size, size), Image.LANCZOS)
    if size <= 64:
        out = out.filter(ImageFilter.UnsharpMask(radius=0.6, percent=50, threshold=0))
    return out


def placed(art: Image.Image, size: int, inset: float, shadow: bool) -> Image.Image:
    """The tile cut-out centred with `inset` margin, with an optional drop shadow."""
    canvas = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    inner = round(size * (1 - 2 * inset))
    off = (size - inner) // 2
    layer = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    layer.alpha_composite(resized(art, inner), (off, off))
    if shadow and size >= 64:
        # macOS template: a soft shadow below the plate.
        sh = Image.new("RGBA", (size, size), (0, 0, 0, 0))
        sh.putalpha(layer.getchannel("A").point(lambda v: int(v * 0.30)))
        sh = sh.transform(sh.size, Image.AFFINE, (1, 0, 0, 0, 1, -round(size * 0.010)), Image.BILINEAR)
        canvas = Image.alpha_composite(canvas, sh.filter(ImageFilter.GaussianBlur(size * 0.012)))
    out = Image.alpha_composite(canvas, layer)
    # Resampling rings a little past the edge; keep the outside exactly clear.
    out.putalpha(out.getchannel("A").point(lambda v: 0 if v < 4 else v))
    return out


@dataclass(frozen=True)
class Art:
    tile: Image.Image  # master cut-out
    small: Image.Image  # glyph cut-out
    face: Image.Image  # opaque master face
    small_face: Image.Image  # opaque glyph face (plain tile colour, no circuit lines)
    face_radius: float  # the face's corner radius, as a fraction of its side

    def for_size(self, size: int) -> Image.Image:
        return self.small if size < GLYPH_BELOW else self.tile


# macOS Big Sur grid: an 824/1024 plate, so 100/1024 margin on each side.
def mac_icon(size: int, art: Art) -> Image.Image:
    return placed(art.for_size(size), size, 100 / 1024, shadow=True)


# Windows and Linux have no system mask: the tile nearly full bleed.
def desktop_icon(size: int, art: Art) -> Image.Image:
    return placed(art.for_size(size), size, 0.0 if size <= 32 else 0.03, shadow=False)


def run_tauri_icon(source: Path, out: Path) -> None:
    cmd = ["pnpm", "--dir", str(REPO / "apps/desktop"), "exec", "tauri", "icon", str(source), "-o", str(out)]
    try:
        subprocess.run(cmd, check=True, capture_output=True, text=True)
    except OSError as e:
        sys.exit(f"`tauri icon` could not start ({e}); is pnpm installed?")
    except subprocess.CalledProcessError as e:
        sys.exit(f"`tauri icon` failed; run `pnpm install` at the repo root first\n{e.stdout}{e.stderr}")


def write_ico(path: Path, art: Art) -> None:
    sizes = [16, 24, 32, 48, 64, 256]
    images = [desktop_icon(s, art) for s in sizes]
    images[-1].save(path, format="ICO", sizes=[(s, s) for s in sizes], append_images=images[:-1])


def write_icns(path: Path, art: Art) -> None:
    if not shutil.which("iconutil"):
        sys.exit("iconutil not found: the icns needs macOS")
    with tempfile.TemporaryDirectory() as tmp:
        iconset = Path(tmp) / "icon.iconset"
        iconset.mkdir()
        for pt in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                px = pt * scale
                name = f"icon_{pt}x{pt}{'@2x' if scale == 2 else ''}.png"
                mac_icon(px, art).save(iconset / name)
        subprocess.run(["iconutil", "-c", "icns", "-o", str(path), str(iconset)], check=True)


def write_desktop(art: Art) -> None:
    with tempfile.TemporaryDirectory() as tmp:
        src = Path(tmp) / "app-icon.png"
        desktop_icon(1024, art).save(src, optimize=True)
        out = Path(tmp) / "out"
        run_tauri_icon(src, out)
        for name in ("128x128.png", "128x128@2x.png", "icon.png"):
            shutil.copyfile(out / name, DESKTOP_ICONS / name)
        shutil.copyfile(src, DESKTOP_ICONS / "app-icon.png")
    # 32x32.png is the tray on every OS (the macOS menu bar too, in colour)
    # and the Linux window icon.
    desktop_icon(32, art).save(DESKTOP_ICONS / "32x32.png")
    write_ico(DESKTOP_ICONS / "icon.ico", art)
    write_icns(DESKTOP_ICONS / "icon.icns", art)


def write_ios(art: Art) -> None:
    # iOS applies its own mask and rejects alpha: the face, full bleed, opaque.
    out = Image.new("RGB", (1024, 1024))
    out.paste(art.face.resize((1024, 1024), Image.LANCZOS))
    out.save(IOS_ICON, optimize=True)


ANDROID_DENSITIES = {"mdpi": 1.0, "hdpi": 1.5, "xhdpi": 2.0, "xxhdpi": 3.0, "xxxhdpi": 4.0}
# Adaptive icon: 108dp layer, 72dp visible, circle masks clip at a 36dp radius.
# The face sits at 64dp so the glyph stays inside a circle mask. Under it, the
# whole layer is the plain face (no circuit lines) mirrored outwards, so a
# square-ish mask or parallax shows smooth tile colour, not reversed traces;
# the detailed face fades into it over its outer few dp. The foreground is empty.
ANDROID_ART_DP = 64
ANDROID_FADE_DP = 5


def android_background(px_per_dp: float, art: Art) -> Image.Image:
    size = round(108 * px_per_dp)
    art_px = round(ANDROID_ART_DP * px_per_dp)
    o = (size - art_px) // 2
    pad = ((o, size - art_px - o),) * 2 + ((0, 0),)
    plain = np.asarray(art.small_face.resize((art_px, art_px), Image.LANCZOS))
    base = Image.fromarray(np.pad(plain, pad, mode="symmetric")).filter(ImageFilter.GaussianBlur(2 * px_per_dp))
    detail = Image.new("RGB", (size, size))
    detail.paste(art.face.resize((art_px, art_px), Image.LANCZOS), (o, o))
    fade = ANDROID_FADE_DP * px_per_dp
    mask = rounded_mask(size, (o, o, o + art_px, o + art_px), (art.face_radius * art_px,) * 4, 1.0, fade / 2)
    mask = mask.filter(ImageFilter.GaussianBlur(fade / 3))
    return Image.composite(detail, base, mask)


NOTIFICATION_DP = 24  # status-bar icon canvas
NOTIFICATION_LIVE_DP = 22  # the glyph's box inside it


def notification_icon(px_per_dp: float, silhouette: Image.Image) -> Image.Image:
    """White glyph on transparency, as Android's status bar wants it."""
    alpha = silhouette.getchannel("A")
    box = alpha.getbbox()
    if box is None:
        sys.exit("the notification silhouette is empty")
    glyph = alpha.crop(box)
    size = round(NOTIFICATION_DP * px_per_dp)
    live = NOTIFICATION_LIVE_DP * px_per_dp
    k = live / max(glyph.size)
    w, h = max(1, round(glyph.size[0] * k)), max(1, round(glyph.size[1] * k))
    out = Image.new("LA", (size, size), (255, 0))
    a = Image.new("L", (size, size), 0)
    a.paste(glyph.resize((w, h), Image.LANCZOS), ((size - w) // 2, (size - h) // 2))
    out.putalpha(a)
    return out


def write_android(art: Art, silhouette: Image.Image) -> None:
    for density, scale in ANDROID_DENSITIES.items():
        d = ANDROID_RES / f"drawable-{density}"
        d.mkdir(exist_ok=True)
        android_background(scale, art).save(d / "ic_launcher_background.png", optimize=True)
        notification_icon(scale, silhouette).save(d / "ic_stat_tamma.png", optimize=True)


def outputs() -> list[Path]:
    desktop = ["app-icon.png", "32x32.png", "128x128.png", "128x128@2x.png", "icon.png", "icon.ico", "icon.icns"]
    android = [
        ANDROID_RES / f"drawable-{d}" / name
        for d in ANDROID_DENSITIES
        for name in ("ic_launcher_background.png", "ic_stat_tamma.png")
    ]
    return [DESKTOP_ICONS / n for n in desktop] + [IOS_ICON] + android


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--master", type=Path, default=HERE / "neon/variant-c-1024.png")
    p.add_argument("--glyph", type=Path, default=HERE / "neon/variant-c-small-1024.png")
    p.add_argument(
        "--notification",
        type=Path,
        default=HERE / "neon/variant-c-notification-1024.png",
        help="the glyph's silhouette on transparency (Android status bar)",
    )
    args = p.parse_args()
    written = {o.resolve() for o in outputs()}
    for given in (args.master, args.glyph, args.notification):
        if given.resolve() in written:
            sys.exit(f"{given} is one of the generated icons; pass a source PNG instead")
    master, glyph = load(args.master), load(args.glyph)
    with Image.open(args.notification) as n:
        silhouette = n.convert("LA")
    tile = find_tile(master)
    print(f"tile {tuple(round(v, 1) for v in tile.box)} radii {tuple(round(v) for v in tile.radii)} face {tile.face}")
    face_side = min(tile.face[2] - tile.face[0], tile.face[3] - tile.face[1])
    face_r = max(0.0, min(tile.radii) - (tile.face[0] - tile.box[0])) / face_side
    art = Art(
        tile=cutout(master, tile),
        small=cutout(glyph, tile),
        face=face_square(master, tile),
        small_face=face_square(glyph, tile),
        face_radius=face_r,
    )
    write_desktop(art)
    write_ios(art)
    write_android(art, silhouette)
    print("icons regenerated")


if __name__ == "__main__":
    main()
