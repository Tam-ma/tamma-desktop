# Implementation Plan — Story D10-2: Opaque-Origin Sandbox, Bridge, and Media Viewer

## Scope & Deliverable

Start after D10-1 fixes manifest and grant scope. Native WebView parity is required for D10-4.

## Pre-Reading

- [Story D10-2](./D10-2-opaque-origin-sandbox-bridge-and-media-viewer.md)
- [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)
- [System design](../../../architecture/SYSTEM-DESIGN.md)

## Design Decisions

- Use separate app/content origins and both sandbox layers. Set restrictive CSP, no-store, fetch-destination handling and platform navigation controls.
- Render in a viewer frame with static script and tighter CSP. Bind parent identity, use bounded bitmaps or sandbox-local SVG blobs and respect media opt-outs.

## Implementation Steps

1. **Isolated frame** (AC1). Use separate app/content origins and both sandbox layers. Set restrictive CSP, no-store, fetch-destination handling and platform navigation controls.

2. **Version grant** (AC2). Sign canonical coordinates and expiry, verify current grant and parent in the tenant writer, and resolve normalized path against the version manifest.

3. **Bridge and locale** (AC3). Bind messages to frame window and navigation generation. Validate sizes and types, render outline as text, and gate media/link dialogs with focus and user activation.

4. **Media viewer** (AC4). Render in a viewer frame with static script and tighter CSP. Bind parent identity, use bounded bitmaps or sandbox-local SVG blobs and respect media opt-outs.

## Data & Schemas

`ContentGrant{tenantId, projectId, versionId, grantEpoch, expiry, keyEpoch, audience}; BridgeEnvelope{kind, frameGeneration, payload}; MediaItem{kind, versionPath or bounded bitmap/SVG}.`

## Events

Reader navigation, bridge and viewer state are transient. Content grant issuance and revocation use scoped audit metadata. Include tenant and applicable project coordinates on durable records. Keep raw credentials and artifact contents out of logs.

## TDD Test Plan

Exercise each contract through the normal route, IPC command or browser entry point with disposable fixtures.

- **`opaque_origin_contract` (AC1).** Exercise direct open, frame navigation and trusted UI access on three engines and the supported native WebViews.
- **`signed_version_scope` (AC2).** Use fake time and mutate tenant, project, version, expiry and path. Revoke access while a page is open and retry a media range.
- **`bridge_allowlist` (AC3).** Send forged and oversized messages, swap frame generation and switch four locale/theme combinations. Verify shell actions still require trusted controls.
- **`viewer_input_and_focus` (AC4).** Check keyboard, pinch/wheel, RTL arrows and Escape. Inject active SVG and a sibling-frame message, including WebKit bitmap and blob coverage.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Isolated frame | 1 | `opaque_origin_contract` |
| 2 — Version grant | 2 | `signed_version_scope` |
| 3 — Bridge and locale | 3 | `bridge_allowlist` |
| 4 — Media viewer | 4 | `viewer_input_and_focus` |

## Dependencies & Sequencing

- [Epic D6](../../epic-D6/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)

Start after D10-1 fixes manifest and grant scope. Native WebView parity is required for D10-4.

## Risks & Mitigations

- Browser policy differs by engine. Record WebRTC/DNS residuals and block native rollout where mandatory containment checks fail.
