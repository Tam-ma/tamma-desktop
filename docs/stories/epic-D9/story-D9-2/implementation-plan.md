# Implementation Plan — Story D9-2: Orchestrator Multi-Provider Delegation and Panels

## Scope & Deliverable

The D4 resident `orc` uses a scoped `tamma-mcp` command surface over D9-1 and the D3 registry, quota observations, chains, handoff and spend guards. D4 retains ownership of document decisions. Planned source locations are `crates/tamma-workflows/src/delegation.rs`, `crates/tammad/src/orchestrator_tools.rs`.

## Pre-Reading

- [Story D9-2](./D9-2-orchestrator-multi-provider-delegation-and-panels.md)
- [Master system design and ADR-D7](../../../architecture/SYSTEM-DESIGN.md#adr-d7-local-direct-execution-agent-runtime-replacing-saas-ci-runner-dispatch)
- [Thread and config architecture](../../../architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)
- [Local event sourcing and workflow execution](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)
- [Provider contracts and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Design Decisions

- Separate discovery visibility from eligibility to launch. Recheck eligibility at the writer before dispatch.
- Pin review membership policy, subject and rubric for each panel. Preserve independent member evidence in the unified review.

## Implementation Steps

1. **Complete capability discovery** (AC1). orc_capability_inventory

2. **Role-chain delegation** (AC2). delegate_role_admission

3. **Independent review panels** (AC3). panel_family_independence

4. **Mid-run quota failover** (AC4). delegate_failover_checkpoint

## Data & Schemas

`CapabilitySnapshot { registry_generation, accounts[], cursor }`. Account views carry typed observation freshness, per-model scope and availability. `DelegationIntent` pins parent generation, selection episode, context source and isolation. `Panel` pins subject digest, policy, family slots and child IDs. Attempts carry D3 handoff and provider coverage references.

## Events

Record `THREAD.DELEGATION.ADMITTED`, `PANEL.MEMBERSHIP.COMMITTED` and `PANEL.REVIEW.SETTLED`. Reuse `PROVIDER.QUOTA.EXHAUSTED` and `THREAD.PROVIDER.SWITCHED` with cooldown/reset, cause and source/target IDs. Private data stays in scoped artifacts.

## TDD Test Plan

Write fixtures against the acceptance contract and exercise the normal daemon entry point alongside isolated reducers or adapters.

- **`Read D3 projected observations and model catalog as one scoped snapshot. Return remaining percentage from verified observations, including timestamps, model scope and reset. Preserve unknown, stale and unsupported distinctions and advertise change subscriptions. Keep visibility independent of launch permission.` (AC1).** Mix same-driver accounts and different drivers with stale, missing, scoped and exhausted windows. Assert full inventory and reason codes, filter behavior, and no credential or native session leakage.
- **`Resolve pinned role/phase chain, options, project allowlist, auth, model compatibility, live quota, budget and machine/role/account limits. Reserve admission and child intent with generation checks. Wait mode uses D9-1 subscriptions for completion or intervention. Emit selection explanations and reuse scoped launch/handoff commands.` (AC2).** Race two clients for the last account slot, change chain mid-selection and test explicit exhausted target, model mismatch, scoped fork, queue pressure and retry.
- **`Use a canonical family mapping across aliases and accounts. Reserve distinct family slots under policy and pass a read-only subject with sealed rubric. Keep reviewer output isolated until aggregation. Record membership and policy, validate each Review, retain dissent and blocking findings. Replacement attempts preserve independence or surface `ReviewUndecidable`.` (AC3).** Give two account aliases of one family, a quota-failing member and a stale review revision. Assert distinct families, provenance, stable aggregation and no acceptance when required evidence is missing.
- **`Apply D3 scoped cooldown, stop and fence previous attempt, reconcile uncertain effects, retain checkpoint and synthesize handoff with document lineage, turn diff, checklist and remaining criteria. Resume only on valid destination admission and context authorization. Suspend with reasons if the chain is exhausted. Preserve review panel constraints during reselection.` (AC4).** Exhaust weekly quota during a child edit and crash before next dispatch. Check unchanged thread identity, Git continuity, one active writer, correct handoff coverage and wakeup, plus explicit suspension when all targets are ineligible.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Complete capability discovery | 1 | `Read D3 projected observations and model catalog as one scoped snapshot. Return remaining percentage from verified observations, including timestamps, model scope and reset. Preserve unknown, stale and unsupported distinctions and advertise change subscriptions. Keep visibility independent of launch permission.` |
| 2 — Role-chain delegation | 2 | `Resolve pinned role/phase chain, options, project allowlist, auth, model compatibility, live quota, budget and machine/role/account limits. Reserve admission and child intent with generation checks. Wait mode uses D9-1 subscriptions for completion or intervention. Emit selection explanations and reuse scoped launch/handoff commands.` |
| 3 — Independent review panels | 3 | `Use a canonical family mapping across aliases and accounts. Reserve distinct family slots under policy and pass a read-only subject with sealed rubric. Keep reviewer output isolated until aggregation. Record membership and policy, validate each Review, retain dissent and blocking findings. Replacement attempts preserve independence or surface `ReviewUndecidable`.` |
| 4 — Mid-run quota failover | 4 | `Apply D3 scoped cooldown, stop and fence previous attempt, reconcile uncertain effects, retain checkpoint and synthesize handoff with document lineage, turn diff, checklist and remaining criteria. Resume only on valid destination admission and context authorization. Suspend with reasons if the chain is exhausted. Preserve review panel constraints during reselection.` |

## Dependencies & Sequencing

- [D9-1 thread runtime](../story-D9-1/D9-1-thread-subthread-tree-runtime-and-context-transfer.md)
- [D3 provider registry, usage and failover](../../epic-D3/README.md)
- [D4 DocumentLifecycle](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

Integrate discovery first, then admission and failover before enabling panels in DocumentLifecycle.

## Risks & Mitigations

- Quota observations can lag admission. Recheck observation generation and limits at reservation and record hard provider failures.
- Two accounts may alias the same model family. Normalize family identity before slot allocation and reject unverifiable independence.
