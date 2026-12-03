#!/usr/bin/env bash
# Regenerate every app icon from master.png and glyph.png (or the PNGs given).
#   ./regenerate.sh [--master PATH] [--glyph PATH]
# Sets up Pillow and numpy in a throwaway venv; needs `pnpm install` and macOS.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
venv="${TMPDIR:-/tmp}/tamma-icon-venv"
if [ ! -x "$venv/bin/python" ]; then
  python3 -m venv "$venv"
  "$venv/bin/pip" install --quiet pillow numpy
fi
exec "$venv/bin/python" "$here/regenerate.py" "$@"
