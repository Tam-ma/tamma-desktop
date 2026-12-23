---
schema: 1
kind: pr
pr: 1086
title: Step report, result and app-computed hash lock/match (engine 8)
date: 2026-12-22
session: 763bfaec-99cc-414f-80ca-85426ab214ee
agent: claude-code
---

## What happened
Desktop now uses engine 8's `output` and `hash` directive fields, which it used to parse and ignore (the cell failed those stages with `output_invalid` or `hash_missing`).
- **Report:** `tamma-brain-client::step_output` reads `output.report` (`enum`, `count` 0..=1,000,000, `bool`, `sha256`) and `result_from`. The driver (`driver/engine8.rs`) adds a reply format built from those declarations to the brief and reads the values from the reply's JSON object. When they don't fit, it gives one repair turn naming each problem. If still wrong, it sends the receipt without a report and with the note `output_invalid`, and the cell judges it.
- **Hash lock:** the app's own SHA-256 of the locking step's saved output (`local_stage_output`). The model never supplies a hash.
- **Hash match:** a `match` step recomputes the hash just before it runs. On a change it does not run and reports the recomputed hash, so the cell fires `hash_changed`.
- **Binds:** a gate with structured `binds` shows the output of the stage that locked the hash, checked against `binds.sha256` by the existing plan-evidence code.
- **Mock:** MockBrain gained an engine 8 catalog path (`mock/catalog.rs`) that judges receipts by the cell's rules. The red-first component test `brain_exec/tests/step_report_hash.rs` failed on main and passes here.

## What we learned
- The cell takes a receipt `reason_code` only for fill reasons. The contract's channel for a bad report is a receipt without that report: `JudgeOutput` then fails it `output_invalid`, after `HashDiffers` and the status checks.
- `HashDiffers` runs before the receipt's status counts. So a failed `match` receipt that carries a differing hash still fires `hash_changed` at once, without a retry.
- `latest_cloud_step_for_wait` treats a bind named `plan` as "the latest planner step". A test that names its hash `plan` passes on main by accident, so name it something else.
- `serde_json` maps sort keys: declared report fields come out by name, not in file order.
- The directive carries no `result` list and no routes. Desktop can only produce a stage's result through `output.result_from` (or the executor's own result).
- Pinning tamma-brain `a475184`'s contract here broke 3 round-trips on engine 13 `prompt` and engine 15 `orchestrator`. Its engine 8 examples equal main's fixture, so the pin was left to the PR that adds those fields.

## Keep doing
- Write the oracle (the mock cell) from the server's code, apart from the client code it checks.
- Make a hash name differ from its stage id in tests, so lookup by lock record is proven.
- Keep `output.rules`, `output.local` and `output`/`hash` on `seats` and `for_each` steps open until they get their own PR.
