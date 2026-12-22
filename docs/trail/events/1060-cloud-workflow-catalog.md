---
schema: 1
kind: pr
pr: 1060
title: Dynamic Brain playbook catalog, delivers_changes, and workflow-backed brain.run.start
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
- Added `GET /v1/lite/workflows/catalog` (and `GET /v1/workflows/catalog` for Full, treating 404 as unavailable until deployed) with bearer + DPoP + protocol/capability headers, `ETag`/`If-None-Match` (`304`) caching in `brain.sqlite` (`workflow_catalog`), `WorkflowCatalogResponse` / `WorkflowCatalogEntry` / `WorkflowCatalogTier`, `StartRunResponse.delivers_changes: Option<bool>`, and the `brain.catalog` RPC method.
- Replaced hardcoded `CLOUD_PLAYBOOKS` with dynamic `tamma-ai.<playbook>` workflow definitions (`CLOUD_PREFIX` / `built_in_prefixes` in `flow-catalog.v1.json`) and dynamic `flow_roles` from the cached catalog.
- Updated `orc.rs` to build the chat prompt from available catalog entries only, exclude and refuse `available: false` playbooks with their neutral reason, refuse unknown playbooks, and refuse honestly when no catalog is available or cached (zero fallback to built-in IDs).
- Routed `brain.run.start` through real `tamma-ai.<playbook>` `WorkflowRow`s (`create_cloud_workflow_for_brain_run`, `bind_cloud_workflow_run`, `finish_cloud_workflow_run`) with `DaemonExecutor` bound to the workflow row so standalone workflow-less runs are eliminated.
- Added `delivers_changes` completion semantics (pinned `StartRunResponse` > cached catalog > fail-safe `true`): non-delivering playbooks skip `test_command_gate`, record per-step outcomes and redacted results, post the redacted result once to chat (`tamma_ai.result`), and pass completion without waiting for landed git changes while failing if any step failed or was refused/blocked.

## What we learned
- `recorded_brain_completion` used `json_extract(w.outputs, '$.' || substr(w.definition_id, 10) || '.run_id')`, which broke on playbook IDs containing dots (like `feature.v1` or `provider_turn.v1`) because SQLite interprets unquoted dots as nested paths; quoting the key (`'$."' || ... || '".run_id'`) fixes lookup for all valid wire IDs.
- Moving `brain.run.start` onto real `WorkflowRow`s activates `keep_cloud_output` and `record_cloud_result` locally in `workflows.sqlite`, so tests verifying zero `compiled_brief` (`MARKER`) bytes on disk must not reuse the `compiled_brief` sentinel as the scripted provider's local output text.
- Binding `run_id` and `delivers_changes` onto the `WorkflowRow` must happen in an `on_started` callback before the driver task spawns, otherwise synchronous `wait: true` runs execute `on_finish` before the workflow row knows its `run_id` or `delivers_changes`.

## Keep doing
- Quote dynamic JSON object keys in SQLite `json_extract` paths whenever the key can contain `.` or `:` (such as wire IDs).
- Keep `StartRunResponse.delivers_changes` authoritative over cached catalog entries, with `None` failing safe to `true`.
