---
schema: 1
kind: pr
pr: 1069
title: Accept verified person chat replies for open waits and show flow-subthread cards immediately
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Fixed two interacting defects that caused requirements and devrun waits to stall in main chat:
1. **Chat-reply forwarding and deadlock fix (`crates/tamma-workflows`):**
   - When `REQUIREMENTS.RUN.WAITING` opened with `actionKey: orc.resolve.ambiguity` and `decision: human`, main chat received only a generic headline without question text or choices, and the Orchestrator hit a deadlock: `workflow.answer` refused ("Only the person can decide this... Give them the question with workflow.ask_person") while `workflow.ask_person` errored ("This run is not waiting on the Orchestrator's decision").
   - Added `person_message_id` (alias `message_id`) to `workflow.answer`, atomically verified inside the answer transaction (`orc/asks.rs` `verify_and_consume_person_reply`) against `orc_messages`: real inbound `chat/user` message with `person: true`, matching `project_id`, non-empty text, strictly after the visible main-chat wait note (`msg_seq > shown_seq` and `seen_seq >= shown_seq`), single-use (`orc.used_person_reply`) across all chat-answer routes including `requirements_chat` and `route_held_answer` (both waiting and busy branches), exact `document_sha256` / `file_issue_asked` hash binding, strict action-specific `PersonReplyIntent` allowlists, and unambiguous single-wait verification at both creation time (`seen_waits` / `seen_waits_ambiguous`, preserved across `Written::then` queued edits) and consumption time (`with_person`).
   - Recorded `answeredBy: "person"` and `messageId` on `REQUIREMENTS.RUN.ANSWERED` / `DEVRUN.RUN.ANSWERED`, persisted exact unmodified `person_words` in `orc.used_person_reply`, and returned a separately sanitized projection in the tool receipt. Kept `requirements` `proceed` and stuck-review / red-edit settlements (other than explicit `abort`) card-only even with `person_message_id`. Suppressed free-text `devruns` `pending_answer` for forwarded chat replies on non-local engines (`!(person_message_id.is_some() && row.engine != "local")`) while preserving direct `devruns.respond` behavior.
   - Updated `workflow.ask_person` to return `already_with_person: true` and `open_questions` when a requirements or devrun wait is already with the person (leaving `not_done` escalation card behavior intact).
   - Formatted main-chat wait notes (`format_wait_chat_note`) with sanitized question text, options, and choices immediately for `REQUIREMENTS.RUN.WAITING` and `DEVRUN.RUN.WAITING` while keeping raw shell/red-diff output off chat events and Brain/non-chat events canary-clean.
2. **Immediate flow-subthread card visibility (`apps/desktop`):**
   - `requirements.inProject(projectId)` (`requirements.svelte.ts`) and `devruns.inProject(projectId)` (`devruns.svelte.ts`) still filtered strictly on `r.threadId === "orc:" + projectId` (and `resume(projectId)` sent `thread_id: "orc:" + projectId`) after D15-6b moved runs onto flow sub-threads (`wf-...`, `workWorkflowId`, own `runId`), hiding `RequirementsCard` and `DevRunCard` in `OrcThread.svelte` until chat input triggered `chat.ask`.
   - Updated both stores to match flow sub-threads mirroring Rust's `narrates_to_project` and resume all open runs for `project_id`.

## What we learned
- D15-6b moved requirements and devruns off `orc:<project>` onto `wf-...` flow sub-threads; Rust's `narrates_to_project` was updated to match `wf-...`, `work_workflow_id`, and `run_id`, while the desktop frontend's `inProject()` and `resume()` still checked `r.threadId === "orc:" + projectId`, silently hiding live question cards.
- Intersecting `Written::then` waits when saving a queued message edit can collapse a multi-wait ambiguity (`[A, B]` -> `[B]` after `A` closes); persisting `ambiguous_when_written` on `Written` and `seen_waits_ambiguous` on `orc_messages` preserves original creation-time ambiguity without breaking legacy array rows.
- Never fold `person_words` into `devruns` `pending_answer`: `tamma-brain-client` rejects any non-digest `answer` on Brain-backed devruns. Keep an independent local audit record in `orc.used_person_reply` and suppress `pending_answer` for forwarded chat replies on non-local engines.

## Keep doing
- Enforce both creation-time (`seen_waits` + `seen_waits_ambiguous`) and consumption-time (`with_person`) single-wait checks plus exact action-specific allowlists before accepting chat replies for discrete approvals or stops.
- Keep desktop thread filters (`inProject`, `resume`) aligned with Rust's `narrates_to_project` rules whenever thread-id conventions evolve.
