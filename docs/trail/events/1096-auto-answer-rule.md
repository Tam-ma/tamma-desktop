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
Desktop's local floor for automatic answers waited for `timeout: "none"`, which the cell never sends, so every `answered_by: auto` answer was forwarded and only the cell decided. The engine is about to make missing approvals and unrouted blocked steps wait with `expires_at_ms: 0`, so Desktop now treats 0, or a missing value, as "a person must answer" on every wait. On the run path an automatic answer passes only for an option marked `orchestrator` (new `WaitOption.orchestrator`, tamma-brain v1.rs naming) or as the cell's exact `decline` id, listed on a plain approval with a deadline; anything else is refused before any request. MockBrain now keeps the cell's `CatalogAnswerRules` per wait (person-only, plain approval, Orchestrator marks, older unrouted flows) and answers `400 approval_requires_user`, on scripted waits too unless the answer carries a reason code. The review also removed dead code: the `timeout` field and its branch, and `evidence_stage_id` (the stage comes from `binds.name`).

The requirements, debug and coding paths never run catalog flows (their starts accept only `desktop-requirements`, `desktop-debug` and `desktop-coding`), so they keep their automation: the dial's approval, the late `change`, the Orchestrator's answers and the hand-off. The mark now travels through `WaitChoice`, and only a marked wait with no deadline is limited to its marked options, on the answer, the dial, the late change and the recovery approval. A wait with marked options still shows every option to the person, who may pick any.

## What we learned
A local safety floor keyed on a field the server never sends is dead code that looks like protection. Check the floor against the confirmed wire shape (here `expires_at_ms: 0`) and the cell's own rule code, not a field name a doc once used: the cell's decline id is `decline`, not `reject`. A required `u64` field also makes a missing value a parse failure of the whole step, so "missing means 0" needs `#[serde(default)]`, not just a check. Before applying a catalog rule to another path, find out how that path knows the run's origin; deciding it from whether an option is marked would hand the person's unmarked waits to automation.

## Keep doing
Mutation-check every assert by breaking each branch of the rule in turn: the local rule, the mock's cell rule and the workflow guards each got their own set. When a mutation makes a test hang instead of fail, stop that test and count it as caught. A guard no test reaches is removed, not kept "for safety" (the hand-off guard went: the hand-off answers a wait with a reason code, which the cell's rule never covers).
