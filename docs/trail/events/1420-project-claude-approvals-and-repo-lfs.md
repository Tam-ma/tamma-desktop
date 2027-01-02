---
schema: 1
kind: pr
pr: 1420
title: Add per-project Claude MCP/plugin approvals and allow standard repo Git LFS (TAM-178)
date: 2027-01-02
session: 79fb2af6-beba-4032-a641-a1e7adaaaa7e
agent: antigravity
---

## What happened
Added computer-only, per-project, exact-definition approvals for repository Claude MCP servers and plugins (`crates/tamma-providers/src/project_claude.rs`, `project.claude_extensions.get`/`.answer` RPCs in `tamma-threads` and `tammad`, Desktop-session-only governance enforcement, Tauri `daemon_ops`, `ProjectClaudeExtensions.svelte` approval card on Settings → Projects and chat notice card in `OrcThread` / `ChatCard`, EN/AR i18n, and `claude` driver + `claude-sdk-bridge` wiring). Each approval pins a SHA-256 digest of the exact server/plugin definition and any referenced local files inside the repository; only explicitly approved matching entries are injected into unrestricted Claude turns, while unapproved or changed entries remain off and prompt again.

Addressed part-1 follow-ups in `claude.rs` and `packages/claude-sdk-bridge`: `@skills-dir` plugins in `system/init` are accepted only when their files live inside the person's own skills folder (or an explicitly approved project plugin directory), missing plugin `source` is never matched by name alone, and repository `sandbox` settings are isolated while Tamma's active command sandbox explicitly disables Claude Code's nested sandbox.

Updated `crates/tamma-git` (`programs.rs`, `repo_guard.rs`) so standard repository-local Git LFS filter setups (`git-lfs clean -- %f`, `git-lfs smudge -- %f`, `git-lfs filter-process`, boolean `filter.lfs.required`) pass `refuse_repo_only_filters` and unrecorded `guard` checks when no custom repository LFS transfer/extension helper is configured, while custom LFS commands, repo LFS helpers, and arbitrary filters remain refused (`unsafe-config`).

## What we learned
- Reusing `crate::persist::write_bytes_atomic` in `project_claude.rs` and `mcp_config.rs` avoids colliding with the `act_sites` scanner's crate-wide `write_atomic` helper matching and reduced the `act_sites` listed-gap count by 2 (`1098` → `1096`).
- In Vitest jsdom tests, calling `userEvent.click` inside a mounted `OrcThread` (which hosts `VirtualStream`) can hang, whereas testing notice-card button navigation directly on the standalone card component and testing chat-stream presence/clearance on `OrcThread` (matching `git-programs.test.ts`) runs deterministically in <200 ms.
- `crates/tamma-git/tests/lfs.rs` previously exercised `stage(..., Stage::All)`, which did not call `repo_guard::refuse_repo_only_filters`; testing `nested::stage_paths` and `git_commit_push` with `paths` covers the actual commit-tool staging path.

## Keep doing
- Reuse `tamma_providers::persist::write_bytes_atomic` for new local state writes in `tamma-providers` so writes automatically record `ACT.STATE.WRITTEN` without introducing new `act_sites` gaps.
- Store only field/entry digests on disk for local approval pins so plaintext environment variables and headers are never copied into Tamma's approval store.
