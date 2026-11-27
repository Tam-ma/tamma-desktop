# Story D3-3: Live Quota Window Probing and Reset Credits

Status: drafted

## User Story

As a **developer monitoring subscribed accounts**,  
I want fresh and attributable quota windows, visible reset times, and explicit reset-credit redemption,  
So that I know which account can run and can deliberately redeem the right credit.

## Priority

P0 — Accurate quota data drives candidate eligibility and the cost/quota UI

## Scope

Quiet probe coordinator, usage projection and merges, reset-credit operations, cliproxy source ingestion, freshness semantics, and account mapping.

## Architectural Context

Use t3code's quota types with device-local metadata for account generation, last trusted sample and source ordering. [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Acceptance Criteria

1. **Window data and scopes.** Ingest session, weekly and monthly windows with stable IDs, used percentages and reset times. Reject invalid numbers and scope eligibility by provider/model where present. Report an explicit zero-spend cap.

2. **Freshness and sparse updates.** Partial windows merge by ID. Empty full snapshots clear bars. Probe failure retains same-generation last-good readings as stale. Unsupported/re-auth clears active readings and older samples cannot overwrite newer ones.

3. **Non-intrusive poll scheduler.** One in-flight quiet probe per account/source respects global cap, timeout, backoff and provider Retry-After. The scheduler refreshes near known resets without assuming new capacity or launching sessions.

4. **cliproxy ingestion and attribution.** Hub reports keep accounts separate by source/account including different base paths on one origin. Only an explicit verified binding can affect a local instance's eligibility.

5. **Explicit and durable reset redemption.** Only an authorized command redeems a selected displayed credit. Retry of the same command returns the original result. A competing request or uncertain timeout cannot redeem twice.

6. **Universal all-provider usage & limits coverage (zero limitation).** Every configured provider and account — including Claude, Codex, Antigravity, Kimi Code, GLM Agent, Cursor, Gemini CLI, OpenCode, Pi, OpenRouter, direct API keys, custom proxies, and local Ollama/LM Studio — produces normalized usage/limit windows via the 3-tier pipeline (`upstream_probe` → `passive_telemetry` from HTTP/ACP headers & turn token/429 extraction → user-configured `local_plan_limit` rolling caps). Provenance (`Live` / `Observed` / `Local Plan`) is explicitly tagged and never conflated; `unsupported` on Tier 1 falls back cleanly to Tier 2/Tier 3 rather than hiding the account.

7. **Pooled capacity, burn-rate ETA, and historical usage analytics.** Compute per-account burn rate and exhaustion ETA alongside `resetsAt` countdowns, aggregate pooled remaining capacity across multi-account groups and role chains, and expose 7d/30d historical usage queries by provider, account, model, project, and workflow for Desktop, CLI (`tamma accounts --usage`), and Mobile widgets.

## Technical Notes

No probe represents unknown capacity. Expired reset timestamps schedule validation. A scheduled refresh cannot silently redeem credits.

## Dependencies

- [D3-1](../story-D3-1/D3-1-multi-account-provider-instance-registry-and-isolation.md) — Credential generation and source ownership
- [D3-2](../story-D3-2/D3-2-subscription-cli-and-acp-driver-adapters.md) — Quiet probe and quota-limit interfaces
- [D2-2](../../epic-D2/story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Idempotent observations, projection persistence and receipts

## Estimated Effort

7–9 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
