# Epic D8: Local Source Control, Forges, and Full Issue Tracker Connectors

Status: in-planning

## Overview

One local daemon coordinates system Git, multi-account forge and tracker effects, native tracker graphs and bidirectional publication through the typed document lifecycle. [Product specification](../../spec/PRODUCT-SPEC.md) · [System design](../../architecture/SYSTEM-DESIGN.md) · [Connector architecture](../../architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

## Design Principles

- Bind accounts and authorize mutations at the daemon. Credentials stay in the OS vault.
- Keep query paths local and report sync freshness on each resource.
- Preserve native identities, relationships and capabilities across providers.
- Use the accepted repository revision as the publication source and retain remote edits as reviewable proposals.

## Scope & Release Demonstration

Use two accounts on the same host and create a stack from a local unpublished parent. Link its PRs, receive a check update, rerun a selected job, and resume an interrupted stack merge after verifying the current head. Navigate a cached Linear initiative, milestone and parent issue offline, then publish an approved design and review a conflicting remote revision after reconnect. Exercise a native GitHub Projects v2 field update and a Jira sprint and transition against discovered metadata.

## Stories

| Story | Title | Plan | Priority | Status | Est. Effort |
|---|---|---|---|---|---|
| D8-1 | [Connector SDK, OAuth Keychain Vault, and Sync Cache](./story-D8-1/D8-1-connector-sdk-oauth-keychain-vault-and-sync-cache.md) | [Implementation plan](./story-D8-1/implementation-plan.md) | P0 | drafted | 8–10 days |
| D8-2 | [Local Source Control, Worktrees, and Branch Stacks](./story-D8-2/D8-2-local-source-control-worktrees-and-branch-stacks.md) | [Implementation plan](./story-D8-2/implementation-plan.md) | P0 | drafted | 7–9 days |
| D8-3 | [Multi-Forge PR Review, CI, and Merge Connector](./story-D8-3/D8-3-multi-forge-pr-review-ci-and-merge-connector.md) | [Implementation plan](./story-D8-3/implementation-plan.md) | P0 | drafted | 12–16 days |
| D8-4 | [Full Linear Connector, Projects, Milestones, Epics, and Docs](./story-D8-4/D8-4-full-linear-connector-projects-milestones-epics-and-docs.md) | [Implementation plan](./story-D8-4/implementation-plan.md) | P0 | drafted | 12–16 days |
| D8-5 | [Full GitHub Projects v2 and Jira Connectors](./story-D8-5/D8-5-full-github-projects-v2-and-jira-connectors.md) | [Implementation plan](./story-D8-5/implementation-plan.md) | P1 | drafted | 10–14 days |
| D8-6 | [Source Control and Tracker Sync UI and Doc Publishing](./story-D8-6/D8-6-source-control-and-tracker-sync-ui-and-doc-publishing.md) | [Implementation plan](./story-D8-6/implementation-plan.md) | P1 | drafted | 10–14 days |

## Dependencies & Sequencing

- D2 supplies the daemon, SQLite event store and system Git substrate. D4 supplies approved document revisions and the Action Catalog.
- Start D8-1 with shared contracts. D8-2 defines stack intent for D8-3. D8-4 and D8-5 build native tracker adapters against D8-1 independently.
- D8-6 consumes all adapter contracts and uses D5 and D7 for desktop and mobile presentation. Close release verification with lost-response recovery, offline latency and concurrent document-edit fixtures.
