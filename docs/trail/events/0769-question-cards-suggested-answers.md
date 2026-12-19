---
schema: 1
kind: pr
pr: 769
title: Interactive question cards with suggested answers and Q&A history
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

chat.ask gained optional options (up to 6 suggestions) and questions (up to 8
structured items), forwarded on ORC.MESSAGE.APPENDED. The desktop got a
QuestionCard (suggested-answer chips, free text, a step-by-step tab wizard for
several questions) and RequirementsCard now keeps each question with its answer.
The hold prompt keeps each held question's suggestions when it wakes the
Orchestrator. Final suite: 2,909 desktop tests, 360 files.

## What we learned

The reply is attached to the open question card by projecting the next
ORC.MESSAGE.SUBMITTED, so an unrelated orchestrator message arriving between
ask and reply must not break the pairing. Questions without ids need generated
fallback ids, and those collided until a test covered it. Review fixes were
about reuse of the card: attachments sent with an ask reply, RTL (arrow icons
and the left/right tab keys swap), and keyboard handling for the tab strip.
Two merges from main rewrote the same projection and prompt code, so the
sendOrc argument order (attachments before the target ask id) had to be
reconciled by hand.
