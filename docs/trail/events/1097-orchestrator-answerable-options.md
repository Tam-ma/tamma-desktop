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
- Desktop accepts an Auto answer only for a flagged option, and refuses any other one locally before sending.
- When a wait has a flagged option, the Orchestrator is asked first, on Brain runs and on issue cycles. It sees only the flagged options plus `ask_person`, which gives the person the full card.
- A debug hand-off without a confirmed root cause no longer stops the coding run. Its wait goes to the Orchestrator with the debug result, and the Orchestrator may pick a flagged option such as `redesign`.
- An issue cycle's coding child (`devrun_run_child`) now waits at such a wait instead of returning stopped.
- The contract pin stays on main. Engine 15 is tested against a verbatim copy of tamma-brain `a475184`'s contract, guarded by its sha256, because that commit also carries engine 13 and 14 examples, which land with #1083.

## What we learned
- Who may answer is decided per option, not per wait: `timeout: none` says nothing about it. `PendingHuman.requires_user_answer` went away with that.
- `devrun_run_child` used to return `DEVRUN.CHILD.STOPPED` whenever its child stopped at a wait. A child the Orchestrator can still answer has to keep the cycle's step waiting and drive again once answered. The child tests fail without that loop.
- Dropping the old "no root cause means abort" made the `DEBUG_ESCALATED` branch unreachable. A person's later `abort` now carries the saved debug result (`facts.debug_handoff_result`), so the branch is reachable again.
- A contract pin that moves for one engine drags in every engine the server added since. Pin to a verbatim copy plus a sha256 for the part this PR needs, and let whichever PR lands last move the main pin.
- New tests from main that build `WaitOption` or `PendingHuman` literals break on a merge (#1091 did). Grep for the literals after every merge, before pushing.
- With the single build slot shared across agents, put clippy and the tests in one job, so the slot is waited for once instead of twice.

## Keep doing
- Red check by switching the new code off (`while false && …`), running the new tests, and putting the code back with `touch`.
- Assert messages with fixed text only, never a wait card, a service error or a request body.
