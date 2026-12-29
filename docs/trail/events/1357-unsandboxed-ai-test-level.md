---
schema: 1
kind: pr
pr: 1357
title: Gate unsandboxed modified tests at 101 and refuse tamma:-prefixed control labels
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added a separate configurable action key `test.run.unsandboxed_modified` (default `101`, `min_level = 30`, unlocked) in `action-matrix-v2.toml` so running AI-modified or unconfirmed tests without a verified OS sandbox always asks by default while remaining overridable in Settings. Wired elevation in both `shell_gate_from_classified` and the outside-allowlist provider gate in `brain_exec.rs`, and added upfront refusal of `tamma:plan-approval`, `tamma:require-plan-approval`, `tamma:plan-decision`, and `tamma:epic` in `tamma-brain-client`. Regenerated `flow-catalog.v1.json`, `tutorial-levels.json`, and `brain-allowed-tools.v1.json`.

## What we learned
- Adding an entry to `action-matrix-v2.toml` requires updating `governance_labels.rs` first and then regenerating all three checked-in fixtures (`flow-catalog.v1.json`, `tutorial-levels.json`, `brain-allowed-tools.v1.json`) in that order, since `flow-catalog.v1.json` includes the label text.
- Unsandboxed Linux CI runners lack user namespaces, so test fixtures that run `verify_gate` on modified or non-git tempdirs must explicitly opt into `test.run.unsandboxed_modified` at 85 with `ALWAYS_ASK_WARNING_ACK`.
