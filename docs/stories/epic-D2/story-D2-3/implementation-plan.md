# Implementation Plan — Story D2-3: Git Worktree Registry and Turn Checkpoints

## Scope & Deliverable

Deliver system Git wrappers, a durable registry, and bounded checkpoint/diff APIs with provenance for base and incoming changes. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D2-3](./D2-3-git-worktree-registry-and-turn-checkpoints.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Design Decisions

- **D1 — Git remains authoritative for checkout registration.** Reconcile managed rows with git worktree list --porcelain -z. Keep operation IDs for crash cleanup and never remove unknown or dirty worktrees automatically.
- **D2 — Observe incoming Git transitions under coordination.** Record pre/post snapshots around each instrumented fetch-and-integrate or merge. Thus a later agent edit to the same file remains attributable.
- **D3 — Fail visibly on untracked provenance.** External base transitions or unresolved merge conflicts may make attribution uncertain. Preserve snapshots and report ambiguity instead of presenting an incorrect turn diff.

## Implementation Steps

1. **Create `crates/tamma-git/src/worktrees.rs`** (AC1). Detect system Git, parse argv and NUL porcelain outputs, verify ref to a full commit OID under lock, persist intent, then call worktree add with a reserved managed branch or detached policy and explicit OID. Record resulting identity.

2. **Implement `repo_lock.rs` and `reconcile.rs`** (AC2). Key the Tokio lock by canonical common Git dir and fence managed operations by generation. Match pending intents, verify Git's registered branch and path, and expose prune readiness only after ownership and clean checks.

3. **Implement `checkpoint.rs`** (AC3). Build snapshot trees with a temporary Git index and stable HEAD/status checks. Pin objects through daemon-owned refs. Persist run/turn IDs, blob digests, and eligibility before provider handoff, respecting path and artifact bounds.

4. **Add `attribution.rs` and integrate Git effect boundaries** (AC4). Seal authored deltas on each side of controlled integration using pre/post snapshots. Compose attributable contributions with ordered segment provenance. Keep conflict resolution and overlapping edits visible as separate authored or uncertain segments.

5. **Implement `diff.rs` and checkpoint preflight API** (AC5). Read Git object pairs lazily with rename/size bounds. Return hunk rows, old/new coordinates, rendering metadata and truncation flags. Verify destination generation, digest, status and requested provider rollback capability before any restore effect.

## Data & Schemas

`worktrees(worktree_id, repo_id, workflow_id, worktree_path, requested_base_ref, resolved_base_oid, HEAD, ownership_state, generation)` plus `turn_checkpoints(checkpoint_id, worktree_id, run_id, turn_id, head_oid, before_tree, after_tree, incoming_boundaries, diff_ref, attribution, captured_seq)`. Git tree/patch references are pinned for retained checkpoints. The repo lock key canonicalizes the Git common directory. Expose paged `workspace.turnDiff` by checkpoint and file/hunk.

## Events

Emit `WORKTREE.CREATE.REQUESTED/SUCCEEDED/FAILED`, `WORKTREE.RECONCILE.SUCCEEDED/FAILED`, and `CHECKPOINT.CAPTURE.SUCCEEDED/FAILED`. Tags include repoId, workflowId, worktreeId and turnId as applicable. Store refs, OIDs and attribution status in payload, with large bytes in blobs.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`base_ref_and_registry` (AC1).** Use fixtures with diverged default and requested branch, a commit ID, invalid refs and two parallel acquisitions.
- **`coordination_and_orphan_reconcile` (AC2).** Hold locks with barriers across linked worktrees and distinct repos, kill after git worktree add, restart, and assert ownership and safe cleanup state.
- **`checkpoint_preserves_index` (AC3).** Compare index bytes before/after and assert recorded content and metadata over staged, unstaged, untracked, deleted, Unicode and binary fixtures.
- **`integration_provenance_matrix` (AC4).** Test fast-forward, merge with overlapping file edits, unresolved conflict, dirty start, and out-of-band HEAD change. Assert the clean incoming-only file disappears and same-file authored edits remain.
- **`diff_paging_and_guarded_restore` (AC5).** Page a 5k-line fixture and compare both coordinates and patch order to Git, then inject concurrent edits and unsupported native rollback and assert the worktree remains intact.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Base ref and worktree registry | 1 | `base_ref_and_registry` |
| 2 — Coordination and restart | 2 | `coordination_and_orphan_reconcile` |
| 3 — Turn checkpoint capture | 3 | `checkpoint_preserves_index` |
| 4 — Incoming changes excluded | 4 | `integration_provenance_matrix` |
| 5 — Bounded diff and restore guard | 5 | `diff_paging_and_guarded_restore` |

## Dependencies & Sequencing

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Workspace RPC
- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Registry, intent and checkpoint event transactions

Build repository identity and worktree lifecycle first, then checkpoint capture, incoming-change attribution and paged diff output.

## Risks & Mitigations

- External Git can bypass in-daemon locks. Detect baseline/HEAD drift and reject or flag provenance when ownership cannot be established.
- Checkout operations can stop midway. Retain durable intent before Git I/O, reconcile the exact reserved path and branch, and require explicit handling for dirty or foreign worktrees.
