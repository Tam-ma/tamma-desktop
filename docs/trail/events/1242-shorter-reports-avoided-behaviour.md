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
Issues #1228 and #1234, for 0.1.76, stacked on #1238.
- The final report asks for one short line of evidence for each check and at most six lines of `document`. No check or field was dropped.
- On one saved checkout, live runs of both prompts: the fix turn's report went from 2,295 to 1,017 tokens and from 20 s to 10 s (three each), the coding turn's from 2,788 to 1,637 tokens and from 25 s to 15.5 s (five each).
- The first short prompt skipped tests for its log lines in three of five runs; none of the old prompt's five did. The one-session check now says to test them also when the project tests none yet, and five of five runs did.
- Two new lists say what the tests leave open: `avoided` (known behaviours they stay clear of) and `tests_not_written` (planned tests that are missing). The reviewer judges both. The next turn that writes tests gets them, and its answer replaces them.
- The words stay in the coding run's local data (`devruns/test_gaps.rs`). A merge task's summary and its events carry counts; only Desktop's own card shows the lines, and only when a merge gate asks.

## What we learned
- Find out who reads a field before shortening it. A check's evidence is only hashed, and a one-session run's `document` reaches the person only.
- In #1234 the agent had said it: the 2027 dates and the reason were in `document`, which the reviewer never gets. The fault was where the line went, not that it was missing.
- The same happened to the answers to a review's findings. They are read from `notes` only, and every compared old run wrote them in `document`.
- A task's `summary` is copied into an event and read by the Orchestrator. The first version put the agent's words there. Text for the person at this computer goes in `subject.local_summary`.
- Before asking a turn to report something, find the reader. `notes` of a first one-session run has none, as no turn follows it.
- `inputs::fenced` cuts the start of a long text. A list needs a limit of its own that says how much is left out.
- Two length rules in one prompt read as none. The brief said one sentence while the reply contract asked for commands and a summary of their output.
- The CLI's session files under `~/.claude*/projects` hold the exact prompts of saved runs, so an old prompt can be run again on the same commit without the benchmark.
- Compare each check's status between the two prompts, not only that it is there. That showed the skipped log tests. Five runs of each are still few: they show a large difference, not that a check is never skipped.

## Open
- One of the five runs with the short coding prompt left out the planned test for criterion 9 ("npm test passes, no new dependencies") and did not say so. No old run did. One run does not show a cause. Neither prompt asked for it to be said, and the short one says to list no tests in `document`, so `tests_not_written` now asks for it. That wording came after the runs and is to be measured with the next planned prompt replay.
- The saved turn behind #1234 ran three times with the new wording. Two runs built the rule behind #1234 (meetings that already started are skipped), dated their tests past it and reported it. The third did not build the rule, so it had nothing to report about it. Two cases are few.
- `avoided` is also used for things that are not avoided behaviour, in about half of the other runs.
