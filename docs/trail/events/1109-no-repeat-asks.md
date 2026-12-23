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
In bench run s1 (orch-claude-opus-5), the moved-occurrence question was asked 3 times and the 24-hour question twice. Both open points restated round questions, r1q5 and r1q2, which the person had answered "No preference … Use your judgment", and the only check for repeats was an exact text match. Now an open point names the question it restates (`restates`, in the stored prompt's `{point, restates, description}` shape), and the person's own answer to that question settles it. The Orchestrator's answer, a whole-round note, and a chat reply the Orchestrator passes on (its per-question answers are its own reading) never do.

The approval was asked twice: the Orchestrator's `chat.ask` never recorded the held wait as shown, so the person's "Approve as described" could not be passed on (seq 6126). Now `chat.ask` names the wait it puts to the person (`workflow_id`, `wait_id`). The shown record is written in the same transaction, with the document digest as it is at that moment.

A behaviour change from #1073, ruled by the supervisor and the shepherd for security: only an explicit approval word ("approve", "I approve", "موافق" …), as the whole message, approves requirements from chat. "looks good", "yes, go ahead" and "agreed" no longer do. The engine adds the approval line, the version and a link under every chat-asked approval, and does not ask the same approval in chat again once the person replied. The requirements thread had its own looser list ("yes", "ok", "تمام" approved there); it now uses the same one, and a generic yes there approves nothing and says how to approve, in the person's language. "Approve: no", "Approve - not yet" and "موافق: لا تعتمد" used to approve through the clause-prefix path. Now every "Approve with …" / "Approve: …" form is refused. The refusal tells the Orchestrator what to do instead: never ask the questions again, give the person the card for a yes, pass a "yes, but" on as a change, and approve nothing for a no. Open points are answered on the open-points card, once.

## What we learned
- The app treated the Orchestrator's run as "asked in chat" everywhere except the one record that `verify_and_consume_person_reply` reads. That record was written only when the card was given.
- A shown record taken from "the latest question after the wake-up" is not a link. Any unrelated `chat.ask` would certify the approval. The question has to name its wait.
- `question-judgments.jsonl` in the run folder shows which round question each answer settled. It showed op-2 restates r1q2.
- Whether an answer leaves the choice to Tamma is the writer's judgment in the stored prompt. A substring list in code read "not up to you" as delegation.

## Keep doing
Link a later question to an earlier one by id, written by whoever knows the link, never by matching text. When a rule tightens, grep for every other list that decides the same thing: a second copy keeps the old hole open.

## Stop doing
Approving from a phrase prefix with a free tail: the tail can say no. Guessing an open point's text from whichever field an unknown shape has: send it back to the writer.

## Open
An open point the writer does not link is still asked, even when an answer covered it.
