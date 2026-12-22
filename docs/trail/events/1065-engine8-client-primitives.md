---
schema: 1
kind: pr
pr: 1065
title: Add Engine 8/9 client primitives, on-device from_labels, Q-D3 review progress, and git-commit-push no-remote report
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added the first `v0.1.70` Engine 8/9 client primitives across `tamma-workflows`, `tamma-brain-client`, and `tammad`:
- **On-device `from_labels` tables (`tamma-workflows::from_labels`):** validates a required `"*"` fallback entry, rejects duplicate keys and free-text mapped values, preserves exact file/document key order via `MapAccess`, and evaluates issue labels strictly on-device without sending label text to Brain.
- **Q-D3 catalog review progress (`tamma-workflows::review_progress` + `DaemonExecutor`):** tracks per-`(workflow_id, run_id, stage_id)` `ReviewLoop` state locally (with sequence-ordered eviction so the newest/current stage never self-evicts), extracts major/security finding ids via `read_review_issues`, runs `review_loop::judge` using the current revision's `last_verify_passed` and verified tree/commit hash (gated strictly on `StepDirective::expects_review_progress()` so legacy reviews never mutate catalog review state), and reports `"approved"`, `"progress"`, or `"stuck"` in `StepReceipt.report` and `StepReceipt.result`.
- **Flows `git-commit-push.push` `no-remote` report:** added `"no-remote"` to `HYGIENE_STEPS` and `git_commit_push::STEP_OUTCOMES`; when `git-commit-push.push` (or `push` on workflow `git-commit-push`) returns `ActionOutcome::Done` with receipt note `git_action.no_remote`, `RemoteRunDriver::execute_step` sets `report.outcome = "no-remote"`, leaving `pushed`, `not-requested`, and `blocked-secret` unchanged.
- **Engine 8/9 & gateway `#81`/`#85` wire support:** added closed-scalar `ReportValue` (enum token, non-negative count, bool, or 64-hex sha256; free text stripped at serialization time), `StartRunRequest.inputs` (with `validate_start` enforcement and `RunStartParams.inputs`), `StepReceipt.report` (stripped by `desktop-triage` sanitizers), `StepDirective.{output, hash}`, `AwaitHumanDirective.timeout: "none"` (no deadline, atomic `AnsweredBy::Auto` refusal in `HumanWaits::answer`, ignores `RUN_HUMAN_WAIT_EXPIRED`), `RunSummary.reason_code` (persisting `"It failed, and the undo failed too."` on `not_delivered` + `undo_failed`), new `ErrorCode` variants, and retryable HTTP `503`.

## What we learned
- `ReviewIssue::is_blocking()` is scoped to coding self-review categories (`security`, `acceptance`, `plan`, `regression`), whereas catalog review progress needs `is_blocking() || is_major()` and must return `None` when no major/security ids are present so `review_loop::judge` applies its `NO_IDS` stop rule instead of treating empty lists as perpetual progress.
- `serde_json::Map` sorts keys alphabetically unless `preserve_order` is enabled; deserializing `FromLabelsTable` directly through a `MapAccess` visitor preserves exact file order independent of `serde_json` features.
- In `tamma-brain@21b04db6`, `StepDirective.output` nests report field schemas under `output.report`, so `StepDirective::expects_review_progress` inspects `output.report` first (falling back to top-level `output`).

## Keep doing
- Enforce closed wire shapes (`ReportValue`, `StepReceipt.report`, `StartRunRequest.inputs`) in custom serializers AND `validate_start` so free text can never leave the device.
- Check the pinned contract file directly before finalizing wire field shapes.
