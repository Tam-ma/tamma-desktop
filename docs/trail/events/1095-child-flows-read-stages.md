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
- A component test runs made-up flows through the real brain-client driver and `DaemonExecutor`, against MockBrain (new `MockBrain::set_flow_child` / `MockChildFlow`). The flows: the parent's `gather`; a child that takes a fixed input, reads `gather` and then its own `look`; a second child that reads the first child's stage; and a parent `write` that reads both children. A second test covers a daemon restart while a child turn runs. A third covers a child that names a caller's stage with no saved output. After review, more tests were added: a for_each whose middle child escalates, a parent step stopped after the children ended, fence checks, and the no-store executor.
- On main it failed: `fan_out` set the child's `inputs` but never used `SubWorkflowSpawn.reads_stages`, and nothing kept a child's result under the parent's stage id. So the child ran without `gather`, and the parent's `write` got `NOT AVAILABLE` for its child stages.
- Fixed, using the existing `reads_stages` floor:
  - `ExactCallExecutor::link_child_reads` runs before a child's first step. By default it refuses, so an executor that keeps no outputs never starts such a child: the child row ends `failed`, `BRAIN.LOCAL_STATE`.
  - `ExactCallExecutor::keep_child_result` runs after the fan-in.
  - In `cloud_inputs`: `link_cloud_child` (a persisted `cloud.child_reads` scope) and `keep_cloud_child_result`. It keeps the result under the parent's run id and stage id (role `child_flow`): one child's latest step output, or every child of the spawn in order as `Result of child i of n`, with a missing one marking the result incomplete. Each new spawn of the stage replaces the old result. The link table refuses a new child when full (`INPUTS.CHILD_LINKS_FULL`), and never drops a link.
  - `check_cloud_reads_stages` and `cloud_turn_inputs` also read the linked caller stages in the caller's run. Each one is named `caller:<stage>` in the input set and shown as "Output of the calling flow's stage '<stage>'".
- Left as is:
  - The `desktop-coding` child's refusal of `reads_stages`. It runs on the devruns driver, which reads the work run's plan and spec itself and never goes through `cloud_turn_inputs`.
  - Requirements runs halting on `spawn_sub_workflows` (`unsupported_decision`).

## What we learned
- A stop while a child runs ends in a new run on the same local work run: today the engine always starts a fresh continuation, and `/workflows/active` lists no children, so #1094's same-run resume does not cover it either. The guard that matters then is run-id scoping: the new child reads the new run's `gather`, never the stopped run's. A stop in a later parent step can be resumed under the same run id (#1094); the children's results are kept on disk under that id, so the resumed step still reads them.
- A for_each result built from "the children that have output" silently renumbers and drops children. Label by spawn index, and let any missing child (not completed, saved nothing, evicted by the shared `MAX_STEPS` window) make the result incomplete, so the editing-step floor stops on it. A new attempt of the stage must also replace the old result, or a failed retry reads the stale one.
- A bounded link table that drops its oldest entry fails open: the dropped child would run without its caller's stages. Refuse the next link instead.
- The Brain contract (Tam-ma/tamma `CatalogFlowPolicy.SubFlows.cs`, README `sub_flow`) says what the client hands the child ("earlier stages whose outputs the client hands to the child"). It does not say which child steps get them, or what text a `sub_flow` stage's result is. The result the cell routes on is the child's outcome; the text stays on the client. So these stay in code until the contract says them: every child step gets the caller's stages, and the result is the child's latest step output (never a person's local answer, role `user`), joined as `Result of child i of n`.
- A joined for_each result over 64 KiB is marked cut, so it blocks editing steps for good. That is safe, but a large for_each that feeds an editing step needs smaller child outputs.

## Keep doing
- Start a protocol gap with a component test through the real driver and executor, with made-up flows on MockBrain, before reading code to fix it. This reading of main was right, but the test turned it into a red/green fact.
- Mutation-check every new assert. In the first round, deleting the driver's `Completed` filter left every test green.
