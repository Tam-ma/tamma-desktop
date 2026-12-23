---
schema: 1
kind: pr
pr: 1110
title: A deadline never widens who may answer a wait
date: 2026-12-23
session: c946723b-3de7-4b0b-baca-8378583daea4
agent: claude-code
---

## What happened
`requirements::auto_answer_allowed` (#1096) let any non-person answer through once a wait had a deadline. `PendingHuman::takes_auto` also let an automatic `decline` through on an approval that had one. Both now take only options the wait marked for the Orchestrator, deadline or not. A deadline that passes leads only to the wait's own expiry path: the cell's, or the local policy's, which keeps waiting. A small named floor, `ENDS_RUN` (`abort`), is never a non-person's answer. On main the Orchestrator could stop its own coding or debugging run at `repeating`, `missing_tool`, `needs_debug` and the declarative flow wait, because only the review and red-edit waits refused it. The two `abort` arms in `orchestrator_may_decide(_red_edit)` became unreachable behind the floor and were removed. The dial asks nothing new at any level: the cell's own requirements, debug and coding flows mark nothing, so the dropped clause never fired there.

## What we learned
#1096's deadline clause was looser than the cell it mirrored. The cell's `CatalogAnswerRules` uses the Orchestrator rule whenever an option is marked, deadline or not, so the cell would have refused what Desktop let through. Check a local copy of a server rule against the server's own branch order, not against the test names that came with it. The wire carries no option metadata for "ends the run", so that one class needs a code floor. Everything else comes from the `orchestrator` marks.

Going past the review's round cap (`retry`/`replan` at `round_cap_reached`) and stopping a run from its stopped card (`reject`) are the person's at any dial level. Restoring edited red tests is not the person-only "undo": it puts the person's own tests back and keeps the checks strict. The debug hand-off's own `abort` is fine because the coding run stops escalated and the person gets the card.

The supervisor's later rulings (from the cell's code):
- The debug hand-off's automatic `abort` (`answered_by: debug_handoff`, so `auto`, with no gate since v0.1.69) is gone. With no root cause, the person gets the open wait and a main-chat question with what was tried (names only), what's blocking and a recommendation. They answer through the cell's own `needs_debug` contract: `retry` with their direction, or `abort`.
- `known_issue*` / `tech_debt*` finish work as done, so they're the person's.
- The step limit (`step_limit_reached`) and debug's fix-round cap (`fix_rounds_reached`) have reason codes of their own. Reusing `repeating` hid a cap from the floor. Debug's reproduction-try and hypothesis-round caps (`not_reproduced`, `no_root_cause`) are floors too: a cap is about what an option does, not about which code it reuses.
- On catalog waits the floor is the mark, not the option id.

## Keep doing
List every call site of a gate and say, for each one, who can reach it (the Orchestrator's own mediated runs, the dial, a local `--answered-by auto` caller) and what other gate covers the unmarked waits. That's how the unprotected `abort` showed up.
