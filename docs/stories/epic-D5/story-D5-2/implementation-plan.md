# Implementation Plan — Story D5-2: Multi-Project Sidebar, Scratch & Workflow Inbox

## Scope & Deliverable

Deliver the daemon projections/RPCs and React surfaces for multi-project navigation, durable scratch workspaces and recoverable promotion, the exact ten-state Workflow Inbox, pin/snooze/settle/archive actions, pending-decision badges and shared rendered-event read watermarks. Include lightweight summary subscriptions, virtualized/keyboard-accessible UI and real cross-surface/restart/crash tests.

## Pre-Reading

- `docs/stories/epic-D5/story-D5-2/D5-2-multi-project-sidebar-scratch-and-workflow-inbox.md` — acceptance criteria and canonical state-pill definitions.
- `docs/spec/PRODUCT-SPEC.md` — sidebar/scratch/inbox product surface and switching/latency budgets.
- D2 projects/worktrees/scratch storage, DCB cursor sync and command receipts.
- D4-3 workflow phases/runs and D4-5 pending-decision/Task View projections.
- D1-4 inbox filters/output and D5-3 selection/unread-render handshake needs.
- D7 Mobile inbox projection needs and existing workspace React state/routing/test conventions.

## Design Decisions

- **D1 — Four independent axes drive the inbox.** `executionState`, organization flags (`pinned`, `snoozedUntil`, `settled`, `archived`), pending-decision projection and read watermark remain separate. One pure resolver derives the ten-state display/filter pill using explicit precedence.
- **D2 — Decision/failure/active visibility outranks snooze.** Suggested precedence is archived → decision → failed → paused → running → queued → waiting → settled → snoozed → completed for a single display pill, while filters expose underlying flags. Snoozed active work retains its live badge/status even if its primary pill reflects execution.
- **D3 — Pinned is ordering, not state.** Pin order is local-principal metadata and stable across pages; decision priority and updated time provide deterministic subsequent ordering.
- **D4 — Watermark means focused and rendered.** Canvas calls `workflow.read.advance` only after visibility/focus and render commit for a contiguous sequence; explicit mark-read supports accessible list action. Shared local-principal high-water monotonically advances across CLI/Desktop/Mobile.
- **D5 — Scratch promotion is an operation journal with staging and verification.** SQLite records intent/project target/mapping; filesystem copy uses daemon-owned staging and content hashes. Final project/workflow mapping commit occurs only after verification; source cleanup is a later reversible-policy step, never part of an uncertain crash window.
- **D6 — Settle/archive never erase.** Settle closes terminal inbox attention and applies worktree retention policy; archive hides settled inactive items. DCB/documents/Git/PR history remains queryable and unarchive restores presentation only.
- **D7 — Summary streams are partitioned.** Sidebar/inbox subscribe to compact summary deltas; active canvas opens transcript/document/diff streams separately. Snapshot fallback rebuilds list state without duplicating IDs/cursors.

## Implementation Steps

