#!/usr/bin/env bash
# Prune Cargo's shared build directory (the `build-dir` set in ~/.cargo/config.toml).
#
# Cargo keeps one build folder per workspace path. Agent worktrees come and go, so
# folders pile up. This removes:
#   * folders whose workspace no longer exists on disk, and
#   * folders not touched for longer than MAX_AGE_HOURS (default 24).
#
# Usage: scripts/prune-cargo-build-dir.sh [--dry-run] [--max-age-hours N] [--worktree PATH]
#   --worktree PATH  remove only the folder that belongs to PATH (use when a worktree is removed)
set -euo pipefail

dry_run=0
max_age_hours=24
only_worktree=""
while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) dry_run=1 ;;
    --max-age-hours) max_age_hours="$2"; shift ;;
    --worktree) only_worktree="$2"; shift ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

config="${CARGO_HOME:-$HOME/.cargo}/config.toml"
build_dir="${CARGO_BUILD_BUILD_DIR:-}"
if [ -z "$build_dir" ] && [ -f "$config" ]; then
  build_dir=$(sed -n 's/^[[:space:]]*build-dir[[:space:]]*=[[:space:]]*"\(.*\)".*/\1/p' "$config" | head -1)
fi
# The configured value is a template like /path/{workspace-path-hash}; keep the fixed prefix.
build_root="${build_dir%%\{*}"
build_root="${build_root%/}"
if [ -z "$build_root" ] || [ ! -d "$build_root" ]; then
  echo "no shared build-dir configured or found; nothing to do"
  exit 0
fi

# Each build folder's dep-info files name the workspace they were built from.
workspace_of() {
  find "$1" -maxdepth 4 -name '*.d' 2>/dev/null | head -200 \
    | xargs grep -ohE '/[^ :]+/(crates|apps)/' 2>/dev/null \
    | grep -v '/\.cargo/' | head -1 | sed -E 's#/(crates|apps)/$##' || true
}

remove() {
  local dir="$1" why="$2"
  local size
  size=$(du -sh "$dir" 2>/dev/null | cut -f1)
  if [ "$dry_run" = 1 ]; then
    echo "would remove $dir ($size, $why)"
  else
    rm -rf "$dir" && echo "removed $dir ($size, $why)"
  fi
}

max_age_minutes=$(( max_age_hours * 60 ))
for dir in "$build_root"/*/*; do
  [ -d "$dir" ] || continue
  ws=$(workspace_of "$dir")
  if [ -n "$only_worktree" ]; then
    [ "$ws" = "${only_worktree%/}" ] && remove "$dir" "worktree removed"
    continue
  fi
  if [ -n "$ws" ] && [ ! -d "$ws" ]; then
    remove "$dir" "workspace gone: $ws"
  elif [ -n "$(find "$dir" -maxdepth 0 -mmin +"$max_age_minutes" 2>/dev/null)" ]; then
    remove "$dir" "unused for over ${max_age_hours}h"
  fi
done
find "$build_root" -mindepth 1 -maxdepth 1 -type d -empty -delete 2>/dev/null || true
