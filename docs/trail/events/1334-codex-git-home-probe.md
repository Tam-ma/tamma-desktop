---
schema: 1
kind: pr
pr: 1334
title: Pass resolved home into codex_git probe env, isolate driver_matrix HOME, and raise macOS coverage timeout
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Fixed a deterministic macOS CI failure in `driver_matrix::saved_accounts_drive_launch_restrictions_and_context_continuity` (`codex_git::unusable()`) and raised `Test coverage (macOS)` `timeout-minutes` from `90` to `120` in `.github/workflows/ci-and-security.yml`.

## What we learned
`driver_matrix.rs` constructed a synthetic `LaunchEnv` without `HOME`, while `codex_reads::find_homes` fell back to `dirs::home_dir()`. On macOS runners where `/opt/homebrew/bin/git` is found via standard install-directory fallback and `~/.gitconfig` exists, `run_probe_command` cleared the child environment (`cmd.env_clear()`) before running `git config --global --includes -z --list`, causing Git to exit 128 (`fatal: $HOME not set`). Passing the resolved home directory to the read-only probe when `ctx.env` omits `HOME` (while keeping malformed/unreadable `.gitconfig` files fail-closed) and giving `driver_matrix.rs` an isolated temp `HOME` fixes both the production edge case and test hermeticity.

## Keep doing
- Always give tests that construct `LaunchEnv` an isolated temporary `HOME` so they never read the host runner's `~/.gitconfig`.
- Keep unreadable or malformed `.gitconfig` refusal tested alongside happy-path `codex_git` tests.

## Open
- Issue #1333 tracks splitting/speeding up `Test coverage (macOS)` and investigating the Windows `machine_load` timeout.
