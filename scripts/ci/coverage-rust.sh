#!/usr/bin/env bash
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
out="$PWD/target/coverage"
mkdir -p "$out"
export CARGO_TARGET_DIR="$PWD/target/coverage-build"
export CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
status=0
for project in workspace desktop; do
  manifest=Cargo.toml
  if [[ "$project" == desktop ]]; then manifest=apps/desktop/src-tauri/Cargo.toml; fi
  export CARGO_LLVM_COV_TARGET_DIR="$CARGO_TARGET_DIR/$project"
  cargo llvm-cov clean --workspace --manifest-path "$manifest"
  # The latency gates (`latency_gate_*`) time the rules decision: an instrumented build beside
  # the whole workspace measures neither, and the CI test jobs run them alone.
  cargo llvm-cov --locked --workspace --all-targets --no-report --no-fail-fast --manifest-path "$manifest" -- --skip latency_gate_ || status=1
  flags=(--manifest-path "$manifest")
  # Count shared workspace crates in the root report once.
  if [[ "$project" == desktop ]]; then flags+=(--ignore-filename-regex '/crates/'); fi
  cargo llvm-cov report "${flags[@]}" --json --summary-only --output-path "$out/$project.json"
  cargo llvm-cov report "${flags[@]}" --lcov |
    awk -v prefix="SF:$PWD/" 'index($0, prefix) == 1 { $0 = "SF:" substr($0, length(prefix) + 1) } { print }' > "$out/$project.lcov"
done
exit "$status"
