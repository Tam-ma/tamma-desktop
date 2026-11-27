# Implementation Plan — Story D8-2: Local Source Control, Worktrees, and Branch Stacks

## Scope & Deliverable

Deliver base resolution, Ownership and recovery, Checkpoint transfer, Stack invariants through the daemon's normal command and subscription entry points. The target source paths describe the planned workspace.

## Pre-Reading

- [Story D8-2](./D8-2-local-source-control-worktrees-and-branch-stacks.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Design Decisions

- **D1.** Reserve checkout identity before Git I/O. Recover from registered paths and refs after restart.
- **D2.** Keep checkpoints independent of workflow provider identity.
- **D3.** Treat externally mutated refs as new observations that invalidate stack plans.

## Implementation Steps

1. **Base resolution** (AC1). Implement `crates/tamma-git/src/handoff.rs`. Resolve explicit refs to OIDs under D2 common-directory lock. Fetch the bound source ref when requested and record the resolved OID before creating.

2. **Ownership and recovery** (AC2). Implement `crates/tamma-git/src/handoff_reconcile.rs`. Reserve path/branch and durable intent, reconcile with Git registration and fence operations by checkout generation. Route cleanup through policy.

3. **Checkpoint transfer** (AC3). Implement `crates/tamma-git/src/worktree_transfer.rs`. Reuse D2 snapshot artifacts and destination preflight. Preserve the source and journal partial application for inspection.

4. **Stack invariants** (AC4). Implement `crates/tamma-git/src/branch_stack.rs`. Persist versioned parent edges and track tip/base OIDs. Emit ordered snapshots for D8-3 and detect external ref drift.

## Data & Schemas

`Handoff { id, workflowId, repoId, baseRef, startFromOrigin, resolvedOid, path, generation }`, `StackNode { id, parentId?, branchRef, tipOid, intendedBaseRef, prId? }`. Reuse D2 checkpoint identity and persist stack generation for compare-and-set.

## Events

Emit `WORKTREE.HANDOFF.REQUESTED`, `WORKTREE.HANDOFF.SETTLED`, `BRANCH_STACK.CHANGED` with scoped identity, correlation ID and generation or observation where applicable. Keep credentials and raw private artifacts outside the event envelope. Projection replay suppresses remote effects.

## TDD Test Plan

Write each fixture against its acceptance contract first. Exercise both the normal daemon entry point and applicable isolated seams.

- **`handoff_base_matrix` (AC1).** Use divergent local and remote branches, detached SHA, missing remote and fetch failure fixtures.
- **`handoff_dirty_restart` (AC2).** Kill after worktree creation, replay intent and compare staged, unstaged and untracked content.
- **`transfer_checkpoint_provenance` (AC3).** Race destination edits, exercise conflicting files and compare source index and resulting turn attribution.
- **`stack_topology_conflicts` (AC4).** Race reparent and push, introduce a cycle and assert only the valid generation is committed.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Base resolution | 1 | `handoff_base_matrix` |
| 2 — Ownership and recovery | 2 | `handoff_dirty_restart` |
| 3 — Checkpoint transfer | 3 | `transfer_checkpoint_provenance` |
| 4 — Stack invariants | 4 | `stack_topology_conflicts` |

## Dependencies & Sequencing

- [D8-1](../story-D8-1/D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) — Connector SDK, OAuth Keychain Vault, and Sync Cache
- [D2-3](../../epic-D2/story-D2-3/D2-3-git-worktree-registry-and-turn-checkpoints.md) — Git locking and checkpoint semantics
- [D4](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md) — typed document lifecycle and Action Catalog

Integrate D2 repository coordination first, then add explicit transfer and publish the stack contract.

## Risks & Mitigations

- External Git can bypass local coordination. Check fresh ref and checkout generations before effects.
- A transfer can conflict partway. Retain the source and show the journaled recovery state.
