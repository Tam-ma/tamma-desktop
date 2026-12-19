---
schema: 1
kind: pr
pr: 788
title: Submit Accept as is once the person acknowledges the failed checks
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

A Gridcalc run stopped at Push changes with "Exact text tested" not done.
Ticking the acknowledgement and pressing Accept as is left the run waiting:
no gate resolution and no override event.

## What we learned

The accessibility snapshots showed a single task, opened by the
Orchestrator's ask_person call. The first two presses hit a disabled button.
The first enabled press only opened a second confirmation below the buttons,
off screen, and the next press closed it, so task.respond was never called.
The fix puts the warning and note before the checkbox and submits on the first
enabled press. Reproduce this class in a component test first: it failed with
zero desktop transport calls after the checked press. Keep consent per revision,
and show refusals and a lost race next to the action. A Rust test now drives the
card through push and checks exactly one exact_strings override.
