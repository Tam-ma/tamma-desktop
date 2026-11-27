# Story D8-6: Source Control and Tracker Sync UI and Doc Publishing

Status: drafted

## User Story

As a **desktop and mobile user**,  
I want to operate source control and tracker sync and review document publications,  
So that my team sees approved specs and local canonical history stays intact.

## Priority

P1 — Completes the desktop and mobile workflow

## Scope

Shared source-control views, Offline tracker views, Typed publication preview, Bidirectional conflict review, Recovery and governance.

## Architectural Context

Clients consume shared daemon projections. The D4 validation and repository lifecycle own accepted revisions. [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Acceptance Criteria

1. **Shared source-control views.** Desktop and mobile show worktree state, stack graph, PR watch/readiness, inline threads, guides and attempt-scoped CI logs. Mutations pass through the same daemon policy.

2. **Offline tracker views.** Scoped search, project/issue navigation and hierarchy render from cache with freshness, sync and conflict status. Capability reasons explain unavailable actions.

3. **Typed publication preview.** All 17 typed document kinds produce deterministic preview and Linear Project Document mappings. Story specs use issue links or managed sections and preserve provider-owned text.

4. **Bidirectional conflict review.** Remote edits arrive as proposals. Concurrent changes show a three-way diff. Accept goes through validation and a repository revision, while existing canonical specs survive delete or conflict.

5. **Recovery and governance.** Publication retries use durable receipts, echo suppression and policy rechecks. An ambiguous or unauthorized write is surfaced with a recovery action.

## Technical Notes

Version the publication renderer independently from the source schema. Keep raw remote edits recoverable as proposals and report formatting loss in preview.

## Dependencies

- [D8-2](../story-D8-2/D8-2-local-source-control-worktrees-and-branch-stacks.md) — Local Source Control, Worktrees, and Branch Stacks
- [D8-3](../story-D8-3/D8-3-multi-forge-pr-review-ci-and-merge-connector.md) — Multi-Forge PR Review, CI, and Merge Connector
- [D8-4](../story-D8-4/D8-4-full-linear-connector-projects-milestones-epics-and-docs.md) — Full Linear Connector, Projects, Milestones, Epics, and Docs
- [D8-5](../story-D8-5/D8-5-full-github-projects-v2-and-jira-connectors.md) — Full GitHub Projects v2 and Jira Connectors
- [D4](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md) — typed document lifecycle and Action Catalog
- [D5](../../../spec/PRODUCT-SPEC.md) — desktop workspace and inspector
- [D7](../../../architecture/MOBILE-REMOTE-AND-E2EE-RELAY.md) — authenticated mobile transport

## Estimated Effort

10–14 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
