# Implementation Plan — Story D5-3: Four-Mode Central Canvas — Chat, Timeline, DAG & Documents

## Scope & Deliverable

Deliver the synchronized four-mode central canvas and rich Composer: resident-Orchestrator Chat, virtualized/filterable DCB Timeline with read-only sequence scrubber, typed workflow/Decomposition DAG Board, all-17 document lineage/viewer, and receipted send/queue/steer with bounded attachments and revisioned durable drafts. Integrate decisions, watermarks, handoff readiness, keyboard accessibility and large-history performance.

## Pre-Reading

- `docs/stories/epic-D5/story-D5-3/D5-3-four-mode-central-canvas-chat-timeline-dag-docs.md` — acceptance criteria and live/history/Composer distinctions.
- D5-2 selection/read watermarks/inbox and D5-1 secure WebView/native file brokering.
- D2 DCB sequence/snapshot/replay/blob contracts; D4-4 Chat/mailbox/context/receipts; D4-3 resolved DAG/turn checkpoints; D4-1/D4-2 all-type lineage; D4-5 decision commands.
- D1-5 attach/readiness/draft handoff needs and D5-4 document/turn diff route contract.
- Existing workspace React routing/state/virtualization/Markdown/editor/test dependencies confirmed in manifests before selecting implementations.

## Design Decisions

- **D1 — One `CanvasSelection` and one independent `ViewCursor`.** Selection holds workflow/mode/document/turn/decision IDs; `live | historical(seq)` controls projection. Live daemon execution and current committed sequence remain separate and visible while scrubbing.
- **D2 — Each mode is a projection adapter over common queries.** Chat uses `CHAT.*`; Timeline uses DCB; DAG uses resolved graph + Decomposition/Plan; Docs uses document lineage. They share IDs and selection but do not synthesize one another's domain state.
- **D3 — Historical reads use pinned upper sequence and effect-free projections.** Every mode query for a historical cursor uses the same pinned seq/snapshot; no decision/composer mutation is enabled against historical generations. Return Live obtains a fresh live snapshot/cursor.
- **D4 — Composer intent is explicit and generation-scoped.** Queue creates durable queued input; steer targets active turn generation and safe checkpoint; send while idle starts a new logical turn/workflow. Stop remains separate. UI reflects requested/acknowledged/applied/denied/unknown from receipts/events.
- **D5 — Drafts use compare-and-swap revisions and revision-checked clear.** Autosave sends base revision; conflicts preserve both local text and server draft with user-visible resolution. Successful send captures the sent revision and clears only if no newer edit exists.
- **D6 — Attachments are staged blobs with no execution authority.** Native file selection/paste/drag resolves explicit user-authorized reads; daemon validates size/type/count/hash and stores blobs. Renderer receives metadata/thumbnail/text preview only within caps. Sending attaches immutable hashes.
- **D7 — Rendering untrusted content is isolated/sanitized.** Markdown uses an approved renderer/sanitizer, raw HTML/scripts and unsafe URLs are denied/brokered, code/diff highlighting is bounded, and structured unknown versions remain inspectable as raw JSON without privileged navigation.
- **D8 — Watermark/readiness are effects of actual render commit.** Focused live visible contiguous events advance watermark; hidden/history do not. Handoff ready fires after workflow snapshot + pending decisions + selected mode coherent render, not on component mount alone.

## Implementation Steps

