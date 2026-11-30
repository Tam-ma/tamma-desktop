# Story D5-3: Four-Mode Central Canvas — Chat, Timeline, DAG & Documents

Status: drafted

## User Story

As a **developer directing and understanding autonomous work**,
I want switchable Chat, Timeline with a DCB Time-Travel Scrubber, Decomposition DAG Board, and Typed Document Lineage Chain, plus a rich Composer with queue-versus-steer, attachments and durable draft stash,
So that I can choose the right view of the exact same workflow, inspect history without changing it, and communicate intent safely without losing drafts or accidentally interrupting a turn.

## Priority

P0 — This is the main Desktop workspace and the user-facing front door to the resident Orchestrator, workflows, documents and decisions. It must preserve one canonical workflow identity across all views and CLI/Desktop handoff.

## Scope

- Implement the central canvas shell (Chat default on the project's single main `orc` thread with **Task/Session Dividers** + `⌘K` task jump, plus Timeline/scrubber, workflow/Decomposition DAG, and all-type document lineage/viewer) and **Zen Focus (`⌘\`)** toggling Left + Right + Bottom panes simultaneously.
- Implement the **Bottom Collapsible Sub-Thread Dock (`⌘J`)** with active sub-thread tabs + `Done (N)` pill, drag-resize, 2-up split, maximize, collapse to a 1-line live status strip, and **direct user↔sub-thread steering** that is **silently injected into `orc`'s context** (0 extra `orc` turns/tokens unless `@orc` mentioned or escalated) and rendered on the main `orc` chat as a **distinct collapsible intervention card**.
- Implement live/historical selection, `@tanstack/svelte-virtual` virtualized streams/graphs/documents, deep-link/handoff readiness, decision cards and shared focus/read-watermark behavior.
- Implement Composer send/queue/steer, attachment/paste-to-file staging, durable revisioned drafts, slash/skill/MCP pickers and safe Markdown rendering.

Out of scope: diff/PR/CI implementation (D5-4), terminal/preview/device panes (D5-5), final command-palette/theme performance pass (D5-6/D6), and mutating historical DCB state or dragging DAG/document nodes into unvalidated state changes.

## Acceptance Criteria

1. **Four modes share one workflow and selection context.** Chat, Timeline, DAG and Documents switch without changing workflow ID, current live cursor, selected issue/document/turn lineage or pending decisions. Mode/layout preference is restorable per local principal/workflow; keyboard navigation and accessible tabs announce the selected mode, and lazy subscriptions open/close on mode/viewport changes.
2. **Chat is a reliable resident-Orchestrator surface with Bottom Collapsible Sub-Thread Dock.** The project's single main `orc` thread renders Task/Session Dividers (jumpable via `⌘K`), user/assistant/workflow messages, fenced tool/decision states, provider/account/failover markers, source citations and streamed deltas in monotonic order via `@tanstack/svelte-virtual`. Below the composer sits the **Bottom Collapsible Sub-Thread Dock (`⌘J`)**: tabs show active/needs-attention sub-threads while finished sub-threads roll into a `Done (N)` pill; users can drag-resize, 2-up split, maximize, collapse to a 1-line live strip, or message/steer any sub-thread directly. Every direct user↔sub-thread exchange is **absorbed silently into `orc`'s context** (no `orc` turn for the steer itself unless `@orc` is mentioned or the sub-thread escalates/completes; not free, since the sub-agent spends tokens and `orc`'s context grows) and rendered inline on the main `orc` chat as a **visually distinct collapsible intervention card** (left accent border, `↳ Direct → @agent · Sent directly, no orc turn`, collapsed to 1–2 lines by default, click to expand). Workflow start/steer/decision claims show actual command receipts and committed/denied/unknown states, not just model prose. Reconnect/snapshot recovery produces no duplicated messages.
3. **Timeline is a complete bounded DCB explorer.** Users can page/filter user-visible `WORKFLOW.*`, `DOCUMENT.*`, `DECISION.*`, `CHAT.*`, `TOOL.*`, `PROVIDER.*`, `COST.*`, Git/test/CI/PR and scheduling events by kind/actor/severity/time/correlation, inspect redacted structured data/tags/blob descriptors, and follow causal links. Large histories are virtualized/paginated with stable sequence ordering and no raw secrets/unbounded stdout loaded into the renderer.
4. **The Time-Travel Scrubber is exact and read-only.** Scrubbing selects a target sequence and obtains a daemon projection/snapshot of Chat, workflow/DAG, documents, decisions and costs as of that sequence; the current mode and shared selection update consistently. Time travel never stops live execution, re-executes tools/providers, resolves decisions, changes read watermarks or rewrites history. Returning Live resyncs from the correct cursor/snapshot; any future branch-from-point feature must explicitly create a new governed workflow ID and lineage.
5. **The DAG Board uses typed graph sources.** Workflow stage nodes/edges come from the D4-3 resolved graph and task nodes/dependencies from accepted `Decomposition`/Plan revisions. Node status derives from events/bookmarks/test/CI/turn evidence; selection opens the corresponding document/turn/diff/decision. Pan/zoom/minimap and an equivalent keyboard-accessible list/tree support large DAGs; invalid/dangling/cyclic input is rejected by D4-1 rather than “fixed” visually. Dragging cannot silently alter dependencies/status—any change is a validated revision command.
6. **Documents show all 17 types and their lineage.** The chain displays issue/correlation anchors, parent/supersedes revisions, producer/state/timestamps, related unified Reviews and acceptance decisions. Users can inspect structured payloads and safe rendered Prose/Markdown with audience labels, open prior revisions/document diffs in D5-4, and follow source evidence/subject links without loading unbounded blobs. Unknown schema versions show a compatible raw/diagnostic view rather than dropping the document; Markdown/HTML cannot execute script or navigate privileged content.
7. **Composer send, queue and steer are distinct receipted operations.** Send while idle starts the intended chat/workflow turn. **Queue** durably appends input for a later safe turn without interrupting active work, exposes queued position and supports cancellation/reorder before dispatch. **Steer** targets the active turn generation and applies only at a daemon-defined safe checkpoint, showing requested/acknowledged/applied/unavailable state. Emergency stop is a separate governed action, not a steer synonym.
8. **Attachments and drafts survive real use.** File picker/drag/paste stages authorized files through native/daemon APIs into typed, size/count-capped content-addressed blobs; large pasted text becomes a named text attachment, no file auto-executes, and IPC frames stay bounded. Unsent text, attachment refs and mode/intent selection auto-stash per local principal/workflow with revisioned saves across mode/app/daemon restarts and handoff. Sending clears only the exact sent draft revision; a concurrent newer edit is never silently erased or overwritten.
9. **Decisions and canvas presence remain shared.** Pending decision cards support Accept/Request Revision/Reject/Escalate through D4-5 with exact revision and conflict refresh; all modes show the same pending state. Focused/rendered live events advance D5-2's shared watermark, while hidden modes/history do not. D1-5 readiness is acknowledged only after coherent workflow and pending-decision render, and switching/handoff restores drafts/selection correctly.
10. **Performance and end-to-end gates pass.** Tests cover 100k-event replay/pagination with bounded memory, large DAG/doc chains, active streaming, queue/steer races, attachment limits, draft conflicts/crash, historical scrubbing with live appends, all-type rendering/XSS corpus, handoff and keyboard accessibility. Cached mode/workflow switch meets <100 ms, committed-event-to-render ≤50 ms p95, and frame budgets feed D5-6's 60 fps floor/120 Hz-capable suite.

## Dependencies

- **Prerequisite:** D5-1/D5-2 shell/navigation/watermarks; D2 event query/replay/blobs/cursors; D4-1/D4-2 documents/lifecycle; D4-3 DAG/turns; D4-4 Chat/queue/steer; D4-5 decisions.
- **Integration:** D5-4 document/turn diffs, D1-5 handoff readiness, D5-6 keyboard/theme/performance infrastructure.

## Estimated Effort

8–10 days

## Dev Notes

- Keep `viewCursor = live | historical(seq)` separate from the workflow's live daemon cursor. Historical view selection must never be sent as a steering target.
- Chat assistant text and command receipts are separate UI regions. Do not parse prose to infer that a workflow/action completed.
- Draft persistence needs an expected-revision compare-and-swap and send-clear revision check. Simple debounce-plus-delete will eventually erase concurrent typing.
- A DAG layout is a view concern. Layout coordinates may be local preferences, but graph structure/status comes only from typed documents/events.
- Sanitize rendered Markdown and links; raw HTML/script/file/application URL navigation should be disabled or explicitly brokered by safe native handlers.
