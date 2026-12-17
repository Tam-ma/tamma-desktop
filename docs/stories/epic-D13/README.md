# Epic D13: Model-First Routing & Reliable Model Discovery

**Status:** drafted  
**Owner:** providers & desktop settings (`tamma-providers`, `tammad`, `apps/desktop`)  
**Documents:** [Product specification](../../spec/MODEL-ROUTING.md) · [Architecture & design](../../architecture/MODEL-ROUTING.md) · [Multi-account providers & failover](../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Overview

Replace flat per-role `(account, model)` lists with three short lists:

1. **Role model order** — models only per role.
2. **Native company & provider account order** — accounts ordered inside each native company and inside each multi-account third-party provider.
3. **Third-party provider order** — providers that serve other companies' models, ordered by provider.

The app discovers verified models per account, derives bounded `ProviderChain`s, wires them into `ProviderHub` with durable policies and clean migration, and updates runtime failover, model sizing, context checks, and reviewer independence. Discovery is **P0** and builds first.

## Build Order & PR Split (Strictly Topological)

- **PR A — Discovery (P0):** `D13-1` → `D13-2` → `D13-3`
  Canonical model identity, reliable per-driver verified discovery with fixtures (including Cursor & Gemini, with zero dependency on PR B), and 5-minute refresh scheduler with unified 6h TTL and 5m/15m/60m failure backoff.
- **PR B — Routing, Hub Wiring, Failover & UI:** `D13-4` → `D13-5` → `D13-6` → `D13-7`
  Pure data shape / bounded resolver / verified pre-fill, Hub persistence / migration / flat-ranking writers / IPC & governance (including unattended setup), real Hub model-first failover / recovered-sibling scoping / model sizing / context checks / canonical reviewer independence, and Desktop Svelte UI.

## Stories

| Story | Title | PR | Priority | Status |
|---|---|---|---|---|
| D13-1 | [Canonical Model Identity & Normalization Table](story-D13-1/D13-1-canonical-model-identity.md) | PR A | P0 | drafted |
| D13-2 | [Reliable Per-Driver Model Discovery & Fixtures](story-D13-2/D13-2-per-driver-model-discovery.md) | PR A | P0 | drafted |
| D13-3 | [Scheduled Catalog Refresh & Discovery Failure Visibility](story-D13-3/D13-3-scheduled-refresh-and-failure-visibility.md) | PR A | P0 | drafted |
| D13-4 | [Model Routing Data Shape, Pure Resolver & Pre-Fill](story-D13-4/D13-4-model-routing-resolver-and-prefill.md) | PR B | P0 | drafted |
| D13-5 | [Hub Wiring, Legacy Chain Migration, Flat-Ranking Writers & IPC/Governance](story-D13-5/D13-5-hub-wiring-migration-and-ipc.md) | PR B | P0 | drafted |
| D13-6 | [Runtime Model-First Failover, Context Checks, Model Sizing & Canonical Reviewer Independence](story-D13-6/D13-6-runtime-failover-and-reviewer-independence.md) | PR B | P0 | drafted |
| D13-7 | [Desktop Settings UI for Model Routing](story-D13-7/D13-7-desktop-settings-ui.md) | PR B | P0 | drafted |

## Dependencies

- Builds on [Epic D3](../epic-D3/README.md) (`ProviderHub`, `chains.rs`, `roles.rs`, `suggestions.rs`, `pricing.rs`, `hub/model_size.rs`, and `drivers/*`).
- Every story depends only on earlier stories in the table above.
- Open design choices await owner confirmation in Lawh before implementation begins (see [Architecture §10](../../architecture/MODEL-ROUTING.md#10-open-design-choices-for-owner-decision-lawh)).
