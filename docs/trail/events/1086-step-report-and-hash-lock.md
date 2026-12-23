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
- **Report:** `tamma-brain-client::step_output` reads `output.report` (`enum`, `count` 0..=1,000,000, `bool`, `sha256`) and `result_from`. The driver (`driver/engine8.rs`) adds a reply format built from those declarations to the brief and reads the values from the reply's JSON object. When they don't fit, it gives one repair turn per step (not per call) naming each problem. Any reply that does not fit makes the step's report invalid: the receipt goes without a report or result and with the note `output_invalid`, and the cell judges it. With `result_from`, the receipt's result is that field or nothing, also for a report the app computed (git-commit-push's `outcome: no-remote`).
- **Hash lock:** the app's own SHA-256 of the locking step's saved output (`local_stage_output`). The model never supplies a hash. Which stage locked which hash name is kept with the run's saved outputs in the workflow database (`Workflows::keep_hash_lock`, scope `cloud.hash_locks`; a later lock of the same name replaces it), so a new driver finds it; the driver keeps none in memory.
- **Hash match:** a `match` step reads its locked output once, recomputes the hash, and fills its brief and params from those same bytes. A repair turn rechecks the hash first. On a change it does not run and reports the recomputed hash, so the cell fires `hash_changed`.
- **Not yet supported:** a seats or `for_each` step with `output` or `hash`, and any step with `output.local`, is refused before any call (`blocked`, note `unsupported`).
- **Binds:** a gate with structured `binds` shows the output of the stage that locked the hash, checked against `binds.sha256` by the existing plan-evidence code.
- **Mock:** MockBrain gained an engine 8 catalog path (`mock/catalog.rs`) that judges receipts by the cell's rules. The red-first component test `brain_exec/tests/step_report_hash.rs` failed on main and passes here.
- **Review round (Codex, supervisor):** five findings plus lock persistence, each with a failing test first. `tests/engine8.rs` (brain-client) uses an executor whose saved output changes between reads. The restart tests stop the first service at the gate, open a second on the same folders, answer the gate at the mock, and drive the matching step with a new driver (`BrainService::driver`).

## What we learned
- The cell takes a receipt `reason_code` only for fill reasons. The contract's channel for a bad report is a receipt without that report: `JudgeOutput` then fails it `output_invalid`, after `HashDiffers` and the status checks.
- `HashDiffers` runs before the receipt's status counts. So a failed `match` receipt that carries a differing hash still fires `hash_changed` at once, without a retry.
- `latest_cloud_step_for_wait` treats a bind named `plan` as "the latest planner step". A test that names its hash `plan` passes on main by accident, so name it something else.
- An early return in `execute_step` (seats, `for_each`) skips everything added below it. A new directive field needs a check at the top that refuses the shapes the other paths can't run.
- Reading the same saved output twice (once to fill, once to hash) lets the step run on bytes nobody approved. Read once, hash that, fill from it.
- Desktop does not yet resume a run waiting at a gate after a restart (`interrupt_live_runs` marks it interrupted). Persisting the lock is still required, and the test drives the rest of the run with a fresh driver.
- `serde_json` maps sort keys: declared report fields come out by name, not in file order.
- The directive carries no `result` list and no routes. Desktop can only produce a stage's result through `output.result_from` (or the executor's own result).
- Pinning tamma-brain `a475184`'s contract here broke 3 round-trips on engine 13 `prompt` and engine 15 `orchestrator`. Its engine 8 examples equal main's fixture, so the pin was left to the PR that adds those fields.

## Keep doing
- Write the oracle (the mock cell) from the server's code, apart from the client code it checks.
- Make a hash name differ from its stage id in tests, so lookup by lock record is proven.
- Refuse `output.local` and `output`/`hash` on `seats` and `for_each` steps until their own PR (after 0.1.70); `output.rules` stays the cell's.
