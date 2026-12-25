---
schema: 1
kind: pr
pr: 1237
title: Answered requirements points are not asked again, and a point the answers may not cover stays the person's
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
Tamma in the first reply. A writer's link settles a point only when the point is the question's
own text, or when the assessment that had read the answers rated it low. Every other point stays
open for the person, and a decision the writer stated for it is left out of the document.

## What we learned
- A step that gains from a link should not be the only one to vouch for it. The writer ends its
  own send-back by linking. The assessment after the answers has read the same words and gains
  nothing.
- "Assumed" on a run means only that nothing more is asked. It does not say that a question went
  unanswered; the answers do.
- The rating is a model's. In a 0.1.70 run a true repeat was rated medium and would be asked
  again. That errs towards the person.

## Keep doing
- Start from a run's real replies as the fixture, with private data removed: both causes showed
  in them, and neither showed in made-up ones.

## Stop doing

## Open
- How often the assessment rates a repeated point low has not been measured on a model.
