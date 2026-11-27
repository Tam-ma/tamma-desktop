# Implementation Plan — Story D8-6: Source Control and Tracker Sync UI and Doc Publishing

## Scope & Deliverable

Deliver shared source-control views, Offline tracker views, Typed publication preview, Bidirectional conflict review, Recovery and governance through the daemon's normal command and subscription entry points. The target source paths describe the planned workspace.

## Pre-Reading

- [Story D8-6](./D8-6-source-control-and-tracker-sync-ui-and-doc-publishing.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Design Decisions

- **D1.** Use the same effect descriptors and policy decisions on both clients.
- **D2.** Treat the last common revision as the merge base for imported proposals.
- **D3.** Require review before in-place publication where providers lack CAS.

## Implementation Steps

1. **Shared source-control views** (AC1). Implement `crates/tamma-connectors/src/connector_views.rs`. Expose cursor-backed snapshots and redacted action descriptors to D5 and D7 clients. Reattach live views from committed cursors.

2. **Offline tracker views** (AC2). Implement `crates/tamma-connectors/src/tracker_views.rs`. Expose paged graph projections, outbox receipts and retry/status controls by binding. Preserve previous views on temporary throttling.

3. **Typed publication preview** (AC3). Implement `crates/tamma-connectors/src/publishing/render.rs`. Reuse D4 validation and render versioned Markdown, loss preview, provenance, redaction and stable managed-section delimiters.

4. **Bidirectional conflict review** (AC4). Implement `crates/tamma-connectors/src/publishing/conflicts.rs`. Persist the common revision and remote observation. Import typed proposals and support accept, republish and fork decisions. Require explicit consent for in-place writes without CAS.

5. **Recovery and governance** (AC5). Implement `crates/tamma-connectors/src/publishing/outbox.rs`. Bind publication to selected account, target, local accepted revision and remote observation. Reconcile correlation and digest after lost responses.

## Data & Schemas

`Publication { bindingId, documentId, targetId, commonRevision, renderedDigest, remoteObservation, operationId }`, `ImportProposal { baseRevision, remoteDigest, actor, validation, resolution }`. Use durable receipts and cursor subscriptions with freshness state.

## Events

Emit `PUBLICATION.REQUESTED`, `PUBLICATION.CONFLICT`, `PUBLICATION.SETTLED`, `DOCUMENT.IMPORT_PROPOSED` with scoped identity, correlation ID and generation or observation where applicable. Keep credentials and raw private artifacts outside the event envelope. Projection replay suppresses remote effects.

## TDD Test Plan

Write each fixture against its acceptance contract first. Exercise both the normal daemon entry point and applicable isolated seams.

- **`client_source_control_resume` (AC1).** Reconnect during rerun and after a head change and verify the same pending decision and stale guide in both clients.
- **`offline_tracker_scope_and_status` (AC2).** Disconnect with cached cross-project data, change binding and verify account separation and actionable recovery.
- **`publish_all_typed_documents` (AC3).** Run the registry fixture for each type and round-trip an issue description with human text and excluded sections.
- **`document_three_way_and_remote_delete` (AC4).** Inject simultaneous local and remote edits, unsupported formatting and remote deletion. Verify controlled resolution and canonical repo history.
- **`publish_retry_echo_and_policy` (AC5).** Kill after provider acknowledgment, replay webhook and revoke publication approval before the next queued effect.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Shared source-control views | 1 | `client_source_control_resume` |
| 2 — Offline tracker views | 2 | `offline_tracker_scope_and_status` |
| 3 — Typed publication preview | 3 | `publish_all_typed_documents` |
| 4 — Bidirectional conflict review | 4 | `document_three_way_and_remote_delete` |
| 5 — Recovery and governance | 5 | `publish_retry_echo_and_policy` |

## Dependencies & Sequencing

- [D8-2](../story-D8-2/D8-2-local-source-control-worktrees-and-branch-stacks.md) — Local Source Control, Worktrees, and Branch Stacks
- [D8-3](../story-D8-3/D8-3-multi-forge-pr-review-ci-and-merge-connector.md) — Multi-Forge PR Review, CI, and Merge Connector
- [D8-4](../story-D8-4/D8-4-full-linear-connector-projects-milestones-epics-and-docs.md) — Full Linear Connector, Projects, Milestones, Epics, and Docs
- [D8-5](../story-D8-5/D8-5-full-github-projects-v2-and-jira-connectors.md) — Full GitHub Projects v2 and Jira Connectors
- [D4](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md) — typed document lifecycle and Action Catalog
- [D5](../../../spec/PRODUCT-SPEC.md) — desktop workspace and inspector
- [D7](../../../architecture/MOBILE-REMOTE-AND-E2EE-RELAY.md) — authenticated mobile transport

Wire daemon projections into D5 and D7 first, then add publish preview, proposal acceptance and recovery.

## Risks & Mitigations

- A lossy remote edit may fail validation. Preserve its body as a draft with provenance.
- A remote writer can race before or after a request without CAS. Retain observed versions and expose uncertain delivery for review.
