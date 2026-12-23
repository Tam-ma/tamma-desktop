---
schema: 1
kind: pr
pr: 1111
title: Status checks stay out of the Orchestrator's prompt; unchanged checks store nothing; prompt sections are sized every turn
date: 2026-12-23
session: 29e32db8-c192-4ffd-baea-fa14044b81f2
agent: claude-code
---

## What happened
In a saved 0.1.69 benchmark run, the Overview made 1,322 status checks in 36.5 minutes, about one every 1.66 s. Each was a stored `status-answer` run (issue `status-overview-<uuid>`, origin `direct`) with 28 events, all tagged with the run: five stages, each with spawn, started, checkpoint, completed and status events, plus run started, answered and completed. The Orchestrator's prompt reads recent events and runs, each section up to a fifth of the window (200,000 characters at 1M tokens), so status checks filled both sections.

The fix is in three parts:
- The `status-answer` definition declares `status_check`. Each run carries it in its params, and every `WORKFLOW.RUN.STARTED` says it, true or false. The prompt leaves out those runs, their events and them in its count of active runs. Desktop's `isStatusAnswerRun`, which the Overview fingerprint uses, now reads the run's mark; the flow id is used only for start events that predate it. Migration 24 marks the status runs already stored.
- Finished runs' results are cut to the background threads' 2,000 characters, with where to read everything (`workflow.status`).
- An Overview check first runs the gather read with no run stored. If the read matches the newest stored check's `inputs_fingerprint`, that check's answer stands and nothing is stored.

Every Orchestrator turn now emits `ORC.PROMPT.SIZED` (sizes only), and the run timing shows it on Orchestrator turns.

## What we learned
- The gather reads only Tamma's own database (tasks, runs, events, thread notes, local issue links). A fingerprint of the same read is therefore exact, with no second list of sources to keep in step. Use a constant run id for the unstored read, or the run's own id makes every read different.
- Events are append-only and get relayed to the store, so a run that is deleted afterwards cannot work as an "ephemeral" run. Skipping before the run starts is the only way that stores nothing.
- The status checks' events all carry a `workflowId` tag, so a single tag join against the run's marker removes all 28.

## Keep doing
- Mark a flow's behaviour on its definition and carry it onto the run; don't match ids in code.

## Open
- The stored shared flow `status.report` (Tam-ma/flows) does not read `status_check` yet. The key needs agreement with the flows thread first.
- The Overview's re-ask loop (every 1.6 s) is fixed on the frontend in a separate change.
