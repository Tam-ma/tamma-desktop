# Story D8-3: Multi-Forge PR Review, CI, and Merge Connector

Status: drafted

## User Story

As a **reviewer shipping stacked changes**,  
I want to watch PRs, triage CI and merge with reviewed head guards,  
So that the reviewed stack lands in order under project policy.

## Priority

P0 — Required for governed forge workflows

## Scope

Forge adapters and associations, Review actions and guides, CI tail and rerun, Guarded readiness, Stack merge recovery.

## Architectural Context

The forge owns check and review facts. The daemon binds external effects to the reviewed commit and policy decision. [Connector architecture](../../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Acceptance Criteria

1. **Forge adapters and associations.** GitHub, GitLab, Gitea/Forgejo and Bitbucket expose negotiated features. Link/unlink and watch/unwatch persist across restart with one refresh schedule per watched resource.

2. **Review actions and guides.** Inline post, reply and resolve use native IDs and reviewed anchors. Guides retain evidence and become stale when head or base changes.

3. **CI tail and rerun.** Log readers receive ordered bounded chunks and reset markers. A rerun targets the selected supported job and retains previous attempts.

4. **Guarded readiness.** Draft, conflict, required checks, review policy, dependency or head mismatch prevents merge. Server guards expectedHeadSha and unsupported guards disable managed merge.

5. **Stack merge recovery.** Root-first merging refreshes and retargets each child, pauses for conflicts/restack and resumes after a partial completion without repeating merged legs.

## Technical Notes

Treat provider readiness as an expiring observation. Permit merge only with a provider-enforced expected head and refreshed evidence.

## Dependencies

- [D8-1](../story-D8-1/D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) — Connector SDK, OAuth Keychain Vault, and Sync Cache
- [D8-2](../story-D8-2/D8-2-local-source-control-worktrees-and-branch-stacks.md) — Local Source Control, Worktrees, and Branch Stacks
- [D4](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md) — typed document lifecycle and Action Catalog

## Estimated Effort

12–16 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
