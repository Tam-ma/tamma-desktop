---
schema: 1
kind: pr
pr: 1073
title: Stop self-review evidence_missing loops, reuse passing check results, settle open points on approval, and auto-run preview at default dial
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Shipped Batch 1 of the v0.1.70 workflow speed and UX fixes from the v0.1.69 Roombook benchmark runs:

1. **Approved `self_review` evidence loops (`coding.rs`):** Approved self-reviews (`review_approved == Some(true)`) now skip `evidence_gaps_for_mode` and are judged by JSON `review_approved` + `review_issues` and Tamma's own recorded test results while keeping the frozen red-test hash guard, blocking findings, and failing-test guard intact.
2. **Deterministic check-result reuse (`devruns/trusted.rs`, `store.rs`, `driver.rs`):** Added fail-closed `worktree_code_fingerprint` hashing `HEAD`, `git status --porcelain=v1 -z`, native path bytes, Unix executable bits, and file/symlink contents, and cached lossless passing test/lint outcomes (with structured `RunnerReport`) only when pre-run and post-run fingerprints match.
3. **Settled open points & person-only `APPROVE` (`requirements/driver.rs`, `stages.rs`, `open_points.rs`, `orc/asks.rs`):** Person-only `APPROVE` waits (assumptions, open points, unwritten messages, or missing action key) now go straight to the person without holding for the Orchestrator (eliminating duplicate asks and premature `ORC.TOOL.FAILED` calls) while keeping raw open-point text out of events. Tightened `matches_requirements_approve` for approval-with-answers clauses and added word-level deferral vetoing in `settled_open_points_from_reply`.
4. **Default-autonomy preview (`visual_verify.rs`):** Lowered `unconfirmed_preview_command_level()` from `shell.run` (85) to `process.server` (45 <= default dial 75), keeping consent gating, fingerprint invalidation, and static fallback intact below dial 45.

## What we learned
- Putting `self_review` short-circuiting ahead of the `match stage` arm bypassed the frozen red-test hash guard; keeping `evidence_gaps_for_mode` skipped only for approved reviews preserves the hash guard before `judge_self_review`.
- Caching failed test/lint runs or runs where the worktree mutated during execution broke retry/lint-clearing semantics; caching must require `outcome.passed()`, `before_fp == after_fp`, and lossless persistence (`full_output.is_none() || report.is_some()`).
- Putting raw open-point text into `ORC.MESSAGE.APPENDED` violates the no-raw-requirements-text-in-events invariant; keeping the chat note generic while showing the document on the card preserves privacy.
- Substring-only or adjacent-phrase checks for approval clauses and open-point deferrals miss inflections (`deployment`, `publishing`, `rotating`, `filing`) and non-adjacent phrasing (`keep the export format open`); word-level verb/state and prefix checks close those gaps cleanly.

## Keep doing
- Reproduce each benchmark defect with a component test using the exact recorded inputs before merging, and advance workflow tests all the way through the stage under test (`visual_verify`, lint cache hit) rather than asserting only the absence of a gate.
