#!/usr/bin/env sh
# Tamma Desktop & CLI installer for macOS and Linux.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.sh | sh -s -- --version v0.1.0
#   curl -fsSL https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.sh | sh -s -- --from-source
#   curl -fsSL https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.sh | sh -s -- --desktop

set -eu

REPO="Tam-ma/tamma-desktop"
VERSION="${TAMMA_VERSION:-latest}"
INSTALL_DIR="${TAMMA_INSTALL_DIR:-$HOME/.local/bin}"
FROM_SOURCE=0
DOWNLOAD_DESKTOP=0

usage() {
  cat <<'EOF'
Install Tamma CLI (tamma + tammad) and optionally download Tamma Desktop.

Options:
  --version <tag>   Release tag to install (default: latest, e.g. v0.1.0)
  --dir <path>      Destination directory for binaries (default: ~/.local/bin)
  --desktop         Also download the Tamma Desktop GUI installer (.dmg / .AppImage)
  --from-source     Build and install tamma + tammad from source using cargo
  -h, --help        Show this help message
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      VERSION="${2:?--version requires a tag}"
      shift 2
      ;;
    --dir)
      INSTALL_DIR="${2:?--dir requires a path}"
      shift 2
      ;;
    --desktop)
      DOWNLOAD_DESKTOP=1
      shift
      ;;
    --from-source)
      FROM_SOURCE=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'Unknown option: %s\n' "$1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    printf 'Error: required command "%s" was not found.\n' "$1" >&2
    exit 1
  fi
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    printf 'Error: neither sha256sum nor shasum is available to verify downloads.\n' >&2
    exit 1
  fi
}

verify_checksum() {
  sums_file="$1"
  asset_name="$2"
  file_path="$3"

  expected="$(awk -v name="$asset_name" '$2 == name { print $1; exit }' "$sums_file")"
  if [ -z "$expected" ]; then
    printf 'Error: no SHA-256 entry found for %s in SHA256SUMS.txt.\n' "$asset_name" >&2
    exit 1
  fi

  actual="$(sha256_file "$file_path")"
  if [ "$expected" != "$actual" ]; then
    printf 'Error: SHA-256 mismatch for %s\n  expected: %s\n  actual:   %s\n' "$asset_name" "$expected" "$actual" >&2
    exit 1
  fi
}

if [ "$FROM_SOURCE" -eq 1 ]; then
  need_cmd cargo
  need_cmd git
  TMP_DIR="$(mktemp -d)"
  trap 'rm -rf "$TMP_DIR"' EXIT INT TERM
  printf 'Cloning https://github.com/%s ...\n' "$REPO"
  if [ "$VERSION" = "latest" ]; then
    git clone --depth 1 "https://github.com/${REPO}.git" "$TMP_DIR/src"
  else
    git clone --depth 1 --branch "$VERSION" "https://github.com/${REPO}.git" "$TMP_DIR/src"
  fi
  printf 'Building tamma and tammad from source (release)...\n'
  cargo build --manifest-path "$TMP_DIR/src/Cargo.toml" --release --locked -p tamma-cli -p tammad
  mkdir -p "$INSTALL_DIR"
  install -m 0755 "$TMP_DIR/src/target/release/tamma" "$INSTALL_DIR/tamma"
  install -m 0755 "$TMP_DIR/src/target/release/tammad" "$INSTALL_DIR/tammad"
  printf 'Installed tamma and tammad to %s\n' "$INSTALL_DIR"
  exit 0
fi

need_cmd curl
need_cmd tar

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Darwin)
    case "$ARCH" in
      arm64|aarch64) PLATFORM="macos-arm64" ;;
      x86_64)        PLATFORM="macos-x64" ;;
      *)
        printf 'Unsupported macOS architecture: %s\n' "$ARCH" >&2
        exit 1
        ;;
    esac
    DESKTOP_ASSET="TammaDesktop-${PLATFORM}.dmg"
    ;;
  Linux)
    case "$ARCH" in
      x86_64|amd64) PLATFORM="linux-x64" ;;
      *)
        printf 'No prebuilt archive for Linux %s yet — re-run with --from-source.\n' "$ARCH" >&2
        exit 1
        ;;
    esac
    DESKTOP_ASSET="TammaDesktop-${PLATFORM}.AppImage"
    ;;
  *)
    printf 'Unsupported OS: %s (on Windows, use scripts/install.ps1)\n' "$OS" >&2
    exit 1
    ;;
esac

if [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi

CLI_ASSET="tamma-cli-${PLATFORM}.tar.gz"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

printf 'Downloading SHA256SUMS.txt (%s)...\n' "$VERSION"
curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "$TMP_DIR/SHA256SUMS.txt"

printf 'Downloading %s...\n' "$CLI_ASSET"
curl -fsSL "${BASE_URL}/${CLI_ASSET}" -o "$TMP_DIR/${CLI_ASSET}"
verify_checksum "$TMP_DIR/SHA256SUMS.txt" "$CLI_ASSET" "$TMP_DIR/${CLI_ASSET}"

tar -xzf "$TMP_DIR/${CLI_ASSET}" -C "$TMP_DIR"
mkdir -p "$INSTALL_DIR"
install -m 0755 "$TMP_DIR/tamma" "$INSTALL_DIR/tamma"
install -m 0755 "$TMP_DIR/tammad" "$INSTALL_DIR/tammad"
printf 'Verified and installed tamma & tammad into %s\n' "$INSTALL_DIR"

if [ "$DOWNLOAD_DESKTOP" -eq 1 ]; then
  DEST_DIR="${HOME}/Downloads"
  mkdir -p "$DEST_DIR"
  printf 'Downloading %s...\n' "$DESKTOP_ASSET"
  curl -fsSL "${BASE_URL}/${DESKTOP_ASSET}" -o "$TMP_DIR/${DESKTOP_ASSET}"
  verify_checksum "$TMP_DIR/SHA256SUMS.txt" "$DESKTOP_ASSET" "$TMP_DIR/${DESKTOP_ASSET}"
  mv "$TMP_DIR/${DESKTOP_ASSET}" "$DEST_DIR/${DESKTOP_ASSET}"
  if [ "$OS" = "Linux" ]; then
    chmod +x "$DEST_DIR/${DESKTOP_ASSET}"
  fi
  printf 'Verified and saved Desktop installer to %s/%s\n' "$DEST_DIR" "$DESKTOP_ASSET"
fi

case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    printf '\nAdd %s to your PATH to run tamma from any shell:\n' "$INSTALL_DIR"
    printf '  export PATH="%s:$PATH"\n' "$INSTALL_DIR"
    ;;
esac
