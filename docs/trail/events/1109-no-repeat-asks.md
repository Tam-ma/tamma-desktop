---
schema: 1
kind: pr
pr: 1109
title: Open points that restate answered or delegated questions, and chat-asked approvals, are not asked again
date: 2026-12-23
session: 03f9db09-5e95-46e3-9582-282e5a759715
agent: claude-code
---

## What happened
In bench run s1 (orch-claude-opus-5), the moved-occurrence question was asked 3 times and the 24-hour question twice. Both open points restated round questions, r1q5 and r1q2. The person had answered both with "No preference … Use your judgment", and the only check for repeats was an exact text match. Open points now name the question they restate (`restates`), and the person's answer to that question settles them, including an answer that leaves it to Tamma. The writer is told to decide such questions under assumptions, and to state a point settled by the request or the repository's data as an assumption that names its source.

The approval was asked twice. `chat.ask` never recorded the held wait as shown, so the person's reply "Approve as described" could not be passed on (seq 6126), and the card followed. Now the wait is recorded as shown when the turn that asked in chat ends.

## What we learned
- The Orchestrator's run was handled as "asked in chat" everywhere except the one record that `verify_and_consume_person_reply` reads. That record (`SHOWN_SCOPE`) was written only when a card was given to the person.
- `question-judgments.jsonl` in the run folder shows which round question each answer settled. It showed that op-2 restates r1q2, a link `events.json` does not show.

## Keep doing
Link a later question to an earlier one by id, not by matching text. The writer is the one that knows which question it is restating.

## Open
- An open point the writer does not link to a question is still asked, even when an answer covered it.
- A bare approval still opens the open-points card for unlinked points (#1073's rule).
