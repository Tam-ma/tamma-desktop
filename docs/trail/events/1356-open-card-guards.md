---
schema: 1
kind: pr
pr: 1356
title: Keep open action cards and shown waits with the person
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Fixed `action_gate_inner` in `crates/tamma-workflows/src/engine.rs` so an already-open action card is never bypassed when the automation level is raised, and persisted `"action_gate.begun"` in the same transaction as the open-card check before an automated action starts. Added local persisted person-only wait guards (`requirements.person_only_wait` and `devruns.person_only_wait`) so flow questions already shown to the person are never auto-answered after a level raise or restart, without sending any "shown" state to the server.

## What we learned
- Do not store `"action_gate.begun"` as a closed `action` bookmark (it inflates user-visible answered-action counts) or under `inputs.kept.*` (which conflicts with `reads_stages` failure-injection triggers); a dedicated `receipts` scope (`action_gate.begun`) avoids both.
- Input validation and specific refusal reasons (`file_issue_wait`, `red_tests_edited`) should run before the generic shown-card rejection so callers still receive actionable error messages.
