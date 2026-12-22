---
schema: 1
kind: pr
pr: 1076
title: Unified Engine 3 declarative flow driver, min_desktop selection, update UX, and brain-call-keys manifest
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added Engine 3 `model` stages (`work`, `review_vote`) and `verify_gate` action stages to the local shared-flow format (`ENGINE_API_VERSION = 3`) and wired both store-owned local `adl.coding`/`adl.debug` flows and Brain 2.0.0 coding/debug flows through one declarative stage driver without stage-name dispatch. Kept worktree safety floors in code (read-only guard, tracked-test protection including pre-turn inline-test deletion checks, new-tests-fail-on-base proof, verify-gate caching only for executed checks on an unchanged worktree). Added `min_desktop` version selection to `FlowStore`, `BRAIN.CLIENT_UPDATE_REQUIRED` update UX in Desktop, `git_action.unsupported` / `tracker_action.unsupported` closed reasons, and checked-in `crates/tammad/contracts/brain-call-keys.v1.json` tested directly against dispatch code.

## What we learned
- Stale `file_issue_asked` keys survive across later steps if not cleared on skip and if approval-binding paths fall back to checking `file_issue_asked.is_some()` instead of `StepMeta::is_file_issue` persisted on the current step.
- Worktree safety floors must run after every model turn outcome (including provider errors, cancellations, and quota limits) and persist pending mutation/UI flags across restarts, or a resumed turn with no new edits can reuse stale verification results.
- Checking `verify_gate` cache families against only checks that actually executed (excluding unconfigured lint/build checks) prevents a passing test run from satisfying a later lint-only or build-only gate without running it.

## Keep doing
- Persist step dispatch metadata (`StepMeta::is_file_issue`, `declarative_flow_sha256`, pending mutation/UI flags) in SQLite so restarts never downgrade action steps into model turns or drop invalidation signals.
- Keep `crates/tammad/contracts/brain-call-keys.v1.json` tested directly against the real executor dispatch tables so flows can pin per-release capability manifests without drift.

## Stop doing
- Never fall back to `file_issue_asked` alone to identify an approval wait; bind strictly to the active step's `is_file_issue` metadata, `action_key`, or legacy stage name.
- Never return `git_action.requires_approval` for an unknown action key that no approval can satisfy.

## Follow-up: the read-only floor in the lite delivery tests
- The read-only floor fails a review turn that edits the worktree (`read_only.mutated_worktree`) before delivery, so the late-edit test now finds that failure instead of a failed merge.
- The mock Brain's fallback repair (a repair stage its playbook does not list) had no calls, so it ran with no write tools and the floor failed it; it now carries the same edit-capable turn and commit as its other repair.
