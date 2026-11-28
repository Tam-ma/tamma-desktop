# Story D3-4: Ordered Provider Chains and Automatic Quota Failover

Status: drafted

## User Story

As a **developer running unattended workflows on several subscriptions**,  
I want the next eligible account selected when the current one exhausts quota or repeatedly fails,  
So that my workflow can continue safely and later use its preferred account again.

## Priority

P0 — Role-based failover is a signature multi-account execution path

## Scope

Ordered account and model selection per role/phase, circuit/admission policy, coordinated automatic/manual switch intent, and failover diagnostics.

## Architectural Context

The run coordinator integrates D3-5's portable/native handoff and D3-6 budget reservations. External work stays fenced by attempt generation. [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Acceptance Criteria

1. **Deterministic precedence, per-task priority, compatible model tiers, and configurable switching policies.** Project, task type, role, phase and default chains resolve in documented order with user-configured provider/model priority lists, role allow/deny filters (e.g., excluding a model from coding tasks), **Compatible Model Tiers**, and per-task switching policies (`auto_within_tier` | `auto_any_in_chain` | `ask_before_switch` | `pin_never_switch`, preemptive threshold %, and `auto_return_on_recovery` toggle) so failover never silently drops to an incompatible model tier or violates task rules. Eligible accounts on the same driver stay distinct. Invalid duplicate or unknown entries receive structured configuration errors.

2. **Quota and error triggers.** An applicable weekly/session quota block switches immediately. Sustained classified transient errors trip configurable cooldown. One transient error or operator cancellation causes no automatic rotation.

3. **One active attempt.** Simultaneous quota signal and user switch produce one transition from the same generation. A replacement dispatch starts only after predecessor quiescence and checkpoint/transfer readiness. Stale callbacks have no mutation effect.

4. **Exhaustion and re-entry.** If no eligible entry remains, suspend with reasons and next useful time when known. Verified quota reset or allowed recovery trial readmits the primary only at a safe boundary without preempting a healthy attempt.

5. **Audit and policy controls.** Replay explains chain revision, failure, exclusions and selected account. A forbidden action stays denied through fallback and a budget-blocked candidate cannot start.

6. **ToS-safe official-harness and cross-provider guard.** Every subscription account runs strictly through its official CLI/SDK/ACP harness (no OAuth token extraction or header spoofing). Automatic quota-exhaustion failover rotates **across distinct provider vendors** (or from a subscription to an explicit BYOK/API key account) and refuses by default to auto-rotate across multiple consumer accounts of the *same* vendor (matching T3 Code's ToS anti-ban policy). Separate Work/Personal accounts on the same vendor are selected via explicit project pinning or explicit user-initiated manual switch.

## Technical Notes

A chain edit applies at the next selection episode. Defaults are configurable. Capture effective policy and chain revision in the decision evidence.

## Dependencies

- [D3-1](../story-D3-1/D3-1-multi-account-provider-instance-registry-and-isolation.md) — Current provider instance and credential generations
- [D3-2](../story-D3-2/D3-2-subscription-cli-and-acp-driver-adapters.md) — Normalized capabilities/outcomes and cancellation
- [D3-3](../story-D3-3/D3-3-live-quota-window-probing-and-reset-credits.md) — Quota freshness and reset observations
- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Workflow generation fencing and durable intents

## Estimated Effort

7–9 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
