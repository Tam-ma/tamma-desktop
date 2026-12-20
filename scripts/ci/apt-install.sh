#!/usr/bin/env bash
# apt-get install for CI's Ubuntu runners, with a time limit on the downloads. A slow mirror
# (98 kB/s instead of several MB/s) keeps sending, so apt's own timeout never ends it and it
# can use up a job's whole limit. When a try runs out of time, the next one drops the Azure
# mirror from the runner's mirror list; apt resumes the partial downloads. Only downloads are
# cut short, never dpkg.
# Usage: scripts/ci/apt-install.sh <package>...
set -euo pipefail

mirrors=/etc/apt/apt-mirrors.txt

fetch() {
  sudo timeout 60 apt-get update &&
    sudo timeout 120 apt-get install -y --no-install-recommends --download-only "$@"
}

for try in 1 2 3; do
  if fetch "$@"; then
    sudo apt-get install -y --no-install-recommends "$@"
    exit 0
  fi
  echo "::warning::apt download try $try failed or ran out of time"
  # Keep the list when the Azure mirror is all it has.
  if [ -f "$mirrors" ] && grep -v azure "$mirrors" | grep -q '^http'; then
    sudo sed -i '/azure/d' "$mirrors"
  fi
done
echo "::error::could not download: $*"
exit 1
