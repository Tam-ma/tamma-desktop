#!/usr/bin/env bash
# apt-get install for CI's Ubuntu runners, with a time limit on the downloads. A slow mirror
# (98 kB/s instead of several MB/s) keeps sending, so apt's own timeout never ends it and it
# can use up a job's whole limit. When a try runs out of time, the next one drops the Azure
# mirror from the runner's mirror list. Only downloads are cut short, never dpkg.
# Usage: scripts/ci/apt-install.sh <package>...
set -euo pipefail

mirrors=/etc/apt/apt-mirrors.txt
# Seconds each try may download. apt keeps the finished packages and resumes the partial ones,
# so the tries add up: at 98 kB/s they fetch about 65 MB, just over the largest set here (64 MB).
read -ra limits <<< "${APT_INSTALL_TRY_SECONDS:-120 120 420}"

# Runs a command as root for at most $1 seconds. `timeout` leads its own process group, with
# apt and its download helpers in it. Its --kill-after ends only apt on runners with uutils'
# timeout, so whatever is left of the group is killed here: a leftover would keep apt's locks.
limited() {
  # shellcheck disable=SC2016 # expanded by the inner shell
  sudo bash -c '
    timeout --kill-after=10 "$@" &
    group=$!
    rc=0
    wait "$group" || rc=$?
    for _ in {1..50}; do
      kill -KILL -- "-$group" 2>/dev/null || break
      sleep 0.1
    done
    exit "$rc"
  ' limited "$@"
}

for limit in "${limits[@]}"; do
  if limited 90 apt-get update &&
    limited "$limit" apt-get install -y --no-install-recommends --download-only "$@"; then
    sudo apt-get install -y --no-install-recommends "$@"
    exit 0
  fi
  echo "::warning::apt download failed or took over ${limit} s"
  # Keep the list when the Azure mirror is all it has.
  if [ -f "$mirrors" ] && grep -v azure "$mirrors" | grep -q '^http'; then
    sudo sed -i '/azure/d' "$mirrors"
  fi
done
echo "::error::could not download: $*"
exit 1
