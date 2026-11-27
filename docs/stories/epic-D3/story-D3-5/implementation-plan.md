# Implementation Plan — Story D3-5: Mid-Run Provider Switching and Context Handoff

## Scope & Deliverable

Implement context resolution and handoff as durable ports callable by the D3-4 coordinator, including rollback/fork coverage and restart reconciliation. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D3-5](./D3-5-mid-run-provider-switching-and-context-handoff.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)
- [t3code provider switching and context](../../../../../t3code/docs/orchestration-v2/provider-switching-and-context.md)

## Design Decisions

- **D1 — Prefer compatible native resume.** Key handles by app lineage, instance, credentials and runtime compatibility. Choose no injection for complete coverage, bounded delta for simple gaps, then full/checkpoint context when needed.
- **D2 — Coverage reflects verified consumption.** Exact run IDs or intervals prevent a max-ordinal shortcut from hiding gaps. Uncertain send leaves coverage unadvanced.
- **D3 — Source points are immutable.** Seal app head and workspace digest before the handoff. Supersede invalidated artifacts and support explicit re-resolution.

## Implementation Steps

1. **Implement `crates/tamma-providers/src/handoff/coverage.rs`** (AC1). Project native thread records and validated interval sets from canonical run completions and applied handoffs. Freeze a source point from exact event, branch and workspace checkpoint identities.

2. **Implement `handoff/strategy.rs` and `summary.rs`** (AC2). Build bounded structured summaries of goals, constraints, decisions, files, tests, unresolved actions and source refs. Authorize remote summarization separately and preserve the original user message as its own input.

3. **Implement `handoff/apply.rs`** (AC3). Persist ready artifact and effect intent in one commit with generation and checkpoint preconditions. Resolve supported native resume and emit coverage only after acceptance/turn verification. Use the outbox reconciler on transport uncertainty.

4. **Implement `handoff/lineage.rs`** (AC4). Compute affected coverage from the retained prefix and use D2-3 checkpoint preflight before effects. Persist branch generation and invalidations atomically. Evaluate fork context on first dispatch.

5. **Wire D3-4 coordinator and IPC status** (AC5). Expose reason and transfer status from projections. Block any new turn until checkpoint, budget and context prerequisites hold. Preserve original run state for retry and expose safe manual resolution.

## Data & Schemas

`ProviderThreadCoverage { providerThreadId, branchGeneration, nativeRunOrdinals[], handoffIds[] }`. `ContextTransfer { transferId, sourceThread, throughOrdinal, throughSeq, checkpointId, checkpointDigest, targetRun, targetInstance, reason, status }`. `ContextHandoff { handoffId, transferId, targetThread, coveredRunRanges[], strategy, summaryRef, generator, version, status, createdAt }`. Run records hold provider instance/thread, attempt fence and consumed handoff ID.

## Events

Emit `CONTEXT_TRANSFER.CREATE.SUCCEEDED`, `CONTEXT_HANDOFF.PREPARE.SUCCEEDED/FAILED`, `CONTEXT_HANDOFF.APPLY.SUCCEEDED/UNCERTAIN`, and `CONTEXT_HANDOFF.INVALIDATE.SUCCEEDED`. Store covered coordinates and artifact refs in payload, tagged by workflowId, appThreadId, target providerInstanceId and relevant run ID.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`mixed_thread_coverage_matrix` (AC1).** Replay Codex work → Claude → Codex work and return to a separate Codex personal account. Verify thread identity, source spans and missing-coverage decisions.
- **`handoff_strategy_and_summary_fixture` (AC2).** Exercise empty gap, simple delta, complex gap, over-budget content, unsupported injection, and incompatible runtime. Verify required facts and absent secret canaries.
- **`apply_handoff_restart_and_drift` (AC3).** Kill before intent and after native send, inject stale callback and workspace change, and assert coverage advances only after proven consumption.
- **`rollback_fork_and_parent_isolation` (AC4).** Roll back through a mixed interval and fork from a retained checkpoint using same and different accounts. Check historical data, invalidated handoffs and parent state.
- **`manual_and_quota_switch_end_to_end` (AC5).** Trigger one manual and one quota-driven switch through normal commands. Assert source checkpoint linkage, preserved user prompt, explicit failure handling and the resumed native thread at return.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Canonical source and coverage | 1 | `mixed_thread_coverage_matrix` |
| 2 — Strategy and context quality | 2 | `handoff_strategy_and_summary_fixture` |
| 3 — Fenced apply and recovery | 3 | `apply_handoff_restart_and_drift` |
| 4 — Rollback and fork lineage | 4 | `rollback_fork_and_parent_isolation` |
| 5 — Integrated manual and automatic switch | 5 | `manual_and_quota_switch_end_to_end` |

## Dependencies & Sequencing

- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Durable event store and checkpoints for transitions
- [D2-3](../../epic-D2/story-D2-3/D2-3-git-worktree-registry-and-turn-checkpoints.md) — Workspace checkpoints and guarded fork/rollback
- [D3-2](../story-D3-2/D3-2-subscription-cli-and-acp-driver-adapters.md) — Resume, native fork/rollback and handoff capabilities
- [D3-4](../story-D3-4/D3-4-ordered-provider-chains-and-automatic-quota-failover.md) — Switch-intent and attempt-ownership contract

Pin transfer schema and pure coverage resolver against D3-4, then wire canonical source acquisition, injection, finalization and rollback/fork. Validate via an end-to-end scripted cycle.

## Risks & Mitigations

- A resumed provider can unknowingly retain old rolled-back context. Invalidate relevant coverage and use a fresh provider thread unless native rollback is verified.
- Summaries can omit workflow constraints or disclose data. Generate from bounded canonical inputs, use provenance, enforce authorized destination scope, and fail explicitly on required data gaps.
