---
schema: 1
kind: pr
pr: 1350
title: Confirm project repository before starting a run and add local-only mode
date: 2026-12-28
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added a pre-start repository confirmation card (`repo_confirm`) for projects with a GitHub remote and a project-bound GitHub account that have not yet confirmed their repository:
- For Tamma AI runs (`brain.run.start`), `repo_confirm_stage` runs before `POST /v1/workflows/start`, leaving zero requests on the server while the card is open or after a decline.
- For local workflows whose graph pushes or opens a pull request (`adl.issue-to-pr`, `adl.spec`), `repo_confirm_gate` pauses before stage 0 runs any AI turn.
- Projects without a remote are not asked; non-Desktop callers cannot answer `repo_confirm`.
- Added "Work only on this computer" (for this run only by default, with an optional per-project toggle stored in `connectors.sqlite` `project_local_only` and reversible in Settings → Connectors). In local-only mode, `effect:git.push`, `effect:forge.pr.create`, `effect:forge.pr.merge`, and `effect:git.merge.base` finish cleanly with `merged: false` so work stays on its own branch and never merges into local `main`.

## What we learned
- `WorkflowRow.outputs` is a `BTreeMap<String, Value>`, not a `serde_json::Value`: indexing `wf.outputs["key"]` panics when the key is absent; always use `wf.outputs.get("key")`.
- Every connector RPC in `METHODS`, including zero-argument `.list` endpoints, must validate its parameters through `parse(raw)?` so `tamma-connectors::method_contract::malformed_parameters_cannot_commit_connector_effects` rejects malformed envelopes with `InvalidParams`.
- In `adl.issue-to-pr`, `research` runs at stage 0 before `implement`, so gating only at `run_implement` would still execute AI turns before confirmation; gating at `stage_index == 0` in the stage runner catches every delivering local workflow before its first AI turn.
