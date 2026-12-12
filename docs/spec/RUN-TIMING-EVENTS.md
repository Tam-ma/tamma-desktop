# Run timing events

Store A (`dcb_events`) answers, for any run, when each stage and step started and ended, and
splits that time into five buckets: the agent working, tools running, waiting on the person,
repair rounds and retries, and blocked or idle with a reason. This page lists the events that
carry it and how a read model joins them. Every event is append-only, carries ids and values
only (never content), and leaves out empty or default fields.

## Events

| Event | Fields (besides the usual tags) | Emitted by | Answers |
|---|---|---|---|
| `WORKFLOW.STAGE.STARTED` (new) | `stage_id`, `stage_index`, `actor` (`agent`, `cloud`, `tamma`), `role` (only when one role does the whole stage), `attempt` and `reason: resumed_after_failure` (only for a stage started again), and the `WORKFLOW.*` common fields | `tamma-workflows` engine, the first time each attempt of a stage of a generation is driven past its holds (tutorial, open points, action gate) | Stage start. With `WORKFLOW.STAGE.COMPLETED`, the stage's span; the gap to the previous stage's completion is the holds and Tamma's own overhead. A failed stage the person resumes starts again as attempt 2, 3, ..., so its span never covers the failure and the wait. `actor: tamma` marks steps with no model: push, PR, merge, local steps (repository check), the headless visual check. A lifecycle stage names its role (`researcher`, `architect`, ...); an implement stage names none, because its coding run's steps are done by several roles (`developer`, `tester`, `senior_developer`), each on its own turns. |
| `WORKFLOW.LIFECYCLE.REPAIR_ENDED` (new) | `stage_id`, `run_id`, `round`, `repair_attempt`, `outcome`, `step_id` | lifecycle, when the turn a repair round asked for ends | Repair round end. `outcome`: `repaired` (valid), `failed_again` (invalid, another round follows), `exhausted` (invalid, no rounds left), `needs_person` (the turn asked the person, or a design step stopped), `failed` (the turn failed), `cancelled` (the turn was stopped). Its start is the `WORKFLOW.LIFECYCLE.REPAIR_REQUESTED` with the same `run_id` and `repair_attempt - 1`, which carries the reason codes (`violation_codes`). `step_id` is the repair turn's, as on its `COST.TURN.RECORDED`. A wait on account limits is not an end: the same turn runs again. |
| `WORKFLOW.LIFECYCLE.STEP_RERUN` (new) | `stage_id`, `run_id`, `round`, `repair_attempt`, `step_id`, `reason` | lifecycle, when a document step's producer turn is dispatched again | A document step running again and why, as a closed code: `repair` (a new attempt for an invalid document), `revision_requested` (a new round after a review asked for changes), `resumed` (the same turn again after it failed, was cancelled or the daemon stopped, and the run was resumed), `failure_retry` (the same turn retried once after a provider failure). `step_id` is the new turn's. A turn sent again after it waited for account limits records no `STEP_RERUN`: that wait is blocked time (e), not a repair or retry. Only producers the local engine dispatches record a reason; review re-runs, a requirements retry other than a write sent back, cloud coding re-runs and `recovered` coding steps have none yet. |
| `DEVRUN.RUN.STEPPED` (changed) | adds `rerunReason`, `attempt`, and `rerunOf` (when another step's result sent it back) | `tamma-workflows` dev runs (local engine), when a coding step runs again | A coding step running again and why, from the coding policy's own closed codes: `evidence_missing` (the receipt's checks fell short: the "evidence gap"), `receipt_unreadable`, `tests_already_pass` (red's new tests already pass), `tests_not_passing`, `needs_revision`, `step_failed`, `no_new_tests`, `wrong_fail_reason`, ..., `person_guidance` and `root_cause_given` (the person sent it back), and `turn_stopped` (the turn was stopped before it finished). `rerunOf` names the step whose result sent it back (`verify`, `red_review`); `attempt` counts the step's runs under that budget. |
| `REQUIREMENTS.RUN.STEPPED` (changed) | adds `sentBack` on a write that runs again | requirements driver | Why the last write was sent back, as a closed code: `not_json`, `no_criteria`, `deferred_assumptions`, `open_points_omitted`, `asked_items`, `too_long`. Never the note's text. |
| `DECISION.APPROVAL.REQUESTED` (new) | `requestId`, `turnId`, `toolCallId` (when the harness gives one), `actionId`, `level`, `timeoutMs`, and the act asked about as `ACT.TOOL.STARTED` records it: `kind`, `toolName`, and its target (`command` through the default-deny redaction, capped; `program`; `paths` relative to the checkout or `~`; `scheme`, `host` and `path` for a fetch; a host inside a command is host plus `/<arg>`, as for `ACT.TOOL.STARTED`). A name shaped like a credential is left out (`toolName`, `server`, `tool`, `program`, `agentType`, `targetThreadId`); only a credential-shaped part of a path becomes `[REDACTED]`. Known gap: a token glued to a letter or digit (as in `x` followed by an AWS key id) is not seen as one. `reasonCode`: why it asked, a closed code from the rule that fired: `dial` (the action's level is above the dial), `write_then_read` (a script reads a file it wrote, so its level rose), `unknown_tool`, `always_asks` (an action no dial runs), `tool_input_unseen` (the harness does not show the tool's input), `no_checkout`, `outside_checkout`, `read_only_step` (a step that may not change the checkout), `protected_dependency` (a write into `node_modules/.bin` and the like), `shell_outside_checkout` (a backslash Windows reads as a path), `git_outside_run` (git reaching a commit, folder or program outside the run), `non_posix_shell`, `action_missing` (no rule names the command), `extra_permissions` (the call asks for more access), `check_changed` (a project check changed since it was confirmed), `access_floor` (an access floor above the action), `spend_over_limit`. `reasonCode` can differ from the audit's level: a read-only step's edit is within the dial yet asks. `shapeKey`: the request's normalised shape (per shell part its program, subcommand, option names, argument kinds and action id; otherwise the action id), as `h:` and a fingerprint when long; never a value, path or URL. It groups waits only: it is too coarse to remember a decision by (`rm -rf x` and `rm -rv x` share a key). `stageId`, `phase`, `stepId`, `role` (the role doing the step) and `workRole`, as the turn's usage record names them. It goes through the act events' `sanitize` (field allowlist, content keys, 300-character and 4096-byte limits); a field it removes is named in `dropped`. `requestId`, `actionId`, `level`, `turnId` and `reasonCode` are never removed: the cap removes the act's target first. A `requestId` too long to store is recorded, here and on its audit, as `h:` and its fingerprint. Never prompt or file content. | turn registry, when a tool call's approval card is put to a person | Start of a person wait, and why it asked. Its end is the `DECISION.AUDIT.MADE` with the same `requestId` (and `escalate` not true); that answer's `shape.parts` are the request's, and a reason typed with "Allow once" is kept on the turn's `approval_resolved` event, redacted and capped as a deny reason. A request with no audit after `timeoutMs` (the daemon died while it waited) ends at the turn's own end: its `COST.TURN.RECORDED`, or for a turn that never settled, the next `WORKFLOW.RUN.RESUMED` or the run's end. |
| `DECISION.AUDIT.MADE` (changed, tool approvals) | adds `requestId`, `turnId` | turn registry | Joins each tool-approval decision to its request and turn. `decider` says who answered, from the decision module's closed set: `user`, `rules`, `local_model`, `fast_decisions`, `orchestrator`, `llm_judged` (the rules allowed an unclear ask once the Orchestrator's model named its actions; see [AGENT-ASKS.md](AGENT-ASKS.md)). |
| `COST.TURN.RECORDED` (changed) | `role` is now the role that does the step (`product_owner`, `developer`, `tester`, `senior_developer`, ...); adds `live_turn_id`, `sub_thread_id`, `stage_id`, `step_id`, `routing_role` (when not `role`), `work_role`, `requested_model` (when the turn ran another model), `resumed` (only `true`), `rank_position` and `fallback_reason` (only for a fallback), `person_wait_ms` (only when it waited) | provider hub, as each turn settles | Agent time per stage, step and role: `at_ms - duration_ms` to `at_ms`, less `person_wait_ms`. Account, provider, the model recorded (`model`; `model_source` says whether the tool reported it or it was resolved from the selection, the account default, the catalog or a placeholder), and the token split (`tokens.input`, `cache_read`, `cache_write`, `output`) were already there. Only a `model_source: reported` model is the model that actually ran. A run that spans the upgrade shows its earlier requirements turns as `planner` and its later ones as `product_owner`. |
| `PROVIDER_RUN.ROLE.RESOLVED` (changed) | `role` is the step's role; adds `routingRole` when it differs; its models are `requestedModel`, `resolvedModel` and `actualModel` (only a model the tool reported) | provider hub | Same role label as the turn record. `workRole` stays the ranking that chose the account. |
| `WORKFLOW.BOOKMARK.CONSUMED` (changed) | adds `answered_by` (`person`, `orchestrator`, `rules`, `local_model`, `fast_decisions`, `llm_judged`, `tamma`) | `tamma-workflows` tasks | Who answered each card. An acceptance Tamma accepted within the autonomy dial names the decision module that decided (`rules`, `local_model`, `fast_decisions`, `llm_judged`), not the Orchestrator principal that consumed it. `tamma` is a card superseded by Tamma's own state or closed by the finished tutorial. |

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
- (c) waiting on the person: `DECISION.APPROVAL.REQUESTED` to its `DECISION.AUDIT.MADE`, by its
  `reasonCode` (the guard that put the call to the person); card
  waits (`WORKFLOW.BOOKMARK.OPENED` to `CONSUMED` with `answered_by: person`); requirements
  questions (`REQUIREMENTS.RUN.WAITING` to `ANSWERED`).
- (d) repair rounds and retries: `REPAIR_REQUESTED` to `REPAIR_ENDED`, and their turns; the
  turns a `STEP_RERUN`, a `DEVRUN.RUN.STEPPED` with `rerunReason` or a `REQUIREMENTS.RUN.STEPPED`
  with `sentBack` opened, by reason.
- (e) blocked or idle: the rest of the run's span, with the reason from the event that opened
  the gap (`WORKFLOW.RUN.WAITING` and its `gate`, a limits wait, a stage hold). The blocker
  column names a person wait by its request's `reasonCode`, so a wait reads as "asked: read-only
  step", "asked: dial" and so on.