1. **Define project/sidebar/inbox contracts.** Add project metadata/icon/accent/pin order, scratch descriptors, summary DTOs, exact ten-state enum/resolver, organization actions, decision badges, watermark and filter/page schemas shared with CLI/Mobile.
2. **Implement project registration/preferences.** Canonicalize/validate local Git paths, register daemon project and default worktree policy, support bounded local icon blobs/fallbacks, pin/reorder, active-summary subscriptions and safe unregister preconditions without source deletion.
3. **Build sidebar UI.** Implement grouped/pinned/reorderable projects, fallback icons, active/decision/unread indicators, loading/empty/error states, keyboard/F6 navigation, accessible names/counts and summary reconnect handling. Lazy-load only visible summaries.
4. **Implement scratch storage/workflows.** Add daemon scratch directory/lifecycle and local intent anchor, project-less Chat/files/attachments/provider execution through normal services, restart recovery and list/reopen/delete-retention policies with explicit data-deletion confirmation where applicable.
5. **Implement scratch promotion journal.** Add new/existing project target selection, collision/type/space/worktree preflight, staged copy/content hash verification, Git init/register where requested, recoverable project/workflow mapping event and original-scratch lineage. Preserve uncommitted state and defer source deletion until verified policy cleanup.
6. **Implement inbox projection/resolver.** Project workflow phase/terminal state, pin/snooze/settle/archive, pending decisions, unread and last user-visible activity. Implement exact pill precedence, unknown-state diagnostics, stable filters/sort/pages and lightweight deltas.
7. **Implement organization commands.** Add receipted pin/reorder/snooze/unsnooze/settle/archive/unarchive with precondition checks and cross-surface events. Keep snooze orthogonal to execution, enforce terminal/no-decision settle and inactive/settled archive, and apply declared worktree retention separately.
8. **Integrate decision badges and quick navigation.** Subscribe to D4-5 pending decision projection, severity/floor priority and exact remaining counts; link to canvas decision card without marking resolved/read implicitly. Handle races/conflicts via fresh snapshots.
9. **Implement read watermark RPC/UI behavior.** Store monotonic local-principal/workflow high-water with event-kind policy; advance from focused rendered canvas or explicit mark-read, synchronize all surfaces, exclude replay/background receives and preserve independent decision badges.
10. **Build virtualized inbox/filter/actions UI.** Add ten state pills/filters, search/project/decision/unread filters, decision/unread badges, pin/snooze/settle/archive menus, accessible action names/state explanations, focus/selection restoration and optimistic display only when safely reconciled by receipt.
11. **Run performance and E2E verification.** Execute frontend/Rust/workspace checks, pure resolver/projection tests, real daemon/SQLite/Git/scratch promotion crash tests, cross-surface decision/watermark races, large-list virtualization/keyboard tests and cached-switch/event-render latency benchmarks.

## Data/Schemas

```text
projects {
  project_id TEXT PRIMARY KEY, canonical_path TEXT UNIQUE, display_name TEXT,
  icon_blob_sha256 BLOB NULL, accent_color TEXT NULL,
  registered_at TEXT, unregistered_at TEXT NULL
}

project_preferences {
  local_principal_id TEXT, project_id TEXT, pinned INTEGER, pin_order INTEGER NULL,
  sidebar_collapsed INTEGER, PRIMARY KEY(local_principal_id, project_id)
}

workflow_inbox_projection {
  workflow_id TEXT PRIMARY KEY, project_id TEXT NULL, scratch INTEGER,
  execution_state TEXT, title TEXT, issue_id TEXT NULL,
  pinned INTEGER, pin_order INTEGER NULL, snoozed_until TEXT NULL,
  settled_at TEXT NULL, archived_at TEXT NULL,
  pending_decision_count INTEGER, highest_decision_severity TEXT NULL,
  read_high_water_seq INTEGER, latest_user_visible_seq INTEGER,
  updated_at TEXT, raw_phase TEXT
}

workflow_read_watermarks {
  local_principal_id TEXT, workflow_id TEXT, high_water_seq INTEGER,
  last_surface TEXT, last_rendered_at TEXT,
  PRIMARY KEY(local_principal_id, workflow_id)
}

scratch_promotions {
  promotion_id TEXT PRIMARY KEY, workflow_id TEXT UNIQUE, command_id TEXT UNIQUE,
  target_project_id TEXT NULL, target_path TEXT, target_worktree_id TEXT NULL,
  source_manifest_sha256 BLOB, state TEXT CHECK(preflight|staged|verified|committed|failed|cleaned_up),
  error_code TEXT NULL, created_at TEXT, completed_at TEXT NULL
}
```

Unread counts derive from user-visible events with `seq > high_water_seq`; pending decisions are a separate query/count. Scratch uses the same workflow IDs before/after promotion. Project icons are size/type-capped content-addressed blobs.

## Events

- `PROJECT.REGISTERED|UNREGISTERED|ICON_UPDATED|PINNED|REORDERED` — safe project ID/display metadata, no secrets.
- `SCRATCH.CREATED|OPENED|PROMOTION_STARTED|PROMOTED|PROMOTION_FAILED|CLEANED_UP` — workflow/promotion/target/manifest hash and recovery state.
- Existing `WORKFLOW.*` events supply execution state; inbox organization emits `INBOX.PINNED|SNOOZED|UNSNOOZED|SETTLED|ARCHIVED|UNARCHIVED`.
- `WORKFLOW.READ_WATERMARK.ADVANCED` — workflow/old/new seq/surface, no event body.
- Existing `DECISION.REQUESTED|RESOLVED|ESCALATED|CONFLICTED` update badges; no duplicate inbox-only decision events.
- `INBOX.SNAPSHOT.RESYNCED` is client telemetry/projection metadata, not a new domain history stream.

