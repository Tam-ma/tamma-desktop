# v0.1.7 Chat & Cards Polish Investigation

Baseline: `main` at `89ee6ec`.

## 1. Raw markdown in chat replies

* `apps/desktop/src/lib/components/canvas/OrcRow.svelte:52-57` renders assistant (`role !== "user"`) messages inside `<p class="text-prose break-words whitespace-pre-wrap">{item.text}</p>`, so `**bold**`, `*italic*`, inline `` `code` ``, fenced code blocks, lists, and links appear as literal raw characters.
* `apps/desktop/package.json:16-25` and `pnpm-lock.yaml` do not currently include a markdown parser or HTML sanitizer. Adding `marked` and `dompurify` (with `@types/dompurify`) provides CommonMark/GFM parsing plus strict allowlist HTML sanitization.
* External link confirmation already exists for sandboxed Lawh frames in `apps/desktop/src/lib/components/lawh/LawhFrame.svelte:102-111,148-162`, calling `daemon.request("open_externally", { target: { kind: "url", url } })` which the host validates in `apps/desktop/src-tauri/src/external.rs:62-79` (`https://` anywhere, `http://` only on loopback, no embedded credentials, max 2048 chars).
* Exporting the sanitizer/renderer from a small shared module (`apps/desktop/src/lib/markdown/render.ts`) and component (`apps/desktop/src/lib/components/primitives/MarkdownText.svelte`) lets both `OrcRow.svelte` and sibling UI work (review thread / reviewer panel) reuse it without duplicating sanitization logic.

## 2. Raw tool JSON & absolute worktree paths on edit approval cards

* `apps/desktop/src/lib/usage/provider-setup.ts:167-211,248-256` extracts `summary` (`summarizeInput`) and `detail` (`formatApprovalInput`). For `Edit`, `MultiEdit`, `Write`, and `apply_patch` payloads, `formatApprovalInput` falls through to `JSON.stringify(input, null, 2)` and `summarizeInput` returns raw `file_path` (including managed worktree roots `<TAMMA_HOME>/worktrees/<repo_id>/<workflow_id>/...` from `crates/tamma-git/src/registry.rs:214-216`).
* `apps/desktop/src/lib/components/canvas/ApprovalCard.svelte:79-85` renders `fullText` (the raw JSON) directly inside `<pre data-testid="approval-detail">`.
* `apps/desktop/src/lib/components/canvas/Approvals.svelte:7-10` renders each `ApprovalCard` for a `projectId`, and `apps/desktop/src/lib/stores/projection.ts:349` receives `proposal.repo_path` on `ORC.TOOL.APPROVAL_REQUIRED`, which can be retained on `Project` to relativize paths alongside managed worktree path stripping.
* Fix: add a pure preview builder (`apps/desktop/src/lib/approvals/edit-preview.ts`) supporting `Edit`, `MultiEdit`, `Write`, and `apply_patch` shapes, relativizing paths against project root / `cwd` / managed worktree layout (never exposing absolute worktree paths in the summary), computing a line-level unified diff truncated to a compact preview with a "Show full" toggle, and placing the full raw JSON input behind a collapsed "Details" disclosure.

## 3. Small copy & metadata fixes

* **Composer provider label ("claude Claude Code")**:
  * `crates/tamma-providers/src/hub.rs:699-709` emits `provider: "claude"` (`DriverKind::ClaudeAgent::display_provider` at `crates/tamma-providers/src/ids.rs:181-188`) and `account: "Claude Code"` (falling back to `display_name`).
  * `apps/desktop/src/lib/components/canvas/Composer.svelte:37-46` joins `[provider, account]` unconditionally, producing `"claude Claude Code"`. `apps/desktop/src/lib/stores/daemon.svelte.ts:651-660` (`formatAccount`) has a similar join when `account` duplicates `display_name`.
  * Fix: format provider/account labels in a shared helper so when `account` already contains the provider name (case-insensitively) or equals it, show just the display name (`"Claude Code"`); otherwise map raw provider IDs via `providerLabel` before joining.
