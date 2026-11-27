# Story D8-5: Full GitHub Projects v2 and Jira Connectors

Status: drafted

## User Story

As a **delivery lead**,  
I want to manage work across GitHub Projects v2 and Jira,  
So that tracker-native planning and workflow semantics survive synchronization.

## Priority

P1 — Expands native tracker coverage

## Scope

GitHub Issues graph, Projects v2 fields, Jira planning, Jira transitions and evidence, Scoped delta discovery.

## Architectural Context

Provider-specific metadata determines available operations and preserves native semantics. [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Acceptance Criteria

1. **GitHub Issues graph.** Repository issues, sub-issues and milestones retain ordered edges, lifecycle and scoped ownership through reads, writes and repair.

2. **Projects v2 fields.** Issue and draft items, memberships, iteration, number, text, date and single-select values preserve native IDs and unrelated values.

3. **Jira planning.** Project and board discovery resolves native epic parents, subtasks, sprints and context-specific story-point fields.

4. **Jira transitions and evidence.** Transition availability and required fields are resolved per issue. ADF, typed links, comments and attachments retain native content.

5. **Scoped delta discovery.** Both adapters repair missed events and report denied or unsupported surfaces with fresh capability snapshots.

## Technical Notes

Keep GitHub item IDs distinct from content IDs. Resolve Jira custom fields and transition inputs from their current context.

## Dependencies

- [D8-1](../story-D8-1/D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) — Connector SDK, OAuth Keychain Vault, and Sync Cache

## Estimated Effort

10–14 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
