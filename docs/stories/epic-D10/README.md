# Epic D10: Interactive Reading Room & Multi-User Isolated Decision Server (Lawh Integration)

Status: in-planning

## Overview

Agents publish self-contained HTML into a local Reading Room or an isolated hosted workspace. Readers review artifacts, discuss sections and record attributable decisions. The daemon binds eligible decisions to typed workflow gates and receives durable event updates.

[Architecture](../../architecture/READING-ROOM-AND-DECISION-SERVER.md) · [System design](../../architecture/SYSTEM-DESIGN.md) · [Product specification](../../spec/PRODUCT-SPEC.md) · [Sprint status](../../sprint-status.yaml)

## Design Principles

- A workspace is the tenant boundary for identity, authorization, storage, search and live traffic.
- Untrusted HTML runs in an opaque-origin reader. Trusted Tamma controls own decisions and comments.
- Local publishing and review work offline. Hosted workspaces and external Lawh sync require explicit destination selection.
- Workflow progression uses verified, revision-bound human decisions and current daemon policy.

## Scope & Release Demonstration

Offline, render a typed Design and bind one decision to a waiting ADL workflow. Record a decision, restart the daemon and verify one resume in Task View and the paired Mobile Companion. In hosted mode create two workspaces with matching slugs, search terms and files. Pair one agent to each, publish and resolve a two-decider question, exercise reconnect and revocation, and verify that storage, search, content URLs and live hints remain isolated. Connect a disposable Lawh copy and verify project mapping and unlink. Attach the browser-engine and tenant isolation evidence before enabling hosted workspaces.

## Stories

| Story | Title | Plan | Priority | Status | Est. Effort |
|---|---|---|---|---|---|
| D10-1 | [Multi-Tenant Reading Room Isolation and Storage](./story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md) | [Implementation plan](./story-D10-1/implementation-plan.md) | P0 | drafted | 10–14 days |
| D10-2 | [Opaque-Origin Sandbox, Bridge, and Media Viewer](./story-D10-2/D10-2-opaque-origin-sandbox-bridge-and-media-viewer.md) | [Implementation plan](./story-D10-2/implementation-plan.md) | P0 | drafted | 8–11 days |
| D10-3 | [Structured Decisions, Agreement, and Anchored Comments](./story-D10-3/D10-3-structured-decisions-agreement-and-anchored-comments.md) | [Implementation plan](./story-D10-3/implementation-plan.md) | P0 | drafted | 8–11 days |
| D10-4 | [Local tammad Reading Room and 17 Document HTML Publishers](./story-D10-4/D10-4-local-tammad-reading-room-and-17-doc-html-publishers.md) | [Implementation plan](./story-D10-4/implementation-plan.md) | P0 | drafted | 10–14 days |
| D10-5 | [Multi-User Agent Connect, Live Events, and Tamma Bridge](./story-D10-5/D10-5-multi-user-agent-connect-live-events-and-tamma-bridge.md) | [Implementation plan](./story-D10-5/implementation-plan.md) | P1 | drafted | 10–14 days |
| D10-6 | [Cross-Tenant Isolation and Hostile Sandbox Security Suite](./story-D10-6/D10-6-cross-tenant-isolation-and-hostile-sandbox-security-suite.md) | [Implementation plan](./story-D10-6/implementation-plan.md) | P0 | drafted | 8–12 days |

## Dependencies & Sequencing

D2 supplies daemon durability, D4 supplies document schemas and bookmarks, D5/D6 supply Task View and accessibility, D7 supplies paired transport, D8 supplies the connector vault, and D9 supplies resident thread wakeups.

Settle D10-1's scopes before D10-2 and D10-3 integrate. Those two contracts feed D10-4, and D10-5 adds pairing, live delivery and external Lawh. Build D10-6 fixtures alongside the contracts and gate both release tracks on their applicable checks.
