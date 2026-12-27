---
schema: 1
kind: pr
pr: 1317
title: Use plain code for run-fixing/start chat updates and clarify worktree-escape refusal text
date: 2026-12-26
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
1. Removed the redundant Orchestrator AI wake-up from `orc::run_fixing` (the plain-code chat update via `record_message` and `ORC.MESSAGE.APPENDED` stays unchanged) and added `orc::plain_start_announcement` so a turn whose only tool call is a completed non-dry-run `workflow.start` announces the started run in plain code without a follow-up AI turn.
2. Added `WORKTREE_ESCAPE_REFUSAL` in `tamma-providers` (`turns.rs`, `approvals.rs`, `env_access.rs`) and `tammad` (`brain_exec.rs`) when a shell command is refused specifically for stepping out of its managed worktree (`StateRootTriggerKind::OpenedPath` on `dir`/`worktrees`), keeping the refusal rule unchanged and revealing nothing about Tamma's internal folder.

## What we learned
Both `RegistryApprovals::decide` (`turns.rs`) and `BrainStepApprovals` (`brain_exec.rs::refusal`) format refusal text for environment access denials, so worktree-escape text must be wired in both places.
