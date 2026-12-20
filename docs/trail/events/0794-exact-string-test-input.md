---
schema: 1
kind: pr
pr: 794
title: Tell the coder an exact string's test must not hold it as input
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In benchmark run gridcalc fix6 the before-merge exact-strings check stopped
the run. The coder's sort test already held the expected formula in its
destination row, so changing the string in the code could not fail it, and the
check marked it `input_also_holds`. That goes to the person, not to the
automatic fix: 13 s orchestrator, 39 s person, a 37 s fix round and a 54 s
second read and review, and the run ran out of time before the push.

## What we learned

The check was right and the brief was incomplete. It said to write the string
as the expected value, but not to keep it out of the input and shared setup
too. The added sentence follows what `exact_proof::tainted_input_places`
actually inspects: the test itself and the setup its file shares. The first
draft's example was the benchmark's own case, so a second commit made it
general. It is prompt text only: whether it saves time was not measured when
it merged (fix7 was still running).
