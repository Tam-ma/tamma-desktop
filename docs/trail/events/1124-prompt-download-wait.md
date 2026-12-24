---
schema: 1
kind: pr
pr: 1124
title: A stage waits for prompts still downloading, then goes on by itself
date: 2026-12-23
session: fe6feb44-5249-4ce4-a866-ff8b7a3c9ce0
agent: claude-code
---

## What happened
A request made during the first prompt download (about 50 s, or as long as the computer is
offline) took a different path in each engine:
- classic planning failed with `PROMPT.NOT_FOUND`;
- a coding run stalled;
- a requirements run ran a turn with no prompt;
- a store flow start was skipped for good;
- with #1105, a downloading action ran on the role's general prompt.

Now the resolver returns `PROMPT.DOWNLOADING` with the store keys it waits for. Every engine
stops its drive and leaves the run as it is (`tamma_workflows::prompt_wait`).
`set_store_prompts` drives each run again once its keys are here. There is no wait limit. Only
the stage path waits: Settings and `config.prompt_set` show what answers now. With no store on
this computer (none set up, or nothing checks it) the daemon calls `set_prompt_store_off`, and a
missing prompt is `PROMPT.NOT_FOUND` again. Once the store answers, the chat says one line per
project and state while a run of it waits: the prompts are coming, the computer seems offline,
the store is failing, only an update helps, or a prompt cannot be saved. A cancelled or ended
run waits for nothing.

A store flow start the person or the Orchestrator asks for (`shared_flow_start`) while its flow
may still come is kept in the database (`held_flow_starts`, migration 24). Each start is kept
on its own; the same caller's same `command_id` for the same flow, project and trigger is the
one kept (Desktop's and the daemon's repository search send one), never the same input, and
never another caller's (a paired device and the person never share one). It starts
once when the flow comes, also across a restart: its `held-` id is the start's `command_id`,
and a start whose receipt is there is let go without starting again or saying anything.
`workflow.cancel` takes the id; Desktop shows a kept repository search with Cancel. Keeping
and cancelling record `WORKFLOW.HELD_START.KEPT` and `.CANCELLED`, ids only. One that ends
without a run says why in its project's chat, in the same transaction that lets it go: not
offered, a definition that did not load, a flow that does not take the start, a recent run,
waited too long, or a revoked device asked for it. One whose project is gone is only logged,
however it would have ended. A paired device's start whose device cannot be told yet (remote
access still opening, or its record unreadable) stays kept, never dropped as not allowed. It
is asked about again when remote access opens (`SaqrHost::on_opened`, on a tracked blocking
thread the drain waits for, nothing once shutdown is asked or the workflows are gone) and at
each check of the flow store, which gives the workflows the flows again; while one waits on
its asker the next check comes within a minute. A pass over the kept starts stops between
starts once the daemon stops: the rest stay kept for after the restart. Nothing is made before the host provided
the flows once: with none yet, every flow would read as not offered.
Code floors, safety only: 64 kept per project and 64 KiB each (refused with
`WORKFLOW.HELD_START.TOO_MANY` / `TOO_LARGE`). A kept start has no age limit unless its flow's
trigger sets one (`held_start_max_age_secs`, engine 3, at least 1 s); Tamma sets no most and
no default: the flow decides. With no flow store on this
computer the daemon calls `set_shared_flows_off`: nothing is kept, and those kept end. Tamma's
own starts are not kept, and schedules never start store flows.

## What we learned
- One error code reached four engines, and each handled it its own way. A silent `warn` and a
  `?` gave two different outages from the same missing file. A new error kind needs a trace
  through every caller of the port (`stage_role_prompt`, the requirements and devruns
  `role_prompts` sites), not only the one that was reported.
- A wake-up that comes from outside the drive must be consumed by the drive's claim. The
  classic loop returns with `claim.finish(true)`, as the limits wait does, or a kick that
  arrives mid-drive is lost.
- The prompts' store hook feeds the threads' copy of the prompts. Waits are released after it
  runs, or a woken run reads the old copy and waits again.
- Two PRs took migration 24 at once (#1111 too). The table is made with `IF NOT EXISTS` by its
  migration and again on every open, so it never hangs on its number: a file stamped 24 by the
  other change still gets it.
- A fake port that answers less than the real one tests a product that does not exist. The
  fake prompt store first failed a run whose action prompt was unlisted, while the real
  resolver falls back to the role's `_system`. Make a fake answer the way the real one does,
  and compare a run that waited with a control run by status, escalation and verdict, not by
  status alone.
- Anything kept for later needs bounds and an end the person sees: code floors on count and
  size, an age only when the flow sets one (a ruled "no limit" default stands), and a line for
  every way it ends.
- `&self.db()?` does not coerce a `MutexGuard` to `&Connection`: `?` fixes the type first.
- A hook that runs work at "something opened" runs before what that work needs may be there:
  gate it on a flag the other side sets (the flows provided once), not on the order the
  daemon wires things in.
- A check that cannot answer yet is not a "no". Make it three-way (yes, no, cannot tell yet),
  keep what waits on "cannot tell", and look again when the answer can come; a wrong refusal
  that drops the work is the fail-silent kind of error.
- A test of a bound must fail when the comparison is turned around or made inclusive: test
  each side and the bound itself, by id, not only by counts.
  Bind the guard (`let conn = self.db()?;`), as the file's other callers do.
- A test clock gives every row the same `held_at`: order kept rows by `rowid`, never by a
  random id, or "in the order made" is flaky.

- A caller that drives a run inline (a Tamma AI cycle's coding child) cannot hand a wait to
  the background driver: the caller must wait too, and forget the wait when it stops, or the
  background drives an orphan. Mark such runs at the wait list, not at each call site.
- A status line driven by "the last file fetched" lies when later files succeed: derive it from
  what the waiting runs need, worst result of the check wins.
- A fast retry "while anything waits" polls forever. Keep the fast ones few, then grow to a
  ceiling, and end any wait whose answer can never come (remote access known off) with a code
  and a line. One whose answer may never come (remote access still opening) ends too: at the
  flow's age if it sets one, else at a named client floor.
- Resolve a stage's prompt before its side effects (dependency check, test baseline, snapshot):
  a stage that waits must have done nothing.

## Keep doing
- One in-memory wait list keyed by run id, woken through `kick`. Recovery drives the runs again
  after a restart, so runs need no new status or column; only kept flow starts, which have no
  run yet, are stored.

## Open
- The red runs on main and the green local runs are still owed. They wait for the benchmark
  hold to lift and the shepherd's go.
