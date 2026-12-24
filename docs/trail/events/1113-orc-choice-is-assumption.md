---
schema: 1
kind: pr
pr: 1113
title: A choice Tamma makes is its assumption, never the person's answer
date: 2026-12-23
session: f9fb8162-7b25-4811-af43-105b404cad23
agent: claude-code
---

## What happened
Benchmark run s1 (0.1.71): the person said "No preference; use your judgment" to four requirements questions. The Orchestrator then answered the held approval with `choice:"change"` and a note of its own about midnight bookings. `requirements.changes` kept that note as a bare string, `asked_sources` turned it into `SourceKind::Answer` (ASK-25..39, "your answer"), and the writer was told "The person asked for this change". AC-8 cited ASK-27, and a test failed on behaviour nobody asked for. The author was in `answeredBy` on the event but was lost before the ledger and the prompts were built.

Now every round and change keeps its author. Tamma's text becomes `SourceKind::Assumption` items, which are never live asks. The prompts say "Tamma assumed …". `workflow.answer` and the writer take a structured `assumptions` contract. Orchestrator `answers` without the person's words are refused. A kept assumption with `keeps_existing` false or unknown keeps the approval with the person on every path. RequirementsCard lists Tamma's assumptions apart from the person's answers.

## What we learned
- Attribution has to be stored with the text. An `answeredBy` on the event does not reach the ledger, the brief or the writer prompt, which each rebuilt "the person's words" from bare strings.
- Every approval path (held wait, Orchestrator approve, the dial's auto-approve) already goes through `approval_on_assumptions`. Putting the floor there covered all three without touching each path.
- `criteria_asks` reads `[asks …]` with `rsplit_once` and trims trailing `]`, so a new tag must go before `[asks …]`, never after.
- ENGINE_API_VERSION went to 4 here, once for all of 0.1.71 (structured assumptions, criterion `source`, `workflow.answer` `assumptions`, #1086's step report and hash locks, #1109's `restates`). Flows gate on `requires.engine: ">=4"`.
- Matching forwarded answers against the person's words has to work in any script without changing meaning. The whole-message check compares letters and digits (NFKC, case folded, combining marks and tatweel left out, never folded to ASCII); it only compares, and nothing it produces is stored. A picked option counts by its text, in a spelling that cannot change its meaning, or by its number.
- 0.1.70 reads the writer's assumptions as a string or `x["description"]`. Keeping `description` accepted lets the stored flows send one shape to both engines.
- Only the person's whole message is theirs. An excerpt can invert it: "allow bookings that cross midnight" out of "Do not allow bookings that cross midnight", or "CSV" out of "not CSV". An answer passed on is theirs only as the whole option they picked (by text, or by number when no option's text matches) or their whole message, and is stored in their spelling. Anything else is refused: a wrong answer is worse than one more click.
- A message kept beside the answers taken from it informs the document but settles only the questions those answers name (`informs_only`, like `busy`). Kept as a round reply, "2" for one of two questions settled both.
- Letter-and-digit matching drops signs ("-5" is "5", "C#" is "C++"), so it can only say a whole message is the same. Picking an option folds only NFC composition, case, spacing, the Arabic harakat (U+064B to U+0652, U+0670), tatweel, one matched pair of quotes and one trailing full stop: "ดู" is not "ดี", "कि" is not "की", "2⁵" is not "25". A question never picks one, and two options that read alike are no pick. A bare number picks by position only when no option has a digit of its own ("2" picks nothing among "2GB" and "1GB", or "2 weeks" and "1 week").
- One forwarded message is one answer. A round's reply settles its questions only when the round has one question, counted over the wait and the questions kept for the round, and only rounds that say `by: "person"` settle points, so a round kept before authors were named settles nothing. A message passed on with only Tamma's assumptions is kept as the person's informing note.
- One normaliser for every stored and prompted text (`stages::clip`): a control character other than a newline is one space and CRLF is `\n`, so "a\tb" never glues.
- Compare and keep the person's recorded words (normalised only as above). The redacted copy is for the outward tool receipt only.
- A list the card cuts must never cut what holds the approval: every assumption that may change existing behaviour is shown, and the rest are counted.
- An author tag has to be checked everywhere a round is read, not only in prompts. `approved_requirements` let a Tamma round note settle open points until it filtered on `by_person()`.
- The person's change at approval settles only Tamma's assumptions that keep existing behaviour. Anything that may change it stays until they approve it, and so does the unreadable marker.
- Kept lists that cannot be read fail closed. The assumptions list reads as an "unreadable" entry that keeps the approval with the person. The changes list refuses the next change rather than being read as empty and written over.

## Keep doing
- Decide attribution in the app from what it recorded (card, verified person message). Never take a step's own label for its text.

## Open
- The criterion source key is `source` (`request | answer | existing | assumption`), as flows confirmed.
