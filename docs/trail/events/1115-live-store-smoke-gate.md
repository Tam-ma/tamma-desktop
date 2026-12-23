---
schema: 1
kind: pr
pr: 1115
title: Release gate that runs the shipped tammad against the live flow store before publishing
date: 2026-12-23
session: fea41aab-3fc0-4d04-ab6b-fb64e85d7b33
agent: claude-code
---

## What happened
v0.1.70 could plan nothing: its reader refused all 403 live prompts silently, and no release step ever started the app against the store. `tammad store-smoke` runs the shipped daemon (`DaemonConfig::hermetic`) on a fresh home against the store it would use, with the workflows' `ScriptedAgent` as the only agent. No flow from the store is run: they are only taken and loaded.

The gate fails in any of these cases:
- The index is refused (`store.index_refused`, at once) or never taken (`store.no_index`).
- A prompt is refused, not loaded when the store wait ends, or missing a stage's own text, bug and feature (`prompts.*`, `role_prompt.*`).
- No flow is meant for this version, or one meant for it doesn't load (`flows.*`).
- The daemon never hands the prompts to its prompt layers (`prompts.not_published`).
- The first prompted turn of an `adl.plan` run doesn't get exactly the app's rendering of the stage's own store text (`role_prompt.mismatch`, `run.stopped`, `turn.timeout`).

Every failure is printed with its detail, then one result line of codes. `release.yml`'s `publish-release` needs `live-store-smoke` (packaged binaries on macOS arm64, Linux x64 and Windows x64; macOS x64 is #1151; the released leg's skip goes in #1159). `live-store-smoke.yml` is a call-only workflow whose one job reads the repository. `live-store-smoke-daily.yml` calls it daily, by hand and on pull requests that touch the reader, and holds the issue report. Built on #1105, merged in before it landed. Its first live run found #1119: `config.prompts` replied over the 1 MiB frame ceiling.

## What we learned
- The live store has one flow (`project.repos.discover`). Planning is the built-in `adl.plan`, whose `plan` stage takes `architect/plan-system-design`, and research and ambiguity take no role prompt. The place to check is `AgentRequest::role_prompt`. A stage error doesn't end the run: it waits with an escalation task, so "stopped" means ended, or waiting with an open task.
- A daemon started from a test binary drops the flow store and keeps its secrets in memory. `DaemonConfig::hermetic` gives a release binary that same config, and the flag is carried in `DaemonConfig::hermetic`, not re-read from the process at each keychain site. The smoke sets `flow_store` itself.
- A reusable workflow's jobs are checked against the caller's permissions when it loads, whatever their `if:`. A called file that also held a job with `issues: write` would have failed `release.yml`, which grants `contents: read`. Keep the called file least-privilege and the writes in its own caller. Prove a release-only call path on a throwaway PR that calls it the same way.
- `publish-release` downloaded every artifact of the run into the release assets, so any new job that uploads logs would have shipped them. It now downloads `cli-*`, `desktop-*` and `shell-reader-*` only.
- The `tammad` people run is the sidecar inside the signed Desktop bundle, not the CLI archive, which has only an unsigned `SHA256SUMS.txt`. The daily released-app leg works like this:
  - It picks the newest `v<major>.<minor>.<patch>` release (`scripts/pick-release-tag.py`). Only `run` or `skip` with exit 0 counts as an answer.
  - It checks the bundle's minisign signature against the updater's `pubkey`, and the signed version against the tag (`scripts/verify-update-signature.py`). Ed25519 is libsodium's, through PyNaCl installed with `pip --require-hashes --only-binary :all:`, never a home-made verifier.
  - It runs the `tammad` inside the bundle. 7-Zip unpacks the NSIS installer, `--appimage-extract` the AppImage.
- A new workflow file can't be dispatched from a branch (404 until it's on the default branch). A `pull_request` path trigger runs it on the PR that adds it.
- A failing daily run opens one issue (a fixed title and label) or comments on it, with the run link, platform and codes only, and the next passing run closes it. That report job in `live-store-smoke-daily.yml` holds `issues: write` and nothing else.

## Keep doing
- Gate a release on the shipped binary against the live service it reads, not on fixtures written from the reader's own code.
- Have the gate count independently what the reader took (taken + refused = listed), so a silent drop shows up as a number. A wait that runs out judges what came instead of failing with no detail.
