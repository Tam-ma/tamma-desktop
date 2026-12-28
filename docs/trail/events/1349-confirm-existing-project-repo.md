---
schema: 1
kind: pr
pr: 1349
title: Add per-project repository confirmation UI in Settings -> Connectors and surface repo-guard refusals locally
date: 2026-12-28
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
- Added `connector.project_repo.list` and Desktop-only purely local `connector.project_repo.remove` (`CONNECTOR.PROJECT_REPO.REMOVED` event, zero network calls) and wired both through `daemon_ops` / `daemon_op_cases` / `daemon-ops.ts`.
- Added a "Project repository" section in `ConnectorsView.svelte` showing each non-scratch project's confirmed repository with Confirm, Change, and Remove actions (showing the detected remote when unconfirmed; never auto-confirming from old syncs).
- Updated `CONNECTOR.REPO.CONSENT_REQUIRED` refusal text in `repo_guard.rs` to name the repository and direct the user to Settings → Connectors; preserved repo-guard refusal codes in `tamma-workflows` (`run_effect_for` + `WorkflowError::is_repo_guard_refusal`) with a reassurance that work is safe on its run branch; surfaced the message via `local_detail` in `brain_exec::undelivered` while keeping only `"git_action.failed"` for the server.

## What we learned
- Projects whose GitHub accounts were connected before `v0.1.84` start with an empty `project_confirmed_repos` table (by design, never auto-migrated from old syncs) and therefore need a direct confirmation path in Settings → Connectors without re-running the connect dialog.
- `brain_exec::undelivered` drops error messages on the catch-all `_ => CallOutcome::failed("git_action.failed")` arm unless the error is explicitly surfaced via `local_detail`.

## Keep doing
- Keep remote server error codes opaque (`git_action.failed`) and pass repository names and recovery guidance only in `local_detail`.
