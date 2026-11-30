# Role Models, Chat Context, Streaming Segments, and Project Picker Seam

Investigated against `ddd120c` (`main`).

## 1. Per-stage role models in Settings → Models for each task

### Stage → role → routing chain audit

In `crates/tamma-workflows/src/engine.rs`:
- `research` (`engine.rs:121-129`): `DocumentTypeKey::Findings`, role `"researcher"`.
- `ambiguity` (`engine.rs:130-138`): `DocumentTypeKey::AmbiguityAssessment`, role `"analyst"`.
- `plan` (`engine.rs:139-147`): `DocumentTypeKey::Plan`, role `"planner"`, plus plan review (`lifecycle.rs:707`, normalized by `ports.rs:274` to `"reviewer"`).
- `test_spec` (`engine.rs:148-156`): `DocumentTypeKey::TestSpec`, currently uses role `"planner"` at `engine.rs:151` instead of `"tester"`, even though `crates/tamma-threads/src/config/builtin.rs:74-78` defines `"tester"` as the producer of `test-spec` / `test-plan`. Changing the Testing model in Settings therefore never applied to `test_spec`.
- `implement` (`engine.rs:180`, `ports.rs:479-483`): `HubAgent::implement` routes with role `"implementer"`.
- `implement-diagnose-*` (`engine.rs:1434-1444`): `DocumentTypeKey::Diagnosis`, role `"debugger"`.
- `diff_review` (`engine.rs:157-168`): `DocumentTypeKey::Review`, role `"reviewer"`.
- `triage` (`engine.rs:195-200`): `DocumentTypeKey::TriageDecision`, role `"triager"` (aliased to `"analyst"` in `crates/tamma-threads/src/config/builtin.rs:129`).
- Chat (`crates/tamma-workflows/src/ports.rs:900-910`): `HubChat::reply` routes with role `"orchestrator"`, `task_type: "chat"`, `phase: "chat"`.

### Gaps found in desktop settings & routing bridge

1. `apps/desktop/src/lib/config/studio.ts:9-22` defines only 5 `TASK_KINDS` (`planning`, `coding`, `review`, `testing`, `docs`) and 6 `ROLES`.
2. `apps/desktop/src/lib/config/settings-routing.ts:4-6,38-51` only emits routing chains for `planner`, `implementer`, `reviewer`, `tester`, `tech-writer`, plus `architect` and `orchestrator` derived from `planning`. It emits **no chains** for `researcher`, `analyst`, `debugger`, or `triager`, and gives `orchestrator` (chat) no independent task row.
3. Because `ProviderHub::default_chain` (`crates/tamma-providers/src/hub.rs:2102-2140`) falls back to `inst.models.first()` whenever `ChainConfig::resolve` (`crates/tamma-providers/src/chains.rs:282-292`) finds no matching chain, `researcher`, `analyst`, and `debugger` silently ran on the provider's first model (`sonnet` for Claude) even when every task in Settings was configured to another model.
4. `apps/desktop/src-tauri/src/daemon_ops.rs:1645` caps `DaemonOp::RoutingOrderSet` at `orders.len() > 8`, which would reject saving all workflow role chains.
5. `apps/desktop/src/lib/stores/projection.ts:263-282` (`asStudioConfig`) maps every `TASK_KINDS` entry directly from saved `c.tasks[k]`; older persisted configs missing newly added task keys would produce empty arrays and fail `validateConfig`, so fallback defaults are needed for backwards compatibility.
6. `apps/desktop/src/lib/components/views/ConfigStudio.svelte:447` displays `{TASK_LABEL[k]} · {ROUTING_ROLE[k]}` in the dry-run dropdown, which would expose the internal role string `orchestrator` (also prohibited by `copy-guard.test.ts:21`).

### Fix plan

- Route `test_spec` in `crates/tamma-workflows/src/engine.rs:151` through `"tester"`.
- Expand `TASK_KINDS` (`studio.ts`) and `studio_default()` (`crates/tamma-threads/src/config/builtin.rs:372-394`) to cover `research`, `clarity`, `planning`, `testing`, `coding`, `review`, `debug`, `chat`, and `docs`, with matching `ROLES`, `TASK_ROLE`, plain-English labels in `ConfigStudio.svelte`, and backwards-compatible defaults in `asStudioConfig` (`projection.ts`).
- Map every workflow role in `settingsOrders` (`settings-routing.ts`): `researcher`, `analyst` (+ `triager`), `planner` (+ `architect`), `tester`, `implementer`, `reviewer`, `debugger`, `orchestrator`, and `tech-writer`.
- Raise the `orders.len()` cap in `apps/desktop/src-tauri/src/daemon_ops.rs:1645` from `8` to `32`.

## 2. Stale run state in chat context

### Root causes

