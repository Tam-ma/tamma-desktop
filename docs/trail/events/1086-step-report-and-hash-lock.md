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
- **Report:** `tamma-brain-client::step_output` reads `output.report` (`enum`, `count` 0..=1,000,000, `bool`, `sha256`) and `result_from`. The driver (`driver/engine8.rs`) adds a reply format built from those declarations to the brief and reads the values from the reply's JSON object. When they don't fit, it gives repair turns per step (not per call) naming each problem: `output.repair_turns` (0 to 3, default 1), a bound the flow sets. Any reply that does not fit makes the step's report invalid and ends the step's calls there (a push after an unread report would act on nothing; `after_calls` are reported `skipped`): the receipt goes without a report or result and with the note `output_invalid`, and the cell judges it. With `result_from`, the receipt's result is that field or nothing, also for a report the app computed (git-commit-push's `outcome: no-remote`). A field the executor computes (a review's `progress`) is never read from the reply or asked for; when the executor did not supply it, the report is invalid. A turn that did not succeed is not read: its receipt keeps only the computed values, so a review sent back still carries `progress` and its result.
- **Hash lock:** the app's own SHA-256 of the output the step's provider turn saved: exactly that row (stage, step and role), not the newest output of the stage, which may be an app call's. The model never supplies a hash. Which row locked which hash name is kept with the run's saved outputs in the workflow database (`Workflows::keep_hash_lock`, scope `cloud.hash_locks`; a later lock of the same name replaces it), so a new driver finds it; the driver keeps none in memory. Each Brain run keeps its own newest 64 locks, and its locks go when it ends. A lock list that does not read is logged (scope and error kind) and counts as no lock.
- **Hash match:** a `match` step reads its locked output once, recomputes the hash, and fills its brief and params from those same bytes. The turn's own inputs (`reads_stages`, the role lookups) pin that row too: `cloud_turn_inputs` checks it still hashes to the given value in the same read that builds the inputs, and drops every other output of that stage, so a row changed after the driver's check never reaches the model (the turn fails `hash_changed`). A repair turn rechecks the hash first. On a change the step does not run and reports the recomputed hash, so the cell fires `hash_changed`.
- **Not yet supported:** a seats or `for_each` step with `output` or `hash` is refused before any call (`blocked`, note `unsupported`). So is any step with `output.local` here; the pull request built on this one runs those and refuses only `local.sections` and `local.documents`.
- **Binds:** a gate with structured `binds` shows exactly the output row that locked the hash, checked against `binds.sha256` by the existing plan-evidence code.
- **Mock:** MockBrain gained an engine 8 catalog path (`mock/catalog.rs`) that judges receipts by the cell's rules. The red-first component test `brain_exec/tests/step_report_hash.rs` failed on main and passes here.
- **Review round (Codex, supervisor):** five findings plus lock persistence, each with a failing test first. `tests/engine8.rs` (brain-client) uses an executor whose saved output changes between reads. The restart tests stop the first service at the gate, open a second on the same folders, answer the gate at the mock, and drive the matching step with a new driver (`BrainService::driver`).
- **Review round (Fable):** seven findings, each with a test. Turns that did not succeed keep the computed report. A computed field is never read from the reply. Match turns pin their input. Locks name their row. Dead code is removed: `HashRule::name`, a `sha256` field kept from the executor, an `ok_or` that could not fail. The repair turns are a flow bound. Locks are capped per run. A corrupt lock list is logged.
- **Second review round (Fable):** the first round's seven findings were fixed. Four more fixes, each with a test. The hash for a `sha256` field or a lock is now taken right after the turn, once, so output that was cut when saved stops the step before a commit or a push. An output that a kept lock names is never evicted, and a verify gate's `app` output no longer makes the turn's output look superseded. An invalid report carries no result of the executor's. A step whose own calls were skipped reports `failed`, as one with skipped `after_calls` did.
- **Third review round (Fable):** the last two limits are closed.
  - *The lock comes first.* It is kept right after the turn. A store that refuses it stops the step with `hash_missing`, so no commit or push runs. The lock also stores what the name was of before. When the step does not succeed, that is put back: a failed step locks nothing. After a crash between the two, the unsettled lock is still in the database with the earlier output beside it. The next step that locks the name goes back to that one if it fails, not to the output of the step nobody heard of.
  - *Locked outputs do not count.* The newest 32 unlocked outputs are kept, besides the locked ones and those a lock may go back to. When a run ends in any way, its locks go and its outputs count again.
  - *What is left:* a run that stopped with Tamma did not end, so it keeps its locks (at most 64, each output at most 64 KiB) until its work item goes. Desktop does not take such a run up again today.

## What we learned
- A check made when the receipt is built is too late for a step with several calls: they have all run by then. What a later call depends on has to be checked before it.
- The cell sends a `failed` receipt and a `succeeded` one without its report the same way: the same retries, then the `failed` route. Only the reason differs (`stage_failed` or `output_invalid`); the receipt's note keeps the cause.
- The cell takes a receipt `reason_code` only for fill reasons. The contract's channel for a bad report is a receipt without that report: `JudgeOutput` then fails it `output_invalid`, after `HashDiffers` and the status checks.
- `HashDiffers` runs before the receipt's status counts. So a failed `match` receipt that carries a differing hash still fires `hash_changed` at once, without a retry.
- `latest_cloud_step_for_wait` treats a bind named `plan` as "the latest planner step". A test that names its hash `plan` passes on main by accident, so name it something else.
- An early return in `execute_step` (seats, `for_each`) skips everything added below it. A new directive field needs a check at the top that refuses the shapes the other paths can't run.
- Reading the same saved output twice (once to fill, once to hash) lets the step run on bytes nobody approved. Read once, hash that, fill from it.
- Desktop does not yet resume a run waiting at a gate after a restart (`interrupt_live_runs` marks it interrupted). Persisting the lock is still required, and the test drives the rest of the run with a fresh driver.
- The cell never judges the report of a `needs_revision` receipt: `ReviseOrEscalate` runs before `JudgeOutput` and reads neither report nor result. The bridge refuses only a malformed one. Keeping the computed values there is harmless and restores what main sent.
- A check that runs before the executor reads again is not enough. The read that feeds the model must itself check, or receive, the checked bytes.
- A stage can have more than one saved output (a model turn, then an app call's). "The stage's output" has to name a row.
- `serde_json` maps sort keys: declared report fields come out by name, not in file order.
- The directive carries no `result` list and no routes. Desktop can only produce a stage's result through `output.result_from` (or the executor's own result).
- Pinning tamma-brain `a475184`'s contract here broke 3 round-trips on engine 13 `prompt` and engine 15 `orchestrator`. Its engine 8 examples equal main's fixture, so the pin was left to the PR that adds those fields.

## Keep doing
- Write the oracle (the mock cell) from the server's code, apart from the client code it checks.
- Make a hash name differ from its stage id in tests, so lookup by lock record is proven.
- Ask, for every bound in code, whether a flow should set it, and give it a default and the app's ceiling.
- Refuse `output`/`hash` on `seats` and `for_each` steps until their own PR (after 0.1.70); `output.rules` stays the cell's.
