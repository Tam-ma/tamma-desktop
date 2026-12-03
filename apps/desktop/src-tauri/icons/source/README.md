# App icon sources

Every Tamma app icon (desktop, iOS, Android) is generated from the two PNGs here.

| File | What it is | Used for |
| --- | --- | --- |
| `master.png` | A square crop of the tamma.dev logo: the neon تمّ and "Done" on the circuit board | 128 px and above |
| `glyph.png` | The same art with only تمّ kept and the board darkened around it | below 128 px (tray, small ico and icns entries), where "Done" can't be read |

The logo's image-generator sparkle (bottom-right corner) is outside both crops.
Keep it out of any replacement master.

## Regenerate

From the repo root, after `pnpm install`, on macOS (the icns needs `iconutil`):

```sh
apps/desktop/src-tauri/icons/source/regenerate.sh
# or from new art (square PNGs, 1024 px or larger):
apps/desktop/src-tauri/icons/source/regenerate.sh --master new-master.png --glyph new-glyph.png
```

The wrapper makes a throwaway venv with Pillow and numpy and runs
`regenerate.py`. Inputs are scaled to 1024 px and saved over `master.png` and
`glyph.png`, so the sources here always match the icons and a rerun with no
flags reproduces them.

Circular Android launchers show only the central circle of the master
(64 dp art, 36 dp radius), so keep lettering and marks out of the corners.

## What it writes

The file names never change, so `tauri.conf.json`, the Xcode project and the
Android manifest need no edits.

- `apps/desktop/src-tauri/icons/`
  - `app-icon.png`: the 1024 px Windows and Linux icon, a near-full-bleed rounded plate.
    `tauri icon` makes `128x128.png`, `128x128@2x.png` and `icon.png` from it.
  - `32x32.png`: the glyph. It is the tray icon on every OS and the Linux window icon.
  - `icon.ico`: 16 to 64 px from the glyph, 256 px from the master.
  - `icon.icns`: the macOS Big Sur grid (an 824/1024 squircle with a soft shadow).
    16 and 32 pt @1x and 16 pt @2x use the glyph, the rest the master.
- `apps/ios/Assets.xcassets/AppIcon.appiconset/Tamma.png`: the 1024 px master,
  opaque and full bleed (iOS applies its own mask).
- `apps/android/app/src/main/res/drawable-*dpi/ic_launcher_background.png`: the
  adaptive icon's background layer (`drawable/ic_launcher.xml`). The master
  takes up 64 of the 108 dp, so a circle mask keeps its corners. The rest is
  the master mirrored and blurred out, and the foreground layer is empty.