1. `crates/tamma-workflows/src/orc.rs:483-525` (`Workflows::orc_prompt`) queries only global counts (`SELECT COUNT(*) FROM workflows WHERE status IN ('running','waiting')` and `SELECT COUNT(*) FROM tasks WHERE state = 'pending'`, neither scoped to the active project) and never includes the project's recent workflows with their live store status (`completed`, `failed`, `cancelled`, `running`, `waiting`).
2. `orc.rs:513-522` injects the last 12 rows from `orc_messages` (including earlier `start.proposal`, `tool.result`, and `steer.mirror` entries) without their `state` column and without any completion summary when a run finishes.
3. `HubChat::reply` (`crates/tamma-workflows/src/ports.rs:902`) shares `workflow_id: format!("orc-{}", req.project_id)` across turns, so providers with `native_resume` (`crates/tamma-providers/src/hub.rs:2433-2466`) resume the prior session where an earlier run was still starting or active. Without an explicit live-status snapshot of runs from SQLite in each turn's prompt, the model assumes earlier runs may still be active.

### Fix plan

- Scope active-run and pending-decision counts in `orc_prompt` (`crates/tamma-workflows/src/orc.rs:484-485`) to `project_id = ?1`.
- Query the project's recent rows from `workflows` live on every turn (`ORDER BY updated_at DESC, created_at DESC, workflow_id DESC LIMIT 8`) and include a `Current runs (live store state):` section reporting each run's authoritative current status (`active (running/waiting, stage: …)`, `completed`, `failed`, `cancelled`), definition, brief/title, and `updated_at`, explicitly instructing the model that this section supersedes earlier chat history.
- Include `orc_messages.state` when formatting `start.proposal` entries in `Recent context` so already-approved proposals are visibly marked `(approved)`.

## 3. Bursty streaming and cleared reply text between tool steps

### Root causes

1. `apps/desktop/src/lib/stores/daemon.svelte.ts:449-472` stores only one flat `{ turn, after, text }` per project in `chatStreams`. When a multi-step `orc_chat` finishes turn 1 (to run a tool in `orc.rs:764-801`) before starting turn 2, line 460 (`if (this.chatSessions[project] !== this.chatStreams[project]?.turn) delete this.chatStreams[project]`) immediately deletes the streamed reply, clearing the screen before turn 2 rewrites from scratch.
2. `crates/tamma-workflows/src/orc.rs:742-804` only emits `ORC.MESSAGE.APPENDED` for the final loop iteration's `reply.text`, dropping earlier steps' prose permanently once tool calls occur.
3. `apps/desktop/src/lib/usage/provider-setup.ts:212-217` (`normalizeTurnPage`) discards `tool_call_started` (`call_id`, `name`, `input`) and `tool_call_completed` (`call_id`, `is_error`), so intra-turn tool steps are never shown between text segments.
4. `apps/desktop/src/lib/stores/daemon.svelte.ts:481` polls every 500 ms until a chat session is discovered and every 100 ms thereafter, causing an initial burst and coarse updates.

### Fix plan

- In `crates/tamma-workflows/src/orc.rs:754-804`, emit non-empty intermediate step prose as `ORC.MESSAGE.APPENDED` before executing that step's tools (`ORC.TOOL.*`), so earlier reply segments persist in order before the tool activity rows.
- Extend `normalizeTurnPage` (`apps/desktop/src/lib/usage/provider-setup.ts:203-227`) to preserve tool-call metadata on `tool_call_started` and `tool_call_completed` events while keeping `text_delta` output shape unchanged.
- Add `apps/desktop/src/lib/stores/chat-stream.ts` to maintain ordered text and tool segments across both intra-turn tool calls and multi-step chat turns, never clearing earlier text when a tool step or turn transition happens.
- Update `daemon.svelte.ts` to track in-flight `sendOrc` calls, wake the stream poll immediately on send, poll at 40 ms while chat is active, drain the final events of a finished step turn, prune only committed segments when `ORC.MESSAGE.APPENDED` arrives, and render interleaved text + tool segments in `OrcThread.svelte`.

## 4. Injectable folder picker seam for "Add project…"

### Root cause

- `apps/desktop/src-tauri/src/daemon_ops.rs:2405-2422` invokes `app.dialog().file().pick_folder(...)` directly inside the `#[tauri::command] daemon_call`, making the picker-to-`project.add` path untestable without a live native OS dialog.
- `apps/desktop/src/lib/components/settings/ProjectsSection.svelte:33` triggers `{ op: "project_add" }` from the `"Add project…"` button, with no vitest covering the button flow (success, cancel, error, disabled when disconnected).

### Fix plan

- Extract `run_daemon_op` and `pick_folder_native` in `apps/desktop/src-tauri/src/daemon_ops.rs` so `daemon_call` passes the real native dialog in production while unit tests inject a fake async folder picker (returning `Some(path)` → calls `project.add` with `params["path"]`; returning `None` → does not call daemon and returns `Value::Null`; returning error → propagates without calling daemon).
- Add a Vitest suite exercising `ProjectsSection.svelte`'s `"Add project…"` button flow for registration, cancellation, error display, and offline disabled state.
