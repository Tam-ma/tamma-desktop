# Story D8-2: Local Source Control, Worktrees, and Branch Stacks

Status: drafted

## User Story

As a **developer running dependent work**,  
I want to handoff isolated worktrees and track their branch stack,  
So that each workflow uses the intended commits and preserves local edits.

## Priority

P0 — Required for parallel and dependent development

## Scope

Base resolution, Ownership and recovery, Checkpoint transfer, Stack invariants.

## Architectural Context

System Git owns checkout and ref facts. D2 provides locking and checkpoint attribution. [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Acceptance Criteria

1. **Base resolution.** Explicit bases win. Independent work refreshes the configured remote default, local-only uses its local default, and unpublished stack bases retain their local tips.

2. **Ownership and recovery.** Dirty and foreign paths survive handoff, reconciliation and prune. Attach validates registration and ownership. Retries converge to one managed checkout.

3. **Checkpoint transfer.** Explicit transfer previews eligible edits and applies only to the reviewed destination version. Turn attribution excludes managed incoming changes.

4. **Stack invariants.** Stack topology rejects cycles, stale edits and invalid repository endpoints. PR intent records distinct head and intended base for each leg.

## Technical Notes

Use argv and NUL porcelain with system Git. Serialize mutations across common-directory aliases and preserve checkpoint evidence on failure.

## Dependencies

- [D8-1](../story-D8-1/D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) — Connector SDK, OAuth Keychain Vault, and Sync Cache
- [D2-3](../../epic-D2/story-D2-3/D2-3-git-worktree-registry-and-turn-checkpoints.md) — Git locking and checkpoint semantics
- [D4](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md) — typed document lifecycle and Action Catalog

## Estimated Effort

7–9 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
