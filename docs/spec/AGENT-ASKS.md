# Agent asks: the Orchestrator routes, the person answers in the main chat

An agent never asks the person directly. When a tool call needs an answer (the autonomy rules
escalated it instead of running or refusing it), the ask goes to the Orchestrator. The Orchestrator
decides, bound by rules, whether it answers itself or needs the person. When the person is needed,
the card is in the **main chat**, not in the agent's thread. The agent's turn waits on the
Orchestrator either way.

Code: `crates/tamma-providers/src/orchestrator_route.rs` (`route`, `RouteMemory`), called from
`LiveTurn::approval` in `crates/tamma-providers/src/turns.rs`. Types (`Routing`, `RouteRule`,
`RouteTo`, `AskedBy`, `OrchestratorAnswer`) are in `crates/tamma-decide/src/decision/mod.rs`.

## The rules

`route` checks these in order. The first that applies decides.

| order | rule (`routing.rule`) | when | who answers |
|---|---|---|---|
| 1 | `always_ask` | level 101, or the guard is `always_human`, `unknown_action` or `action_missing` | the person |
| 2 | `remembered` | a remembered decision for the project covers the ask (`RouteMemory::recall`) | the Orchestrator |
| 3 | `above_dial` | the action's level is above the dial | the person |
| 4 | `read_only_step` | at or below the dial, the guard is `out_of_scope` only because the step is read-only (`ReadPolicy::read_only_step_answer`) | the Orchestrator |
| 5 | `guard_needs_person` | any other guard at or below the dial (a changed project check, a policy that names the person, a revision or folder the run does not own) | the person |

Rule 4 is the only rule that answers today. The Orchestrator:

- **allows** a write inside the run's temp folder (`scratch_write`), or a command that changes
  nothing outside it (`local_run`);
- **refuses** a change to project files (`project_write`). The agent gets the reason "this step is
  read-only and may not change project files. Write scratch files under $TMPDIR instead, or leave
  the change to the implement step", and the turn continues.

Rule 2 is a seam. This change ships `NoMemory`, which remembers nothing. Remembered decisions per
project, keyed by the normalised shape (`shape` in the audit), plug in there. An always-ask action
is never answered from memory.

Rule 5 keeps the person on the hook for guards that are not about the step being read-only. Whether
the Orchestrator should answer some of those too is an open owner decision.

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
`always_ask`), agent help requests, thread and delegation questions, and the requirements, dev-run
and brain respond paths. They are follow-ups.
