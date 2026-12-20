---
schema: 1
kind: pr
pr: 967
title: Run the status answer as the shared local flow status.report
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
The owner ruled that #894's status answer becomes a shared local flow that Local, Lite and Full
all call (#957), reusing its code rather than rewriting it. `status.report` is now a shipped
definition with five steps. Each step is a primitive that calls the existing
`run_status_answer`, under the same `fs.read` action key the step had before, so no status
logic and no level changed.

The rows read per source and the number of gather loops became the flow's parameters. The old
constants are now the ceilings, and the shipped defaults equal them, so nothing reads less than
before. A run recorded before the change has no parameters and reads with the ceilings.

Two things the repository flow never needed had to be added. A deliverable step (`answer`)
went into the definition format. A trigger rule `each_start_runs` gives every status question
its own run: the shared-flow start otherwise answers with a run already going, which would have
given one person's question another question's answer.

The Orchestrator chat and the Overview start the flow through `workflow.shared.run`, like any
other caller. The old ids still load the runs recorded under them. A `workflow.start` under an
old id starts `status.report` and records the id on the start event (`started_as`); a plain
start of `status.report` is refused.

Review changes: the steps now find each other by action, not by step id, so a definition may
name its steps freely; the load refuses a deliverable that is not a step and status steps out
of order. `max_gather_loops` counts loop-backs (0 gathers once; the shipped 2 is the old three
gathers). Events carry the flow and the version the run pinned through the shared `FlowStamp`;
a run from before the flow carries no version rather than a null one. The engine API is 2 and
the flow needs it: an engine-1 build refuses the flow by name (tested through
`load_for_engine`). #947 had a bug where a start used the shipped graph instead of the loaded
one; starts now take the loaded definition.

Second review: the alias moved into the engine's one start function, so a Tamma turn's start,
a start refused while requirements are open and a retried command behave as they did under
the old id. `started_as` comes only from that start path, never from a caller's input. The
answer event carries the flow and version too. A step naming no primitive is refused, rather
than falling through to the last primitive.

## What we learned
A rule that suits one shared flow (one run per project at a time) can be wrong for the next.
Make it a trigger rule the definition sets, not engine behaviour.

When a flow is renamed, its old ids have three jobs: old runs must still load, new starts under
them must reach the new flow, and anything that filters by id (here, "never read your own runs")
must include them all, in every query, built from one list.

Finding a step by its id ties the code to one definition's names; finding it by its action lets
the definition own its names, and the load can check the order instead.

## Open
- Lite and Full call it by id (TAM-128).
- Whether the status steps keep level 0 for every source is #968.
- The SaaS port, through the supervisor.
