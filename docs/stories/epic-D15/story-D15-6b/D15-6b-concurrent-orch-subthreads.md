# Story D15-6b: Concurrent Orchestrator Flows in Sub-Threads (Excluding Nested Flows)

**Wave:** 1 · **Priority:** P0 · **Repos:** `tamma-desktop`, `tamma`

## Behaviour

Implements the owner rule (*"now one thing, the orch should be able to handle multiple flows at the same time, so each flow triggered by orch is a sub thread, now this is not for nested flows"*):

1. **One sub-thread per orchestrator-triggered flow:** Every top-level flow started by the orchestrator (including `requirements`, `work`, `triage`, `debug`, `research`, etc.) spawns its own sub-thread and runs concurrently beside other active flows in the same project.
2. **Nested flows stay in their parent's sub-thread:** Any child flow started from inside a running flow (e.g., `work` → `requirements` / `plan` / `coding` / `debug` / `ui-test`, or `release` → `artifact-publish` / `deployment-pipeline`) executes inside its parent flow's sub-thread and never creates a new sub-thread.
3. **Resolve current `origin/main` conflicts:**
   - **Move `requirements` out of `orc:<project>` (`crates/tamma-workflows/src/requirements/driver.rs:99-101`, `orc.rs:2399`):** Run each requirements flow in its own flow sub-thread instead of binding it to the main project thread `orc:<project>`.
   - **Remove single-flow refusal while requirements is open (`crates/tamma-workflows/src/orc.rs:2394-2408`):** Allow the orchestrator to start a second top-level flow in a new sub-thread while an existing requirements run is open, without requiring the person's `new_request` bypass.
   - **Replace hardcoded 4-thread side-quest cap (`crates/tamma-workflows/src/orc/subthreads.rs:575`, `MAX_LIVE_SIDE_QUESTS = 4`):** Apply the parallel-flow concurrency policy decided by the owner in **D-9** (do not hardcode a cap before **D-9** is answered).

## Evidence & Contract Test

| Deliverable | Measurable result | Failure case |
|---|---|---|
| Concurrent top-level flows | Orchestrator starts `requirements` (flow A) and `debug` (flow B) in the same project while A is open → both run concurrently in distinct sub-threads; `orc:<project>` main thread stays free | Refusing flow B with `WORKFLOW.START.REQUIREMENTS_OPEN` or attaching flow A to `orc:<project>` |
| Nested flow containment | `work` spawns nested `requirements` → `plan` → `coding` → `ui-test` → all nested flows share `work`'s single sub-thread (`subthread_count == 1`) | Creating a new sub-thread for any nested child flow |
| Parallel cap policy (**D-9**) | Enforces the **D-9** owner-chosen concurrency behavior instead of hardcoded `MAX_LIVE_SIDE_QUESTS = 4` | Silently rejecting a 5th concurrent flow under an unapproved hardcoded cap |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md) · Lawh decision **D-9**
