---
schema: 1
kind: feature
pr: 1116
title: Honour the flow store's on/off switch for each flow
date: 2026-12-23
session: c683ed78-19da-47bc-b8ef-404a54f7025e
agent: claude-code
---

## What happened

The flows repository asked Desktop to read `enabled`, the on/off switch the flow store writes for each flow in the signed index. A flow that is off keeps its chosen version loaded (`Loaded::turned_off`). Runs already going finish and resume on it, but no new run starts. `workflow.shared.run` answers `flow_turned_off` and names the off flow. A start is also refused, before any step runs, when any flow in its `requires.flows` tree is off. The walk follows every way down the tree, a flow reached by more than one way once for each, and refuses with `flow_too_deep` when any way goes more than 3 levels down. A `load.leftovers` step whose stop flow was turned off after its run started refuses with `flow_turned_off`. `workflow.list` gained an `unavailable` list that keeps turned-off flows apart from broken ones (`flow_disabled`).

## What we learned

- Off must not drop the definition. A resumed shared-flow run drives from its stored graph, and the leftovers step looks up its pinned check flow in `Loaded::flows`. Removing an off flow from `flows` would break runs already going. A separate set leaves those paths untouched.
- `tamma-workflows` does not depend on `tamma-brain-client`, so the child-run depth was moved to `tamma_core::MAX_WORKFLOW_DEPTH`, which both crates use (the shepherd's ruling: one constant, not a copy plus an equality test).
- Off means off for coding and debug too (the supervisor's and flows owner's ruling). Falling back to the built-in path, as a broken flow does, was overruled. The work run keeps the request as a `flow_off` wait, and `set_shared_flows` releases it once the flow is on again.
- A garbled switch (`enabled` there but not a boolean) keeps `adl.coding` and `adl.debug` off too (main's ruling). It reuses the `flow_off` wait with its own reason, `flow_switch_unreadable`, and the note says the switch can't be read, not that anyone turned it off.
- `startable()` is shared by the catalog and the stop sweep. Putting the refusal there gave both the off rule at once. The devrun driver needs its own check in `devrun_start`, because there `startable() == None` used to mean the built-in path.

- A parked step must save what it decided before parking, or the resume decides it again. Here that meant a person's escalation answer: the supervisor ruled that asking it twice is the repeated-question defect.
- `drive_step` sets every waiting run back to running before it runs the stage. A new kind of wait needs its own early return there, or every resume or recovery drive runs the stage again. Here that refused the start again and posted a second `WORKFLOW.RUN.WAITING` event and a second `run.paused` note (caught by CI as `(2, 2)` instead of `(1, 1)`).
- Off is a local switch, so a wait on it must also end when the run would no longer start locally. Signed in to Tamma AI, a new coding or debug run starts there, where this store has no say. The release check asks which backend a new run of that kind would use, at every drive and on each sign-in.
- A wait whose release depends on what the store says has to fail closed when the store can't be read (the supervisor's ruling). That covers no saved index, a damaged one, a key that changed, and an address the app can't use. Opening the store with an unusable address used to publish nothing, and nothing looked like "no store in use", so the work was released. Only work already parked fails closed: a new start with no index runs as before.
- No cycle survives loading. A flow may not use the same primitive twice, and every `requires.flows` entry must be started by a step, so a flow starts at most one other flow, and `refuse_cycles` sees every edge. The start walk's `seen` guard was unreachable, so it was deleted; the depth limit still ends any walk. A test that claimed otherwise failed in CI on `flow_unused`.

## Keep doing

- Answer "cannot start" as a skipped reply with a reason code, as the absent reasons do, so callers such as the repository search can show a plain line instead of failing.
- Write each new store-contract test so that it fails on main through behaviour, not only by not compiling. Use a signed index with `enabled: false` and check that the start is refused.
