# Agent asks: the Orchestrator routes, the person answers in the main chat

An agent never asks the person directly. When a tool call needs an answer (the autonomy rules
escalated it instead of running or refusing it), the ask goes to the Orchestrator. The Orchestrator
decides, bound by rules, whether it answers itself or needs the person. When the person is needed,
the card is in the **main chat**, not in the agent's thread. The agent's turn waits on the
Orchestrator either way.

Code: `crates/tamma-providers/src/orchestrator_route.rs` (`route`), called from
`LiveTurn::approval` in `crates/tamma-providers/src/turns.rs`. Types (`Routing`, `RouteRule`,
`RouteKind`, `RouteTo`, `AskedBy`, `OrchestratorAnswer`) are in `crates/tamma-decide/src/decision/mod.rs`.

## The rules

`route` checks these in order. The first that applies decides.

| order | rule (`routing.rule`) | kind (`routing.kind`) | when | who answers |
|---|---|---|---|---|
| 0 | `agent_question` | `agent_question` | the agent asks the person a question (`agent.ask.person`: AskUserQuestion), whatever its level | the Orchestrator decides whether a person is needed (follow-up); the person until then |
| 1 | `always_ask` | `always_ask` | level 101, or the guard is `always_human`, `unknown_action` or `action_missing` | the person |
| 2 | `above_dial` | none | the action's level is above the dial | the person |
| 3 | `read_only_step` | none | at or below the dial, the guard is `out_of_scope` only because the step is read-only (`ReadPolicy::read_only_step_answer`) | the Orchestrator |
| 4 | `guard_needs_person` | none | any other guard at or below the dial (a changed project check, a policy that names the person, a revision or folder the run does not own) | the person |

Every routing records its `rule`. `kind` is written only for the kinds the router tells apart by
what an ask is rather than by its level; the other rules have no `kind` field. This is #587's
contract: #587 adds the kinds `unclear` and `unseeable_value` (and the rule `unclear` for asks
the rules could not read), and `routing.judge`, the record of how the Orchestrator's model judged
an unclear ask. Neither is written by this branch. The desktop already reads and labels
`unclear`.

Rule 0 is the agent's own question (tabby 104). It is level 101 so that no dial answers it for
the person, but it is not a risk the rules weigh, so it is not always-ask; and `unclear` is only
for asks a model judges, so it is its own kind (supervisor's ruling on #578). The owner's rule is
that the agent asks the Orchestrator, which decides whether a person is needed and, if so, asks
in the main chat, not the agent's chat. Until that path lands the person answers, and the audit
says `rule: agent_question`, `to: person`.

Rule 3 is the only rule that answers today. The Orchestrator:

- **allows** a write inside the run's temp folder (`scratch_write`: a file tool's write there, or
  a shell line that only writes there and runs nothing), or a command that runs something and
  changes nothing outside it (`local_run`). A temp folder inside the run folder is project files,
  not the temp folder;
- **refuses** a change to project files (`project_write`). The agent gets the reason "this step is
  read-only and may not change project files. Write scratch files under $TMPDIR instead, or leave
  the change to the implement step", and the turn continues.

Remembered decisions are not consulted yet. When they are, they come after the guard rules: a
remembered decision may answer an ask above the dial, but never an always-ask action or an ask
a guard sends to the person (`guard_needs_person`).

Rules 1 to 4 are settled by the decision engine, with no model call, within the 100 ms budget.
Rule 4 is a policy or scope guard (a changed project check, a policy that names the person, a
revision or folder the run does not own): the person answers, and no model is asked (the
shepherd's call on #578, the same rule as #587's `guard_needs_person`). Asks the rules could
not read at all are #587's `unclear`, which the Orchestrator's model judges.

## No delay under the threshold

Under automation the accepted delay for an approval is 100 ms, and once an action is known to be
under the threshold nothing may delay it (owner, 2026-12-06). Taking the model off that path, as
below, is the supervisor's option-A ruling on #578, not the owner's. So:

1. The decision engine classifies the action.
2. A known action under the dial that the rules allow runs at once. So does an ask the
   Orchestrator answers itself (rule 3). Both are decided by the rules alone, synchronously on
   the turn's approval path. No model is asked: neither the fast-decisions point (P4) nor its
   acting decider. Nothing waits on the Orchestrator's session, another turn or another open
   ask. The dispatch recheck below is a local path check, inside the same budget.
3. The model may still review what the rules do not allow (above the dial). Asks the rules
   could not read (`unclear`) are for the Orchestrator's model, with #587.

Every automatic answer's audit carries `delayMs`: the time from the request reaching the turn
to the answer. The read-only summary carries the slowest of the calls it batches. A delay over
100 ms is logged, and `workflow.timing` counts it per phase as `slow_auto_approvals`, a defect.
#552's request and answer events are to carry the same delay, with a `slow_auto_approval`
reason, once it lands.

