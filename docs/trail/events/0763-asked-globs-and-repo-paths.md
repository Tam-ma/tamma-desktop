---
schema: 1
kind: pr
pr: 763
title: exact_to_show skips wildcard globs and repository file paths
date: 2026-12-20
session: adopt-763
agent: claude-code
---

## What happened
The exact-strings check asked a run to prove that the page shows `notify.*` (a log-event
glob) and `src/observe.js` (where logging goes), because an output word earlier in the
bullet ("log", "writes") was read as governing them. Neither is text a program prints, so
the check could never pass. #763 makes `is_pattern` treat a wildcard glob (`notify.*`,
`/api/*`, `event:*`, `room-*`, `*.csv`) as a pattern, and makes `asks_to_show` treat a
relative repository file path with a known extension like a command: it does not inherit
an earlier clause's output word and needs passive phrasing after it.

Adopted after its session ended. Main's `asks_to_show` had gained the same treatment for
commands and HTTP routes (`invocation_or_route`); the path rule was re-applied as a third
kind of non-output reference and the flag renamed `not_output`. Guards that later checks
already covered were removed, and each remaining branch got a positive and a near-miss
assert.

## What we learned
- A guard whose condition a later check also rejects is invisible to mutation testing:
  remove it rather than keep it as "defensive".