1. **Define canvas selection/view cursor/routes and contracts.** Add mode tabs, live/historical state, shared document/turn/decision selection, persisted view preferences, lazy subscription manager and accessible keyboard/tab behavior. Keep historical and live generations explicit in every request.
2. **Implement Chat projection and streaming.** Build paginated Chat history, assistant deltas/tool/decision/citation/receipt/failover rendering, stable sequence reconciliation and snapshot fallback. Separate model text from canonical command outcome and expose queued/steering lifecycle.
3. **Implement Timeline explorer.** Add 128-event/default bounded pages, kind/actor/severity/time/correlation filters, virtualized rows, redacted data/tag/blob detail drawer, causal links and stable scrolling/follow-latest behavior under active append.
4. **Implement DCB Time-Travel Scrubber.** Add min/max/current/live markers, keyboard-accessible sequence/time input, pinned historical snapshot queries for all modes, loading/gap/error states and Return Live resync. Assert no mutation/watermark/provider/tool call on historical navigation.
5. **Implement DAG Board.** Consume D4-3 graph and accepted Decomposition/Plan, derive statuses/evidence links, add deterministic worker-assisted layout where supported, pan/zoom/minimap/node detail and equivalent keyboard tree/list. Keep layout preferences separate and route structural edits to lifecycle revision flows only.
6. **Implement Document Lineage Chain/viewer.** Query all 17 types, revisions/parent/Review/decision links, render schema-specific summaries/structured JSON/Prose with audience/source evidence, lazy blobs, unknown-version diagnostics, prior-revision and D5-4 diff navigation. Add sanitized Markdown/link handling.
7. **Implement Composer command paths.** Build idle send, durable queue list/position/cancel/reorder, active-turn steer generation/safe-checkpoint ack and separate stop. Wire slash-command parity, skill/MCP metadata pickers and policy-disabled states without installing/executing arbitrary content.
8. **Implement attachments/paste-to-file.** Add native picker/drag/paste authorization, extension/MIME/size/count limits, hash/dedupe/upload progress/cancel, text paste threshold/naming, safe previews/removal before send and immutable attachment IDs on queued/steer/send commands.
9. **Implement durable revisioned draft stash.** Add local-principal/workflow draft table/RPC, debounced autosave/flush-on-hide, attachment/intent metadata, restart/handoff restore, revision conflict UI, exact-revision clear after accepted send and cleanup/retention policy.
10. **Integrate decisions/watermarks/handoff.** Render shared pending cards and four responses with expected revision/conflict refresh; update all modes via canonical deltas; advance read watermark only after focused live render; acknowledge D1-5 ready after semantic readiness.
11. **Run large-data, adversarial and E2E verification.** Execute frontend/Rust/workspace checks, unit/component/integration suites, 100k-event/large-DAG/doc benchmarks, active streaming/mode-switch/handoff/queue-steer/draft-race/crash tests, XSS/attachment corpus and keyboard/accessibility/performance audits.

## Data/Schemas

```text
CanvasSelection {
  workflowId, mode: chat|timeline|dag|documents,
  viewCursor: { kind: live } | { kind: historical, seq: uint64 },
  selectedDocumentId?, selectedTurnId?, selectedDecisionId?
}

composer_drafts {
  local_principal_id TEXT, workflow_id TEXT, revision INTEGER,
  body_text TEXT, intent TEXT CHECK(auto|queue|steer),
  attachment_ids_json TEXT, updated_by_surface TEXT, updated_at TEXT,
  PRIMARY KEY(local_principal_id, workflow_id)
}

workflow_message_queue {
  queue_entry_id TEXT PRIMARY KEY, workflow_id TEXT, position INTEGER,
  command_id TEXT UNIQUE, message_id TEXT, target_turn_generation INTEGER NULL,
  state TEXT CHECK(queued|dispatched|applied|cancelled|failed),
  created_at TEXT, dispatched_at TEXT NULL, receipt_id TEXT NULL
}

StagedAttachment {
  attachmentId, workflowId, sha256, displayName, mediaKind,
  byteLength, sourceKind: picker|drag|paste_text,
  status: staging|ready|failed|orphaned, createdAt
}

HistoricalCanvasSnapshot {
  workflowId, upperSeq, chatCursor, workflowProjection,
  dagProjection, documentLineageCursor, decisionProjection, costProjection
}
```

Draft body/attachments are user content in daemon storage but excluded from logs/event tags. Queue messages and sent Chat become canonical events; unsent drafts are not presented as Chat history. Historical snapshots are query results, not mutable copies of the workflow.

## Events

- Existing `CHAT.MESSAGE.RECEIVED|QUEUED|STEERING_APPLIED|RESPONDED|FAILED` and `ORCHESTRATOR.*` drive Chat/Composer states.
- `COMPOSER.DRAFT.SAVED|CONFLICTED|CLEARED` — workflow/revision/attachment hashes only; body excluded from event/log payload.
- `ATTACHMENT.STAGED|READY|REMOVED|FAILED` — ID/hash/size/media kind/status, no local sensitive path in broad telemetry.
- Existing `WORKFLOW.*`, `DOCUMENT.*`, `DECISION.*`, `TOOL.*`, `PROVIDER.*`, `COST.*`, Git/test/CI/PR and schedule events feed Timeline/scrubber.
- `WORKFLOW.READ_WATERMARK.ADVANCED` comes only from focused live render or explicit action.
- Time travel emits query telemetry (`REPLAY.*`) but no workflow/tool/provider execution events and no new domain timeline.

