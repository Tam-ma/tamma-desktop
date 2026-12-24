# Flow routes: a step's result and a flow's own choices

A flow's `routes` say where a run goes after each stage. The brain cell in Tam-ma/tamma takes the
route. Desktop reports what a step came to and passes the person's answer on, by id. It never
picks a route, and it knows no flow, result or choice by name. This is engine 5 (`routes`), issue
#1173.

Tamma's code below is `apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell/` at tamma `4f6b6f946`.
Desktop's is `crates/tamma-brain-client/src/` at `ff8956087`.

## A step's declared result

A stage lists its results (`result`) and gives each a route. The step Desktop gets does not carry
that list. It carries the stage's `output` (`BrainCellDtos.cs:1956`, set at
`CatalogFlowPolicy.cs:1054`):

- `output.result_from` names one field of `output.report`.
- That field's `enum` is the stage's list of results, exactly. The flow checker refuses anything
  else (`CatalogFlowPolicy.Outputs.cs:179`).

Desktop sends two things in the receipt: the whole `report`, and `result` with the same id as the
`result_from` field (`BrainCellDtos.cs:554`: a closed id, never text).

| What the step reported | What Desktop sends | What the cell does |
|---|---|---|
| Every field, each a declared value | `report` and `result` | Takes the route of that result (`CatalogFlowPolicy.cs:1322`) |
| A field missing, a value not declared, or no JSON | No `report`, no `result`, note `output_invalid` | `output_invalid`: another attempt up to `max_retries`, then the `failed` route (`CatalogFlowPolicy.cs:1314`) |
| Anything, on a stage with `result` and no `result_from` | No `result`: Desktop cannot tell which one applies | `result_not_declared`: the same retries, then `failed` (`CatalogFlowPolicy.cs:1317`) |

A result that is not on the list is `result_not_declared` too (`CatalogFlowPolicy.cs:1287`). A
`result` that differs from the report is `output_invalid`. After a confirmed action or change there
is no other attempt.

Desktop never reads a result out of prose, never changes a value's case to make it fit, and never
sends a result that only its own code claims. `output.rules` are the cell's to apply: Desktop
sends the value as reported.

## A flow's own choices

A gate's `choices` (id and label) and an ask's `choices` (id and route) reach Desktop the same way,
as `await_human.options`: `id`, `label`, and `orchestrator: true` on an option the Orchestrator may
pick (`BrainCellDtos.cs:2063`).

| | Gate | Ask |
|---|---|---|
| `kind` | `action_approval` | `escalation`, or `action_approval` for an action that needs approval |
| `wait_id` | `approve-<stage>-<n>` | `ask-<stage>-<n>` |
| Label | The flow's | Made from the id by the cell (`CatalogFlowPolicy.Routes.cs:531`) |
| `reason_code` | None | Why it asks |
| Marked options | None | Those that keep the run going within its limits (`CatalogFlowPolicy.Routes.cs:493`) |

Desktop shows every option by its label and sends back `wait_id`, the picked `choice` unchanged,
and `answered_by` (`BrainCellDtos.cs:1129`). An id that was not offered is refused here. The cell
would refuse it too (`invalid_choice`, `BrainCellBridgeService.cs:1142`).

Only an option marked `orchestrator: true` may be picked automatically (`answered_by: auto`).
Every other answer is the person's. An option's name, its position and a deadline change nothing
about that. The cell holds the same line (`approval_requires_user`,
`CatalogFlowPolicy.cs:443`, `BrainCellBridgeService.cs:1161`).

An answer's `client_request_id` comes from the run and the wait, so a retry, also after a restart,
is answered from the first one and never counts twice.

## What a client must say it can do

Nothing. A start is refused for missing `for_each`, `calls_and_fill`, `seats` and others
(`BrainCellBridgeService.cs:671`), but there is no capability for `routes`, results or choices.
What holds a flow back is Tam-ma/flows: `engine-features.json` has `routes.desktop: null`. It
becomes `0.1.72` when that version ships.

`routes` is not the only thing the 72 held versions wait for (flows `4c46dfc0`):

| Also needed | Versions |
|---|---|
| `step-outputs` | 71 |
| `orchestrator-asks` | 70 |
| `subflow-call` | 59 |
| `open-wait` | 51 |
| `step-report` | 50 |
| `calls-and-fill` | 43 |
| `hash-lock` | 41 |
| `on-fail-route` | 11 |
| `delivery-result` | 8 |

20 of them use `output.local`, which #1086 refuses as `unsupported`. Flows' `step-report` feature
includes it, so `step-report` cannot be marked done before Desktop checks those caps. Five declare a result without
`result_from`: backlog-refinement 1.1.0, file-tracker-issues 1.0.0, meeting-actions 1.1.0,
split-work 1.1.0 and status-report 1.1.0. Each has a newer version that names it, so those five
need no change to the protocol.

## What works today, and what is missing

Works on main:

- The receipt has `result`, and an id that is not well formed is left out (`omit_receipt_result`).
- A gate's and an ask's options are shown by id and label, and the picked id is sent unchanged
  (`PendingHuman::from_directive`, `HumanWaits::answer`).
- An id that was not offered is refused, and so is an automatic answer that is not marked, but for
  the case below.
- A retried answer is one answer.

Missing:

1. **Nothing reads the declared result.** `build_receipt` passes on a `result` an executor set, and
   none sets one from the reply. Every stage with `result_from` fails. #1086 fixes this: it asks for
   the declared fields in the brief, reads them from the JSON reply, allows repair turns, and sends
   `report` and `result` or neither (`step_output.rs`, `driver/engine8.rs`). This work builds on it
   and does not do it again.
