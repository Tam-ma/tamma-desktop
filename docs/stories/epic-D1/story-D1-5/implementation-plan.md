# Implementation Plan — Story D1-5: Bidirectional CLI↔Desktop Live Handoff

## Scope & Deliverable

Deliver daemon-owned attachments and a fenced control lease, atomic CLI↔Desktop handoff with readiness acknowledgement, both launch directions, observer/detach semantics, and validated `tamma://` routing through one Desktop instance. The result is a live view switch over the same workflow, not session export/reconstruction. Cross-process tests must prove identity, sequence, lineage, provider, worktree, and decision continuity under races and failures.

## Pre-Reading

- `docs/stories/epic-D1/story-D1-5/D1-5-bidirectional-cli-desktop-live-handoff.md` — acceptance criteria and boundaries.
- `docs/design/CLI-MODE-AND-HANDOFF-DESIGN.md` §7–§10 — attachment/control model, deep links, RPC, and security.
- D1-1 cursor/receipt implementation and D1-2 attach/decision UI.
- D5-1 Tauri single-instance/protocol registration and D5-3 workflow canvas/composer readiness.
- D2 session sequence/snapshot and lease/fencing primitives; D3 provider native-thread continuity model.
- D7 remote attachment/pairing trust requirements to avoid designing a local-only bypass into shared RPCs.

## Design Decisions

- **D1 — Execution is independent of attachment and lease.** Providers/workflows use durable run IDs and checkpoints. Attachments and steering leases are control-plane records; losing either cannot cancel execution.
- **D2 — Many observers, one steering lease.** Composer/steer requests require the current attachment ID and fencing token. Decision responses use decision revision + command receipt instead, allowing the first valid authorized response to win even if it comes from an observer.
- **D3 — Handoff commits only after target readiness.** `requested → target_attached → ready → completed` transfers the lease in one store transaction. Failure/timeout/source cancel enters `failed|expired|cancelled` and leaves the old generation valid.
- **D4 — Readiness is semantic, not a process spawn acknowledgment.** Desktop/TUI must have rendered a coherent workflow snapshot, current pending decisions, and connection state. Lazy diff/preview/PTY streams need not be open.
- **D5 — Source chooses observer or detach, never workflow stop.** `/desktop` and `tamma desktop --attach` support a detach option; default observer behavior keeps synchronized read-only state visible. Closing any client unsubscribes its streams.
- **D6 — OS launch uses direct argv and trusted application identity.** Desktop single-instance routing and terminal launch integrations accept structured IDs, never shell-built commands or secrets. CLI locates the signed Desktop installation through the native integration rather than executing a URL-provided binary.
- **D7 — Deep links are route requests, not commands.** External `new` links prefill and require confirmation. Existing workflow/inbox links only navigate after same-user daemon validation. Pairing links require a live daemon-issued pairing session.
- **D8 — Sequence continuity uses the standard sync contract.** Target starts from source-provided cursor as an optimization, but daemon validates it; gaps return snapshot + current cursor. Source events arriving during launch remain in the canonical stream and need no special transfer buffer.

## Implementation Steps