## TDD Test Plan

- **Canvas selection/subscription tests** — mode/workflow/document/turn switching, live vs historical isolation, lazy subscribe/unsubscribe, persisted preferences, keyboard tabs/focus and D1-5 selection restore.
- **Chat stream/receipt tests** — deltas/pages/snapshot gap/dedupe, tool/citation/provider failover markers, false model action claim vs committed/denied/unknown receipt and pending decision convergence.
- **Timeline tests** — 100k events, stable pagination/virtual scroll/filter combinations/correlation links, redaction/blob caps, active append/follow behavior and bounded renderer memory.
- **Scrubber exactness/property tests** — projections at every sampled seq, shared selection across modes, live appends during history, Return Live gap, no decisions/composer/stop/tool/provider effects and no watermark advance.
- **DAG tests** — resolved stage and Decomposition/Plan sources, valid/invalid graphs, event/test/CI status, selection links, large layout/pan/zoom/minimap/keyboard tree and no silent drag mutation.
- **All-type document tests** — 17 summaries/payloads, Prose audiences, revisions/parent/Reviews/decisions, unknown version, large blob/lazy loading, source/diff links and Markdown/raw-HTML/script/URL XSS corpus.
- **Composer semantics tests** — idle send, queue order/cancel/reorder/dispatch receipts, steer current/stale generation/safe checkpoint/ack/failure, stop separation and duplicate retry.
- **Attachment tests** — picker/drag/paste auth, text threshold, MIME/size/count/hash/dedupe/cancel/remove/retry, frame cap and no auto-execution/path leak.
- **Draft race/crash tests** — autosave across modes/restart/handoff, concurrent surface revision conflict, send accepted but clear response lost, newer typing never cleared/overwritten and orphan attachment cleanup policy.
- **Decisions/watermark/readiness E2E** — four responses/races/conflicts in every mode, focused vs hidden/history read behavior and ready only after coherent pending-decision render.
- **Accessibility/performance** — keyboard-only large histories/DAG/docs/Composer, screen-reader labels/live-region throttling, <100 ms cached switch, ≤50 ms p95 committed-event render and D5-6 frame-budget scenarios.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — synchronized four-mode shell | Step 1 | Selection/mode/subscription/keyboard/handoff tests |
| 2 — reliable receipt-grounded Chat | Step 2 | Stream recovery/dedupe/receipt-outcome tests |
| 3 — bounded complete Timeline | Step 3 | 100k-event/filter/virtualization/redaction tests |
| 4 — exact read-only scrubber | Step 4 | Historical projection/property/no-effect/no-watermark tests |
| 5 — typed DAG Board | Step 5 | Graph/status/layout/keyboard/no-silent-mutation tests |
| 6 — all-type document lineage | Step 6 | 17-type/revision/unknown-version/XSS/blob tests |
| 7 — distinct send/queue/steer | Step 7 | Generation/receipt/queue/race/stop-separation tests |
| 8 — durable attachments/drafts | Steps 8–9 | Limits/auth/blob and revision-conflict/crash/clear-race tests |
| 9 — shared decisions/presence/readiness | Step 10 | Four-action/cross-mode/watermark/handoff E2E |
| 10 — performance/accessibility quality | Step 11 | Large-data benchmarks, keyboard audit and standard checks |

## Risks & Mitigations

- **Historical view accidentally steers the live workflow.** Mitigation: explicit view cursor/generation in every command, disable historical Composer/decisions and property tests asserting no mutation.
- **Assistant prose is mistaken for committed action.** Mitigation: separate receipt UI sourced only from daemon command/event state and adversarial false-claim tests.
- **Draft autosave erases newer text after send.** Mitigation: revisioned compare-and-swap, revision-checked clear and concurrent-surface/crash race tests.
- **Scrubbing loads 100k events into the WebView.** Mitigation: daemon historical snapshots/pages, pinned upper seq, virtualization and bounded-detail/blob loading with memory benchmarks.
- **DAG edits bypass document validation.** Mitigation: board is a projection; structural changes invoke lifecycle revision commands only, with no local edge mutation presented as committed.
- **Markdown/attachments compromise the privileged WebView.** Mitigation: approved sanitizer/unsafe URL broker/no raw script, native authorized blob reads and adversarial payload tests; do not broaden global Tauri CSP.
- **Mode subscriptions waste memory/CPU.** Mitigation: active viewport-only heavy streams, immediate unsubscribe and subscription/performance assertions.
