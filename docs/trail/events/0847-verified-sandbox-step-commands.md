---
schema: 1
kind: pr
pr: 847
title: Credit verified sandbox on Tamma AI step shell commands
date: 2026-12-17
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

`DaemonExecutor::provider_turn` and `verify_gate` in `brain_exec.rs` never passed the turn's sandbox state into `ReadPolicy.sandbox_verified`, which stayed false, and they left the dial at its default. `tamma-decide` therefore raised every `shell.run.local` from level 40 to 85 (`no_sandbox`) and opened approval cards at dial 75 even when the turn ran inside a verified Seatbelt or bwrap sandbox. The change adds a single-poll `TurnConfinement` enum (`Verified`, `Pending`, `Failed`, `Unsandboxed`) and `TurnSandboxController::confinement()`, passes `sandbox_verified` and the live effective dial into the policy, and fails closed in `shell_gate` unless confinement is sandboxed. The action matrix levels are unchanged. 4 commits, 6 files.

## What we learned

- The first design remembered a Claude binary's finished handshake across turns (keyed by canonical path, inode, device, length and mtime). Review removed it: `sandbox_verified` may only be credited from confinement evidence the wrapper reports inside the current dispatch, so a later turn or another account sharing the binary never inherits an earlier handshake. Regression tests pin two accounts, `claude-acct-a` and `claude-acct-b`.
- Claude Code waits for `can_use_tool` approval before it runs `CLAUDE_CODE_SHELL_PREFIX`, so the handshake cannot complete before the first command is judged. While confinement is `Pending`, a first project command that exceeds the dial unsandboxed but fits once sandboxed is denied once per armed attempt with a prompt to run `pwd` first. `pwd` auto-approves and completes the handshake, and the retry then runs with no person gate. Retrying without handshaking, failed confinement and unconfined turns still ask the person.
- Poll the confinement state once and branch on it. Reading `is_latched_failed()` and `is_verified()` separately can classify a tripped failure marker as Unsandboxed.
