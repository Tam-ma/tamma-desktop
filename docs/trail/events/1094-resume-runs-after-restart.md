---
schema: 1
kind: pr
pr: 1094
title: A Tamma AI run goes on after a restart instead of ending
date: 2026-12-22
session: e6a2cabc-2d51-4163-90f3-192f3cddb3d9
agent: claude-code
---

## What happened
A graceful stop cancelled every live Brain run (the driver read Tamma's own shutdown as a person's cancel, so the run ended `cancelled` and the workflow `TAMMA_AI.CANCELLED`, #1088), and a hard stop left the run `interrupted` and the engine started a fresh continuation that repeated finished steps. Now a stop leaves the run `interrupted`; `BrainService::resume_run` picks the same run up from `/v1/workflows/active` (same question at a wait, the current step again via `respond {resume_state}`, the cell's own end when the wait expired), one driver per run. The engine resumes once before any continuation and posts one plain chat line. A resumed push/PR/merge that already happened reads the effect ledger and is not done again. Three daemon tests (gate, mid-step, after a push) were red on main and are green.

## What we learned
- A cancel token shared by "person cancelled" and "app stopping" must be told apart at the driver, or every restart becomes a cancel.
- A call cut off by a stop must record no step outcome; a recorded `blocked` makes the completion check fail the resumed run.
- Tamma's git disables hooks and a remote-less push is "local", so count `WORKFLOW.EFFECT.COMPLETED` effects, not remote hook runs, to prove one push.
- The cell's `ActiveWait` lacks binds and fill fields, so an approval shown again from it is checked against nothing and can only be declined (fail closed). On Lite there is no `/active`: `respond {resume_state}` shows the same wait again with the same token, binds, deadline and marks kept as the cell sent them. A run at its children still falls back to a fresh continuation.
- A run missing from `/active` is not ended (the gateway leaves out runs it cannot read, tamma-brain #115): ask the run itself, and follow the cell's own ending only when it refuses that for good.
- An event history can be incomplete (engine 20 `history_incomplete`): no ending found in it is not "not ended". A refused resume with an incomplete history is escalated, never redone by a fresh run.
- A 401 is not always the seat's: `run_token_expired` is the run's refusal, and refreshing the seat for it spends the single-use refresh value. Only a seat 401 refreshes.
- A delivery of an unverified change must not ask for an approval: no answer can make it good, so the person approves the same push over and over. It now reports `needs_revision` with `git_action.unverified_change` and the flow sends it back to its checks; `requires_approval` is only for a verified change. A restart that finds the checkout changed goes on in it as it is, one removed is made again from the run's branch and saved commit without asking, and with the change gone the checks send the work back to be done again. `workflow.status` carries a `notice` saying which, until the new checks pass.
- A Tamma AI change is a `commit-tree` commit the run branch does not have: a checkout made again from the branch alone does not hold it, so it is made from the saved commit's tree.
- A stop that cuts off a turn is not a failed turn: it keeps the change's checks (the floors and the restart's checkout check judge any change), or a stop during review makes every restart verify again.
- A checkout folder a person deleted leaves Git's entry, still under Tamma's `tamma-op:` lock, which `git worktree prune` skips: unlock, then prune, before making it again.
- What a run keeps in memory across steps is lost on a restart unless it is stored with the run: a `for_each` stage chained to an earlier one read that stage's own output as its target list after a resume. The target-list history (ids, digest, each target's outcomes) is now kept in `brain_runs`. A stage run again after a stop inside it replaces its own entries, and a run from before the column existed (`NULL`, where new runs start with `{}`) fails closed at its first `for_each` stage with its own code (`BRAIN.STARTED_BEFORE_UPDATE`), so the app can say in one plain line that the work must be started again. A new failure code also needs its own `orc::run_failed` branch: anything else wakes the Orchestrator to resume or restart the work, which loops on a failure a resume cannot fix.
- A restore must keep what it found before any later step can read the old state. One that changes things (makes a checkout again, writes a notice) and keeps nothing is undone by the next: a resume tried again later restores again, and read the checkout the first one made as one a person changed, so a lost change was dropped and the base tree passed the checks and was pushed. Keeping it is not enough while a try that never drives the run (a retry, or the loser of two tries at once) also restores: the restore now runs only in `BrainService::resume_run`, once it holds the run and the cell said where it is (`ExactCallExecutor::resuming`). The restart tests make the first resume try fail.
- "Try again later" has two causes that must not share a count: this computer cannot ask (signed out, consent, a kept state it cannot read), which waits as long as it takes, and the cell cannot answer (5xx, 429, unreachable), which a fixed code floor bounds (12 in a row, until a flow sets it: TAM-155; the definition's params could not carry it, as start params refuse unknown fields). Past the bound the person is asked (`resume_tries_spent`); any other 4xx is the cell's answer and is never asked again.
- A cell on engine 21 (tamma #874) answers a resume of a finished run with its ending, not 409. Read that as the run's end, never as "it went on": nothing is restored, no line says it went on, and nothing fresh starts. `ended_by_cell` is only a note. An ending the cell made is no failure of Tamma's.
- An escalation's English text belongs in the app, not the store: the engine keeps a `reason_code`, and the app words it in the person's language. An escalated run must also drop the stop's error code, or the planner reads it as failed.
- A truncated event list cannot prove a wait still open, either: with `history_incomplete` and no closing event the driver asks the run itself (the open list on Full, `respond {resume_state}` on Lite) and escalates when it still cannot tell.
- A try that finds another try driving the run, or that finds Tamma stopping, must say so and nothing else: "already driven" read as "went on" posts a chat line for a run this try never touched.
- A restart test that drops "the change" must name every commit the run keeps for it: the commit step makes its own commit of the same tree, so deleting only the implement commit left the delivered one, and the checkout was made again holding it.
- A guard that allows one try per drive must be re-armed once the try succeeds. The engine tried a resume once per run per drive, so a run that went on and was stopped again while the same drive still watched it fell through to the fresh-continuation arm during shutdown, and that start's `cancelled` failed the work. A second stop is a new stop.

## Keep doing
- Test restarts through the real daemon with `MockBrain` holding a step, and mutation-check the guard (with the ledger check off, the push test never finishes).
- When concurrency cannot be forced in a test, test what each side may do: a try that does not drive the run makes nothing and says nothing (checked between two failed tries), and a second restart in a row reads what the first one kept.
