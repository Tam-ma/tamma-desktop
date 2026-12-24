---
schema: 1
kind: pr
pr: 1099
title: "fix(brain): every playbook start is v2 with a run context and every capability"
date: 2026-12-23
session: c3b4caf5-89f0-4aca-b705-b0da65af5a57
agent: claude
---

## What happened

Only the requirements → issue-cycle hand-off sent v2, a `run_context` and `capabilities`. Every other playbook start went out on v1 with none of them: chat (`run_from_chat_gated`), IPC `brain.run.start` and the CLI `ai run start`. So the cell refused store flows that need a capability (`422`) or a run context (`400`), and the coded issue cycle could not ask the person (#1087).

Every start now sends v2, a run context and `protocol::START_CAPABILITIES`:
- A chat start sends its thread's salted ids (`Workflows::cloud_run_context`).
- A start without a thread gets `BrainService::own_run_context`: this device's id and a thread id hashed from the `client_request_id` (a UUID without one), origin `issue`.

The v1 start path, `capabilities_for` and the mock's `set_v1_only` are gone. Only `StartContext::HandOff` pins the full Brain.

After review:
- Devrun and requirements starts declare the same seven capabilities as every other start. A review first narrowed them to what their runtimes run. tamma-brain then ran their flows to the end with both lists on live cells and engine 19, and the shepherd ruled for all seven everywhere.
- A cloud start takes its origin from the work's requirements source, else from how the work was started.
- A run context that can't be made fails the start.
- A start refused with `409` for a reused `client_request_id` starts once more under a derived id. Playbook, devrun and requirements starts share this (`service::start_once_more_if_reused`), since all three bodies changed.
- `validate_start` refuses a start without v2, a run context or capabilities, and returns the list the header repeats.
- Third review: a repeated `brain.run.start` whose row is bound is answered from its run and sends no start, and `bind_cloud_workflow_run` refuses a row bound to another run unless the caller names the run it replaces (a continuation). The `409` re-send fires only on the server's own `client_request_id reused with a different request`. A context failure keeps its stable code (a locked keychain stays `BRAIN.KEYCHAIN_UNAVAILABLE`).
- Second review: a `brain.run.start` sends its workflow row's thread (`cloud_run_context`), so a gate retry of the same work names the same thread. Without the workflow store the start is refused with `BRAIN.UNAVAILABLE`; the daemon has no start without a row. The `409` re-send logs only the derived id and has a dated removal note, tied to the server's 15-minute idempotency window.

## What we learned

- The full Brain and Lite fingerprint the whole start body for `client_request_id` idempotency. A run context with a random thread id would turn a replay into `409`. A start that has a cid needs a context derived from it.
- Lite (tamma-brain `seat.rs` `negotiate`, `new_run_allowed`) accepts v2 and a schema-valid `run_context`, which it ignores. It refuses no capability value; it only limits the list to 64 entries of at most 32 characters. Lite refuses a start only for a *missing* `optional_max_turns`, `reads_stages` or `stage_prompts`. So one capability list serves both engines.
- A `pgrep -f 'cargo (check|…)'` wait loop run inline matches its own `zsh -c` command line and never ends. Put the loop in a script file.
- Read a capability list as a promise about the runtime that runs the steps. The devrun and requirements runtimes don't run `for_each`, fills, seats or stage prompts, but declaring them is safe only because tamma-brain's flows for those cells don't send them. Settle that with a run on the real cells, not by reading either side alone.
- No start may declare `read_only_steps`, `pr_delivery`, `preview_teardown` or `local_flows` until next-step, respond and resume send the capabilities header too (tamma-brain #119). A unit test guards it.
- A change to the start body breaks the server's idempotency for a start that an older version sent and that crashed before its binding was saved. Plan the `409` path whenever a start body gains a field.
- "Own context" is right only for a start that has no work behind it. A start with a workflow row must name the row's thread, or every retry of the same work looks like new work to the cell.
- A recovery that re-sends a start under a new id can start a second run for work that already has one. Check the local binding first, and make the bind itself refuse a different run.
- Read the server's wire text in its own source before matching on it: a core `Error::Conflict` displays as `conflict: <text>`, so an exact match on the bare text never fires. Make the mock render errors the same way.
- Key a retry on the server's exact refusal, not on its status code: `409 conflict` also means a cell's own conflict or a concurrent placement.
- A conversion that returns `Option` on a start path silently changes what the start is: an unpinned hand-off, or a different context than its retry. Make it `Result`.

## Keep doing

- Make the mock refuse the way the cell does (`set_required_capabilities` → `422`), so the test fails on the old start body and not only on a body assertion.
- When a coupling is removed (context ⇒ v2 ⇒ Full), test each half on its own: the v2 body on every start, and the engine route (Lite stays Lite, the hand-off pins Full).
