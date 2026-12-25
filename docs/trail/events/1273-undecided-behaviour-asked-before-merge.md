---
schema: 1
kind: pr
pr: 1273
title: The person is asked about behaviour the coding agent had to choose, before the merge
date: 2026-12-25
session: 94c44a17-d3f8-4338-a853-b39d86496a64
agent: claude-code
---

## What happened
Issue #1267, for 0.1.76, stacked on #1242. Code and tests are written; nothing was compiled or run when this was written.
- Coding turns report behaviour nobody decided (`undecided`), the reviewer judges it and adds more, and one ledger per work run holds every point (`undecided.rs`).
- After the review passes, one question card asks about all open points before anything is pushed or merged. The rule is the requirements' own: `orc.resolve.ambiguity` and the dial both at 100, else the person.
- A run on Tamma AI asks at its delivery approval. The server cannot take another reading back into the run yet, so a no delivers nothing and says where the change is.

## What we learned
- A review document refuses members it does not know, also when it is read again later. The points are taken out of the reply before it is checked, so a bad list costs no second turn.
- An event never carries a card's local words. A card that needs them must make the app read the inbox when it appears. The new delivery approval does; the merge card of #1242 does not.

## Open
- Build, tests and Clippy.
- What the new question costs, and whether agents find the point behind #1234, is not measured.
- The routes for another reading in the server's issue cycle.
