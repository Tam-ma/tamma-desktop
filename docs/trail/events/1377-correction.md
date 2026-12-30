---
schema: 1
kind: correction
pr: 1377
corrects: 1377-blocks-v1-piece1-pr8b-2
title: Clarify messages fixture playback coverage in PR 1377
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
PR #1377 stated that piece-1 `messages/*.json` cases were played through production code, but `piece1_messages_fixtures_accounted_by_side_and_app_cases_played_through_real_code` only verified case schema fields for `old-or-unknown.json` and `wrong-messages.json` alongside a small set of validator assertions rather than executing full case-by-case playback through `BlockDriver`.

## What we learned
Counting JSON entries and checking schema shape is not playback. Each app-side message fixture must be exercised through `BlockDriver` (and the real rule modules), with any unplayed cases explicitly accounted for.

## Keep doing
- Distinguish clearly between fixture schema checks, rule-module unit tests, and end-to-end `BlockDriver` playback tests in PR descriptions and trail events.
