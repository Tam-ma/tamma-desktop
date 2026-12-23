---
schema: 1
kind: pr
pr: 1096
title: Only a person answers a wait with no deadline
date: 2026-12-23
session: e6a2cabc-2d51-4163-90f3-192f3cddb3d9
agent: claude
---

## What happened
Desktop's local floor for automatic answers waited for `timeout: "none"`, which the cell never sends, so every `answered_by: auto` answer was forwarded and only the cell decided. The engine is about to make missing approvals and unrouted blocked steps wait with `expires_at_ms: 0`, so Desktop now treats 0, or a missing value, as "a person must answer" on every wait. An automatic answer passes only for an option marked `orchestrator` (new `WaitOption.orchestrator`, tamma-brain v1.rs naming) or as a decline of a plain approval with a deadline; anything else is refused before any request. MockBrain answers `400 approval_requires_user` as the cell does.

## What we learned
A local safety floor keyed on a field the server never sends is dead code that looks like protection. Check the floor against the confirmed wire shape (here `expires_at_ms: 0`), not the field name a doc once used. A required `u64` field also makes a missing value a parse failure of the whole step, so the "missing means 0" rule needs `#[serde(default)]`, not just a check.

## Keep doing
Mutation-check every assert by breaking each branch of the rule in turn (11 mutations here, all caught). When a mutation makes a test hang instead of fail, stop that test and count it as caught.
