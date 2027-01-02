---
schema: 1
kind: pr
pr: 1240
title: An out-of-scope line that shares words with an asked item no longer counts as dropping it
date: 2026-12-24
session: 38a2adcd-6577-4d02-a746-121883902134
agent: claude-code
---

## What happened
`asked::about` compares words, and its result went straight to the drop card. "Restoring a cancelled booking" shares two of three words with "When a booking is cancelled, the room is free for that time again", so a second identical reply made a false `asked_drop` card although a criterion delivered the item (#1220). A plan with that line used up its repairs and stopped at a card, and a delivered SPEC.md with it ended "not finished".

Now only an id links a line to an item. An `outOfScope` entry can be `{"description": "the line", "drops": ["ASK-2"]}`; `drops: []` says it leaves nothing out. An item reaches the card when `drops` (or an id in the text) names it, or when no criterion delivers it. A line that only shares words is asked about once, and the writer's answer stands. The plan, test specification and design brief have no such list: an id in the "out of scope" sentence is refused every time (`ASKED.ITEM_CONTRADICTED`), shared words once (`ASKED.ITEM_UNCLEAR`), and never in the last reply, when no repair is left to answer. For delivered work, the completion check that already reads the change answers `left_out`, one boolean per line. No answer counts as left out.

#1229 is in the same pull request: "No preference; the ticket doesn't specify that" became an asked item, because the list of phrases that leave a decision open knew "doesn't say" only. The first version also read the new phrases in the ticket and in messages, and matched them anywhere in a clause, so "The API request doesn't specify a content type" and "The spec doesn't define a rate limit so cap it at 100" were lost without a word. The review found it. Now they count only in an answer, with the ticket itself as the subject and nothing after the verb but "that", "it", "this" or "anything".

## What we learned
- A phrase that throws text away needs a rule for the whole clause, not a word inside it. When unsure, keep the ask: an extra ask is seen, a lost one is not.
- A full disk looks like broken tests. 18 consecutive failures came from one minute with no space for temp folders, and a whole build failed in the linker. Look for "No space left on device" before reading a failure.
- The text field had to be `description`, not the issue's `point`: released versions read an object entry only through `description`, so the shape needs no engine version gate.
- Every criterion line ends with `[asks ASK-n]`. With "an id in the sentence is a drop", a criterion that says "refused as not supported" would name its own items as dropped. Those tags are read as delivery, never as a drop.
- "ASK-1: moving rooms is not supported" lost its id, because the clause was cut at the colon. So did "Note on ASK-1: …", which a first fix for bare ids missed. An id now counts for the whole sentence, unless a clause of it names an item itself.
- An id in the words of an out of scope entry wins over its `drops`: `{"description": "ASK-1: … is out of scope", "drops": []}` contradicts itself, and the item must not lose.
- One hit per item was enough while any hit was a failure. Once a hit can be answered "about something else", the first line would hide a second, real one, so every line is asked about.
- When an item has no criterion, the card gives that as the reason and quotes the line only as what the document also says.

## Keep doing
Ask the writer when words are all there is, and keep the item asked for whatever the answer: later steps and the completion check still look for it.

## Open
- The phrases that mean "not supported" are English, so Arabic prose in a plan or in delivered text is not read. The Arabic out of scope list is compared by exact words, with no stemming; `drops` works in any language.
- A person's reply on a card ("we don't need the PDF export") still finds its item by shared words and proposes the drop. The words saying it is not wanted are the person's own, so this change leaves it.
