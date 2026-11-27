# Epic D3: Multi-Account Subscriptions, Provider Drivers, Quota Tracking, and Auto-Failover

Status: drafted  
Release: v0.5 Subscriptions, Workflows & Desktop Alpha

## Overview

Developers configure named accounts independently of provider integrations. The daemon selects an eligible account from an ordered role/phase chain. Quota observations explain why candidates are blocked or stale. One canonical app conversation owns workflow checkpoints and reconciles native provider threads across switches. [Product specification](../../spec/PRODUCT-SPEC.md) · [System design](../../architecture/SYSTEM-DESIGN.md) · [Provider architecture](../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Design Principles

- Credentials, helper processes, session state, and usage belong to a provider instance. Configuration cannot silently fall back to ambient credentials.
- Adapters describe capabilities and normalize failures at the integration boundary. Quiet probes leave sign-in and paid turn creation to explicit actions.
- One coordinator fences attempts and arbitrates routing, handoff and spending admission. Commands and causal failover decisions remain replayable.
- Use confirmed quota blocks and make stale observations and unknown outcomes visible. Credit redemption requires explicit intent.
- Preserve actual charges, estimated charges, and imputed subscription value as distinct ledger categories.

## Scope & Release Demonstration

Register two accounts on one driver and one account on a second driver. A scripted weekly quota exhaustion switches at a reconciled checkpoint, and a later verified reset enables the first account at a safe boundary. The resumed native thread receives only missed work where coverage permits. Show a hard API budget veto, one idempotent explicit credit redemption, and an all-candidates-unavailable suspension with an actionable reason.

## Stories

| Story | Title | Plan | Priority | Status | Est. Effort |
|---|---|---|---|---|---|
| D3-1 | [Multi-Account Provider Instance Registry and Isolation](./story-D3-1/D3-1-multi-account-provider-instance-registry-and-isolation.md) | [Implementation plan](./story-D3-1/implementation-plan.md) | P0 | drafted | 7–9 days |
| D3-2 | [Subscription CLI and ACP Driver Adapters](./story-D3-2/D3-2-subscription-cli-and-acp-driver-adapters.md) | [Implementation plan](./story-D3-2/implementation-plan.md) | P0 | drafted | 12–16 days |
| D3-3 | [Live Quota Window Probing and Reset Credits](./story-D3-3/D3-3-live-quota-window-probing-and-reset-credits.md) | [Implementation plan](./story-D3-3/implementation-plan.md) | P0 | drafted | 7–9 days |
| D3-4 | [Ordered Provider Chains and Automatic Quota Failover](./story-D3-4/D3-4-ordered-provider-chains-and-automatic-quota-failover.md) | [Implementation plan](./story-D3-4/implementation-plan.md) | P0 | drafted | 7–9 days |
| D3-5 | [Mid-Run Provider Switching and Context Handoff](./story-D3-5/D3-5-mid-run-provider-switching-and-context-handoff.md) | [Implementation plan](./story-D3-5/implementation-plan.md) | P0 | drafted | 9–12 days |
| D3-6 | [Local Cost, Budget Monitor, and Spending Guards](./story-D3-6/D3-6-local-cost-budget-monitor-and-spending-guards.md) | [Implementation plan](./story-D3-6/implementation-plan.md) | P1 | drafted | 7–9 days |

## Dependencies & Sequencing

- D2-1/2 provide command receipts, projection storage and subscriptions. D2-3 provides checkpoint and lineage identities. D2-5 provides the optional supervised JS adapter path.
- D3-1 pins account and lease identity for D3-2, which publishes the capability and normalized error contracts D3-3 and D3-4 consume. Develop D3-4 against scripted transfer and budget ports. Close auto-switch acceptance only with D3-5's real handoff and D3-6's budget admission wired.
- D4 supplies role/phase assignments and governance policy. D5 consumes quota, chain, and cost projections. Fixtures cover supported driver shims without requiring paid accounts in CI.
