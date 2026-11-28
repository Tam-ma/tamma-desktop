# Story D9-2: Orchestrator Multi-Provider Delegation and Panels

Status: drafted

## User Story

As a **resident orchestrator**,  
I want to route specialist work across all configured local accounts,  
So that parallel reviews are independent and active work survives quota exhaustion.

## Priority

P0 — Required for the local orchestration runtime

## Scope

Complete capability discovery, Role-chain delegation, Independent review panels, Mid-run quota failover.

## Architectural Context

The D4 resident `orc` uses a scoped `tamma-mcp` command surface over D9-1 and the D3 registry, quota observations, chains, handoff and spend guards. D4 retains ownership of document decisions. [Thread and config architecture](../../../architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)

## Acceptance Criteria

1. **Complete capability discovery.** `orchestrator_capabilities(filter?)` enumerates every configured `ProviderInstanceId`, including disabled, cooling or unsupported instances. It exposes drivers, models, supported options, current session/weekly remaining, freshness and role eligibility without disclosing credentials.

2. **Role-chain delegation.** `delegate_task(role, task, target?, isolation, mode)` defaults async and uses a fresh scoped brief, with explicit `fork_from` for richer context. Omitted targets choose the highest-priority eligible account/model. Explicit targets honor admission and report denial without silently rerouting.

3. **Independent review panels.** A review stage runs two or three independent reviewer threads across distinct model families against the same pinned revision. Findings aggregate into a unified typed Review with provenance, and insufficient independence or evidence escalates deterministically.

4. **Mid-run quota failover.** Quota exhaustion and configured 429/5xx streaks switch the same thread to the next eligible account at a safe boundary via `ContextHandoff`. Parent and clients receive status. Manual reassignment uses the same pipeline.

5. **Proactive orchestrator limit awareness, `orc`-initiated switching, and automatic switch-back on recovery.** `orc` reads live 3-tier usage/limits (`Live`/`Observed`/`Local Plan`, `usedPercent`, `resetsAt`, burn-rate ETA, and user-classified Compatible Model Tiers) for every configured account and receives proactive threshold, exhaustion, and recovery wakeups (`PROVIDER.QUOTA.THRESHOLD`, `PROVIDER.QUOTA.EXHAUSTED`, `PROVIDER.QUOTA.RECOVERED`). `orc` can invoke the governed `thread_switch_provider(thread_id, target_provider_instance_id, target_model, reason)` tool to proactively switch any waiting/active sub-thread — or its own root thread — via `ContextHandoff` at a safe boundary, respecting Compatible Model Tiers, ToS-safe cross-provider rules, and user routing constraints (audited as `THREAD.PROVIDER.SWITCHED`). When a preferred primary provider/model recovers (verified post-reset probe), `orc` or chain policy automatically switches back at the next safe turn boundary (without preempting an in-flight turn), resuming the primary's preserved native `ProviderThread` with only a delta `ContextHandoff` of the missed turns.

## Technical Notes

‘All providers’ is the capability inventory. Actual delegation is limited by the current project, role, budget and account admission policy. [Implementation plan](./implementation-plan.md)

## Dependencies

- [D9-1 thread runtime](../story-D9-1/D9-1-thread-subthread-tree-runtime-and-context-transfer.md)
- [D3 provider registry, usage and failover](../../epic-D3/README.md)
- [D4 DocumentLifecycle](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Estimated Effort

8–11 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