2. **`decline` is automatic by name.** `PendingHuman::takes_auto` lets an unmarked option called
   `decline` through on an approval with a deadline. The cell refuses that answer and the run stops.
   #1110 removes the exception.
3. **A yes and a no are told apart by name.** See the next part.
4. **No restart.** `HumanWaits` is in memory, and a restart marks the run `interrupted`. #1094
   resumes a run and shows its wait again. It does not bring back the wait's `binds` or its filled
   text yet.
5. **A `commit` call never counts as done.** The cell takes a stage's `call` only with
   `action_outcome: done` (`missing_action_done`, `CatalogFlowPolicy.cs:1302`). Desktop sent an
   outcome for a `git_action` only when it was a push, a pull request or a merge
   (`is_delivery_action`, `execute_step`). Eight of the 72 versions have a `commit` stage: adr,
   add-logging, branch-sync, container-image, diagram-update, docs-task, new-project and
   pr-review-feedback, all 1.1.0. The commit fix (`fix/commit-step-outcome`) ends this: the daemon
   says `done` for a commit that is on the run's branch, and the driver sends what it says.

## What tamma has to add

Desktop needs to know whether a picked choice is a yes, in two places:

- A gate with `binds` approves one exact text. If Desktop cannot show that text whole, it must
  refuse a yes and still take a no. Today `is_plan_rejection_choice` has a fixed list of words that
  count as a no. A flow's `keep`, `skip`, `none`, `hold` or `decline` is not on it, so the person
  cannot say no.
- After a yes, Desktop records the approval, so the approved action does not ask again. Today only
  the id `approve` counts (`await_human`). After a flow's `post` or `go` the approved action can
  ask a second time.

An option on the wire does not say this, and Desktop must not guess it from a name. Tam-ma/tamma#892
adds it: `approves: true` on an option, left out when false. Left out means the answer is not an
approval. The cell sets it on a gate's choice whose route is `next`, and on `approve` of a gate
without choices. tamma-brain has to know the field first (`WaitOption` in
`crates/tamma-brain-protocol/src/v1.rs`), because it reads options into a type of its own.

The mark is not the cell's `Approves` (`CatalogFlowPolicy.Hashes.cs:93`). That one says whether the
run may go on with the locked text, and is true for any choice that goes to a later stage, a `skip`
or a `reject` too. So a step can match a locked text after an answer that was no approval, on
purpose:

- `scope-change` 1.1.0: `reject` leads to `post_rejected`, which posts the rejection the person saw.
- `adr` 1.1.0: `propose` leads to `check_proposed`, which checks the record that is opened as
  proposed.

Desktop runs such a step when the hash is right, and records no approval. Whether the step may run
is the cell's decision; Desktop checks only that the text is the locked one. #1086 does that: a
`match` step looks at the lock and the hash (`Engine8::before`), never at the gate's answer.

## The change

1. Build on #1086 for the result, and #1110 for `decline`. No new protocol types: `output`,
   `report`, `result`, `options` and `orchestrator` are all there.
2. Build on the commit fix, which reports the outcome of a `commit` call.
3. Restart: with #1094, a gate, an ask and a step with a result each resume, with one answer sent.
4. When options carry `approves`: `is_plan_rejection_choice` and the comparison with `approve` go,
   and both places read the mark. An option without it records no approval, and is taken also when
   the bound text cannot be shown. A `match` step after it still runs.
5. Flows sets `routes.desktop` to `0.1.72` when the release is out.

## Tests

`crates/tamma-brain-client/tests/flow_routes.rs` runs flows against `flow_routes/cell.rs`, a
stand-in that takes routes by the cell's rules. Its header says what it leaves out. Four flows are
real held ones, copied from Tam-ma/flows without their texts: `write-and-prove-tests` 1.0.0 (four
stages with results), `test-plan` 1.2.0 (asks, a review that sends the draft back, a gate),
`scope-change` 1.1.0 and `adr` 1.1.0 (a locked text used after an answer that was no approval).
`scope-change` runs without its `output.local`, which Desktop refuses for now.

Run on main (`ff8956087`) and with #1086 merged in:

| Test | On main | With #1086 |
|---|---|---|
| `a_real_flow_takes_the_route_of_each_result_its_steps_report` | fails | passes |
| `another_result_ends_the_same_flow_another_way` | fails | passes |
| `a_reply_without_a_declared_result_is_never_sent_as_one` | fails | passes |
| `no_choice_is_automatic_because_of_its_name` | fails | fails until #1110 |
| `a_commit_the_flow_calls_reports_that_it_was_done` | not run | passes with the commit fix |
| `a_rejected_scope_change_is_still_posted_from_the_locked_text` | needs #1086 | passes |
| `a_proposed_adr_is_still_checked_against_the_locked_text` | needs #1086 | passes |
| `a_result_the_wire_does_not_name_is_not_guessed` | passes | passes |
| `a_gate_shows_its_own_choices_and_sends_the_picked_id_unchanged` | passes | passes |
| `an_ask_shows_its_own_choices_and_sends_the_picked_id_unchanged` | passes | passes |
| `an_id_the_question_does_not_offer_is_refused_here` | passes | passes |
| `an_automatic_answer_takes_only_a_marked_choice` | passes | passes |
| `a_lost_reply_to_an_answer_does_not_answer_twice` | passes | passes |
| `the_real_test_plan_flow_runs_through` | passes | passes |

Not written yet, because what they call is not on main:

- A gate, an ask and a step with a result, each across a restart, with one answer sent (#1094's
  `resume_run`).
- A gate with `binds` whose text cannot be shown: the flow's own no is taken and its own yes is
  refused (tamma#892).
- `pr-review` to its end (#1086's hashes, and #1095 for the flow it starts). In the stand-in a
  stage that starts another flow counts as completed.
