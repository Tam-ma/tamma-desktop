---
schema: 1
kind: pr
pr: 1347
title: Paginate connect-dialog repositories, stop pre-ticking, auto-close on sync, and allow removing one synced repository locally
date: 2026-12-28
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
- Paginated `connector.account.resources` across pages (up to 10 pages; 100/page on GitHub and GitLab, 50/page on Gitea), stopping early on partial pages, deduplicating case-insensitively, and returning `repo_id`.
- Added Desktop-only, purely local `connector.sync.remove` (`connector_sync_remove` in `daemon_ops` / `daemon_op_cases`) to delete a single synced resource's `sync_cursors` and cached rows (`cached_prs`, `cached_ci_checks`, `cached_tracker_entities`, `tracker_edges`) and emit `CONNECTOR.SYNC.REMOVED` without touching the account, its credential, or the remote provider.
- Updated `ConnectorConnectDialog.svelte` to suggest the open project's repository first with a "This project" badge, leave repositories unchecked by default (no pre-ticking of `list[0]`), add a search input, confirm the open project's repository via `connector.project_repo.confirm` before syncing, and auto-close the dialog on full sync success (staying open on error or partial sync).
- Updated `ConnectorsView.svelte` with a per-resource Remove button calling `connector_sync_remove`.

## What we learned
- Pre-ticking the first discovered repository caused users to sync an unintended repository when clicking "Sync now" after connecting.
- Only returning the first 50 updated repositories made older or less-recently-updated repositories hard to find in the connect dialog.

## Keep doing
- Leave repository checkboxes unchecked by default in connect dialogs and suggest the open project's repository first.
- Keep `connector.sync.remove` strictly local with zero network calls so removing an unintended sync never touches the remote provider or disconnects the account.
