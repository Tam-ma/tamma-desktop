---
schema: 1
kind: pr
pr: 870
title: Keep the clarification questionnaire below the decision heading
date: 2026-12-18
session: 01a28979-4a72-7ba0-87e1-93504deee37f
agent: codex
---

## What happened

In the 1440 × 900 room booking UI recording u41g at 03:50.84, the decision
began at y=161 and its sticky footer began around y=190, cutting through the
badges and covering the heading. The footer held three resizable answer
fields, the acknowledgement and the actions. Keeping the clarification
footer in normal flow leaves the heading visible as the card enters the pane.

## What we learned

The overlap was already visible at 03:21.36 before the driver filled in any
answers. Inspect a partially visible card with the agent dock open. An
ordinary short review action bar still needs its sticky positioning. Test
the ancestors of the fields as well as the order of the heading and form,
since DOM order alone passed even when the form obscured the heading.
