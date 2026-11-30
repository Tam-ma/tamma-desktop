"""Build the Tauri v2 update feed from the merged release assets."""
import argparse
import json
from datetime import datetime, timezone
from pathlib import Path

ASSETS = {
    "darwin-aarch64": "TammaDesktop-macos-arm64.app.tar.gz",
    "darwin-x86_64": "TammaDesktop-macos-x64.app.tar.gz",
    "windows-x86_64": "TammaDesktop-windows-x64-setup.exe",
    "linux-x86_64": "TammaDesktop-linux-x64.AppImage",
}


def manifest(directory, tag, version, notes):
    if tag != f"v{version}":
        raise ValueError(f"Tag {tag} does not match bundled version {version}")
    platforms = {}
    for platform, asset in ASSETS.items():
        if not (directory / asset).stat().st_size:
            raise ValueError(f"Empty bundle for {platform}")
        signature = (directory / (asset + ".sig")).read_text().strip()
        if not signature:
            raise ValueError(f"Empty signature for {platform}")
        platforms[platform] = {
            "signature": signature,
            "url": f"https://github.com/Tam-ma/tamma-desktop/releases/download/{tag}/{asset}",
        }
    return dict(version=version, notes=notes, pub_date=datetime.now(timezone.utc).isoformat(), platforms=platforms)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("directory", type=Path)
    parser.add_argument("tag")
    parser.add_argument("notes", type=Path)
    args = parser.parse_args()
    version = json.loads(Path("apps/desktop/src-tauri/tauri.conf.json").read_text())["version"]
    feed = manifest(args.directory, args.tag, version, args.notes.read_text())
    (args.directory / "latest.json").write_text(json.dumps(feed, indent=2) + "\n")
