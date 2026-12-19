---
schema: 1
kind: pr
pr: 887
title: Wait for model discovery before pinning opus in a test
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

turn_usage_records failed about 1 run in 8 (also on main before #877, and
on the CI runs of #866 and #882) with "opus is not a model of account
claude-work". The test pinned opus before the background model discovery
that follows register had listed it. Calling models_refresh first made the
full file pass 20 of 20 locally.

## What we learned

A pin check reads the account's discovered model list, and register fills
that list in the background. A test that pins right after register races
discovery, so refresh explicitly before the pin. Read the failure message
before blaming the timing: it named the missing model, which pointed at
discovery and not at the usage code under test.
