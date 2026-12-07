#!/usr/bin/env bash
# Starts a real tammad (the workspace's debug build) in a new, empty state root and runs the
# desktop host's `real_tammad_smoke` test against it, ending with the confirmed shutdown that
# stops the daemon. Run from anywhere after `cargo build -p tammad --bin tammad`.
#
# The daemon keeps its secrets in memory and stays offline: it never reads the computer's
# keychain or the person's ~/.tamma.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
tammad="$repo/target/debug/tammad"
[ -x "$tammad" ] || tammad="$tammad.exe"
[ -x "$tammad" ] || { echo "build tammad first: cargo build -p tammad --bin tammad"; exit 1; }

dir=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/tammad-live.XXXXXX")
log="$dir.log"
# The programs get a native path (on Windows, Git Bash's /d/... is not one).
home="$dir"
if command -v cygpath >/dev/null 2>&1; then
  home=$(cygpath -w "$dir")
fi
export TAMMA_TEST_NO_OS_KEYCHAIN=1 TAMMA_CONNECTORS_OFFLINE=1
unset TAMMA_HOME

pid=
# However the script ends: stop a tammad still running, show its log on failure, clean up.
finish() {
  local code=$?
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
  if [ "$code" != 0 ] && [ -f "$log" ]; then
    echo "tammad's log:"
    cat "$log"
  fi
  rm -rf "$dir" "$log" || true
  exit "$code"
}
trap finish EXIT

"$tammad" run --home "$home" --log-stderr >"$log" 2>&1 &
pid=$!
ready=
for _ in $(seq 1 120); do
  if "$tammad" status --home "$home" >/dev/null 2>&1; then
    ready=1
    break
  fi
  kill -0 "$pid" 2>/dev/null || break
  sleep 0.5
done
if [ -z "$ready" ]; then
  echo "tammad did not start in 60 s"
  exit 1
fi

if ! (
  cd "$repo/apps/desktop/src-tauri"
  TAMMA_DESKTOP_LIVE_HOME="$home" TAMMA_DESKTOP_LIVE_SHUTDOWN=1 \
    cargo test --locked --lib -- --ignored --exact daemon_link::tests::real_tammad_smoke
); then
  echo "the smoke test failed"
  exit 1
fi

# The test's confirmed shutdown drains and stops the daemon.
for _ in $(seq 1 60); do
  kill -0 "$pid" 2>/dev/null || break
  sleep 0.5
done
if kill -0 "$pid" 2>/dev/null; then
  echo "tammad was still running 30 s after the test"
  exit 1
fi
code=0
wait "$pid" || code=$?
pid=
if [ "$code" != 0 ]; then
  echo "tammad exited with $code"
  exit 1
fi