* **Start card command arrays & wording**:
  * `apps/desktop/src/lib/stores/projection.ts:348-356` formats `proposal.test_command` and `proposal.input.lint_command` with `JSON.stringify(...)` (producing `Test: ["npm","run","test"]`), includes raw `proposal.repo_path` in `details`, and labels `ORC.TOOL.APPROVAL_REQUIRED` as `"Approval needed"`.
  * `crates/tamma-workflows/src/engine.rs:170-174` titles `adl.issue-to-pr` as `"Issue to merged PR"`, returned as `flow_title` by `crates/tamma-workflows/src/orc.rs:709` and projected as `flowTitle` in `projection.ts:349`. Tests asserting the old title live at `crates/tammad/tests/workflows.rs:510` and `apps/desktop/src-tauri/tests/golden_path.rs:203`.
  * Fix: format command arrays as plain space-separated strings (`Test: npm run test`, `Lint: npm run lint`), omit raw `repo_path` from the visible start summary (storing it on the project for path relativization), rename the start label to `"Ready to start"`, and rename `adl.issue-to-pr`'s title to `"Fix and merge"` (also mapping legacy `"Issue to merged PR"` on event replay).
* **Decision card raw IDs ("shop-utils · task-6ad0cf4f…", "Subject wt-01a22e01-…")**:
  * `apps/desktop/src/lib/components/lawh/DecisionCard.svelte:123` renders `{project} · {decision.id}` in the card header.
  * `crates/tamma-workflows/src/engine.rs:1633` sets the diff review subject to `{"kind": "diff", "id": "wt-<worktree_id>", "revision": "<head>"}`. `apps/desktop/src/lib/lawh/document-view.ts:32-59,91-110` renders unknown object fields generically, producing section heading `"Subject"` with raw value `"wt-01a22e01-…"`.
  * Fix: show project name + plain subject (plan title or `"Change in <project>"`) in the header and in `DocumentPreview` (`extractDocumentView`), and move raw IDs (`decision.id`, `workflowId`, `documentId`, raw subject id/revision) into a collapsed `"Details"` disclosure on `DecisionCard.svelte`.
* **"Review the review and decide"**:
  * `crates/tamma-workflows/src/lifecycle.rs:1059` formats `format!("Review the {} and decide whether work should continue.", key.name().to_lowercase())`, which produces `"Review the review and decide whether work should continue."` when `key == DocumentTypeKey::Review`.
  * Fix: special-case `DocumentTypeKey::Review` to `"Check the reviewer's verdict and decide whether work should continue."` in `lifecycle.rs` and normalize any legacy replayed string in `projection.ts`.
* **"Assess ambiguity"**:
  * `crates/tamma-workflows/src/engine.rs:365` maps stage `"ambiguity"` to `"Assess ambiguity"`.
  * Fix: rename to `"Clarity check"` in `engine.rs:365` and normalize any legacy replayed title in `projection.ts`.

## 4. Two-click decisions on single-choice gates

* `apps/desktop/src/lib/components/lawh/DecisionCard.svelte:63-98,174-244` treats every decision as a two-step radio selection (`choose` sets `draft`) followed by clicking `"Lock decision"` (`decision-submit`).
* Multi-voter decisions (`quorum > 1`, e.g. `lawh-14` with `quorum: 3` and `lawh-15` with `quorum: 2` in `apps/desktop/src/test/fixtures/demo-data.ts:296,321`) need explicit vote submission and locking.
* Single-choice decisions (`quorum <= 1`, including all workflow task gates) should commit immediately in one click for non-destructive choices (`Accept` etc.), while keeping an inline confirmation step for destructive choices (`Reject`) and the feedback + confirm step for `Request revision`, and preserving explicit acknowledgement when `severity === "always_escalate"`. State remains strictly daemon-confirmed (never optimistic).
