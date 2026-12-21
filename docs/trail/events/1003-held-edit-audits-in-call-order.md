---
schema: 1
kind: pr
pr: 1003
title: The held-edit test reads its audits in call order by waiting for the allow's record
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
`held_edit_preserves_matrix_action_and_strictest_level_across_targets` failed on #999: audit 0
read `fs.write.ci`. An allow is answered first and its record written later by the background
writer; a refusal is written before it is answered. On a slow runner the next refusal's row came
first. The test now holds the writer during the allow, then waits (bounded) for the record before
the next call. Scratch run 50684311445: 20 of 20 passes on Linux and Windows, and the old order
fails on both.

## What we learned
- Audit rows of held tool calls are in write order, not call order: an allow's row can come after
  a later refusal's.
- `pause_held_records_for_tests` turns the slow-runner order into the order of every run, so the
  fix is tested on that order.
- tammad lists `tamma-workflows` again as a dev-dependency with `test-fixtures`: workspace builds
  turn the feature on through other crates, but `cargo test -p tammad` alone does not, and the
  pause and the queue count are behind it.

## Keep doing
A test that reads held-call audits by position waits for each allow's record before the next call.
