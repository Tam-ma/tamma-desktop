# Story D3-5: Mid-Run Provider Switching and Context Handoff

Status: drafted

## User Story

As a **developer steering an active workflow**,  
I want switches to preserve current work, provider-native continuity, and the canonical conversation,  
So that a new account can pick up from the right checkpoint and a returning account can resume with a focused delta.

## Priority

P0 — Automatic failover needs continuity without duplicate execution or stale workspace assumptions

## Scope

App/provider thread separation, coverage tracking, transfer/handoff artifacts, checkpoint-linked manual and automatic switch, rollback and fork invalidation.

## Architectural Context

Switching preserves the app thread. Native handles belong to a compatible provider instance and account epoch. Workspace snapshots and app history remain canonical. [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Acceptance Criteria

1. **Canonical source and coverage.** A mixed-provider workflow stores one app history. Native coverage and consumed handoffs are queryable per account/thread, and resolvers identify gaps including noncontiguous history.

2. **Strategy and context quality.** An eligible returning thread gets only missed content where supported, complete coverage gets no injection, and incompatible resume chooses full/checkpoint context or a typed unsupported result.

3. **Fenced apply and recovery.** A ready handoff is linked to one target run/checkpoint. A changed workspace prevents dispatch. Crash after send with unknown acknowledgement does not automatically inject twice.

4. **Rollback and fork lineage.** Rollback supersedes handoffs that cover removed runs and marks affected threads divergent unless rollback is proven. Fork seals the selected source point, lazily chooses a compatible native/portable path, and never changes the parent's lineage.

5. **Integrated manual and automatic switch.** Both switch entry points use the same handoff resolver and produce an auditable ready, failed, or superseded result. A failed transfer suspends or selects another eligible target according to policy.

## Technical Notes

Preserve user input separately from injected context, record how the summary was generated, and authorize every cross-account/provider disclosure. Store large summaries in durable bounded artifacts.

## Dependencies

- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Durable event store and checkpoints for transitions
- [D2-3](../../epic-D2/story-D2-3/D2-3-git-worktree-registry-and-turn-checkpoints.md) — Workspace checkpoints and guarded fork/rollback
- [D3-2](../story-D3-2/D3-2-subscription-cli-and-acp-driver-adapters.md) — Resume, native fork/rollback and handoff capabilities
- [D3-4](../story-D3-4/D3-4-ordered-provider-chains-and-automatic-quota-failover.md) — Switch-intent and attempt-ownership contract

## Estimated Effort

9–12 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
