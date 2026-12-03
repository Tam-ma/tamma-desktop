#!/usr/bin/env python3
"""Regenerate every Tamma app icon from two square source PNGs.

    master.png  the full art (glyph and "Done"), used at 128 px and above
    glyph.png   the glyph alone, used below 128 px (tray, favicon-sized,
                small ico and icns entries), where "Done" can't be read

Writes, keeping the existing file names:
    apps/desktop/src-tauri/icons/   app-icon.png, 32x32.png, 128x128.png,
                                    128x128@2x.png, icon.png, icon.ico, icon.icns
    apps/ios/Assets.xcassets/AppIcon.appiconset/Tamma.png
    apps/android/app/src/main/res/drawable-*dpi/ic_launcher_background.png

Usage (see README.md; regenerate.sh sets up Pillow for you):
    python3 regenerate.py [--master PATH] [--glyph PATH]

Needs Pillow and numpy, `pnpm install` in the repo (for `tauri icon`), and
macOS `iconutil` for the icns.
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
from PIL import Image, ImageFilter

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[4]
DESKTOP_ICONS = REPO / "apps/desktop/src-tauri/icons"
IOS_ICON = REPO / "apps/ios/Assets.xcassets/AppIcon.appiconset/Tamma.png"
ANDROID_RES = REPO / "apps/android/app/src/main/res"

# Below this size the glyph-only art replaces the full art.
GLYPH_BELOW = 128
SS = 4  # supersampling for masks


SOURCE_PX = 1024


def load_square(path: Path) -> Image.Image:
    """Opaque RGB at SOURCE_PX, so a rerun from the stored copy renders identically."""
    with Image.open(path) as src:
        w, h = src.size
        if w != h:
            sys.exit(f"{path} must be square, got {w}x{h}")
        im = src.convert("RGB")
        if im.size != (SOURCE_PX, SOURCE_PX):
            im = im.resize((SOURCE_PX, SOURCE_PX), Image.LANCZOS)
    # A fresh image drops metadata such as a PNG tRNS colour, which would
    # otherwise make some pixels of the "opaque" iOS icon transparent.
    clean = Image.new("RGB", im.size)
    clean.paste(im)
    return clean


def squircle_mask(size: int, inset: float, n: float = 5.0) -> Image.Image:
    """Superellipse mask (close to Apple's continuous-corner rounded rect).

    `inset` is the margin on each side as a fraction of `size`.
    """
    big = size * SS
    c = (big - 1) / 2
    r = big * (0.5 - inset)
    y, x = np.mgrid[0:big, 0:big].astype(np.float64)
    inside = (np.abs((x - c) / r) ** n + np.abs((y - c) / r) ** n) <= 1.0
    m = Image.fromarray((inside * 255).astype(np.uint8))
    return m.resize((size, size), Image.LANCZOS)


def art_for(size: int, master: Image.Image, glyph: Image.Image) -> Image.Image:
    return glyph if size < GLYPH_BELOW else master


def resized(art: Image.Image, size: int) -> Image.Image:
    out = art.resize((size, size), Image.LANCZOS)
    if size <= 64:
        out = out.filter(ImageFilter.UnsharpMask(radius=0.6, percent=60, threshold=0))
    return out


def plated(art: Image.Image, size: int, inset: float, shadow: bool) -> Image.Image:
    """Art clipped to a squircle on a transparent canvas, with an optional drop shadow."""
    canvas = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    inner = round(size * (1 - 2 * inset))
    off = (size - inner) // 2
    mask = squircle_mask(size, inset)
    if shadow and size >= 64:
        # macOS template: soft shadow below the plate.
        sh = Image.new("RGBA", (size, size), (0, 0, 0, 0))
        alpha = mask.point(lambda v: v * 0.30)
        sh.putalpha(alpha)
        sh = sh.transform(
            sh.size, Image.AFFINE, (1, 0, 0, 0, 1, -round(size * 0.010)), Image.BILINEAR
        ).filter(ImageFilter.GaussianBlur(size * 0.012))
        canvas = Image.alpha_composite(canvas, sh)
    layer = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    layer.paste(resized(art, inner), (off, off))
    layer.putalpha(mask)
    return Image.alpha_composite(canvas, layer)


# macOS Big Sur grid: 824/1024 plate, so 100/1024 margin on each side.
def mac_icon(size: int, master, glyph) -> Image.Image:
    return plated(art_for(size, master, glyph), size, 100 / 1024, shadow=True)


# Windows and Linux have no system mask: a near-full-bleed rounded plate.
def desktop_icon(size: int, master, glyph) -> Image.Image:
    inset = 0.0 if size <= 32 else 0.03
    return plated(art_for(size, master, glyph), size, inset, shadow=False)


def run_tauri_icon(source: Path, out: Path) -> None:
    cmd = ["pnpm", "--dir", str(REPO / "apps/desktop"), "exec", "tauri", "icon", str(source), "-o", str(out)]
    try:
        subprocess.run(cmd, check=True, capture_output=True, text=True)
    except OSError as e:
        sys.exit(f"`tauri icon` could not start ({e}); is pnpm installed?")
    except subprocess.CalledProcessError as e:
        sys.exit(f"`tauri icon` failed; run `pnpm install` at the repo root first\n{e.stdout}{e.stderr}")


def write_ico(path: Path, master, glyph) -> None:
    sizes = [16, 24, 32, 48, 64, 256]
    images = [desktop_icon(s, master, glyph) for s in sizes]
    images[-1].save(path, format="ICO", sizes=[(s, s) for s in sizes], append_images=images[:-1])


def write_icns(path: Path, master, glyph) -> None:
    if not shutil.which("iconutil"):
        sys.exit("iconutil not found: the icns needs macOS")
    with tempfile.TemporaryDirectory() as tmp:
        iconset = Path(tmp) / "icon.iconset"
        iconset.mkdir()
        for pt in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                px = pt * scale
                name = f"icon_{pt}x{pt}{'@2x' if scale == 2 else ''}.png"
                mac_icon(px, master, glyph).save(iconset / name)
        subprocess.run(["iconutil", "-c", "icns", "-o", str(path), str(iconset)], check=True)


def write_desktop(master, glyph) -> None:
    with tempfile.TemporaryDirectory() as tmp:
        src = Path(tmp) / "app-icon.png"
        desktop_icon(1024, master, glyph).save(src, optimize=True)
        out = Path(tmp) / "out"
        run_tauri_icon(src, out)
        for name in ("128x128.png", "128x128@2x.png", "icon.png"):
            shutil.copyfile(out / name, DESKTOP_ICONS / name)
        shutil.copyfile(src, DESKTOP_ICONS / "app-icon.png")
    # 32x32.png is the Linux window icon and the tray on every OS: glyph only.
    desktop_icon(32, master, glyph).save(DESKTOP_ICONS / "32x32.png")
    write_ico(DESKTOP_ICONS / "icon.ico", master, glyph)
    write_icns(DESKTOP_ICONS / "icon.icns", master, glyph)


def write_ios(master) -> None:
    # iOS applies its own mask and rejects alpha: full-bleed, opaque.
    master.resize((1024, 1024), Image.LANCZOS).convert("RGB").save(IOS_ICON, optimize=True)


ANDROID_DENSITIES = {"mdpi": 1.0, "hdpi": 1.5, "xhdpi": 2.0, "xxhdpi": 3.0, "xxxhdpi": 4.0}
# Adaptive icon: 108dp layer, 72dp visible, circle masks clip at a 36dp radius.
# The art sits at 64dp so its corners survive a circle mask; the rest of the
# layer is the art mirrored, blurred and darkened so masks and parallax
# never show an edge.
ANDROID_ART_DP = 64


def android_background(px_per_dp: float, master) -> Image.Image:
    size = round(108 * px_per_dp)
    art_px = round(ANDROID_ART_DP * px_per_dp)
    art = master.resize((art_px, art_px), Image.LANCZOS)
    o = (size - art_px) // 2
    # Mirroring keeps the layer continuous at the art's edge, so there is no seam.
    a = np.asarray(art)
    mirrored = np.pad(a, ((o, size - art_px - o),) * 2 + ((0, 0),), mode="symmetric")
    sharp = Image.fromarray(mirrored)
    soft = Image.eval(sharp.filter(ImageFilter.GaussianBlur(3 * px_per_dp)), lambda v: int(v * 0.3))
    # 1 over the art, falling to 0 within 6dp outside it.
    y, x = np.mgrid[0:size, 0:size].astype(np.float32)
    dx = np.maximum(np.maximum(o - x, x - (o + art_px - 1)), 0)
    dy = np.maximum(np.maximum(o - y, y - (o + art_px - 1)), 0)
    t = np.clip(1 - np.hypot(dx, dy) / (6 * px_per_dp), 0, 1)
    ramp = Image.fromarray((t * t * (3 - 2 * t) * 255).astype(np.uint8))
    return Image.composite(sharp, soft, ramp)


def write_android(master) -> None:
    for density, scale in ANDROID_DENSITIES.items():
        d = ANDROID_RES / f"drawable-{density}"
        d.mkdir(exist_ok=True)
        android_background(scale, master).save(d / "ic_launcher_background.png", optimize=True)


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--master", type=Path, default=HERE / "master.png")
    p.add_argument("--glyph", type=Path, default=HERE / "glyph.png")
    args = p.parse_args()
    master = load_square(args.master)
    glyph = load_square(args.glyph)
    # Store exactly what the icons are rendered from, so a rerun with no flags
    # reproduces them byte for byte.
    master.save(HERE / "master.png", optimize=True)
    glyph.save(HERE / "glyph.png", optimize=True)
    write_desktop(master, glyph)
    write_ios(master)
    write_android(master)
    print("icons regenerated")


if __name__ == "__main__":
    main()
