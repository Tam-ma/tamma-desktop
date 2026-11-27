# Epic D4: Single-Machine Workflows, Typed Work Documents & Resident Orchestrator

## Overview

Epic D4 delivers Tamma's autonomous development drivetrain as a native, single-machine runtime. It replaces scattered JSON formats and one-off approval loops with 17 typed work documents, one deterministic quality lifecycle, composable ADL workflows, a resident Orchestrator agent, daemon-enforced autonomy governance, and durable scheduling.

The runtime is local but not isolated conceptually: versioned document/event fixtures preserve wire parity with Tamma SaaS while `tammad`, SQLite WAL, Git worktrees, and the user's own multi-account subscriptions replace PostgreSQL, Elsa Server, tenant infrastructure, and cloud billing. No Docker or external database is required.

## Design principles

- **Static vocabulary, dynamic composition.** Document types, domain rules, lifecycle states, outcomes, and actions are closed and drift-tested. Workflow ordering, review composition, policies, and schedules are runtime configuration.
- **Issues are anchors, not documents.** Every document carries `issueId` and correlation lineage. Code remains in Git; build/test/gates validate code, and a typed `Review` evaluates its diff.
- **One lifecycle, written once.** Produce → validate → deterministic repair ring → single/panel `Review` → bounded revise → orchestrator-routed accept applies to every document family.
- **The accept gate always routes through the Orchestrator.** Higher autonomy permits more orchestrator decisions; it never skips the acceptance actor or hard guardrails.
- **Resumable by construction.** Durable bookmarks and latest-state re-entry make restart normal operation, not a special recovery script. Terminal unhandleable outcomes escalate with full lineage.
- **The Orchestrator is resident, not a per-turn function.** One long-lived local agent has governed tools over projects, Git, events, documents, workflows, quotas, costs, and acceptance rules. It routes and decides; workflows execute.
- **Chat is the front door; Task View is the inbox.** Conversation can initiate/inspect/steer work, while concrete decisions remain revisioned suspended-workflow tasks with first-completion-wins semantics.
- **Autonomy is a dial with a floor.** Integer levels `70–100` and per-document overrides govern routing. The exhaustive Action Catalog and always-escalate classes remain effective at `100`.
- **Scheduling is honest about delivery.** A SQLite ledger provides at-most-once scheduled invocation; missed/crashed triggers are visible and may be explicitly run now, never claimed as exactly-once execution.

## Stories

| Story | Title | Priority | Status | Est. Effort |
|---|---|---|---|---|
| D4-1 | [Local Typed Work Documents Registry & Validators](./story-D4-1/D4-1-local-typed-work-documents-registry-and-validators.md) | P0 | drafted | 7–9 days |
| D4-2 | [Universal Document Lifecycle Engine & Bookmarks](./story-D4-2/D4-2-universal-document-lifecycle-engine-and-bookmarks.md) | P0 | drafted | 8–10 days |
| D4-3 | [Local ADL Autonomous Workflow Catalog](./story-D4-3/D4-3-local-adl-autonomous-workflow-catalog.md) | P0 | drafted | 8–10 days |
| D4-4 | [Resident Local Orchestrator Agent & Toolset](./story-D4-4/D4-4-resident-local-orchestrator-agent-and-toolset.md) | P0 | drafted | 8–10 days |
| D4-5 | [Autonomy Dial, Task View & Action Governance](./story-D4-5/D4-5-autonomy-dial-task-view-and-action-governance.md) | P0 | drafted | 7–9 days |
| D4-6 | [Scheduled Workflows, Cron & Local Triggers](./story-D4-6/D4-6-scheduled-workflows-cron-and-local-triggers.md) | P1 | drafted | 5–7 days |

**Total estimated effort:** 43–55 days.

## Dependency flow

```text
D2 events / SQLite / Git / processes ──► D4-1 documents + lineage ──► D4-2 lifecycle
                                           │                             │
D3 providers / quotas / handoff ───────────┼─────────────────────────────┼──► D4-3 ADL catalog
                                           │                             │         │
                                           ▼                             ▼         ▼
                                        D4-5 governance ◄────────────► D4-4 resident Orchestrator
                                           │                             │         │
                                           └──────────────► D4-6 schedules/triggers
```

D4-1 and D4-2 must land before workflow migration. D4-4 and D4-5 share an acceptance-channel contract and should be developed against common fixtures. D4-3 consumes both; D4-6 starts only durable, resumable workflows and never implements a separate execution path.

## Epic-level acceptance evidence

1. All 17 document keys round-trip against SaaS-exported fixtures, valid examples pass, invalid examples return matching deterministic violation codes, and issue lineage remains queryable after restart.
2. Fault injection at every lifecycle transition yields either a resumable bookmark or one typed outcome with full lineage—never a restart from scratch or bare failed parse.
3. The ADL catalog can take an issue through research, planning, isolated TDD, CI/debug, diff review, acceptance, and governed PR/merge while respecting dry-run and worktree boundaries.
4. The resident Orchestrator survives daemon restart, handles Chat and workflow acceptance channels, uses only authorized tools/accounts, and never executes workflows directly.
5. Dial changes affect the next decision immediately; per-document overrides and action floors resolve deterministically, and competing Task View responses cannot double-resume a gate.
6. Cron/file/Git/webhook triggers create no duplicate scheduled invocation after retry/restart, expose missed runs, and support pause/resume/run-now without bypassing governance.
