#!/usr/bin/env bash
# Builds the Rust `tamma-saqr-ffi` core that the UniFFI Kotlin bindings load through JNA.
#
#   apps/android/scripts/build-jni-libs.sh            # Android ABIs + host library
#   apps/android/scripts/build-jni-libs.sh --host     # host library only (JVM tests)
#   apps/android/scripts/build-jni-libs.sh --android  # Android ABIs only
#   ... --debug                                       # debug profile (default: release)
#
# Android: app/src/main/jniLibs/{arm64-v8a,armeabi-v7a,x86_64}/libtamma_saqr_ffi.so, linked
#          with the NDK's clang for API $MIN_SDK (= :app minSdk). Needs an NDK via
#          ANDROID_NDK_HOME / ANDROID_NDK_ROOT, or the newest one under $ANDROID_HOME/ndk/.
# Host:    native/host/libtamma_saqr_ffi.{dylib,so} (tamma_saqr_ffi.dll on Windows). Run the
#          live Kotlin → Rust parity test with:
#            TAMMA_SAQR_FFI_LIB_DIR="$PWD/native/host" ./gradlew :core:domain:test
#
# Both output directories are gitignored.
set -euo pipefail

MIN_SDK=28
CRATE=tamma-saqr-ffi
LIB=libtamma_saqr_ffi

ANDROID_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd "$ANDROID_DIR/../.." && pwd)"
JNI_DIR="$ANDROID_DIR/app/src/main/jniLibs"
HOST_DIR="$ANDROID_DIR/native/host"

build_android=1
build_host=1
profile=release
for arg in "$@"; do
  case "$arg" in
    --host) build_android=0 ;;
    --android) build_host=0 ;;
    --debug) profile=debug ;;
    --release) profile=release ;;
    -h | --help)
      sed -n '2,17p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "unknown option: $arg (see --help)" >&2
      exit 2
      ;;
  esac
done

cargo_profile_args=()
[[ "$profile" == release ]] && cargo_profile_args=(--release)

target_dir="$(cd "$REPO_ROOT" && cargo metadata --format-version 1 --no-deps |
  sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
[[ -n "$target_dir" ]] || {
  echo "could not resolve the cargo target directory" >&2
  exit 1
}

find_ndk() {
  local candidate
  for candidate in "${ANDROID_NDK_HOME:-}" "${ANDROID_NDK_ROOT:-}"; do
    [[ -n "$candidate" && -d "$candidate/toolchains/llvm" ]] && {
      echo "$candidate"
      return
    }
  done
  local sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
  if [[ -n "$sdk" && -d "$sdk/ndk" ]]; then
    candidate="$(find "$sdk/ndk" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -n 1)"
    [[ -n "$candidate" && -d "$candidate/toolchains/llvm" ]] && {
      echo "$candidate"
      return
    }
  fi
  return 1
}

build_android_abis() {
  local ndk host_tag toolchain
  ndk="$(find_ndk)" || {
    echo "no Android NDK found: set ANDROID_NDK_HOME or install one under \$ANDROID_HOME/ndk/" >&2
    exit 1
  }
  case "$(uname -s)" in
    Darwin) host_tag=darwin-x86_64 ;; # universal binaries on Apple silicon too
    Linux) host_tag=linux-x86_64 ;;
    *)
      echo "unsupported host for the NDK toolchain: $(uname -s)" >&2
      exit 1
      ;;
  esac
  toolchain="$ndk/toolchains/llvm/prebuilt/$host_tag/bin"
  [[ -d "$toolchain" ]] || {
    echo "NDK toolchain not found at $toolchain" >&2
    exit 1
  }
  echo "==> NDK: $ndk"

  # abi:rust-target:clang-prefix
  local spec abi triple clang env_triple
  for spec in \
    "arm64-v8a:aarch64-linux-android:aarch64-linux-android" \
    "armeabi-v7a:armv7-linux-androideabi:armv7a-linux-androideabi" \
    "x86_64:x86_64-linux-android:x86_64-linux-android"; do
    IFS=: read -r abi triple clang <<<"$spec"
    if ! rustup target list --installed | grep -qx "$triple"; then
      echo "==> rustup target add $triple"
      rustup target add "$triple"
    fi
    env_triple="$(echo "$triple" | tr '[:lower:]-' '[:upper:]_')"
    echo "==> $abi ($triple, API $MIN_SDK)"
    (
      cd "$REPO_ROOT"
      export "CARGO_TARGET_${env_triple}_LINKER=$toolchain/${clang}${MIN_SDK}-clang"
      export "CC_${triple//-/_}=$toolchain/${clang}${MIN_SDK}-clang"
      export "AR_${triple//-/_}=$toolchain/llvm-ar"
      cargo build -p "$CRATE" --lib --target "$triple" ${cargo_profile_args[@]+"${cargo_profile_args[@]}"}
    )
    mkdir -p "$JNI_DIR/$abi"
    cp "$target_dir/$triple/$profile/$LIB.so" "$JNI_DIR/$abi/$LIB.so"
  done
  echo "==> jniLibs: $JNI_DIR"
}

build_host_lib() {
  echo "==> host ($profile)"
  (cd "$REPO_ROOT" && cargo build -p "$CRATE" --lib ${cargo_profile_args[@]+"${cargo_profile_args[@]}"})
  mkdir -p "$HOST_DIR"
  local name copied=0
  for name in "$LIB.dylib" "$LIB.so" "tamma_saqr_ffi.dll"; do
    if [[ -f "$target_dir/$profile/$name" ]]; then
      cp "$target_dir/$profile/$name" "$HOST_DIR/$name"
      copied=1
    fi
  done
  [[ "$copied" == 1 ]] || {
    echo "no host cdylib found in $target_dir/$profile" >&2
    exit 1
  }
  echo "==> host library: $HOST_DIR"
  echo "    TAMMA_SAQR_FFI_LIB_DIR=\"$HOST_DIR\" ./gradlew :core:domain:test"
}

[[ "$build_android" == 1 ]] && build_android_abis
[[ "$build_host" == 1 ]] && build_host_lib
exit 0
