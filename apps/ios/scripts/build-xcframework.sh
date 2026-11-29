#!/usr/bin/env bash
# Builds TammaSaqrFFI.xcframework (iOS device + simulator + macOS) from crates/tamma-saqr-ffi
# and regenerates the Swift bindings. Usage: apps/ios/scripts/build-xcframework.sh [--release]
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
root="$(cd "$here/../.." && pwd)"
profile=debug; flag=""
if [[ "${1:-}" == "--release" ]]; then profile=release; flag="--release"; fi
targets=(aarch64-apple-ios aarch64-apple-ios-sim aarch64-apple-darwin)
cd "$root"
# Cross targets come from rustup; use its toolchain even if another cargo (e.g. Homebrew's)
# shadows it on PATH.
if command -v rustup >/dev/null; then
  toolchain="$(rustup show active-toolchain | cut -d' ' -f1)"
  rustup target add --toolchain "$toolchain" "${targets[@]}" >/dev/null
  rustup_cargo="$(rustup which --toolchain "$toolchain" cargo)"
  rustup_rustc="$(rustup which --toolchain "$toolchain" rustc)"
  cargo() { RUSTC="$rustup_rustc" "$rustup_cargo" "$@"; }
fi
export IPHONEOS_DEPLOYMENT_TARGET=18.0 MACOSX_DEPLOYMENT_TARGET=15.0
for t in "${targets[@]}"; do cargo build -p tamma-saqr-ffi --lib $flag --target "$t"; done
cargo run -q -p tamma-saqr-ffi --bin uniffi-bindgen -- generate \
  --library "target/aarch64-apple-darwin/$profile/libtamma_saqr_ffi.dylib" \
  --language swift --metadata-no-deps --out-dir "$here/Bindings"
hdr="$(mktemp -d)"
cp "$here/Bindings/tamma_saqr_ffiFFI.h" "$hdr/"
cp "$here/Bindings/tamma_saqr_ffiFFI.modulemap" "$hdr/module.modulemap"
rm -rf "$here/Frameworks/TammaSaqrFFI.xcframework"
mkdir -p "$here/Frameworks"
args=()
for t in "${targets[@]}"; do args+=(-library "target/$t/$profile/libtamma_saqr_ffi.a" -headers "$hdr"); done
xcodebuild -create-xcframework "${args[@]}" -output "$here/Frameworks/TammaSaqrFFI.xcframework"
echo "built $here/Frameworks/TammaSaqrFFI.xcframework"
