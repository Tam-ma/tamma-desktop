---
schema: 1
kind: pr
pr: 966
title: Check how busy the computer is and hold heavy steps with the shared flow machine.load.check
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
The owner ruled that Tamma reads how busy the computer is, ties each busy process to what
started it, holds heavy steps when the flow's limits are crossed, and stops leftovers (#959).
Nothing in the tree read CPU, memory or the process list on all three platforms, so this adds
`sysinfo` (system only) instead of three readers to maintain. Free space is read on the
folder's own volume: statvfs, and `GetDiskFreeSpaceExW` on Windows in `tamma-providers`, where
unsafe code may live.

`machine.load.check` is the third shared local flow: read → judge → leftovers → report. A busy
process is tied to a run only when its id and start time match a row of the registry from
#965. Otherwise it is tied to an agent turn or the daemon, or it is marked "not Tamma's". The
leftovers step starts `project.processes.stop`, so the stop flow's floors apply unchanged.

The flow owns its limits: load per CPU, free memory, free disk, heavy steps at once, how long a
step queues, and how often it looks again. The engine's gate before test runs, mutation runs
and the screen check reads those limits from the same definition. The code holds only
the ceilings, at least one heavy step, and a minimum look-again interval.

The daemon turns the gate on, and test binaries leave it off. A CI runner's free disk after a
Rust build can sit under the default 5 GB, and every heavy step in the daemon's suites would
then queue for ten minutes.

The first review found the check could stop a live thread's preview on a status request, and
that the gate read the machine while holding its lock, so one hanging read stalled every heavy
step. It also found unreadable values counted as fine, and a broken flow switched the gate off.

Now `stop_on` in the flow names the triggers that may stop leftovers (a person's request, say). Reads run on one bounded worker with the flow's timeout. An unreadable input makes
its limit `unknown`, and the flow says per limit whether unknown holds. A broken flow gates with
the code's own ceilings. The queue is first in, first out, per-kind limits are flow params, and
`on_timeout` fails a step on a full disk. Cancelled runs and shutdown leave the queue.

While reworking, `shared_flow_run_in` turned out to start a run with the shipped steps rather
than the definition it checked, so no test's edited params ever reached a run (fixed in #965).

The second review found a preview a live thread still shows counted as a leftover once its run
ended, so a row with a thread is now a leftover only when the thread runtime says the thread is
gone or closed. A held step whose project has leftovers starts `project.processes.stop` once per
hold when the flow lists `heavy-hold`. A failed lookup of the run's project or folder, and a
read that panics, leave values unknown instead of failing the step. Tamma's own folder is always
read, tickets leave the line through a guard, a CPU share is measured over at least 200 ms (sysinfo's shortest interval), recorded rows
are read newest first and capped per project, and the brain's project checks are heavy steps
too. The engine API stays at 2: #965, #966 and #967 ship in the same release.

Re-check: the gate reused its last reading for any step, so one project's free disk could stand
in for another's full one; a reading is now kept for the volumes it was taken of. Leftovers are
counted with the stop flow's own list, so the check never promises a stop that flow would not
make, and `leftovers_stop_started` is said only for a new run. The stop flow's id is a
parameter, declared in `requires.flows` with a version range. A full disk always fails the step,
whatever the flow says. The kinds a thread keeps and the kind each family of checks counts as
moved into the definitions. Limits are an enum, so an unknown name has nothing to fall back to.

No definition ships in this repository (owner ruling). The gate looks the check up for each
step; with none provided, the gate holds nothing and only the code's disk floor applies.

The third review found a shutdown failed queued steps, the gate still held steps with no flow
loaded, a waited-out count stayed open for later steps, one kind with no room held up every
other kind, and a held-out check read as failed tests. Now a shutdown leaves steps for the
restart, the floor alone gates without a flow (a full disk fails the step, an unreadable one
is said once), counts are waited out in full each time, the queue admits by kind, and a check
the gate turned away is blocked (or, when Tamma is stopping, sends no receipt). The loader
refuses a leftovers flow that is the check itself, built in, or in a cycle. A CPU share over a
window older than the flow's is unknown; Windows judges CPU by how busy all CPUs were; memory
under 256 MB fails the step after the wait; a read gets at least a second. An agent turn is tied
to the project the turn registry names, so another project's chat or dev-run turn shows as
another project's.

The re-review found a shutdown or a cancel during the gate's read lost to the cut-short reading
(the step ran, or was said to have an unreadable disk). Now either wins, with or without a flow,
and nothing of the read is kept. With no CPU sample in the flow's window (the first read, or
after an idle gap) the OS takes a second sample 200 ms later instead of reporting unknown, so
the flow's `on_unknown.cpu` no longer applies to a first read. The disk floor asks for no CPU
and never pauses, and a process scan is timed after that pause. A step Tamma stopping turned
away leaves its brain run `interrupted`, as a hard stop does, never `cancelled` as a person's
cancel reads. The shutdown arms (re-run at baseline, base verification in coding and in a
session, red's run on commit A) each have a test that stops a run inside them; both completion
sweeps are tested by `verified_done::every_sweep_the_gate_turns_away_at_shutdown_leaves_its_check_for_the_restart`
(proof pending the slot run).

## What we learned
A cached reading needs its key: what was read belongs with when it was read.

Two flows that must agree on a set (what is left over) should share one definition of it: ask
the flow that acts, never keep a second copy of its rule.

A gate that reads the real machine must not reach the test suites by default. Make it the
host's choice, and give the tests a scripted source.

A held step should wake on the event that frees it: a heavy step ending notifies at once. Only
a change in load waits for the flow's next look.

A gate that waits on a clock should wait on the run's injectable clock: tests then move the
clock and wake the gate instead of sleeping, and every hold, timeout and recheck is exact.

Never read slow OS state under a shared lock: one hung read becomes everyone's hang.

A relaxation meant for measurements (look once more after a wait) must not reach counts: a
count relaxed once stays open for every later step.

FIFO across kinds is head-of-line blocking: order within a kind, let a kind with room pass.

A source that closes the gate while it is read for the Nth heavy step stops the run inside a
shutdown arm, with no hook in the code under test. Counting stops proves nothing on its own: the
gate counts every heavy step, so test runs alone can meet the count. Tell each stop by what it
hit (the gate's `closed` event names the step) and by what the run had recorded by then, and
check the run really reaches the arm: an accepted check skips its sweep.

A check that the gate is closed must come after any wait as well as before it: a shutdown that
lands during a slow read otherwise loses to the read's cut-short answer.

A reading is as old as when it was taken: stamped when the read ends, a clock move during the
read keeps it fresh forever, and a held step never looks again.

Read a query's extra column by name, not by position, when the shared column list can grow.

The wall clock can be set back. A reading whose age is below zero is stale, not fresh, and a
wait's start and deadlines move back with the clock, or the step looks never again or waits twice.

## Open
- Brain runs are not resumed locally: an `interrupted` run stays so, and on the Brain side
  the run stays open with no receipt.
- Asking for the reading in chat or from the status bar (`status-request`), and for the stop
  (`person-request`): #966b. Until then the gate reads the check's limits and nothing in the app
  starts a run of it.
- Gate events per kind in the status view.
- The SaaS port, through the supervisor.
