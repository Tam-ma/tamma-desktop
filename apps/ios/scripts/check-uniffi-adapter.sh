#!/usr/bin/env bash
# Type-checks Bindings/UniFFISaqrBridge.swift + the generated bindings against TammaCore and
# the generated C header, so a Rust API change that breaks the Swift adapter fails CI.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
cd "$here"
swift build --target TammaCore >/dev/null
bin="$(swift build --show-bin-path)"
xcrun swiftc -typecheck -swift-version 6 -module-name TammaSaqrFFI \
  -I "$bin" -I "$bin/Modules" -I Bindings -Xcc -fmodule-map-file=Bindings/tamma_saqr_ffiFFI.modulemap \
  Bindings/tamma_saqr_ffi.swift Bindings/UniFFISaqrBridge.swift
echo "UniFFI adapter type-checks against TammaCore"
