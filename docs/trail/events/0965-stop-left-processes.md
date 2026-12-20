---
schema: 1
kind: pr
pr: 965
title: Stop the processes Tamma's runs left behind with the shared flow project.processes.stop
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
The owner ruled that Tamma ends the processes its runs leave behind (#958). The work started by
looking for a registry to reuse. There was none: the preview server, headless Chrome, terminals
and MCP servers are held only by in-memory guards. Those guards end the process when they drop.
A daemon crash skips them, and nothing on disk says what was left running. What did exist was
the identity primitive: a process id and the OS start time (`run_ports`).

So the registry is new: `recorded_processes` (workflows schema 22), with the project, run and
thread a process was started for, its id, start time and boot id. The first version recorded
the preview from its own stage. Review asked for a choke point instead: `tamma_core::long_lived`.
`Cmd::spawn_long_lived` (or `long_lived::started` for a sandboxed check or a Windows browser)
hands the new child to the recorder the engine installs while it drives a run, right after the
spawn. The record type can only be built there, and a ratchet test fails on any place in the
run's crates that starts a program without it. Previews, the headless browser and every check
the runner starts are recorded; each record and its close are events.

`project.processes.stop` is the second shared local flow: list → stop → report, level 0 under
the owner's dial. It needs engine 2: this PR is the first after #947's release to add engine
features. The flow owns the kinds, the count and the waits; the code holds the ceilings and the
floors. A stop matches the id, the start time and the boot right before each signal (through a
pidfd on Linux), asks the whole batch first, waits once, and kills only what is still the same
process. A zombie is gone; a process the OS cannot see is never signalled and stays open. The
intent is an event written before any signal. A run that ends while the flow stops joins it
after its list, so the step lists again until nothing is new.

The issue named the action `process.stop.own`. That id already exists at level 25 as the agent
harness's KillShell. Re-levelling it would have made the agent's own stop tool never ask too, so
the flow uses a new `process.stop.recorded`.

Second review: a process is killed only when at least the grace floor is left of the step's
waits to see the kill land, and the kill's wait is charged only when a kill was sent. A kill
writes its own intent event first, as the first ask does. A signal that finds the process
already ended (`ESRCH`) reports it gone. A process with no readable boot id is not recorded,
and `PROJECT.PROCESS.NOT_RECORDED` says so. A drive that fails still stops what its ended run
left. The cloud brain's checks are recorded for their run, and a run's own test runner leads
its own process group. A record whose process the OS cannot verify is never signalled; once
it is as old as the flow's `unverifiable_max_age_ms` (floor 1 h, ceiling 7 days) it is closed
unsignalled and `PROJECT.PROCESS.AGED_OUT` says so, so such rows do not pile up. On Linux a group is signalled only while its leader's pidfd shows it
has not ended. The spawn ratchet checks each spawn on its own, ignores comments and now scans
the daemon. The engine API stays at 2: this PR and #967 both raise it, and they ship in the
same release.

Re-check: the age-out counted from the day a record was written, so an old record was closed at
its first failed read. It now counts from the first time the process could not be verified, and
a verified read starts it again. A `run-ended` trigger that joined a stop run after its last
list was dropped; that run's end now starts one follow-up for all that joined. A record from
another boot is closed as gone only when no process with its id and start time runs, because
macOS derives the boot id from the clock. The pass count and the total wait became flow
parameters. Each primitive declares which ones must run before it, and the loader refuses a
definition that breaks the order.

Those waiting triggers live in memory, so a restart lost them, and the leftovers stayed until
some later run in the same project left a process too. When Tamma starts it now runs the stop
flow once for each project with a process an ended run left open. A first start has no definitions
yet, so that stop stays owed and runs once when the host provides the flow.

No definition ships in this repository (owner ruling). With none provided, a run that leaves
processes stops nothing and `SHARED_FLOW.DEFINITION.UNAVAILABLE` says so; the records stay open.

## What we learned
Work kept only in memory needs a query at start that finds the same work from what is stored.

A trigger that is answered by a run already going may have come after that run read its inputs.
Register the trigger before looking for the run, so the run's end cannot miss it.

Look for the name in the matrix before adding an action an issue names. One id can already mean
a different actor, and changing its level changes that actor's behaviour as well.

An RAII guard is a good stop, but it is no record. Anything that must survive a crash needs a
row written while the process runs and closed by the guard after the process is gone. Recording
it from each caller misses the next caller; recording it where the program starts does not.

macOS's `proc_pidinfo` says there is no such process for a zombie, while a signal still finds one,
unless its `arg` is 1. A stopped process its parent had not collected read as unverifiable.

An id's prefix is not the run's engine. A caller that knows the engine calls it; going through the
general drive lost a debug run with another kind of id, and only a log line said so.

"The OS cannot say" must never read as "gone": a check that treats `Unknown` as ended kills
nothing wrong today and closes a row for a process that may still run. Only "no such process",
a zombie, or another start time is gone.

Run liveness differs per engine (`workflows` statuses, `dev_runs` and `requirements_runs`
`active`); a check that knows only one engine calls a live dev run ended.

A group whose leader ended is not a stopped group: a member that ignores `TERM` runs on with
its record closed. Count a group stopped only when no process of it runs (`proc_listpids`
with `PROC_PGRP_ONLY` on macOS, `/proc/*/stat` on Linux; zombies only wait to be collected),
and reach it by the group's id, which nothing else can take while it has a member.

Whether a run ended is a read that goes stale: read it with the record right before the
signal and again before the kill, not only when the list picked the record. A stop must
never run on the caller's thread: its waits hold up the call that ended the run.

After a crash a run's row can still say running while no process of the old daemon belongs
to a live turn: each record carries the instance that made it, and only the start sweep
counts another instance's record as a leftover. A second opener of the same file (CLI,
tray, tests) must never do that, or it would stop the daemon's live processes.

