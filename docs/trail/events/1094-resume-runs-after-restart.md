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
- The cell's `ActiveWait` lacks binds/timeout/fill fields, Lite has no `/active`, and children are not listed: those cases still fall back to a fresh continuation.

## Keep doing
- Test restarts through the real daemon with `MockBrain` holding a step, and mutation-check the guard (with the ledger check off, the push test never finishes).
