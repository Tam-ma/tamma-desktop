---
schema: 1
kind: pr
pr: 953
title: A refused run's outcome is read from its record, not its removed folder
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
`above_dial_and_always_ask_pipelines_are_refused_by_the_orchestrator_with_no_card_at_dial_75`
failed on Linux CI (#948) with NotFound reading `x` from the run's worktree. The refused turn
fails the research step. `fail_workflow` then archives the run's checkout (`capture_failed`)
and removes it (`remove_failed`), by design. The test waited only for the turn and read the
folder afterwards, so under load the removal won. The refused branch now waits for the run to
settle as failed and asserts no `STEP.WORKTREE.CHANGED` for it. It checks only the person's
checkout.

## What we learned
- A failed run's checkout is the product's to remove. A test that needs to know whether a step
  changed it should ask the read-only watch's record. That record is written before the step
  fails, so it is never raced.
- A check like `read_to_string(...).ok() == None` passes vacuously when its folder is gone.
  "Absent" must be asked of something that still exists.
- Ruled out before calling it a test race: the fixture provider never runs a refused command,
  `x` is committed in the checkout's base, and failure cleanup never touches the person's
  checkout.

## Keep doing
Wait on the run's own state (`settled`) before reading anything a state change may remove.
