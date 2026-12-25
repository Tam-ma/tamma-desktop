---
schema: 1
kind: pr
pr: 1242
title: Shorter coding reports, and what the tests avoid reaches the reviewer and the merge card
date: 2026-12-24
session: 94c44a17-d3f8-4338-a853-b39d86496a64
agent: claude-code
---

## What happened
Issues #1228 and #1234, for 0.1.74, stacked on #1238.
- The final report asks for one short line of evidence for each check and at most six lines of `document`. No check or field was dropped.
- On one saved checkout, three live runs each: the fix turn's report went from 2,295 to 1,017 tokens and from 20 s to 10 s, the coding turn's from 2,772 to 1,635 tokens and from 25 s to 15 s.
- A new `avoided` line names a known behaviour the tests stay clear of. The reviewer is asked to check it and the merge card shows it.

## What we learned
- Find out who reads a field before shortening it. A check's evidence is only hashed, and a one-session run's `document` reaches the person only.
- In #1234 the agent had said it: the 2027 dates and the reason were in `document`, which the reviewer never gets. The fault was where the line went, not that it was missing.
- The same happened to the answers to a review's findings. They are read from `notes` only, and every compared old run wrote them in `document`.
- Two length rules in one prompt read as none. The brief said one sentence while the reply contract asked for commands and a summary of their output.
- The CLI's session files under `~/.claude*/projects` hold the exact prompts of saved runs, so an old prompt can be run again on the same commit without the benchmark.
- Compare each check's status between the two prompts, not only that it is there. That showed the open question on log tests below.

## Open
- With the final wording two of three coding runs marked `logs_traces` as not applicable; no old run did. More runs of both are needed.
- The saved turn behind #1234 ran once with the final wording and reported the behaviour. Two more runs are due.
- `avoided` is also used for things that are not avoided behaviour, in about half of the other runs.