Signalling a group by its id after its leader ended needs its own floor: the id can name a
later, unrelated group once the old one is gone. Never the daemon's own group, and only while
every running process of it started at or after the recorded leader and is in the session the
leader was recorded in (a `setsid` launcher that ends leaves its daemon in a later group with
the same id, all of it newer). What this does not cover: a later group in the same session,
all of it newer, which needs the ids to come round within that session while the record is
open. A listing that reads nothing is not an empty group unless the OS says no such group
(`killpg` with no signal, `ESRCH`); an unreadable `/proc` is "cannot say", never "gone", but
a process that exits while its `/proc` line is read says `ESRCH`, which Rust does not map to
`NotFound`: that one is not a member.

Write a `TERM`'s intent only once it will be sent: after the target's run was asked, per
target, so no `STOPPING` exists for a `TERM` that never went out. A kill's intent is one
write for the batch, before any kill. Count records
kept for a live run in one set of ids across the list, the later passes and the signals.

A test whose failure could signal the wrong process group must run where that group is its
own: the own-group test re-runs itself in a helper that joins a fresh group a sleeper leads
and plays the daemon. A helper that led the group would be refused earlier, as the daemon's
own process, and prove nothing. A test that passes on the code before the fix pins behaviour; it is not the red test.
`a_failed_read_of_the_run_counts_as_live_and_nothing_is_killed` passed before review 3 and
stays as such a pin; the red case for a run read that fails before the `TERM` is
`a_run_read_that_fails_before_the_term_sends_nothing`.

## Open
- A trigger for "Tamma started", apart from `run-ended` (#994).
- Windows records nothing yet: no start time or boot id (#969).
- PTY terminals and MCP servers are owned by their own registries, not by a run.
- `load-leftovers` from `machine.load.check` (#959), a person asking for the stop (#966b), and
  `chat-request` (TAM-128).
- The SaaS port, through the supervisor.
