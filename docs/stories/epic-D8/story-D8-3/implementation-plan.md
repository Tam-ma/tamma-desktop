# Implementation Plan — Story D8-3: Multi-Forge PR Review, CI, and Merge Connector

## Scope & Deliverable

Deliver forge adapters and associations, Review actions and guides, CI tail and rerun, Guarded readiness, Stack merge recovery through the daemon's normal command and subscription entry points. The target source paths describe the planned workspace.

## Pre-Reading

- [Story D8-3](./D8-3-multi-forge-pr-review-ci-and-merge-connector.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Design Decisions

- **D1.** Use one scheduler for overlapping watches. Persist associations independently of observers.
- **D2.** Bind check history and guide validity to attempt and commit identity respectively.
- **D3.** Require the provider to enforce the submitted head precondition.

## Implementation Steps

1. **Forge adapters and associations** (AC1). Implement `crates/tamma-connectors/src/forge/mod.rs`. Implement account-bound adapter discovery and workflow association receipts. Coalesce events and use adaptive keyed deadlines where hooks are unavailable.

2. **Review actions and guides** (AC2). Implement `crates/tamma-connectors/src/forge/review.rs`. Map anchor coordinates per provider and persist guide revisions against commit pairs. Gate external review writes.

3. **CI tail and rerun** (AC3). Implement `crates/tamma-connectors/src/forge/ci.rs`. Normalize run/job/attempt identity, implement range or snapshot sources and route retry through the Action Catalog and outbox.

4. **Guarded readiness** (AC4). Implement `crates/tamma-connectors/src/forge/merge.rs`. Bind policy confirmation to SHA, base, strategy and evidence. Refresh readiness and submit guarded provider merge.

5. **Stack merge recovery** (AC5). Implement `crates/tamma-connectors/src/forge/stack_merge.rs`. Persist per-leg progress, reconcile landed commits, and request a separate approved restack where required.

## Data & Schemas

`PrKey { accountId, repoId, nativeId }`, `ReviewAnchor { baseOid, headOid, path, side, line }`, `CheckAttempt { runId, jobId, attempt }`, `MergeIntent { expectedHeadSha, baseOid, evidenceRevision, strategy }`. Persist watch membership separately from scheduled refresh and per-leg progress.

## Events

Emit `PR.WATCH.CHANGED`, `PR.READINESS.CHANGED`, `CI.ATTEMPT.CHANGED`, `PR.MERGE.SETTLED` with scoped identity, correlation ID and generation or observation where applicable. Keep credentials and raw private artifacts outside the event envelope. Projection replay suppresses remote effects.

## TDD Test Plan

Write each fixture against its acceptance contract first. Exercise both the normal daemon entry point and applicable isolated seams.

- **`forge_watch_restart_matrix` (AC1).** Replay duplicate deliveries and overlapping watches on four adapter fixture sets, then unwatch one workflow.
- **`review_anchor_and_guide_revision` (AC2).** Push a new head after drafting review and verify stale anchor rejection and durable thread replies.
- **`ci_attempt_tail_and_rerun` (AC3).** Exercise truncation, expiring credentials, unsupported external check and ambiguous rerun completion.
- **`merge_preflight_head_race` (AC4).** Change head after preflight and assert provider refusal. Test a denied approval and unsupported guard.
- **`stack_merge_partial_resume` (AC5).** Crash after parent lands, simulate squash divergence and verify child remains blocked until reconciled.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Forge adapters and associations | 1 | `forge_watch_restart_matrix` |
| 2 — Review actions and guides | 2 | `review_anchor_and_guide_revision` |
| 3 — CI tail and rerun | 3 | `ci_attempt_tail_and_rerun` |
| 4 — Guarded readiness | 4 | `merge_preflight_head_race` |
| 5 — Stack merge recovery | 5 | `stack_merge_partial_resume` |

## Dependencies & Sequencing

- [D8-1](../story-D8-1/D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) — Connector SDK, OAuth Keychain Vault, and Sync Cache
- [D8-2](../story-D8-2/D8-2-local-source-control-worktrees-and-branch-stacks.md) — Local Source Control, Worktrees, and Branch Stacks
- [D4](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md) — typed document lifecycle and Action Catalog

Build one adapter end to end, then exercise the common fixture suite across all four forge families before enabling stack merges.

## Risks & Mitigations

- Provider capabilities vary by installation. Discover granular operations and preserve actionable reasons.
- Squash merges can invalidate child diffs. Pause for restack and rerun readiness after the new head.
