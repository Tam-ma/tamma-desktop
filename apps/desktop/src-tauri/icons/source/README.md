# App icon sources

Every Tamma app icon (desktop, iOS, Android) is generated from three square PNGs:

| Input | Default | Used for |
| --- | --- | --- |
| master | `neon/variant-c-1024.png` (the Neon C art: a raised neon تمّ on a circuit-board tile) | 48 px and above |
| glyph | `neon/variant-c-small-1024.png` (C with the circuit lines removed) | 16–32 px: the tray, the menu bar, and the small ico and icns entries |
| notification | `neon/variant-c-notification-1024.png` (the glyph's silhouette, white on transparency) | the Android status-bar icon |

The master and glyph both show a rounded tile on a dark background, in the same framing. The script
finds the tile in the master by fitting a rounded rect with one radius per
corner. It then cuts that outline out of both inputs onto transparency,
2 px inside the edge so no background fringe survives. See `neon/README.md` for
where the art comes from.

## Regenerate

From the repo root, after `pnpm install`, on macOS (the icns needs `iconutil`):

```sh
apps/desktop/src-tauri/icons/source/regenerate.sh
# or from other art (square PNGs, a tile on a dark or transparent background):
apps/desktop/src-tauri/icons/source/regenerate.sh --master new.png --glyph new-small.png --notification new-silhouette.png
```

The wrapper makes a throwaway venv with Pillow and numpy and runs
`regenerate.py`. The script never writes its inputs and refuses any input
path that is also one of its outputs. To switch art for good, commit the new
PNGs here and change the defaults in `regenerate.py`.

## What it writes

The file names never change, so `tauri.conf.json`, the Xcode project and the
Android manifest need no edits.

- `apps/desktop/src-tauri/icons/`
  - `app-icon.png`: the 1024 px Windows and Linux icon, the tile nearly full bleed.
    `tauri icon` makes `128x128.png`, `128x128@2x.png` and `icon.png` from it.
  - `32x32.png`: the glyph. It is the tray icon on every OS (in colour on the
    macOS menu bar too; it is not a template image) and the Linux window icon.
  - `icon.ico`: 16, 24 and 32 px from the glyph; 48, 64 and 256 px from the master.
  - `icon.icns`: the macOS Big Sur grid (the tile in the 824/1024 safe area
    with a soft shadow). The 16 pt @1x and @2x and 32 pt @1x entries use the glyph.
- `apps/ios/Assets.xcassets/AppIcon.appiconset/Tamma.png`: the tile face (inside
  the rim), full bleed and opaque. iOS applies its own mask.
- `apps/android/app/src/main/res/drawable-*dpi/ic_launcher_background.png`: the
  adaptive icon's background layer (`drawable/ic_launcher.xml`), with an empty foreground.
  - The face sits at 64 of the 108 dp, so a circle mask (36 dp radius) keeps the glyph.
  - Under the face, the whole layer is the plain face (no circuit lines)
    mirrored outwards. The detailed face fades into it over its outer 5 dp, so
    square-ish masks show smooth tile colour at the edges.
  - Keep marks out of the face's corners, because circular launchers crop them.
- `apps/android/app/src/main/res/drawable-*dpi/ic_stat_tamma.png`: the
  notification small icon (24 dp, white glyph on transparency), used by
  `Notifications.kt`.
