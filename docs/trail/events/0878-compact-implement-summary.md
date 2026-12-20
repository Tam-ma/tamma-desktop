---
schema: 1
kind: pr
pr: 878
title: Keep the implement summary compact and stop test soak loops
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In u41i the developer spent 31.3 s (432.2 s to 463.5 s) writing an 11,451-byte
final document at the end of implement, plus about 11 s re-running the test
command six times after the suite was already green. The one-session TDD
prompts now ask for a 1-2 KiB bullet summary and for finishing once the full
suite and linter pass cleanly once.

## What we learned

Tamma reads the git diff and test output itself, so the summary only needs the
design choices, changed files and verification result. The edit is prompt
text only; the red-green, lint, docs/config and acceptance requirements stay at
full strength, and the change trims wall-clock time, not rigour.
