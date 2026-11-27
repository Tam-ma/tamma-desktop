# Story D8-4: Full Linear Connector, Projects, Milestones, Epics, and Docs

Status: drafted

## User Story

As a **Linear workspace owner**,  
I want to read and write the native planning graph from Tamma,  
So that workflows preserve the structure my team uses.

## Priority

P0 — First-class tracker integration

## Scope

Workspace topology, Issue hierarchy and fields, Relations and evidence, Project Documents, Live delta and webhook sync.

## Architectural Context

Provider-native identities anchor the workspace graph and document publication targets. [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Acceptance Criteria

1. **Workspace topology.** Workspace, teams, initiatives, project memberships, milestones and cycles hydrate with native IDs and scoped write capabilities.

2. **Issue hierarchy and fields.** Parent epics and sub-issues round trip with priorities 0–4, native workflow states and scoped/grouped labels.

3. **Relations and evidence.** Directional blocks/blockedBy, relatesTo and duplicate semantics survive reads and writes. Comments and attachments stay bound to the issue and account.

4. **Project Documents.** Project Document CRUD exposes title, body, assigned project, version observation and archive/delete state to the publication service.

5. **Live delta and webhook sync.** Verified relay or tunnel delivers issue and document changes. Missed events and uncovered types converge through scoped repair.

## Technical Notes

Keep GraphQL operation documents and response fixtures versioned. Prefer bounded per-entity streams over nested fan-out.

## Dependencies

- [D8-1](../story-D8-1/D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) — Connector SDK, OAuth Keychain Vault, and Sync Cache

## Estimated Effort

12–16 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
