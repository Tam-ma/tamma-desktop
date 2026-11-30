# Desktop Run Bugs — Code Investigation

Verified root causes (file:line) and fix designs for the desktop run bugs, CLI consistency fixes, and the experimental launch-flag gate for Arabic/RTL.

---

## 1. First message of every new conversation disappears

### Verified code locations
- `apps/desktop/src/lib/stores/projection.ts:143-149` (`pushThread`):
  ```ts
  const thread = (state.threads[projectId] ??= []);
  ```
  In JavaScript, `a ??= b` evaluates to the assigned right-hand side (`b`), which is the plain unproxied `[]` array, not the Svelte 5 `$state` Proxy created when `state.threads[projectId] = []` runs. `thread.push(item)` therefore mutates the raw backing array behind the proxy's back (never bumping the proxy's reactive `length` signal). When the next event arrives (`ORC.MESSAGE.APPENDED`), `state.threads[projectId]` is truthy and returns the live proxy whose tracked `length` is still `0`; pushing through the proxy writes at index `0` and overwrites the first item.
- Same raw-reference-after-insert hazard in:
  - `apps/desktop/src/lib/stores/reducer.ts:174-181` (`threadFor`)
  - `apps/desktop/src/lib/stores/reducer.ts:207-211` (`addUnread`)
  - `apps/desktop/src/lib/stores/projection.ts:122-141` (`ensureProject`)
  - `apps/desktop/src/lib/stores/projection.ts:164-202` (`upsertAccount`)
- `apps/desktop/src/lib/stores/projection.test.ts:21-27` passed because tests exercised `applyStoredEvents` on a plain `initialDaemonState()` object rather than a real Svelte 5 `$state` `DaemonStore`.

### Fix
- Always read back through the reactive `$state` container after inserting a new array/object (`if (!state.threads[projectId]) state.threads[projectId] = []; const thread = state.threads[projectId];` and the same pattern in `threadFor`, `addUnread`, `ensureProject`, `upsertAccount`).
- Add a Vitest test against the real reactive `DaemonStore` (`$state` + `$derived` `store.activeThread`) verifying the first and subsequent messages of a brand-new conversation are both preserved and reactive.

---

## 2. Plan approval "Lock decision" fails, shows no plan text, and leaves stale error

### Verified code locations
- `crates/tamma-workflows/src/tasks.rs:397-412` (`create_task`): workflow acceptance/clarification/action/escalation gates emit `LAWH.DECISION.PUBLISHED` with `decisionId: task_id` (`task-...`), `url: ""`, and no source/revision/document body fields.
- `crates/tamma-workflows/src/lifecycle.rs:998-1016`: creates the plan acceptance task (`Accept Plan r1`) with `subject: {"kind": "document", "id": doc.envelope.document_id, "revision": ...}`.
- `crates/tammad/src/ipc/workflows.rs:60,76-77`: daemon already serves `document.get`, `task.inbox`, and `task.respond`.
- `apps/desktop/src-tauri/src/daemon_ops.rs` & `apps/desktop/src/lib/ipc/daemon-ops.ts`: `task_inbox`, `task_respond`, and `document_get` are not yet exposed in the typed `DaemonOp` allowlist.
- `apps/desktop/src/lib/stores/daemon.svelte.ts:509-558` (`answerDecision`): unconditionally looks up every decision in `lawh_decisions` and submits via `lawh_decision_answer`, which fails with `"This decision was not found in the local Reading Room."` for workflow task items (`task-...`).
- `apps/desktop/src/lib/components/right/RightPane.svelte:217-222` & `apps/desktop/src/lib/components/views/ReadingRoom.svelte:74-79`: unconditionally render `<LawhFrame contentUrl={...} />`, which renders `"This decision has no rendered page."` (`apps/desktop/src/lib/components/lawh/LawhFrame.svelte:121`) whenever `contentUrl` is empty, and never renders the workflow document (e.g., Plan tasks/summary).
- `apps/desktop/src/lib/components/lawh/DecisionCard.svelte:213-214`: local `error` and `conflict` `$state` are never cleared when `locked` transitions to `true`, leaving a stale red error visible beside the "Locked" badge.

