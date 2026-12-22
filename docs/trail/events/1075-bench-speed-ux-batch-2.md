---
schema: 1
kind: pr
pr: 1075
title: Batch 2 benchmark speed and UX fixes (additive test imports, session reuse, external personChecks, screen-check repair, ack UX)
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Implemented the five Batch 2 speed and UX fixes identified from the v0.1.69 RoomBook benchmark runs:

1. **Clarification / acknowledgement card UX (`DecisionCard.svelte`):** Show why action buttons wait for the acknowledgement checkbox, and exempt safe non-committing actions (`reject`, `escalate`, clarification `request_revision`) and freeform replies from requiring acknowledgement while keeping destructive options (`delete*`, `discard*`, `abort*`) gated.
2. **Additive tracked test-file imports and exact rerun feedback (`tracked_guard.rs`, `devruns/driver.rs`):** Allow adding new tests to a tracked test file alongside a same-module additive import (stripping Python `#` comments and parsing bindings strictly so shadowed/swapped bindings are still refused), and include the exact file, changed lines, and requirement in the rerun prompt when a tracked-test edit is refused.
3. **Incomplete screen-check flow planner (`visual_verify.rs`):** Repair an incomplete flow-planner reply once before reporting the screen check as not done rather than asking the person to accept blocking findings, while keeping blocking console/runtime errors intact when present.
4. **External manual checks and readable task failures (`requirements/stages.rs`, `asked.rs`, `completion.rs`, `done_gates.rs`):** Record outside-only checks once under `## Checks a person must run` with strict single-clause positive external-noun validation so repo-implementable and mixed local+external asks cannot bypass criteria or completion coverage; fix `LocalScope` detection of indented JS declarations; format `tasks` gate failures into readable text.
5. **Same-session reuse within a coding round (`devruns/driver.rs`, `tamma-providers`):** Continue the same coding session when role and model match within a round, resetting `round_session` on interrupted, failed, stopped, or malformed turns while keeping reviews fresh with diff and changed files.

## What we learned
- Any ask-exemption filter for `personChecks` must fail closed structurally, not just by verb blocklist: multi-clause `"and"` asks (including two-word verb predicates like `"retain reminders"` and clauses repeating the dependency on both sides of `"and"`) can otherwise let repo-side work slip past acceptance criteria and completion checks. Requiring positive external-noun pairing on both sides of `"and"` and rejecting any `"and"` where the left clause already names the dependency closes all mixed-ask bypasses.
- When exempting card buttons from an acknowledgement checkbox, never reuse a generic `isDestructiveOption` predicate: explicitly allow-list only the safe non-committing option IDs so `delete*`/`discard*`/`abort*` options stay gated.

## Keep doing
- Reproduce every benchmark defect with its exact recorded input in a component test before fixing it, and include direct completion-coverage assertions alongside requirements-stage rejections.
