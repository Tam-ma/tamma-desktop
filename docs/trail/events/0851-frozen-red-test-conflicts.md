---
schema: 1
kind: pr
pr: 851
title: Prevent and auto-resolve frozen red test vs existing test conflicts
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In the roombook-move benchmark run, design planned an unrequested
semicolon-escaping change, red froze a test for it that contradicted an
existing passing test, and green used all 3 attempts and escalated straight
to the person. On `engine = "brain"` the guarded-test restore was also
skipped, which wasted an attempt. The PR adds an existing-behaviour rule to
the design and red prompts, enables restore for brain runs, and detects the
case where every new test passes and only baseline tests fail.

## What we learned

Review ran about six rounds, and each one widened the guard. Compare existing
tests, and the helpers they import (transitively, through re-export barrels),
against the run's base commit in git, never against RED's own snapshot, or
RED can weaken the old tests unnoticed. A citation of a requirement is not
enough; relevance must be judged per changed test, and file names must not
count as matches. Verify edited tests fail on the base implementation, in
place with a restore journal, not by copying node_modules. Fail closed when
git blobs are missing, and refuse oversized diffs instead of truncating them.
ACT-SITES requires file-change events on every new overlay and restore path.
On macOS a temp dir under /var is a symlink to /private/var, so compare
canonical paths when containing symlinks.
