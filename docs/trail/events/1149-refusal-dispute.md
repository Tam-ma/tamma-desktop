---
schema: 1
kind: pr
pr: 1149
title: A refusal can be disputed once, is checked again by Tamma, and the flow routes how it ends
date: 2026-12-23
session: a690b940-3d5e-4db3-bda7-8d9219bbb9e0
agent: claude-code
---

## What happened
Builds #1146 (tamma#875) for 0.1.72.
- What an agent may dispute, and where it is read:
  - the local flow path's two disputable refusals, `existing_tests_edited` and `new_tests_pass_on_base`;
  - the dispute is read from the step's JSON reply.
- Verdict: Tamma measures again itself.
  - `lifted` is settled by Tamma as a FAULT in the run.
  - `upheld` or `inconclusive` opens a `refusal_disputed` wait that offers only the outcomes the measurements allow.
- Routing: the published flow's top-level `refusal_routes` routes the answer. That field needs engine 5, so `ENGINE_API_VERSION` went from 3 to 5 (0.1.71's #1111 and #1113 take 4). A flow without routes has disputes off.
- An issue cycle's coding child holds a `refusal_disputed` wait instead of stopping, and `/active` lists such a child. Every other child wait still stops the child. The `refusal_dispute` capability stays undeclared until the gateway passes the new fields (after engine 22's first PR).
- The code holds only primitives and floors:
  - one dispute per (stage, code, subject);
  - outcome rules;
  - path containment;
  - `outcome_not_allowed`.

## What we learned
- Format errors stop `read_definition` at `schema` before any later check runs. So a check of a field's keys in code is unreachable whenever the schema already constrains them. Check in code only what the schema can't see, such as targets that must be a stage id.
- A note on an answer reaches the backend only for choices in the driver's `forwards` list. A new wait whose note matters must be added to that list.
- An engine number taken in a release branch that hasn't landed is still taken. Check the open release work before claiming the next one.
- A child's wait can't be answered while `devrun_run_child` returns at the first wait: the cycle retries the spawn, and `/active` never lists the child. Surfacing a child wait needs both the hold in `devrun_run_child` and the `/active` listing.
- The floors run only when a step changed the worktree. A dispute step changes nothing, so the refusal must be measured again explicitly (tracked edits, or the base run). Otherwise "Clean" would lift every refusal.

## Open
- Not built locally: the build slot was busy with 0.1.71, and CI compiles this PR.
- Still to do:
  - starting `desktop-debug` with `measured_failure`;
  - `flow:` route targets;
  - the cell side (engine 22, desktop-coding `refusalRoutes`);
  - Desktop reading tool-availability's `install?: {tool, how}` (with the flow-target work);
  - declaring `refusal_dispute`.
- Hole found on main: on the declarative path, a retry that changes nothing passes the floors while the earlier test edits stay in place. A failing component test for it is on its own branch; it is not fixed here.
