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
In bench run s1 (orch-claude-opus-5), the moved-occurrence question was asked 3 times and the 24-hour question twice. Both open points restated round questions, r1q5 and r1q2, which the person had answered "No preference … Use your judgment", and the only check for repeats was an exact text match. Now an open point names the question it restates (`restates`, in the write step's `{point, restates, description}` output shape, which the app reads in `requirements/stages.rs`), and when the person answered that question, the write goes back once (`linked_open_points`) for Tamma's concrete decision under assumptions, stated with the answer it rests on, so the person sees it on the approval card and approves it; a point still listed after that stays open. A link never settles a point as the person's answer: the writer's link can be wrong, and the answer may leave the choice to Tamma. Every answer round now records who gave it (`by`: `person` or `orchestrator`). A round that does not say settles nothing. The Orchestrator's answer, a whole-round note, and a chat reply the Orchestrator passes on never settle a point. A passed-on reply is stored as two rounds: the person's message, whole, as theirs, and the Orchestrator's reading of it as its own. The same rule applies to a point whose text simply repeats a question.

The approval was asked twice: the Orchestrator's `chat.ask` never recorded the held wait as shown, so the person's "Approve as described" could not be passed on (seq 6126). Now `chat.ask` names the wait it puts to the person (`workflow_id`, `wait_id`). The shown record is written in the same transaction, with the document digest as it is at that moment.

A behaviour change from #1073, ruled by the supervisor and the shepherd for security: only an explicit approval word ("approve", "I approve", "موافق" …), as the whole message, approves requirements from chat. "looks good", "yes, go ahead" and "agreed" no longer do. The engine adds the approval line and a link under every chat-asked approval. It offers the exact word ("approve" or «موافق») as the suggested answer in place of "Approve as described", and does not ask the same approval in chat again once the person replied. When Tamma asks another question in chat after the approval question, the person's next reply answers that later question, so a decision is never taken from it. A decision is taken from chat only when the message is the person's first reply after the question was shown. An issue filing is decided on its card only: a chat reply passed on is refused, both to file and to skip, and the chat intents for filing are gone. On a wake-up that holds a question, a `chat.ask` naming no wait is refused, because that was the s1 repeat. A reply to a whole round answers its question only when the round asked exactly one; otherwise it only informs. The requirements thread had its own looser list ("yes", "ok", "تمام" approved there); it now uses the same one, and a generic yes there approves nothing and says how to approve, in the person's language. "Approve: no", "Approve - not yet" and "موافق: لا تعتمد" used to approve through the clause-prefix path. Now every "Approve with …" / "Approve: …" form is refused. The refusal tells the Orchestrator what to do instead: never ask the questions again, give the person the card for a yes, pass a "yes, but" on as a change, and approve nothing for a no. Open points are answered on the open-points card, once. A question already asked in chat is not asked there again, even before the person replies. Showing a wait again keeps its first showing, and giving it to the person on its card does too. A chat reply the Orchestrator passes on informs only: it never settles an open point, even in a one-question round. In the requirements thread an approval word counts only as the person's first reply to the document, by the same check (`asks::not_first_reply`). Only a message the thread answered with how to answer the approval (its generic-yes reply, or the card asking where a held message goes, named by `reply_kind` on the reply) does not count as an earlier reply. Any other reply, the run's own included, does. The Orchestrator can neither approve nor skip an issue filing. Under a chat-asked approval, only the approval question gets the exact word as its suggested answer; other questions keep their own options.

## What we learned
- The app treated the Orchestrator's run as "asked in chat" everywhere except the one record that `verify_and_consume_person_reply` reads. That record was written only when the card was given.
- A shown record taken from "the latest question after the wake-up" is not a link. Any unrelated `chat.ask` would certify the approval. The question has to name its wait.
- A suggested answer is something the person can send back word for word, so under an exact-word rule every suggestion that approves must be the exact word.
- "Card only" has to be enforced where the answer lands (`devruns_answer_inner`), not only where the question is asked: the Orchestrator can pass a chat reply on without ever asking in chat.
- A plain-text reply from Tamma can ask a question too, so "the next question" is any message, not only `chat.ask`.
- Releasing a hold must not clear the wait's first showing: the first-reply check reads it. `settled` is for an answered wait only. A release drops the hold before it shows the card, because the sub-thread view reads the hold.
- "Nothing was asked in between" has to cover Tamma's own words in any other turn, not only `chat.ask` and the person's messages: a wake-up's plain question, or Tamma's turn on a held message the person sent on, sits between the question and the reply.
- A test setup at dial 75 with a clean document is approved by the dial before any chat: keep thread-approval tests below the approval level (55).
- The project chat has no thread column, so "the person's first reply" covers the whole project chat, in the main thread and in the run's sub-thread alike.
- A test that counts events from zero breaks when its setup gains a step that emits one: count from the setup's last value.
- `question-judgments.jsonl` in the run folder shows which round question each answer settled. It showed op-2 restates r1q2.
- Whether an answer leaves the choice to Tamma is the writer's judgment in the stored prompt. A substring list in code read "not up to you" as delegation.
- Only the turn that made a showing may write after it: the turn that asked it in chat (its message's cause), or the turn whose tool call made a run's note show it. Each tool call stamps its turn on the showings it made, because a note has no cause of its own. Excusing "any turn that started before the showing" also excused a wake-up for another run. Even the showing turn's closing words refuse when they carry a question mark (`?`, `؟`). A question written without one is a known limit.
- The requirements thread and a reply the Orchestrator passes on have to read one gate (`verify_person_reply`), or a gap in one copy reopens the hole: the thread missed "another run's question was open when they wrote".
- #1113 decides whose words a passed-on chat reply is (the whole option they picked, or their whole message). The open-points rule stays on top of that: a round passed on from chat (`passed_on`) answers its question, but settles no open point.

## Keep doing
Link a later question to an earlier one by id, written by whoever knows the link, never by matching text. When a rule tightens, grep for every other list that decides the same thing: a second copy keeps the old hole open.

## Stop doing
Approving from a phrase prefix with a free tail: the tail can say no. Guessing an open point's text from whichever field an unknown shape has: send it back to the writer.

## Open
An open point the writer does not link is still asked, even when an answer covered it.