## TDD Test Plan

- **Pure state resolver exhaustive tests** — exact ten states, all execution/organization combinations, decision/failure/active-under-snooze precedence, unknown phase, pinned orthogonality and stable filter behavior.
- **Project registration/sidebar tests** — canonical/symlink/duplicate/missing/non-Git paths, local icon size/type/fallback, pin/reorder persistence, safe unregister active-work denial/no source deletion and summary reconnect.
- **Scratch durability tests** — project-less files/chat/attachments/intent/provider/decisions, daemon/app restart, normal governance and no unintended project path.
- **Promotion integration/crash matrix** — new/existing project, target collisions/untracked changes/space failure, Git init/worktree, file hashes/uncommitted preservation, workflow/chat/document/decision/cost identity, kill at preflight/stage/verify/commit/cleanup and retry without duplicates/loss.
- **Organization command tests** — pin/reorder, snooze times/unsnooze/no-pause, settle terminal/no-pending precondition, archive settled inactive only, unarchive, worktree retention and original receipt across retry.
- **Decision badge race tests** — multiple decisions/severity, resolution from CLI/Desktop/Orchestrator, escalation/conflict/restart and exact actual pending counts independent of read state.
- **Watermark tests** — background receive no advance, focused contiguous render advance, explicit mark-read, out-of-order/snapshot gap, shared CLI/Desktop convergence, replay no effect, new events unread and decision badge remains.
- **Inbox UI accessibility/virtualization** — ten filters/search/project/unread/decision, stable pages/order, keyboard/F6/action menus/focus restore, accessible state/count labels and thousands of rows without selection jumps.
- **Performance/E2E** — <100 ms cached switch, ≤50 ms p95 summary commit-to-render, summary-only subscriptions, no transcript/diff/PTY stream for closed workflows and standard three-OS checks.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — persistent safe multi-project sidebar | Steps 2–3 | Registration/icon/pin/unregister/no-delete tests |
| 2 — lightweight current summaries | Steps 3, 6 | Subscription partition/reconnect/performance tests |
| 3 — durable first-class scratch | Step 4 | Scratch restart/chat/files/decision integration |
| 4 — identity-preserving promotion | Step 5 | Collision/uncommitted/crash/retry/hash/identity matrix |
| 5 — exact ten-state resolver | Steps 1, 6 | Exhaustive pure resolver/precedence/unknown tests |
| 6 — receipted non-destructive organization | Step 7 | Pin/snooze/settle/archive precondition/receipt tests |
| 7 — authoritative decision badges | Step 8 | Multi-decision/cross-surface race/restart tests |
| 8 — actual-viewing watermarks | Step 9 | Focus/render/background/replay/shared-surface tests |
| 9 — fast accessible navigation | Steps 3, 10–11 | Virtualization/keyboard/F6/latency benchmarks |
| 10 — real cross-surface/restart safety | Step 11 | Packaged daemon/UI E2E and standard quality checks |

## Risks & Mitigations

- **Overloaded status hides an active decision because an item is snoozed.** Mitigation: independent axes, explicit precedence, persistent decision badge and exhaustive combination tests.
- **Opening a workflow clears its decision badge.** Mitigation: read watermark and decision resolution are separate projections/commands; test opening/mark-read without responding.
- **Promotion loses uncommitted scratch files in a crash.** Mitigation: staged copy/hash verification, recoverable journal, source cleanup only after commit/verification and crash-at-every-step tests.
- **Background subscriptions falsely mark everything read.** Mitigation: focused/rendered RPC handshake and explicit mark-read only; background/replay negative tests.
- **Summary clients accidentally subscribe to heavy streams.** Mitigation: separate RPC topics/capabilities and network/subscription assertions in performance tests.
- **Project removal deletes source code.** Mitigation: unregister-only application service with separate explicitly governed destructive operations, active-work preconditions and no-delete tests.
- **Virtualization breaks keyboard/focus or stable ordering.** Mitigation: stable IDs/cursors/order keys, focus restoration by ID and large-list keyboard E2E.
