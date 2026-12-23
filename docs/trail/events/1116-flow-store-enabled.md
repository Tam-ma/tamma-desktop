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

The flows repository asked Desktop to read `enabled`, the on/off switch the flow store writes for each flow in the signed index. A flow that is off keeps its chosen version loaded (`Loaded::turned_off`). Runs already going finish and resume on it, but no new run starts. `workflow.shared.run` answers `flow_turned_off` and names the off flow. A start is also refused, before any step runs, when any flow in its `requires.flows` tree is off. The walk visits each flow once and goes at most 3 levels down (`flow_too_deep` past that). A `load.leftovers` step whose stop flow was turned off after its run started refuses with `flow_turned_off`. `workflow.list` gained an `unavailable` list that keeps turned-off flows apart from broken ones (`flow_disabled`).

## What we learned

- Off must not drop the definition. A resumed shared-flow run drives from its stored graph, and the leftovers step looks up its pinned check flow in `Loaded::flows`. Removing an off flow from `flows` would break runs already going. A separate set leaves those paths untouched.
- `tamma-workflows` does not depend on `tamma-brain-client`, so the child-run depth could not be imported. `MAX_FLOW_DEPTH` copies it, and a tammad test, which sees both crates, keeps the two equal.
- Load-time `refuse_cycles` only covers `load.leftovers` chains. The start-time walk still needs its own guard for flows that start each other.
- `startable()` is shared by the catalog, the devrun driver and the stop sweep. Putting the refusal there gave all of them the off rule at once. It also means a turned-off store devrun flow falls back to the built-in path, the same way a broken one does.

## Keep doing

- Answer "cannot start" as a skipped reply with a reason code, as the absent reasons do, so callers such as the repository search can show a plain line instead of failing.
- Write each new store-contract test so that it fails on main through behaviour, not only by not compiling. Use a signed index with `enabled: false` and check that the start is refused.
