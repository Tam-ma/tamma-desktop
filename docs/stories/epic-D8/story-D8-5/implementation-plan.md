# Implementation Plan — Story D8-5: Full GitHub Projects v2 and Jira Connectors

## Scope & Deliverable

Deliver gitHub Issues graph, Projects v2 fields, Jira planning, Jira transitions and evidence, Scoped delta discovery through the daemon's normal command and subscription entry points. The target source paths describe the planned workspace.

## Pre-Reading

- [Story D8-5](./D8-5-full-github-projects-v2-and-jira-connectors.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Design Decisions

- **D1.** Model project membership separately from issue identity.
- **D2.** Discover field schemas in each Jira context and validate mutability against the current issue.
- **D3.** Maintain independent repair cursors for topology, work items and planning fields.

## Implementation Steps

1. **GitHub Issues graph** (AC1). Implement `crates/tamma-connectors/src/github_tracker/issues.rs`. Discover repository capabilities, normalize relationship IDs and map native issue mutations under binding scope.

2. **Projects v2 fields** (AC2). Implement `crates/tamma-connectors/src/github_tracker/projects.rs`. Discover project field types and options. Scope updates to project/item/field IDs and preserve opaque extensions.

3. **Jira planning** (AC3). Implement `crates/tamma-connectors/src/jira/planning.rs`. Use Cloud REST and Agile adapters with metadata-driven field matching and provenance for project/board identity.

4. **Jira transitions and evidence** (AC4). Implement `crates/tamma-connectors/src/jira/issues.rs`. Discover transitions on demand, validate required input and persist provider detail for lossless reads.

5. **Scoped delta discovery** (AC5). Implement `crates/tamma-connectors/src/tracker_repair.rs`. Use scoped repository/project inventories and Jira updated-time JQL with overlapping windows, tombstones and rotation.

## Data & Schemas

`ProjectFieldValue { projectId, itemId, fieldId, valueKind, value }`, `JiraFieldContext { siteId, projectId, issueTypeId, fieldId }`, `TransitionIntent { issueId, transitionId, expectedStatus, fields }`. Preserve native payloads for unknown fields.

## Events

Emit `TRACKER.METADATA.CHANGED`, `TRACKER.MUTATION.SETTLED` with scoped identity, correlation ID and generation or observation where applicable. Keep credentials and raw private artifacts outside the event envelope. Projection replay suppresses remote effects.

## TDD Test Plan

Write each fixture against its acceptance contract first. Exercise both the normal daemon entry point and applicable isolated seams.

- **`github_issue_hierarchy_and_milestones` (AC1).** Test reparenting, milestone removal and two repos with equal issue numbers.
- **`github_project_typed_fields` (AC2).** Exercise one issue in two projects, unset values, draft items and unknown field types.
- **`jira_epic_sprint_field_context` (AC3).** Use two contexts with different field IDs and preserve points and sprint history during updates.
- **`jira_transition_and_adf_roundtrip` (AC4).** Remove a transition between preview and dispatch, and verify unsupported ADF blocks survive unrelated mutation.
- **`tracker_permission_and_gap_repair` (AC5).** Inject missing events, partial pages and access revocation across two organizations.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — GitHub Issues graph | 1 | `github_issue_hierarchy_and_milestones` |
| 2 — Projects v2 fields | 2 | `github_project_typed_fields` |
| 3 — Jira planning | 3 | `jira_epic_sprint_field_context` |
| 4 — Jira transitions and evidence | 4 | `jira_transition_and_adf_roundtrip` |
| 5 — Scoped delta discovery | 5 | `tracker_permission_and_gap_repair` |

## Dependencies & Sequencing

- [D8-1](../story-D8-1/D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) — Connector SDK, OAuth Keychain Vault, and Sync Cache

Build field discovery before write surfaces. Exercise repair after both adapter projections are wired.

## Risks & Mitigations

- A renamed field can retain its ID or change shape. Revalidate discovered schema before writes.
- A permission change can look like deletion. Only tombstone from authoritative observations.
