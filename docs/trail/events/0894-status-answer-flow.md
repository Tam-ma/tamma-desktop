---
schema: 1
kind: pr
pr: 894
title: Answer status questions with the status-answer flow (D15-26)
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

The backend half of D15-26: a status-answer workflow (classify, gather,
reconcile, answer, fix-stale) reads local records only, names a source
for every claim, and loops back to gather when a claim has none, through
a new Step::RevisitStage. Status-shaped chat routes to it, never to a
direct answer.

## What we learned

Routing took five review rounds because a wrong route is worse than a
miss. Phrase lists failed in both directions ("what is running on port
8080?", "what's next.js?"), so messages are read word by word and any
request later in the message rules a question out. Caller fields live
under params.input, so the first version classified nothing. The run
excluded itself so an answer never reports itself as running. The store
rejected STATUS.ANSWERED and accepts STATUS.ANSWER.COMPLETED
(AGGREGATE.ACTION.STATUS). A cancelled retry must not replace the earlier
failure.

## Open

SaaS port and editing stale docs are not done.
