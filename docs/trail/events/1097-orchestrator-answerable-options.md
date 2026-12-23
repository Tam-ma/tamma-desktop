---
schema: 1
kind: pr
pr: 1097
title: "feat(brain): Orchestrator may answer flagged ask options (engine 15)"
date: 2026-12-23
session: 22d6e5cd-d10a-4de4-8862-4bfd5a22ba04
agent: claude
---

## What happened
Engine 15 support: a wait option may say `orchestrator: true`.
- The answer rule is #1096's (`PendingHuman::takes_auto`, and `requirements::auto_answer_allowed` for requirements and dev runs), with one clause added for Tamma's own answers: when the flow flagged options, the Orchestrator and the debug hand-off pick only a flagged option, whatever the deadline. #1097 first shipped its own flagged-only check beside #1096's, and dropped it when it was rebuilt on #1096.
- The Orchestrator answers a person's run only at the very wait held for it with flags, and `brain_answer` checks the live wait's flags itself.
- When a wait has a flagged option, the Orchestrator is asked first, on Brain runs and on issue cycles. It sees only the flagged options plus `ask_person`, which gives the person the full card.
- A debug hand-off without a confirmed root cause no longer stops the coding run. Its wait goes to the Orchestrator with the debug result, and the Orchestrator may pick a flagged option such as `redesign`.
- An issue cycle's coding child (`devrun_run_child`) now waits at such a wait instead of returning stopped.
- The contract pin moves to tamma-brain `a475184` (sha256 `41ee54d4…`). Until #1083 brought engine 13's step `prompt`, the PR tested engine 15 against a sha256-guarded copy of that file instead.

## What we learned
- Who may answer is decided per option, not per wait: `timeout: none` says nothing about it. `PendingHuman.requires_user_answer` went away with that.
- `devrun_run_child` used to return `DEVRUN.CHILD.STOPPED` whenever its child stopped at a wait. A child the Orchestrator can still answer has to keep the cycle's step waiting and drive again once answered. The child tests fail without that loop.
- Dropping the old "no root cause means abort" made the `DEBUG_ESCALATED` branch unreachable. A person's later `abort` now carries the saved debug result (`facts.debug_handoff_result`), so the branch is reachable again.
- A contract pin that moves for one engine drags in every engine the server added since. Pin to a verbatim copy plus a sha256 for the part this PR needs, and let whichever PR lands last move the main pin.
- Two PRs that each add an answer check end up with two rules. Keep one rule, and have the routing on top only choose what to offer.
- A deadline clause written for the automation dial must not decide what the Orchestrator may pick: a review found that a flagged wait with a deadline let it pick `abort`.
- Permission held per workflow lets one flagged wait open every other wait of that run. Key it to the exact wait.
- A test fake that refuses what the code should refuse hides the missing check. Let the fake accept everything.
- A child waiting on its parent's step needs a signal, not a poll: `drive_done` under `driving`, plus a notify when the child is stopped.
- Only `tamma-cli`'s `ai` test caught the stricter check (an automatic approval decline). Run every test file that sends `answered_by: auto`, not just the ones that look related.
- New tests from main that build `WaitOption` or `PendingHuman` literals break on a merge (#1091 did). Grep for the literals after every merge, before pushing.
- With the single build slot shared across agents, put clippy and the tests in one job, so the slot is waited for once instead of twice.

## Keep doing
- Red check by switching the new code off (`while false && …`), running the new tests, and putting the code back with `touch`.
- Assert messages with fixed text only, never a wait card, a service error or a request body.
