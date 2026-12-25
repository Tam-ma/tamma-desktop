---
schema: 1
kind: pr
pr: 1237
title: Requirements questions have no round limit, an answered point is not asked again, and one step's word settles nothing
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
Tamma in the first reply. A point counts as answered only when it is the question's own text, or
when the assessment that read the answers and the writer each name the same answered question.
Every other point goes to the person, advice on how to build it included, and the document states
no decision on it.

The limit of one question round is gone in local runs. A round is asked when the assessment finds
a point no question already asked settles. A point that comes back in the same words is asked in
those words, so its answer settles it. Runs on Tamma AI keep the server's own limit.

## What we learned
- A step that gains from a link should not be the only one to vouch for it. The writer ends its
  own send-back by linking.
- A severity is not an answer. The first version of this change let a low rating stand in for the
  second opinion, and a test asserted the very mistake the change was for. The review caught it.
- Two steps agree only if neither is told what the other said: the write prompt must not repeat
  the assessment's link.
- "Assumed" on a run means only that nothing more is asked. It does not say that a question went
  unanswered; the answers do.

## Keep doing
- Start from a run's real replies as the fixture, with private data removed and its real ratings
  kept.

## Stop doing
- Changing a fixture's rating to make an older test pass: it hides the case the run had.

## Open
- A point the assessment rewords every time, naming no question, is still asked each time.
- The two-step rule is barely proven: in 12 assessment calls on two saved runs, 1 of 37 points
  named a question (rightly), and that one was a recommendation, which is asked anyway.