### Fix
- Enrich `LAWH.DECISION.PUBLISHED` in `crates/tamma-workflows/src/tasks.rs:398-412` with `source: "task"`, `taskKind`, `revision: 1`, `workflowId`, `subject`, and (when `subject.kind == "document"`) the stored document's `id`, `type`, `revision`, and `body`.
- Expose `task_inbox` (`task.inbox`), `task_respond` (`task.respond`), and `document_get` (`document.get`) in `apps/desktop/src-tauri/src/daemon_ops.rs` and `apps/desktop/src/lib/ipc/daemon-ops.ts`.
- Project task metadata/document body in `apps/desktop/src/lib/stores/projection.ts` (and infer `source: "task"` for `task-` IDs from older events), and update `project.pendingDecisions` on publish/lock.
- Route `DaemonStore.answerDecision` through `task_respond` (with revision lookup/refresh via `task_inbox`) for task items, while keeping Lawh decisions on `lawh_decision_answer`.
- Render structured document content (e.g., plan summary, tasks, files, test intent) via a dedicated `DocumentPreview.svelte` in `DecisionCard.svelte`, `RightPane.svelte`, and `ReadingRoom.svelte` (fetching via `document_get` if an older event lacked the embedded body), instead of showing `"This decision has no rendered page."`.
- Clear `error` / `conflict` / `draft` whenever `locked` becomes `true` in `DecisionCard.svelte`, and add a feedback input when `request_revision` is selected on task items.

---

## 3. Usage shows 0 tokens, "Checked now ago", developer copy, and `tamma cost` reports "unavailable"

### Verified code locations
- `apps/desktop/src/lib/stores/projection.ts:686-710`:
  - Line 690-691: `const model = str(p, "model"); if (!usage || !account || !model) return;` drops every `PROVIDER_RUN.FINISH.SUCCEEDED` row when `model` is empty (`""`, which is always true for default-model turns).
  - Line 704 hardcodes `cacheWrite: 0` instead of reading `usage.cache_write_input_tokens`.
