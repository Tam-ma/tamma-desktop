---
schema: 1
kind: pr
pr: 1370
title: Add blocks.v1 piece 1 guarantees 8-11 (taken-back, who-checks, open-wish, choice-with-words)
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `blocks_v1::taken_back` (permission/account/level withdrawals during running step AI or Orchestrator, result vs. withdrawal race ordering), `blocks_v1::who_checks` (persistent author history across versions, `WhoMayCheck` policy, fresh-start outside-change checks, check-version binding, independent multi-check tracking), `blocks_v1::open_wish` (durable wishes preserving prohibitions after task settlement and marking withdrawn words info-only), and `blocks_v1::choice_with_words` (takes_words validation, Orchestrator exclusion, durable retention across look/record steps, `no`-with-words file-change race, scoped Orchestrator help reset). `SUPPORTED_BLOCKS_V1_PIECE` remains `0`.
