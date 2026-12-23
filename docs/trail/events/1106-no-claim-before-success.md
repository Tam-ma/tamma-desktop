---
schema: 1
kind: pr
pr: 1106
title: The Orchestrator's text alongside tool calls is shown only after the calls completed
date: 2026-12-23
session: 03f9db09-5e95-46e3-9582-282e5a759715
agent: claude-code
---

## What happened
In bench run s1 (orch-claude-opus-5), the chat said "I've approved the requirements" (seq 5060) in the same millisecond that the approval failed (seq 5061). The text a model writes in the same reply as its tool calls was recorded before those calls ran. Now that text is held until the round's calls have run, and it is shown only when every call completed or waits for the person's OK (that call shows its card with it). Questions run after the round's other calls, and the text goes with a question only when the question was posted. Later words, or a question, clear the "withheld" state, so the fallback sentence appears only when the person has no words at all. Otherwise it is withheld, and the next round is told that the person did not see it.

## What we learned
The message was not written by app code. It was the model's own text from the same reply as the tool call. The app can't make the model stop claiming, but it decides when that text is shown.

## Keep doing
Look up the event order in the run's `events.json` (message seq against tool seq) before you blame the prompt. A claim in the same millisecond as the failure points to the order in which things are recorded.

## Stop doing
Treating "not completed" as "failed". The first version also held back text from a call that returned `approval_required`. That text was the Orchestrator's question about the check commands, so the person's "yes" in `gridcalc_v0160_the_first_yes_in_chat_starts_the_work` confirmed nothing. A call held for the person's OK is shown with its card. The second version then listed the bad outcomes (`failed`, `denied`) and missed `refused`, which orchestrator tools return. The check is now an allowlist: only `completed` and `approval_required` let the text through.
