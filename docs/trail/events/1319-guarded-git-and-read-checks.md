---
schema: 1
kind: pr
pr: 1319
title: Route daemon Git reads through repo_guard and harden agent Git env
date: 2026-12-26
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Hardened Tamma's own Git read calls and agent Git environment defaults:
- Added `core.pager=cat`, `safe.bareRepository=explicit`, `core.hooksPath=/dev/null` (on `for_checks`), and `diff.<driver>.{command,textconv}` disabling in `tamma_git::repo_guard`.
- Routed `brain_exec.rs` `review_diff` and `git_action` (`status`, `diff_stat`) through `repo_guard::for_checks`, and hardened `project_checks::safe_git_command`.
- Added `AGENT_GIT_GUARD_ENV` (`GIT_NO_LAZY_FETCH=1`, `GIT_CONFIG_COUNT=6` disabling `core.fsmonitor`, `core.pager`, `safe.bareRepository`, `core.alternateRefsCommand`, `gc.auto`, `maintenance.auto`) to `LaunchEnv` and `tamma-sandbox`'s `confined_env`, while scrubbing ambient `GIT_EXTERNAL_DIFF`, `GIT_CONFIG_PARAMETERS`, and `GIT_CONFIG_COUNT`.
- Added permanent tests `no_raw_git_calls.rs` and `research_command_guard.rs`.

## What we learned
- Setting `diff.external=` (empty) in Git config causes `git diff` to fail with `cannot run : No such file or directory`; external diff drivers must be disabled via `--no-ext-diff --no-textconv` on the command line (plus `diff.<driver>.{command,textconv}` emptied via `--config-env` in `repo_guard::filters_off`).
