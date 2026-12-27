---
schema: 1
kind: pr
pr: 1321
title: Require approval-gated read-only providers for requirements steps
date: 2026-12-26
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `Capabilities::asks_before_actions` (default `false` for unknown/non-interactive transports) across all provider drivers, added `TurnSpec::require_approval_gate` and `APPROVAL_GATE_REQUIRED` in `tamma-providers`, blocked `CodexTransport::Auto` from falling back to `codex exec` on gated or read-only turns, and updated `HubRequirements::turn` to set `require_approval_gate = true`, `allowed_tools = Some(["read", "grep", "glob"])`, and `sandbox_read_only = true`.

## What we learned
- When `require_approval_gate` is set, `restriction_gate` checks the primary candidate (pinned model, pending switch, resumed route's current account, or chain head) before starting any provider and returns `APPROVAL_GATE_REQUIRED` naming the rejected program and eligible set-up programs instead of silently switching.
- `requirements/driver.rs` handles `APPROVAL_GATE_REQUIRED` alongside `NO_ACCOUNT`, keeping the requirements run active with all prior answers intact while stopping the parent work run and surfacing the message in chat.
