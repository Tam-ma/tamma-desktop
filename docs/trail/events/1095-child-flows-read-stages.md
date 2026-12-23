---
schema: 1
kind: pr
pr: 1095
title: Child flows read parent stages and parents read child results
date: 2026-12-22
session: e4d51a18-976c-47d9-9080-b56a5fc122b1
agent: claude-code
---

## What happened
- A component test runs made-up flows through the real brain-client driver and `DaemonExecutor`, against MockBrain (new `MockBrain::set_flow_child` / `MockChildFlow`). The flows: the parent's `gather`; a child that takes a fixed input, reads `gather` and then its own `look`; a second child that reads the first child's stage; and a parent `write` that reads both children. A second test covers a daemon restart while a child turn runs. A third covers a child that names a caller's stage with no saved output.
- On main it failed: `fan_out` set the child's `inputs` but never used `SubWorkflowSpawn.reads_stages`, and nothing kept a child's result under the parent's stage id. So the child ran without `gather`, and the parent's `write` got `NOT AVAILABLE` for its child stages.
- Fixed, using the existing `reads_stages` floor:
  - `ExactCallExecutor::link_child_reads` runs before a child's first step. By default it refuses, so an executor that keeps no outputs never starts such a child: the child row ends `failed`, `BRAIN.LOCAL_STATE`.
  - `ExactCallExecutor::keep_child_result` runs after the fan-in.
  - In `cloud_inputs`: `link_cloud_child` (a persisted `cloud.child_reads` scope) and `keep_cloud_child_result` (the child's latest kept output, role `child_flow`, under the parent's run id and stage id).
  - `check_cloud_reads_stages` and `cloud_turn_inputs` also read the linked caller stages in the caller's run. Each one is named `caller:<stage>` in the input set and shown as "Output of the calling flow's stage '<stage>'".
- Left as is:
  - The `desktop-coding` child's refusal of `reads_stages`. It runs on the devruns driver, which reads the work run's plan and spec itself and never goes through `cloud_turn_inputs`.
  - Requirements runs halting on `spawn_sub_workflows` (`unsupported_decision`).

## What we learned
- A restart does not resume a cloud run at the Brain. The work engine starts a fresh continuation run on the same local work run. So the guard that matters after a restart is the run-id scoping: the new child must read the new run's `gather`, never the stopped run's. The test checks this with per-round output texts.
- The Brain contract (Tam-ma/tamma `CatalogFlowPolicy.SubFlows.cs`, README `sub_flow`) says what the client hands the child ("earlier stages whose outputs the client hands to the child"). It does not say which child steps get them, or what text a `sub_flow` stage's result is. The result the cell routes on is the child's outcome; the text stays on the client.

## Keep doing
- Start a protocol gap with a component test through the real driver and executor, with made-up flows on MockBrain, before reading code to fix it. This reading of main was right, but the test turned it into a red/green fact.
