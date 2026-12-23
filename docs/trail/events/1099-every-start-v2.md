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
- Devrun and requirements starts declare named lists of what their runtimes run (`DEVRUN_CAPABILITIES`, `REQUIREMENTS_CAPABILITIES`).
- A cloud start takes its origin from the work's requirements source, else from how the work was started.
- A run context that can't be made fails the start.
- A start refused with `409` for a reused `client_request_id` starts once more under a derived id.
- `validate_start` refuses a start without v2, a run context or capabilities.

## What we learned

- The full Brain and Lite fingerprint the whole start body for `client_request_id` idempotency. A run context with a random thread id would turn a replay into `409`. A start that has a cid needs a context derived from it.
- Lite (tamma-brain `seat.rs` `negotiate`, `new_run_allowed`) accepts v2 and a schema-valid `run_context`, which it ignores. It refuses no capability value; it only limits the list to 64 entries of at most 32 characters. Lite refuses a start only for a *missing* `optional_max_turns`, `reads_stages` or `stage_prompts`. So one capability list serves both engines.
- A `pgrep -f 'cargo (check|…)'` wait loop run inline matches its own `zsh -c` command line and never ends. Put the loop in a script file.

- A capability list is a promise about the runtime that executes the steps, not about the protocol. The devrun and requirements runtimes don't run `for_each`, fills, seats or stage prompts, so they must not declare them even when "every start declares everything" sounds simpler.
- A change to the start body breaks the server's idempotency for a start that an older version sent and that crashed before its binding was saved. Plan the `409` path whenever a start body gains a field.
- A conversion that returns `Option` on a start path silently changes what the start is: an unpinned hand-off, or a different context than its retry. Make it `Result`.

## Keep doing

- Make the mock refuse the way the cell does (`set_required_capabilities` → `422`), so the test fails on the old start body and not only on a body assertion.
- When a coupling is removed (context ⇒ v2 ⇒ Full), test each half on its own: the v2 body on every start, and the engine route (Lite stays Lite, the hand-off pins Full).
