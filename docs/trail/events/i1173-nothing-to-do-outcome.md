---
schema: 1
kind: incident
issue: 1173
title: A commit stage with nothing to commit can say nothing_to_do
date: 2026-12-24
session: f53bb4c8-0ed9-4349-aec2-1cfdf65c493b
agent: claude-code
---

## What happened
The Desktop side of Tam-ma/tamma#893. A commit stage with nothing to commit reports `action_outcome: nothing_to_do` beside `failed` and `git_action.nothing_to_commit`, only when the step's `accepts_action_outcomes` names it and only for the action `commit`.
- A gateway that answers that receipt with a 400 (one rolled back in the middle of a run) gets it once more without the value.
- The second receipt is kept in the run's row with its `step_seq` before it is sent. It is sent again only for that step. The cell's next run token drops it.

## What we learned
- A run that a restart interrupted stays `interrupted`: the app does not take it up again by itself. So the kept receipt is not reached in the app today. The restart test drives the run with a new driver.

## Keep doing
- Send a new wire value only when the step announces it, and keep the old status and note beside it.
- Store which step a kept receipt belongs to, and check it. The run token alone is not proof.