On a read-only step, a pinned project check may run only while the checkout is clean at its
pinned commit. Checking that starts `git` four times. v0.1.46 checked it at every place one
approval needed the turn's test commands, in the approval event and again in the decision: 44
`git` processes for one Bash approval, about a second on a busy machine (g46). Now each approval
checks once and keeps the answer until it is decided, so it starts `git` at most four times. It
checks again within the approval after a tool call that may write started or ended alongside it,
and keeps nothing while one runs; a read (`Read`, `Grep`, `Glob` ...) changes nothing. The next
approval checks again, so an edit made between two approvals is seen, whoever made it.

## Checked again at dispatch

The Orchestrator's allow is checked again when the tool call is dispatched, as the rules' own
allow is. If the answer no longer holds (a scratch file became a link out of the run), the ask is routed again and
the new decision recorded: a refusal, or a card to the person.

## What is recorded

Every ask the rules escalate gets one `DECISION.AUDIT.MADE` with:

- `routing`: `{ to: "orchestrator" | "person", rule, guard, answer, askedBy: { role, subThreadId, stageId, phase } }`;
- `guard`: the reason code the rules escalated with (`out_of_scope`, `exceeds_dial`, ...). The names
  are the existing `ReasonCode` names, the same ones #552 puts on `DECISION.APPROVAL.REQUESTED`.

When the Orchestrator answers, the same audit also has `decider: "orchestrator"`,
`escalate: false`, `reasonCode: "orchestrator_allowed"` or `"orchestrator_refused"`, the reason
text, and the usual `auditId` (a stable decision id), `actionId`, `level`, `dial` and `shape`.
The tool's `ACT.TOOL.STARTED` / `ACT.TOOL.COMPLETED` say `decidedBy: "orchestrator"` with
`decision: "auto"` (allowed) or `"denied"` (refused). See [ACT-EVENTS.md](ACT-EVENTS.md).

When the person answers, the audit keeps the rules' decider and reason code, and `routing.to` is
`person`. The pending approval in `provider.turn.events` (`pending_approvals[].routing`) and the
`approval_requested` event carry the same `routing`.

## Where it shows

- **Main chat** (`OrcThread`, the strip marked `data-chat-approvals`): the one card with Allow and
  Deny. It says which agent and step asked ("@tester asked in the verify step") and why (the rule).
- **The agent's thread** (the sub-agent dock): "@tester is waiting on Tamma (Bash)", with a link
  that brings the main chat's card into focus. No buttons.
- **Decisions panel**: lists the same pending asks.

An ask the Orchestrator answered shows no card anywhere.

## A read-only step that changes the run folder

A `local_run` the Orchestrator allows runs code (`node "$TMPDIR/check.mjs"`, `npm run lint`).
Until the sandbox mounts the run folder read-only for read-only steps, that code can still write
inside the run's worktree. This was the supervisor's ruling on #578, not the owner's: keep the
Orchestrator's answer, and record any such change.

Tamma diffs the worktree around every read-only step's turn: research and the other stages of a
workflow that do not implement, and the coding and debugging stages that do not edit (design,
red review, verify, self-review, ...). Code: `crates/tamma-workflows/src/read_only_watch.rs`.
The checkout belongs to the agent, so it is read with `tamma_git::observe::RepoSnapshot`: only
the checkout's own git folders, guarded git (no file-system monitor, filter or hook a step could
have planted), no link followed, no file content read. What counts is what git sees: created,
modified, deleted, renamed or restored tracked and untracked files (by size, modification time
and, on unix, change time and file id, which a program cannot set back), and a moved `HEAD`.
Ignored files (dependencies, build output) and files inside submodules are not compared. If the
checkout's git folders were replaced during the step, that is recorded instead.

A change is recorded as `STEP.WORKTREE.CHANGED`, an event and not an ask:

| field | value |
|---|---|
| `workflowId`, `projectId` | the work run (also tags) |
| `stage` | the step's stage id (`research`, `design`, `verify`, ...) |
| `devRunId` | the coding or debugging run, when the step is one of its stages |
| `readOnly` | `true` |
| `paths` | changed paths relative to the worktree, sorted, at most 20, each secret-redacted and cut to 200 bytes |
| `pathCount` | how many paths changed in all |
| `headMoved` | whether the branch's last commit changed |
| `gitFoldersReplaced` | the checkout's git folders were replaced during the step, so its file changes could not be read |

The coding run's verify and self-review briefs list every change recorded for the work run
("Changes a read-only step made to the run folder"), each path quoted as data, and ask the step to
report each one and say whether it belongs in the work.

## Timing

An Orchestrator answer is a decision, not a person wait. A timing view (#552 / #556) counts a person
wait only when `routing.to` is `person`; #552's `answered_by: "orchestrator"` is the matching value
for the Orchestrator's answers.

## For a simulated person (benchmarks)

Watch the main chat strip (`[data-chat-approvals]`), or `provider.turn.events` →
`pending_approvals[]` with `routing.to == "person"`, and answer with
`provider.turn.approval.respond`. The agent's dock has nothing to click. Below-dial asks from
read-only steps (verify, self-review) no longer reach the person at all.

## Not routed yet

These asks still reach the person without passing through `route`: a provider's own ask-the-person
tool as a question (`AskUserQuestion`, Codex `requestUserInput`; the approval part is routed as
`agent_question`, rule 0), agent help requests, thread and delegation questions, and the requirements, dev-run
and brain respond paths. They are follow-ups.
