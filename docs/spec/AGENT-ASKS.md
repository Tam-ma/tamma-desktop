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
| 1 | `unclear` | the guard is `unknown_action` (a tool the harness does not have), or `action_missing` (a program the command map does not know) and every other shell part is within the dial | the Orchestrator's model, else the person |
| 2 | `always_ask` | level 101, or the guard is `always_human`, or `action_missing` beside a part above the dial | the person |
| 3 | `remembered` | a remembered decision for the project covers the ask (`RouteMemory::recall`) | the Orchestrator |
| 4 | `unclear` | above the dial with the guard `exceeds_dial`, and only parts the rules could not read reach that level: a file the line writes and then reads or runs (`raised_by: write_then_read`), or a structural disqualifier (`reason: map.structural_disqualifier`, such as `cat $(ls src)`, placed at `fs.read.outside`) | the Orchestrator's model, else the person |
| 5 | `above_dial` | any other ask above the dial | the person |
| 6 | `read_only_step` | at or below the dial, the guard is `out_of_scope` only because the step is read-only (`ReadPolicy::read_only_step_answer`) | the Orchestrator |
| 7 | `guard_needs_person` | any other guard at or below the dial (a changed project check, a policy that names the person, a revision or folder the run does not own) | the person |

A clear ask (every rule but `unclear`) is decided by `route` alone: pure, synchronous, no model
call, within milliseconds. The owner's ruling: "after you know its an action under the threshold it
should never be dealyed".

Rule 6 answers by rule. The Orchestrator:

- **allows** a write inside the run's temp folder (`scratch_write`), or a command that changes
  nothing outside it (`local_run`);
- **refuses** a change to project files (`project_write`). The agent gets the reason "this step is
  read-only and may not change project files. Write scratch files under $TMPDIR instead, or leave
  the change to the implement step", and the turn continues.

Rule 3 is a seam. This change ships `NoMemory`, which remembers nothing. Remembered decisions per
project, keyed by the normalised shape (`shape` in the audit), plug in there. An always-ask action
is never answered from memory.

Rule 7 keeps the person on the hook for guards that are not about the step being read-only. Whether
the Orchestrator should answer some of those too is an open owner decision.

## Unclear asks: the Orchestrator's model judges

The owner's ruling: "no you should involve llm when its not clear". An ask is unclear when the rules
escalated it because they could not prove the act safe, not by policy (rules 1 and 4). Policy is
never unclear and never reaches the model: a managed refusal (never an ask), turning the sandbox
off (`shell.run.unsandboxed`, 101), any level-101 action, an always-ask rule, a part whose own
action is above the dial, and an ask that is also out of scope.

Code: `crates/tamma-providers/src/orchestrator_judge.rs`, attached by the daemon as
`ChatJudge` over `HubChat` (`crates/tamma-workflows/src/ports.rs`).

- **Its own turn key.** Each judge turn runs on a fresh key, `orc-judge-<uuid>`, like the help
  replies' `orc-help-…`. Never the Orchestrator's chat `orc-<project>`: a turn there would make the
  chat "in flight", and a switch of its provider or model is refused while a turn is live. The
  supervisor's rulings: "all sub agents of orch should be run on sub threads that dont block orch's
  provider or model switch", and "any side quest that the orch need to do is a bg thread".
- **A background thread.** The judge runs on its own thread. Only the asking agent's turn waits,
  for at most the deadline (`JUDGE_DEADLINE`, 20 s). Every other turn and the chat go on.
- **Data, not instructions.** The prompt fences the tool call as `<tool_call untrusted="true">`,
  with secrets redacted, control and direction characters stripped, and tag delimiters escaped.
  A tool input over 16 KiB is not judged (the model must read it whole): the person answers.
- **Only a clear yes.** The reply must be exactly `{"verdict":"allow","reason":"…"}` (optionally
  in one code fence). `"ask"`, any other verdict ("maybe"), prose, extra fields, a failed turn, no
  judge attached, or no reply by the deadline: the ask goes to the person in the main chat, as any
  other card. The judge never refuses on its own.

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

When the Orchestrator's model allows an unclear ask, the audit has `decider: "llm_judged"`,
`reasonCode: "llm_judged_allowed"`, a reason naming the model and its one-sentence reason,
`routing.rule: "unclear"`, `routing.answer: "judged"`, and `routing.judge`:
`{ outcome, model, reason, delayMs }`. Whenever the model was asked, `routing.judge` is there,
whatever it answered (`allowed`, `declined`, `unreadable`, `timed_out`, `failed`, `unavailable`,
`too_large`), so a card the person answers says why the model did not clear it.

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

An Orchestrator answer is a decision, not a person wait. The run timing view counts the model's
allowances apart (`phases[].llm_judged_tool_calls`) and adds up how long asking turns waited on the
model, whatever it answered (`phases[].llm_judge_ms`, from `routing.judge.delayMs`). That is the
LLM path's delay, kept apart from the clear path, which records none. A timing view (#552 / #556) counts a person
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
