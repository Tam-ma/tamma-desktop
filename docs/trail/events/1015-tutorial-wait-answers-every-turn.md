---
schema: 1
kind: pr
pr: 1015
title: The tutorial-wait thread test answers every turn until the driver is done, not until a 2 s gap
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
`a_turn_started_by_an_agent_waits_until_the_tutorial_is_finished` failed on Windows with `Timeout`
at agent_messaging.rs:28. That happened on #998 and #1003. The test stopped answering turns after
2 s with no new turn. The second of its two turns started later than that on a slow runner and
waited 20 s for an answer. The test now answers turns until the driver thread has finished.
Scratch run 50695699865 used a provider that ends each turn 3 s late. The old loop failed 3/3
with the CI error on Linux and Windows, and the new one passed 5/5.

## What we learned
- A quiet gap is not an end signal: "nothing for N seconds" only measures the runner. End on
  the producer's own completion (the driver thread finishing), with a long bound as a floor.
- A twin that slows the producer reproduces a gap-based race on demand. No loaded runner is needed.

## Keep doing
When a test drains a channel, stop on what proves the work is done, never on a timeout between
items.