- `crates/tamma-providers/src/driver.rs:422-437`, `crates/tamma-providers/src/drivers/claude.rs:392-455`, `crates/tamma-providers/src/drivers/harness.rs:260-298`, `crates/tamma-providers/src/hub.rs:2668-2695`:
  - `TurnOutcome` does not carry a provider-reported `model` name; when `d.selection.model` is `""`, `TURN_COMPLETED` emits `"model": ""`.
  - For `Billing::Subscription`, `hub.rs:2668-2680` only records `ImputedSubscriptionValueUsd` when `price_book.models.get(&d.selection.model)` matches, ignoring `outcome.reported_cost_micros` (e.g. Claude's `total_cost_usd`).
- `apps/desktop/src/lib/usage/limits.ts:250-257`: `formatCountdown(ms)` returns `"now"` for `ms <= 0` and `"0m"` for `< 30s`, which `UsageLimits.svelte:71`, `LimitsSnapshot.svelte:33`, and `AccountDrawer.svelte:50` embed into `` `Checked ${formatCountdown(now - checkedAt)} ago` `` → `"Checked now ago"`.
- `apps/desktop/src/lib/components/usage/UsageTab.svelte:34,84`: exposes developer internals (`PROVIDER_RUN.FINISH`, `provider.budget.status`) in user-facing empty/error text.
- `crates/tamma-cli/src/ops.rs:850-887` (`cost`): reads `/spend/{actual,estimated,imputed}/usd` or `/{actual,estimated,imputed}/usd`, whereas `crates/tamma-providers/src/hub.rs:2850-2889` (`budget_status`) returns `/totals/actual_usd/usd`, `/totals/estimated_usd/usd`, `/totals/imputed_subscription_value_usd/usd` and nests budget fields under `budget.*`.

### Fix
- Capture `reported_model: Option<String>` in `TurnOutcome` (populated from Claude `system`/`assistant`/`result` frames when present) and emit `effective_model` (`d.selection.model` if non-empty, else `outcome.reported_model`) in `hub.rs:2687`. Also fall back to `outcome.reported_cost_micros` for `Billing::Subscription` imputed value when the price book has no entry for the model.
- In `projection.ts:686-710`, accept empty/missing `model` (labeling `"Default model"` via catalog) and read `cacheWrite: num(usage, "cache_write_input_tokens") ?? 0`.
- Add `formatCheckedAgo(checkedAt, now)` / `formatRelativeAgo(ms)` so fresh checks read `"Checked just now"` (or `"just now"` in `AccountDrawer`) instead of `"Checked now ago"`.
- Replace developer text in `UsageTab.svelte:34,84` with plain English catalog strings.
- Update `crates/tamma-cli/src/ops.rs:850-887` to read `provider.budget.status`'s real `/totals/{actual_usd,estimated_usd,imputed_subscription_value_usd}/usd` paths and nested `budget.*` fields.

---

## 4. Approval prompt truncates the command

### Verified code locations
- `crates/tamma-providers/src/turns.rs:232,702-715`: `provider.turn.events` already returns the full `request.input` inside `pending_approvals`.
- `apps/desktop/src/lib/usage/provider-setup.ts:115-190`: `PendingApproval` discards the full `req["input"]` and keeps only `summary: summarizeInput(req["input"])` clipped to 160 characters (`MAX_SUMMARY = 160`).
- `apps/desktop/src/lib/components/canvas/ApprovalCard.svelte:48`: renders only `<p class="mt-1 truncate font-mono text-muted">{approval.summary}</p>` with CSS `truncate` and no copy action.

### Fix
- Extend `PendingApproval` in `apps/desktop/src/lib/usage/provider-setup.ts` with `detail: string` holding the complete untruncated command / formatted tool arguments (`formatApprovalInput(req["input"])`), keeping `summary` strictly for the collapsed single-line preview.
- Update `ApprovalCard.svelte` to render the full `approval.detail` in a scrollable monospace block (`max-h-48 overflow-auto whitespace-pre-wrap break-all font-mono`), add a Copy button with feedback, and allow collapsing to the truncated `summary`.

---

## 5. Autonomy dial mismatch (75 in app vs 85 default in `tamma status`)

### Verified code locations
- `crates/tamma-workflows/src/governance.rs:20`: `pub const DIAL_DEFAULT: u8 = 75;` (served by `governance.dial.get` / `governance.dial.set`).
- `apps/desktop/src/lib/stores/daemon.svelte.ts:148-150,461-472`: desktop reads and writes via `governance.dial.get` / `governance.dial.set` (and defaults to `75` in `reducer.ts:138` and `studio.ts:85`).
- `crates/tamma-cli/src/model.rs:35,441-529`:
  - Hardcodes `pub const DEFAULT_DIAL: u8 = 85;`.
  - `read_dial` replays raw `POLICY.AUTONOMY.CHANGED` events checking `payload["policy"] == "autonomy_dial"` instead of calling `governance.dial.get`, so it misses `governance.dial.set` updates and falls back to `85 (default)`.
  - `set_dial` submits a raw `command.submit` event instead of calling `governance.dial.set`.

### Fix
- Change `DEFAULT_DIAL` in `crates/tamma-cli/src/model.rs:35` to `75`.
- Route `model::read_dial` through `governance.dial.get` and `model::set_dial` through `governance.dial.set` as the single source of truth (falling back to event replay/submit only when the daemon lacks the `workflows` governance RPCs or for non-contract custom document-type overrides).
- Teach `model::dial_from_event` to recognize `governance.dial.set`'s `POLICY.AUTONOMY.CHANGED` payload (`policyGeneration` present) as well as legacy events.

---

## 6. Fresh install Tasks screen claims "0 issues · synced from Linear"

### Verified code locations
- `apps/desktop/src/lib/components/views/TasksBoard.svelte:80`: unconditionally renders `{tasks.length} issue{...} · synced from Linear` even when `daemon.state.tasks.length === 0` and no tracker is connected.

### Fix
- Derive the actual source label(s) from synced tasks when tasks exist (Linear / GitHub / Jira) instead of hardcoding Linear.
- When no tasks exist, omit `"synced from Linear"` from the header and show an honest empty state in `TasksBoard.svelte` with a clear button to open Connectors settings.

---

## 7. `tamma logs --json` produces invalid JSON (bare `[REDACTED]`)

### Verified code locations
- `crates/tamma-core/src/redact.rs:66-93`: `sensitive_key_pattern` matches JSON keys containing `token` (e.g. `"input_tokens":28`, `"output_tokens":4520`) and replaces unquoted scalar values with unquoted `[REDACTED]`, producing invalid JSON (`"input_tokens":[REDACTED]`). Its unquoted character class `[^\s,}&]+` also consumes `{`, `[`, and `]`.
- `crates/tamma-cli/src/format.rs:53-61`: `format::redacted` stringifies JSON, runs regex `redact`, and when `serde_json::from_str` fails on bare `[REDACTED]`, collapses the entire JSON object into a raw string containing invalid JSON.
- `crates/tammad/src/logging.rs:82` & `crates/tamma-cli/src/stream.rs:133-136`: run `redact::redact` on JSON log lines, where bare `[REDACTED]` produces invalid JSON lines.

### Fix
- In `crates/tamma-core/src/redact.rs`, exclude `{`, `[`, `]` from the unquoted value match, and whenever `caps[1]` is a quoted JSON key (`"..." :` or `\"...\" :`), wrap `[REDACTED]` in matching quotes (`"[REDACTED]"` or `\"[REDACTED]\"`) even when the original value was unquoted.
- In `crates/tamma-cli/src/format.rs`, implement `format::redacted` via structural `serde_json::Value` traversal so JSON payloads always remain valid structured JSON with string `"[REDACTED]"` values rather than collapsing into broken strings.

---

## 8. Message box tool label shows "— —" until something ran

### Verified code locations
- `apps/desktop/src/lib/stores/reducer.ts:137` & `apps/desktop/src/lib/stores/projection.ts:845`: initialize `state.quota = { provider: "—", account: "—", ... }`.
- `apps/desktop/src/lib/components/canvas/Composer.svelte:32-33,198`: computes `providerLabel = `${quota.provider} ${quota.account}`.trim()` → `"— —"`, which is truthy so `providerLabel || "Choose a provider"` always displays `"— —"` until a quota event arrives.

### Fix
- Add `DaemonStore.loadChatProvider()` (called on live connect when `providers` is available, and refreshed after studio/routing updates) that resolves the configured chat provider from `routing_order_get` (`role: "orchestrator"`) + `provider_account_list`.
- In `Composer.svelte`, ignore placeholder dashes (`"—"`, `"-"`) and resolve the displayed label in priority order: active quota account → active `state.accounts` entry → routed `daemon.chatProvider` → `"Choose a provider"` (`i18n.t("chat.chooseProvider")`).

---

## 9. Gate Arabic/RTL behind launch flag (`--experimental=arabic` / `TAMMA_EXPERIMENTAL=arabic`)

### Verified code locations
- `apps/desktop/src-tauri/src/ipc.rs:99-105,205-225`: `BridgeState` and `ShellInfo` (`shell_info` command) carry host startup info to the frontend.
- `apps/desktop/src/lib/ipc/select.ts:46-73`: `NativeTransport::connect()` builds `ConnectionInfo`.
- `apps/desktop/src/lib/i18n/i18n.svelte.ts:68-115`: unconditionally exposes `LOCALES = ["en", "ar"]` and loads `"ar"` from `localStorage`.
- `apps/desktop/src/lib/components/prefs/PreferencesView.svelte:93`, `apps/desktop/src/lib/components/status/StatusBar.svelte:139-141`, `apps/desktop/src/lib/components/shell/CommandPalette.svelte:65`: unconditionally expose Arabic UI controls.

### Fix
- Parse `--experimental=<comma-list>` / `--experimental <comma-list>` and `TAMMA_EXPERIMENTAL=<comma-list>` in the Rust host (`apps/desktop/src-tauri/src/ipc.rs`), store the read-only enabled set in `BridgeState`, and expose `experimental: Vec<String>` in `ShellInfo`.
- Pass `experimental` through `NativeTransport::connect()` → `ConnectionInfo` → `DaemonStore.start()` → `i18n.setExperimental(...)`.
- When `"arabic"` is not in the enabled set (default): `i18n.availableLocales` is `["en"]`, saved `"ar"` loads as `"en"`/LTR, `setLocale("ar")` is ignored, Arabic is absent from `PreferencesView` and `CommandPalette`, and the `StatusBar` locale toggle is hidden. No UI toggle or mention of experimental flags exists anywhere in the app.
- Document `--experimental=arabic` and `TAMMA_EXPERIMENTAL=arabic` in `apps/desktop/README.md` under "Experimental (developer) flags".
