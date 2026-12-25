---
schema: 1
kind: pr
pr: 1103
title: Overview shows a run that waits on no person as in progress, and status checks stop re-asking themselves
date: 2026-12-23
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
Benchmark run s1 (`s1__orch-claude-opus-5-87b53600`) showed two Overview defects.

D: run `wf-01a2a30f` (`adl.issue-to-pr`) waited on its own coding run (seq 8154,
`waiting_on: "coding"`), yet the tree and subway said "Waiting on you". The model turned every
waiting stage into `waiting_on_person`. The Overview now reads the current stage's sub-thread,
which carries tammad's `sub_thread_wait_status` decision, with live tool approvals added. A
waiting stage waits on you only when that sub-thread says `waiting`. With no live stage
sub-thread, the run's flags decide (`waitingRunWorksOn`: coding wait, held for the Orchestrator,
or a wait on the machine). The station shows no "Waiting for approval or input" for a run that
waits on no one.

Review found that a timed retry still read as the person's wait. The stage-failure park
(`pause_for_retry`) sent `reason: "stage_failures"` with no bookmark. It set its stage
`waiting`, the Overview showed the raw code under the station, and `syncProjectWorkflowStatus`
counted the project as waiting on the person. Now both timed retries, that park and the
bookmarked `cloud_backoff` wait, send `waiting_on: "machine"` on `WORKFLOW.RUN.WAITING` and on
the stage sub-thread. The projection counts such a run as working and stores no reason code
for it. Older daemons don't send the field: their park still waits on you, and their bookmarked retry works.

The flow store waits (`gate: "flow_off"`) were counted as working too, all of them. Review found
that two of them, `flow_store_address_unusable` and `flow_store_client_unusable`, end only when
Tamma is started again, so the project said "Running" forever. Now only the ones Tamma ends by
itself count as working (turned off, unreadable, switch). Those two and any reason the app does
not know wait on you in the project, the sidebar and the Overview. tammad still says `running` on
the stage for all of them, so the Desktop checks the reason before that word.

E: 1,322 status-answer runs in 36 minutes, 1.6 s apart, 28 events each, 92% of the run's
40,103 events. #909 left status runs out of the fingerprint, but each run's five sub-threads
(classify, gather, reconcile, answer, fix-stale) still counted. So every answer asked again
after the 1.5 s debounce. The fingerprint now leaves out the sub-threads of status-answer runs.

## What we learned
Leaving a status check's run out of the fingerprint is not enough. Leave out everything the run
produces too, here its sub-threads, keyed by the run's `workflowId`. A wait that belongs to the
machine needs one generic engine field (`waiting_on: "machine"`), not a list of gates and reason
codes in TS. The tests replay the recorded payloads. The only change from the recording is the
home folder in `sandbox_write_roots`, which is a `/home/user` placeholder, and the Overview never
reads that field.

A wait on something outside is Tamma's only while Tamma keeps trying. Ask what ends it, and let a
reason nobody knows wait on the person.

## Keep doing
Use a recorded wait that really waits on the person as the counter-case. Here that was seq 6636,
`gate: "open_points"`, so the fix can't hide real waits. Replay what the engine really sends
for each wait (here the park's payload, with no bookmark), not a payload that looks like it.

## Open
- The Overview asks again only when its fingerprint changes. Coding-step changes stay out of
  the fingerprint, because each ask is a model call.
- A same-state round trip inside the 1.5 s debounce isn't asked (#1164).
- Which waits count as the person's is hard-coded in `sub_thread_wait_status`. It should come
  from the flow (#1165).
- Backend: `workflow_status_answer` still stores a full run for every check, even when nothing
  changed. That belongs to a separate PR, which also keeps status checks out of the
  Orchestrator prompt.
