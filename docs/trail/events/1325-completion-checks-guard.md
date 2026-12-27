---
schema: 1
kind: pr
pr: 1325
title: Require approval-gated read-only providers for completion checks and verify working copy before merge
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Hardened the four completion-check turns in `crates/tamma-workflows/src/completion.rs` (`judge_outside_only_item`, `ask_request`/`asked_before_merge`, read-only completion check, and code completion check) to require approval-gated transports (`require_approval_gate = true`), read-only OS sandboxing (`sandbox_read_only = true`, also set in `person_checkout_policy`), and the fixed `["read", "grep", "glob"]` tool allowlist. Closed the fail-open error path in `asked_before_merge` so a check that cannot run fails closed (`Not checked`) instead of skipping the gate, added a before/after working-copy digest check (covering `HEAD`, tracked edits, and untracked files) around `asked_before_merge`, and added a start-of-run notice in `workflow_start` when no configured program can ask before actions. Added 5 regression tests in `crates/tamma-workflows/tests/completion_checks_guard.rs`.

## What we learned
- `asked_before_merge` previously returned `None` on `chat.reply` errors, which caused `add_premerge_ask` to omit `DoneGate::AskCompleted` and let a merge proceed unchecked.
- Because `Capabilities::satisfies` requires the full read set (`read`, `grep`, `glob`) on drivers with `tool_allowlist_requires_read`, completion checks use `["read", "grep", "glob"]` alongside `reply.tool_calls.is_empty()` enforcement so Claude Code, Codex, and OpenCode serve all work while writes, shell, MCP, and non-asking providers stay blocked.
