---
schema: 1
kind: pr
pr: 1318
title: Tighten Codex permission profile defaults and per-run temp directory
date: 2026-12-26
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Tightened Codex's `tamma-*` permission profile in `codex.rs`, `codex_reads.rs`, and `brain_exec.rs`:
- Closed home, user, mounted-drive, and shared-temp roots by default on every turn while keeping the project root, shared Git metadata, home toolchains (without credential files), and a deterministic per-run temp directory open.
- Wired `TMPDIR`, `TEMP`, and `TMP` to the per-run temp directory via `shell_environment_policy.set.*`.
- Set `permissions.<profile>.network.enabled = false` and `approvalPolicy = "untrusted"` on Codex turns by default.
- Added `sandbox_read_only` on `ReadPolicy` / `TurnRequest` so reading-only Brain steps force `:read-only` on Codex (with only the per-run temp directory writable) and prepend a top-of-result notice when shell network access is disabled for external sources.

## What we learned
- Computing `project_root` (`scan_root`) before `self.close` is required so running from a subdirectory inside a repository does not close sibling files in the same repository.
- When `:read-only` has a writable per-run temp directory, Codex reports `type: "workspaceWrite"` with `excludeTmpdirEnvVar: true`, `excludeSlashTmp: true`, and `writableRoots: [tmp_dir]`; `sandbox_matches_request` must require all three so a plain `workspaceWrite` (`writableRoots: []`) is still rejected.
- A deterministic per-`(profile_root, cwd)` fallback temp directory keeps the permission profile name stable across `thread/resume` turns unless the closed-paths list actually changes.
