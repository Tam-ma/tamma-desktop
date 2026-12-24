---
schema: 1
kind: incident
issue: 1193
title: A coding child stopped with its cycle ends the cycle cancelled, not "tries again" or failed
date: 2026-12-24
session: 641923f6-31cd-4ade-99f2-b4027a8ada5a
agent: claude-code
---

## What happened
Windows CI on #1116 failed once in `a_cycle_stopped_while_its_coding_child_waits_leaves_nothing_to_drive`
(#1124's test). `devrun_cancel_run` forgot the run's prompt wait before it recorded the
cancel. That rang the caller in `wait_inline`, which found no wait (`NotWaiting`, checked
before the stop), and `devrun_run_child` read the row while it was still active. The cycle got
`DEVRUN.CHILD.STOPPED` ("The coding step stopped before it ended. Tamma tries again.") for a
child that had been stopped on purpose. The cancel was recorded a moment later and no turn ran.

Now the cancel is recorded first, and the wait is forgotten after. Prompts that come in between
do nothing for the cancelled run. An inline child (driven by `devrun_run_child`) is rung and
drives the pass itself, which finds the run no longer active. Any other run gets a kicked pass,
which also does nothing. The test holds the stop
just after the wait is forgotten (a test hook, `wait_forgotten`) until the child has answered,
so it fails every time on the old order, with no sleeps.

`requirements_cancel_run` and `workflow_cancel` still forget first. They don't have this race:
no caller drives those runs itself and reads the row once rung (`drive_inline` is used only by
`devrun_run_child`). Recording first would be as safe there, and better when the cancel cannot be
recorded: the run would keep its wait instead of staying active with none. That is left for a
change a test can show, as no test makes a cancel's own transaction fail.

The wrong error marked the cycle as failed too. The child's `Protocol` error went up through the
parent's `drive_inner`, and `drive` recorded the cycle `failed` in `brain_runs` instead of
`cancelled`, with the child left `running` until the next start marked it `interrupted`. The same
happened before #1124 when the cycle was cancelled after it spawned a child and before the
child's row existed, or when the child's approval was refused because of the cancel. Now a
child that ends with an error while its cycle's cancel is set reports
`BrainClientError::Cancelled` (`brain_exec.rs`), and its own code is logged: at info for the
expected stop or refusal, at warn for any other code. The token is also set by a shutdown and a
sign-out, not only a cancel. The brain client then records the child `cancelled` before the cycle
returns (`fan_out` in `driver.rs`), even when the child stopped before it had a row of its own. The tammad test
cancels the cycle from the coding backend's lookup, which comes after the approval and before
the row, so the cancel lands there every time.

## What we learned
- When one thread wakes another, record the state the woken one reads before ringing it. If the
  ring comes first, the woken thread can read the old state.
- Map an error from a part that stopped because its caller was cancelled to the caller's cancel,
  not to a failure. Log the part's own code, so a real error that came with the cancel still
  shows.
- A timing race needs a test that forces the bad order. Hold the waking thread just after the
  ring, in a test hook, until the woken one has answered. Then the old order fails every time.

## Open
- A pass already going when a person cancels only the child can park a new prompt wait after the
  cancel forgot the old one. The run is cancelled, so its pass does nothing, but the wait stays
  (and can be said in the chat) until the prompts come or ended runs' waits are dropped. A
  follow-up on #1193.
