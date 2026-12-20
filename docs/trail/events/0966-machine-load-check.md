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
`sysinfo` (system and disk only) instead of three readers to maintain.

`machine.load.check` is the third shared local flow: read → judge → leftovers → report. A busy
process is tied to a run only when its id and start time match a row of the registry from
#965. Otherwise it is tied to an agent turn or the daemon, or it is marked "not Tamma's". The
leftovers step starts `project.processes.stop`, so the stop flow's floors apply unchanged.

The flow owns its limits: load per CPU, free memory, free disk, heavy steps at once, how long a
step queues, and how often it looks again. The engine's gate before test runs, mutation runs
and the screen check reads those limits from the same shipped definition. The code holds only
the ceilings, at least one heavy step, and a minimum look-again interval.

The daemon turns the gate on, and test binaries leave it off. A CI runner's free disk after a
Rust build can sit under the default 5 GB, and every heavy step in the daemon's suites would
then queue for ten minutes.

## What we learned
A gate that reads the real machine must not reach the test suites by default. Make it the
host's choice, and give the tests a scripted source.

A held step should wake on the event that frees it: a heavy step ending notifies at once. Only
a change in load waits for the flow's next look.

A test that has to know a hold happened can wait on the event sink. A harness condvar notified
on each recorded event replaces sleeps and polling.

## Open
- The status icon showing the reading (`status-request` is declared).
- The SaaS port, through the supervisor.
