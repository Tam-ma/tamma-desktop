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
the identity primitive. `run_ports::ProcessAnchor` holds a process id and the OS start time, and
the local-host check already uses it to catch reused ids.

So the registry is new, and it stores exactly that anchor: `recorded_processes` (workflows
schema 21), with the project, run and thread a process was started for. The preview server
records itself, and its guard closes the row after ending the group. A row still open after its
run ended is a leftover.

`project.processes.stop` is the second shared local flow: list → stop → report. Its steps are
level 0 under the owner's dial: stopping Tamma's own recorded processes never asks. The flow
owns the defaults: kinds, whether a live run keeps its own, 50 processes, a 5 s wait and a 2 s
kill confirmation. The code holds the ceilings (200, 30 s, 5 s) and the floors:
- the id and start time must match right before each signal;
- only the run's own project's rows;
- no start time means no record and no signal;
- never process 0, 1 or the daemon;
- the group only while the process leads it;
- TERM before KILL.

Each stop is an event that carries the row id and kind, never the process id. The engine starts
the flow when a run ends with a recorded row still open.

The issue named the action `process.stop.own`. That id already exists at level 25 as the agent
harness's KillShell. Re-levelling it would have made the agent's own stop tool never ask too, so
the flow uses a new `process.stop.recorded`.

## What we learned
Look for the name in the matrix before adding an action an issue names. One id can already mean
a different actor, and changing its level changes that actor's behaviour as well.

An RAII guard is a good stop, but it is no record. Anything that must survive a crash needs a
row written while the process runs and closed by the guard after the process is gone. Then an
open row means exactly "left behind".

A process Tamma does not parent sends no exit notice. A real-process test therefore reaps its
own child on a thread and signals a channel: the test waits on that event, never on a sleep, and
the code's own poll sees the process gone instead of a zombie.

## Open
- Record headless Chrome and PTY terminals through the same `record_process` call.
- `load-leftovers` from `machine.load.check` (#959), and `chat-request` (TAM-128).
- The SaaS port, through the supervisor.
