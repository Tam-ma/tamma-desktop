# Run timing events

Store A (`dcb_events`) answers, for any run, when each stage and step started and ended, and
splits that time into five buckets: the agent working, tools running, waiting on the person,
repair rounds and retries, and blocked or idle with a reason. This page lists the events that
carry it and how a read model joins them. Every event is append-only, carries ids and values
only (never content), and leaves out empty or default fields.

## Events

| Event | Fields (besides the usual tags) | Emitted by | Answers |
|---|---|---|---|
| `WORKFLOW.STAGE.STARTED` (new) | `stage_id`, `stage_index`, `actor` (`agent`, `cloud`, `tamma`), `role` (agent stages), and the `WORKFLOW.*` common fields | `tamma-workflows` engine, the first time a stage of a generation is driven past its holds (tutorial, open points, action gate) | Stage start. With `WORKFLOW.STAGE.COMPLETED`, the stage's span; the gap to the previous stage's completion is the holds and Tamma's own overhead. `actor: tamma` marks steps with no model: push, PR, merge, local steps (repository check), the headless visual check. |
| `WORKFLOW.LIFECYCLE.REPAIR_ENDED` (new) | `stage_id`, `run_id`, `round`, `repair_attempt`, `outcome` (`repaired`, `failed_again`, `exhausted`), `step_id` | lifecycle, when the turn a repair round asked for is validated | Repair round end. Its start is the `WORKFLOW.LIFECYCLE.REPAIR_REQUESTED` with the same `run_id` and `repair_attempt - 1`, which carries the reason codes (`violation_codes`). `step_id` is the repair turn's, as on its `COST.TURN.RECORDED`. |
| `DECISION.APPROVAL.REQUESTED` (new) | `requestId`, `turnId`, `toolCallId` (when the harness gives one), `actionId`, `level`, `timeoutMs` | turn registry, when a tool call's approval card is put to a person | Start of a person wait. Its end is the `DECISION.AUDIT.MADE` with the same `requestId` (and `escalate` not true). |
| `DECISION.AUDIT.MADE` (changed, tool approvals) | adds `requestId`, `turnId` | turn registry | Joins each tool-approval decision to its request and turn. `decider` says who answered (`user`, `rules`, `jev`, ...). |
| `COST.TURN.RECORDED` (changed) | `role` is now the role that does the step (`product_owner`, `developer`, `tester`, `senior_developer`, ...); adds `live_turn_id`, `sub_thread_id`, `stage_id`, `step_id`, `routing_role` (when not `role`), `work_role`, `requested_model` (when the turn ran another model), `resumed` (only `true`), `rank_position` and `fallback_reason` (only for a fallback), `person_wait_ms` (only when it waited) | provider hub, as each turn settles | Agent time per stage, step and role: `at_ms - duration_ms` to `at_ms`, less `person_wait_ms`. Account, provider, actual model (`model`), token split (`tokens.input`, `cache_read`, `cache_write`, `output`) were already there. |
| `PROVIDER_RUN.ROLE.RESOLVED` (changed) | `role` is the step's role; adds `routingRole` when it differs | provider hub | Same role label as the turn record. `workRole` stays the ranking that chose the account. |
| `WORKFLOW.BOOKMARK.CONSUMED` (changed) | adds `answered_by` (`person`, `orchestrator`, `rules`, `jev`, `tamma`) | `tamma-workflows` tasks | Who answered each card. An acceptance Tamma accepted within the autonomy dial is `rules` (or `jev`), not the Orchestrator principal that consumed it. |

## Steps

- Requirements and coding runs: `REQUIREMENTS.RUN.STEPPED` and `DEVRUN.RUN.STEPPED` mark each
  step's start (`stage`, `stepSeq`); the next `STEPPED`, `WAITING` or `COMPLETED` of the run
  ends it. Their turns carry `step_id` = `{stage}-{stepSeq}` (`assess-1`, `design-1`).
- Lifecycle stages (research, plan, design, test spec): each producer attempt and review is a
  turn with `step_id` = its op id less the `{workflow}:` prefix
  (`research:g1:produce:r0:a1`, `plan:g1:review:r0:...`). `WORKFLOW.ACCEPTANCE.REQUESTED` to
  `WORKFLOW.BOOKMARK.CONSUMED` is the acceptance wait, with `answered_by`.
- A stage that ran no model has a `WORKFLOW.STAGE.STARTED` with `actor: tamma` (or a lifecycle
  stage with no `COST.TURN.RECORDED` between its start and completion: the clarity check is
  skipped with no turn once the person approved the requirements).

## Tools inside a turn

Tool start and end pairs come from `ACT.TOOL.STARTED` and `ACT.TOOL.COMPLETED` (PR #532), which
carry `workflowId`, `turnId` and `toolCallId`. Their `turnId` is the turn registry's id, which
`COST.TURN.RECORDED` now records as `live_turn_id`; that join gives each tool call its stage,
step and role without repeating them on every act event. Until #532 lands, the streamed
`PROVIDER_RUN.TURN.STREAMED` events (`tool_call_started`, `tool_call_completed`, by `call_id`,
under the same `turnId`) give the same pairs.

## Buckets

For one run (`workflowId` tag):

- (a) agent working: the sum of its turns' spans, less tool time and `person_wait_ms`.
- (b) tools running: the union of each turn's tool call spans.
- (c) waiting on the person: `DECISION.APPROVAL.REQUESTED` to its `DECISION.AUDIT.MADE`; card
  waits (`WORKFLOW.BOOKMARK.OPENED` to `CONSUMED` with `answered_by: person`); requirements
  questions (`REQUIREMENTS.RUN.WAITING` to `ANSWERED`).
- (d) repair rounds and retries: `REPAIR_REQUESTED` to `REPAIR_ENDED`, and their turns; turns
  of the same step after a failed one.
- (e) blocked or idle: the rest of the run's span, with the reason from the event that opened
  the gap (`WORKFLOW.RUN.WAITING` and its `gate`, a limits wait, a stage hold).
