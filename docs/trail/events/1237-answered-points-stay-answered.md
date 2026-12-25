---
schema: 1
kind: pr
pr: 1237
title: Requirements questions have no round limit, and only the person's answer to the same question settles a point
date: 2026-12-24
session: a370268a-2cb1-4ee7-878d-bde059e6dd2c
agent: claude-code
---

## What happened
In a 0.1.73 benchmark run the person answered all five requirements questions, three of them with
"no preference". The write prompt still said "Some questions were not answered. Do not settle
them", so the first reply listed those three as open and was sent back for the decisions. The
writer also linked "are past ones excluded?" to a question about a slot that is taken. That link
counted as the person's answer, and Tamma decided the point against their words (#1232).

The write prompt now names the answered questions and asks for a decision on each one left to
Tamma in the first reply. A point counts as answered only when it is a question the person
answered, in the same words (ignoring case, spacing and a closing `?` or `.`; every other sign
counts). Every other point goes to the person, a
reworded repeat and advice on how to build it included, and the document states no decision on it.
The writer's `restates` link (#1109) is gone: without a second opinion it proves nothing.

The limit of one question round is gone in local runs. A round is asked when the assessment finds
a point that is no question already asked. A point that comes back in the same words is asked in
those words, so its answer settles it. Runs on Tamma AI keep the server's own limit.

Rounds the person answers have no limit. Once Tamma answered a whole round itself (autonomy level
and dial at 100), it asks no more in that run: later points are its decisions, listed under
assumptions, and the person approves the document. If the dial is lowered, new points go to the
person again.

Skipping the questions leaves Tamma the points known at that moment. A point found later is asked
like any other, and one left blank stays the person's.

## What we learned
- A second rule was tried and taken out before release: a reworded point also counted as answered
  when the assessment and the writer each named the same question. Measured on 12 assessment calls
  (the saved 0.1.70 and 0.1.73 runs, 6 each, Claude Opus 5.5): 37 points came back and 1 named a
  question. The id was right, but the point was a recommendation, which is asked anyway, so the
  rule would have settled nothing. One link in 12 calls does not show that it is safe.
- Telling the assessment that an answered question is settled did more: it stopped repeating
  answered questions, which three of the four points in the original 0.1.70 run did. The prompt had
  the removed rule's text in it then, and was not measured again without it.
- A step that gains from a link should not be the only one to vouch for it. The writer ends its
  own send-back by linking.
- A severity is not an answer. The first version of this change let a low rating stand in for the
  second opinion, and a test asserted the very mistake the change was for. The review caught it.
- "Assumed" on a run means only that nothing more is asked. It does not say that a question went
  unanswered; the answers do.

- Taking the limit away let Tamma answer itself: a review probe ran 13 rounds with nobody there.
  A limit that also stops something else has to be replaced there, not only removed.
- Comparing only letters and digits made "amounts >= 100" and "amounts <= 100" one question.
- Removing every decision that might be on an open point also removed Tamma's decisions for
  questions answered "no preference", while criteria built on them stayed. Only a decision about
  the open point itself is taken out now.

## Keep doing
- Start from a run's real replies as the fixture, with private data removed and its real ratings
  kept.

## Stop doing
- Changing a fixture's rating to make an older test pass: it hides the case the run had.

## Open
- A point the assessment rewords every time is asked each time. That follows from the rule: only
  the person's own answer to the same question counts.
- A decision the writer files under a reworded name while its point is open stays in the document,
  beside the open point. Nothing in the reply shows that the two are the same.
- A decision missing from the first reply still costs a full rewrite, so #1232 stays open.
