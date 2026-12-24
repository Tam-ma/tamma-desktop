---
schema: 1
kind: pr
pr: 1104
title: A step's held command is asked in the main chat
date: 2026-12-23
session: 2d907a8a-817a-47e4-bbc6-3cc5f83253f3
agent: claude
---

## What happened
- A workflow step's shell command that the rules held used to be refused outright (`STEP_HELD_REFUSAL`). The agent reported a blocker, and nothing structured left the turn.
- Now some of these commands are put to the person in the main chat. A command qualifies when the person's answer can be remembered for exactly that command (`ReadPolicy::memory_key`, #1100's one key) and the run's asks go to the Orchestrator (`mediating_run`). The call waits for the person's answer, parked with no card.
- The question is a held ask of the existing `orc.held_ask` mechanism, kind `step_command`, not a second question system.
  - Only the person's own reply answers it: `workflow.answer` with a verified `person_message_id`. The Orchestrator's own answer is refused.
  - The answer is written to approval memory as the person's decision, then resumes exactly the parked call.
  - A no refuses the call, and the step goes on.
  - The Orchestrator may refuse a command itself, but never allow one (the deny-only mark, taken from #1100's c34ebd621). Its refusal remembers nothing, and the question stays with the person.
- The wait is bounded by spec data (default 1 h, never longer than the approval maximum), and that time is the person's, not the step's. The question itself never expires: a later answer answers the next try.
- The question survives a restart and re-binds to the same step's retry. An answer that comes after the step moved on keeps nothing.

## What we learned
- The turn already had what was needed: parked approvals, `memory_key` on the pending entry, and the answer path (`deliver`). The new path is a flag on routing plus a channel hand-off, not a new wait loop.
- The driver's own approval bound (`with_approval_timeout`) caps every approval wait. A wait longer than a card's needs that bound raised too, but only on turns that can actually hold a command, so other tests and steps keep their short bound.
- #1100 built its own version of the ask in parallel (c34ebd621, later reverted there). Its deny-only mark was the piece this PR lacked. Here it is a type (`HeldCommandAnswer`) with no Orchestrator-allow case, rather than a flag on a choice.
- #1100's key moved while this was being built (it now refuses compound unlisted commands). Merging its branch in, rather than copying its rules, kept a single key.

## Keep doing
- Bind a person's answer to a key computed once, where the command is classified, and store that key with the question. Never recompute the key elsewhere.
- Write the memory only in the transaction that verifies the person's message. Resume the call after that commit, so a lost turn still leaves the answer for the next try.
