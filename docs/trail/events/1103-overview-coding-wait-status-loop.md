---
schema: 1
kind: pr
pr: 1103
title: Overview shows a coding wait as in progress, and status checks stop re-asking themselves
date: 2026-12-23
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
Benchmark run s1 (`s1__orch-claude-opus-5-87b53600`) showed two Overview defects.

D: while run `wf-01a2a30f` (`adl.issue-to-pr`) waited on its own coding run (seq 8154,
`waiting_on: "coding"`), the tree and subway said "Waiting on you". The projection always marks
the stage `waiting` on `WORKFLOW.RUN.WAITING` and gives only the sub-thread `waitingStageStatus`.
The model mapped every waiting stage to `waiting_on_person`. Now `stageWorkStatus` gives a waiting
current stage its run's state (`runStatusToWorkStatus` already reads `codingWait` and
`heldForOrchestrator`). The station's reason no longer says "Waiting for approval or input" for
such a run either.

E: 1,322 status-answer runs in 36 minutes, 1.6 s apart, 28 events each, 92% of the run's 40,103
events. #909 left status runs out of the fingerprint, but each run's five sub-threads (classify,
gather, reconcile, answer, fix-stale) still counted, so every answer asked again after the
1.5 s debounce. The fingerprint now leaves out sub-threads of status-answer runs.

## What we learned
Leaving a status check's run out of the fingerprint is not enough: leave out everything the run
produces. Here that was its sub-threads, keyed by the run's `workflowId`. The tests replay the
recorded payloads. The only change from the recording is the home folder in `sandbox_write_roots`,
built at run time for the CI instance guard.

## Keep doing
Use a recorded wait that really waits on the person as the counter-case. Here that was seq 6636,
`gate: "open_points"`, so the fix can't hide real waits.

## Open
Backend: `workflow_status_answer` still stores a full run for every check, even when nothing
changed. An ephemeral run, or skipping storage when the inputs match the last check, needs an
input fingerprint in tammad and changes to `workflow_start`'s stored run. That is left for a
follow-up.
