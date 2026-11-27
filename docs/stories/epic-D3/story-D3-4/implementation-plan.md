# Implementation Plan — Story D3-4: Ordered Provider Chains and Automatic Quota Failover

## Scope & Deliverable

Implement ordered account chains, deterministic eligibility, and a durable failover coordinator linked to handoff, checkpoint and budget ports. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D3-4](./D3-4-ordered-provider-chains-and-automatic-quota-failover.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Design Decisions

- **D1 — Specific chain wins.** Resolve project role+phase → project role → global role+phase → global role → global default. Preserve configured order and reject invalid duplicates at update.
- **D2 — Only classified failures trigger rotation.** Verified applicable hard quota errors trigger immediately. A proposed default of three consecutive transient failures within five minutes opens a circuit. A verified success clears the streak. Auth failure disables the account until setup. User cancel and global governance denials stop rotation.
- **D3 — Cooldown and durable ownership.** Commit transition intent and fences before starting a replacement. After a reset/cooldown use fresh evidence when available, or permit one fenced recovery trial under policy when quiet probing is unsupported. Provider error incidents stay in force until verified recovery or the permitted trial.

## Implementation Steps

1. **Implement `crates/tamma-providers/src/chains/config.rs`** (AC1). Store ordered entries under CAS chain revision, validate instance/model reference and required capability keys, and resolve one selected chain per episode.

2. **Implement `chains/eligibility.rs`** (AC2). Use window/model-scoped evidence, retain hard-block incidents separately from stale bars, track transient streak and cooldown, and check auth, capability and budget admission.

3. **Implement `chains/coordinator.rs`** (AC3). Use a DCB compare-and-append on the attempt, fence old operations, persist selection intent, reconcile external effects, and request checkpoint-linked handoff and budget authorization before admitting a replacement.

4. **Implement `chains/recovery.rs`** (AC4). Publish wait state and schedule bounded re-evaluation, coalesce refresh and timer triggers, and distinguish allowed half-open requests from verified recovery.

5. **Wire DCB and UI/CLI read projections** (AC5). Commit sanitized decision evidence and causal attempt IDs, propagate policy-wide denial to the coordinator, and integrate the budget and handoff ports through normal dispatch.

## Data & Schemas

`ProviderChain { scope, role?, phase?, revision, entries[] }` with each entry listing `instanceId, modelId, capabilities[]`. `SelectionEpisode { workflowId, generation, chainRevision, priorAttempt?, reason, exclusions[], nextEligibleAt?, selected?, attemptFence }`. Track incidents scoped to instance plus model/window when applicable, including evidence sequence and timestamps.

## Events

Emit `PROVIDER_FAILOVER.SELECT.REQUESTED`, `PROVIDER_FAILOVER.SWITCH.SUCCEEDED/FAILED`, `PROVIDER_FAILOVER.CHAIN.EXHAUSTED`, and `PROVIDER_FAILOVER.CIRCUIT.RECOVERED` with workflowId, relevant provider instance IDs, chain revision, normalized reason, checkpoint and transfer IDs when present.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`chain_precedence_and_account_identity` (AC1).** Exercise precedence combinations, config edits between decisions, duplicate entries, and two accounts under one driver.
- **`quota_and_error_trigger_matrix` (AC2).** Use fake time with full and stale observations, model-scoped exceptions, three transient errors, success reset, and cancellation.
- **`competing_switch_and_late_callback` (AC3).** Race switch causes, inject delayed callback and incomplete predecessor effect, and assert one live successor after confirmed reconciliation.
- **`chain_exhausted_then_reset` (AC4).** Exhaust all candidates, cross an unverified reset, ingest fresh confirmation, and assert no interruption of an in-flight backup.
- **`failover_audit_projection_and_policy` (AC5).** Replay a scripted exhausted-primary run, compare live and rebuilt traces, and verify cap and governance vetoes before launch.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Deterministic precedence and ordering | 1 | `chain_precedence_and_account_identity` |
| 2 — Quota and error triggers | 2 | `quota_and_error_trigger_matrix` |
| 3 — One active attempt | 3 | `competing_switch_and_late_callback` |
| 4 — Exhaustion and re-entry | 4 | `chain_exhausted_then_reset` |
| 5 — Audit and policy controls | 5 | `failover_audit_projection_and_policy` |

## Dependencies & Sequencing

- [D3-1](../story-D3-1/D3-1-multi-account-provider-instance-registry-and-isolation.md) — Current provider instance and credential generations
- [D3-2](../story-D3-2/D3-2-subscription-cli-and-acp-driver-adapters.md) — Normalized capabilities/outcomes and cancellation
- [D3-3](../story-D3-3/D3-3-live-quota-window-probing-and-reset-credits.md) — Quota freshness and reset observations
- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Workflow generation fencing and durable intents

Develop policy/resolver and coordinator against scripted handoff and budget ports. Integrate D3-5 and D3-6 before enabling automatic failover in production.

## Risks & Mitigations

- Optimistic re-entry can cause a tight retry loop. Use one fenced half-open attempt, fresh observation preference and bounded cooldown.
- Automatic rotation after an unknown effect can duplicate a charge or change. Require reconciliation before starting a replacement workflow mutation.
