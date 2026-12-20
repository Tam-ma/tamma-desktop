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

The Orchestrator chat and the Overview start the flow as a shared flow. The old ids still load
the runs recorded under them, and a plain start under any of them is refused.

## What we learned
A rule that suits one shared flow (one run per project at a time) can be wrong for the next.
Make it a trigger rule the definition sets, not engine behaviour.

When a flow is renamed, its old ids have three jobs: old runs must still load, new starts under
them must be refused, and anything that filters by id (here, "never read your own runs") must
include them.

## Open
- Lite and Full call it by id (TAM-128).
- The presentation limits in `render_answer` are candidates for `answer` parameters.
- The SaaS port, through the supervisor.
