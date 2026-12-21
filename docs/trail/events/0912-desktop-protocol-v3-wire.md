---
schema: 1
kind: pr
pr: 912
title: Protocol v3 wire types, strict facts and v3 starts in the brain client (D14-1)
date: 2026-12-20
session: ad56e7ed-3fab-40ca-b95e-6e20087421d1
agent: claude-code
---

## What happened
The Desktop side of D14-1. `tamma-brain-client` gained the protocol v3 DTOs
(`protocol_v3.rs`), strict validation that refuses out-of-range values instead of clamping
them (`autonomy_dial` 0..=100, bounded lists, closed fact structs), and a v3 start behind
the off-by-default `full_v3` rollout gate (full Brain only; Lite stays on v2). The driver
records the workflow Brain resolved and starts from any first decision, so a preflight
`await_human` pauses the run at once. `tammad` blocks the v3 typed calls (`project_probe`,
`hygiene_action`, `done_facts`, `tracker_action`) as `unsupported` until D14-6. 31 shared
fixtures (19 valid, 12 invalid) are copied byte-for-byte into Elsa.

The PR was adopted after its first session stopped and main moved on (#914 canonical roles,
#909, #910, #911). The merge conflicts were only in `StepReceipt` literals. Every literal
keeps both main's local-only `executed_role` and #912's flattened `v3` facts.

## What we learned
- Coverage plus mutation found three gaps that the first round of tests missed: the v3 start
  header, `decision` taking precedence over a `directive` sent with it, and receipt
  validation in `next_step`. Every one of these mutants survived until a test named it.
- A mutation run whose test filter matches no test reports SURVIVED with zero failures.
  Check the filter against the real test name before believing a survivor.
- `first_decision().ok_or_else(..)` after `check_start_response` was an error branch no
  input could reach. Returning the `Decision` from the check removes the `Option`; the tammad
  devrun and requirements starts now use the same check, so they also refuse `auto`.
- `bound_hygiene` builds a status-only receipt, so it drops the local `executed_role`. That
  is harmless, because the bounded copy is only serialized and `executed_role` is never
  serialized.
- A review then asked for the checks to know what was asked for. `check_start_response` takes
  the start request: an `auto` or v3 start must come back with a resolved workflow. The devrun
  and requirements starts don't negotiate v3 yet, so `check_v2_start` makes them open on a
  step, and their first step comes back typed (a `StepDirective`). Supporting a preflight wait
  there, before they could ever send one, was unreachable code. A Lite route refuses a v3
  start, and `evaluate` validates and bounds its receipt like `next_step`.
- `ReceiptV3::validate` had skipped the facts nested inside it (`project_facts` and the nested
  hygiene receipt). Each nested fact struct needs its own `validate` wired into the parent.
- `DaemonExecutor` would have run a provider turn without its `timeout_ms`, a git action
  without its `base_ref` or `allow_detached`, and a verify gate without its `checks`. A call
  that carries a v3 field the executor cannot honour is now refused as `unsupported`, and so
  is a whole step whose directive carries a v3 limit or policy (`timeout_ms`,
  `poll_interval_ms`, `retry_policy`, `approval_policy`, `output_schema`), default turn
  included. `unsupported` must fail closed: `derive_action_outcome` had mapped any blocked
  delivery action to `denied`, which starts the local-merge fallback, so an unsupported
  `base_ref` would have been delivered another way.
- That round had no local build slot (at most 2 agents build at once), so CI was the first
  compile.
- Reporting no outcome was not enough to fail closed: the run's fate was left to the server,
  and a server that moves past a blocked step reaches the next delivery stage. Fail closed
  means every layer refuses on its own. The executor withdraws the approval, the driver ends
  the run once it has sent the receipt (`BRAIN.UNSUPPORTED_STEP`), and the mock escalates a
  blocked delivery.
- A check that lives in one loop doesn't cover a path that skips that loop. Coding children
  that the executor runs itself never reach `execute_step`, so `fan_out` checks their first
  step before handing them over.
- A test that never reaches the code it is named for proves nothing. The mock now sends a
  well-formed `decision` on a v2 start, so the tammad test actually reaches `check_v2_start`.
  The order "report the engine, then check the answer" also has its own test.
- Find every path a step can take to run, not only the driver loop. Dev-run and coding-child
  steps run in the devruns runtime, and it takes only the brief. So `brain_devruns::decision`
  refuses v3 step fields and call fields on every step, and `run_coding_child` refuses the
  child's first calls. A child's stop code must also survive `fan_out`'s re-map, or the parent
  reports `BRAIN.PROTOCOL`.
- When a refusal ends the run, the run ends on every step-level refusal, not only on delivery
  stages. A stage named `push` with only a default turn showed why.
- Clippy `err_expect`: write `.expect_err(..)`, never `.err().expect(..)`. CI caught it because
  that round wasn't compiled locally.
- A refusal in a child runtime must come back up as a refusal. The devruns runtime closed the
  `unsupported_step` halt into an ordinary halt, which the parent read as "needs revision"
  and then went on. The child now returns `DEVRUN.CHILD.UNSUPPORTED_STEP`, and tammad maps it
  back to `UnsupportedStep`. Every runtime that drops exact calls (dev runs, coding children,
  requirements) shares one `runtime_cannot_run` check, and v3-only call kinds are covered too.
- A compile-only `cargo check` / `clippy` before pushing costs little CPU and saves a CI round
  trip.
- A code that crosses crates belongs in one place. `unsupported_step` and
  `DEVRUN.CHILD.UNSUPPORTED_STEP` now live in `tamma_core::error`, so the writer and the
  reader can't drift apart.
- #860 made `max_turns` optional while this PR was open. Protocol v3 takes both sides: a v3
  provider turn may omit `max_turns`, and a v3 start still declares `optional_max_turns` in its
  body and header. v3 does not imply it: the gateway (its v3 branch too) reads only the declared
  capabilities, and gives any other run a legacy integer.
- git merged five new `ProviderTurn` literals from #860 without a conflict, all missing this
  PR's `timeout_ms`. After such a merge, check every literal of each changed type.
- The first mutation run found that no brain-client test refused a v2 start carrying both a
  question and a directive.
- A stage that acts on its name ignores the call it was sent: `triage.mark`, `triage.unmark`,
  `labels.write` and `split.create` would have run their own action for a v3-only call. The
  executor now refuses v3-only calls before it looks at the stage (shepherd ruling: a call that
  asks for one thing must never run another).
- The full deliberate-break run (#931) made 98 mutations, and every one ended up caught by a
  named test. Two survived at first because the tests could not tell them apart from the
  correct code. Skipping the driver's start check went unseen because no test sent a v3 start
  with an unresolved `workflow_id`. Taking a v2 requirements start's directive without
  checking its decision went unseen because the refused fixture sent a `halt` with no
  directive. Pass a decision and a directive that disagree, so a shortcut has something wrong
  to pick.

## Keep doing
Run coverage on the added lines and a mutation pass on the key behaviours before calling
an adopted PR done.

## Open
TammaBrain still has no copy of the shared fixtures and no parity test. The v3 typed calls
run in D14-6.