1. **Add attachment and lease contracts/migrations.** Define attachment, handoff, control-lease generation/fencing token, expiry/heartbeat, and readiness DTOs. Add daemon tables/projections and enforce unique current steering lease per workflow.
2. **Implement attach/detach and stream synchronization.** Add `session.attach`, heartbeat, detach, snapshot/replay, current pending-decision loading, and reconnect identity. Ensure one workflow can serve many lightweight observers with partitioned subscriptions.
3. **Implement the handoff state machine.** Add receipted request, target attach, ready ack, complete/fail/cancel/expire, fencing-token validation, timeout, and daemon-restart cleanup. Persist transition events and original receipts idempotently.
4. **Implement CLI commands.** Add `/desktop`, `tamma desktop --workflow/--attach`, detach option, and `tamma start --attach --take-control`. Render requested/waiting/ready/completed/failed states and preserve TUI control on failure. Exit standalone launch failures with the correct typed code.
5. **Implement Desktop launch/focus and readiness.** Use D5-1 single-instance IPC to route workflow/inbox requests, restore/create the window, load the D5-3 workflow view, and call ready only after its first coherent render. Keep large inspector streams lazy.
6. **Implement Desktop → terminal.** Add **Open in terminal** with configured terminal integration, direct argv, workflow-ID validation, TUI readiness, and Desktop observer transition. Handle no-terminal/launch-denied/cancelled states without altering workflow execution.
7. **Implement deep-link registration and parser.** Register `tamma://` per OS, forward subsequent launches to the running instance, enforce URL/parameter length and closed schemas, canonicalize route IDs, and implement new/workflow/inbox/pair navigation with external-input confirmation.
8. **Implement new-workflow prefill staging.** Resolve registered repo/issue/catalog/provider IDs, bounded prompt text or authenticated blob reference, requested autonomy, and source label into a Composer draft. Do not submit until user confirmation and normal workflow start/policy validation.
9. **Add conflict/recovery handling.** Test duplicate handoff commands, competing lease generations, stale ack, target/source disconnect, daemon restart, decision races, cursor gaps, and expired deep links. Every terminal state must leave a discoverable valid attachment/lease or no controller with execution still safe.
10. **Run real cross-process verification.** Package and launch all three processes on macOS, Windows, Linux; exercise both directions during streaming, paused and approval states, close/reopen surfaces, provider failover, and repeated handoffs. Measure post-attach event-to-render p95 and compare final DCB/worktree/provider/PR snapshots.

## Data/Schemas

```text
SessionAttachment {
  attachmentId, clientInstanceId, clientKind: cli|desktop|mobile,
  workflowId, connectedAt, lastHeartbeatAt, lastSeenSeq,
  capabilities: string[], state: attached|ready|detached
}

ControlLease {
  workflowId, attachmentId, generation: uint64,
  fencingToken: uint64, acquiredAt, expiresAt?, state: active|released|expired
}

SessionHandoff {
  handoffId, commandId, workflowId, sourceAttachmentId,
  targetKind, targetAttachmentId?, requestedSeq,
  state: requested|target_attached|ready|completed|failed|expired|cancelled,
  reason?, createdAt, completedAt?
}

NewDeepLink {
  repo?, issue?, workflow?, prompt?, promptBlobRef?,
  provider?, autonomy?: integer, source?
}
```

Lease generation and fencing token are monotonic per workflow. Handoff uniqueness includes its command ID; only one nonterminal handoff may target a workflow control transfer at a time. Attachment records can be reaped after disconnect, while handoff/decision audit events remain durable.

## Events

- `SESSION.ATTACHED|READY|DETACHED|HEARTBEAT_EXPIRED` — attachment/client/workflow/cursor metadata.
- `SESSION.HANDOFF.REQUESTED|TARGET_ATTACHED|READY|COMPLETED|FAILED|CANCELLED|EXPIRED` — handoff ID, source/target kind, generation and reason.
- `SESSION.CONTROL.ACQUIRED|RELEASED|REJECTED_STALE` — fencing generation, no user prompt payload.
- `DESKTOP.ROUTE.REQUESTED|ACKNOWLEDGED|FAILED` — validated route kind and workflow/decision ID.
- `DEEPLINK.RECEIVED|VALIDATED|REJECTED|OPENED` — route and rejection category, never full prompt/query string.
- Existing `WORKFLOW.*`, `DOCUMENT.*`, `DECISION.*`, `PROVIDER.*`, `GIT.*`, and `CHAT.*` events remain the single execution history; handoff must not synthesize duplicates.

## TDD Test Plan

- **State-machine unit tests** — every legal/illegal handoff transition, timeout/cancel, repeated command, stale ready, competing request, lease fencing, heartbeat expiry, and restart recovery.
- **Attachment/cursor tests** — attach from live/old/unknown cursor, snapshot fallback, multiple observers, partitioned unsubscribe, detached reconnect, and no workflow/provider/worktree creation.
- **CLI parser/view tests** — `/desktop`, workflow/attach/detach/take-control flags, waiting/failure output, observer input rejection, standalone exit codes, and no workflow stop on close.
- **Deep-link table tests** — every valid route and parameter, Unicode/double encoding, unknown/oversized values, path/command injection, credential-like query, invalid provider/autonomy, blob authorization, external confirmation, and single-instance forwarding.
- **Launch security tests** — workflow IDs with shell metacharacters cannot alter argv; no secret in process command line; trusted installation/terminal allowlist; failed launches leave source control intact.
- **Two-client decision race** — controller and observer submit simultaneously; first completion wins, retries return same receipt/conflict, all surfaces converge on one decision event.
- **Streaming zero-loss test** — emit ordered provider/tool/document/CI events throughout repeated CLI→Desktop→CLI transfers; assert exact persisted sequence once and contiguous target rendering after allowed snapshot compaction.
- **Identity snapshot comparison** — before/after each direction compare workflow ID/generation, issue/correlation/document lineage, worktree path/HEAD, provider native thread handles, pending decision IDs/revisions, bookmarks, budgets, and final PR.
- **Fault matrix** — source disconnect before ack, target crash before/after ready, daemon restart, stale target, terminal unavailable, Desktop uninstalled, protocol handler failure, and provider failover mid-handoff.
- **Cross-OS packaged E2E/performance** — real CLI/Desktop/daemon on macOS/Windows/Linux, warm/cold focus, 50 ms p95 post-attach local event-to-render, and clean process/window close without orphan clients or duplicate daemon.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — shared workflow attachments | Steps 1–2 | Multi-observer attach/cursor identity tests |
| 2 — CLI→Desktop atomic handoff | Steps 3–5 | Ready/lease transition and launch-failure integration |
| 3 — Desktop→terminal handoff | Step 6 | Real terminal/TUI readiness E2E |
| 4 — observer/detach semantics | Steps 2–6 | Lease authorization, decision, close-survival tests |
| 5 — zero event/turn/state loss | Steps 2–3, 10 | Streaming sequence and before/after identity snapshots |
| 6 — race/failure recovery | Steps 3, 9 | Fencing, duplicate, restart, crash and conflict matrix |
| 7 — validated deep links | Steps 7–8 | Route/parser/single-instance/confirmation tests |
| 8 — no deep-link execution/secret channel | Steps 6–8 | Injection, size, credential and authorization corpus |
| 9 — useful launch failure | Steps 4–6 | Unavailable Desktop/terminal/protocol tests |
| 10 — real cross-OS continuity | Step 10 | Packaged three-process E2E and latency audit |

## Risks & Mitigations

- **A target is considered ready before pending decisions render.** Mitigation: semantic readiness contract and E2E assertions for visible decision ID/revision before lease commit.
- **Two surfaces steer concurrently and corrupt turn intent.** Mitigation: one fenced steering lease, stale-token rejection, and clear observer UI; decisions use their separate revisioned concurrency model.
- **Handoff implementation duplicates provider turns.** Mitigation: no execution calls in attachment/handoff services and identity/provider-call count assertions under repeated transfers.
- **Terminal or URL input enables command injection.** Mitigation: closed ID validation, direct argv, no shell string construction, trusted installation resolution, and adversarial tests.
- **Deep link unexpectedly starts autonomous work.** Mitigation: `new` opens a confirmation draft only; workflow start uses normal daemon policy after user submission.
- **Daemon restart strands a lease.** Mitigation: lease expiry/generation recovery independent of durable workflow state and explicit reconnect tests.
- **E2E tests rely on UI sleeps and become flaky.** Mitigation: wait on daemon handoff states/readiness and rendered semantic locators, not fixed delays; capture attachment/cursor diagnostics on failure.
