---
schema: 1
kind: pr
pr: 1066
title: Pin contract df302fe0 (sha256 b777d579), harden structured binds, and implement Engine 7 for_each
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Pinned `crates/tamma-brain-client/tests/fixtures/brain-protocol-contract.v1.json` (SHA-256 `b777d57940088bb0aae11571d98887bc202571f5eb2cacd14d30dbc319469268`) and `.sha` to live `tamma-brain` commit `df302fe05d3a76225dc63f5ca9f79648ba3df26c` (#85), expanded `protocol_contract.rs` to round-trip all 13 contract sections, added Engine 7–11 protocol DTOs and all 35 `cell_errors` codes, hardened structured `WaitBinds { name, sha256 }` approval binding before `/respond`, and implemented Engine 7 `for_each` step execution with `"for_each"` capability advertisement.

## What we learned
- In the Tamma cell (`CatalogFlowPolicy.ForEach.cs`), undo steps are not marked by stage-id or label contracts and can run even when the earlier `for_each` stage succeeded and a later stage failed, referencing either the listing stage or the earlier `for_each` stage in `from_stage`. Guessing undo from stage names breaks on non-standard names; instead, run every target in order while passing each target's recorded prior outcomes locally, and track `is_for_each_stage_alias` + `source_listing_stage` so referencing an earlier `for_each` stage validates the original listing stage rather than parsing persisted provider prose.
- Structured `binds { name, sha256 }` waits must reject approval atomically inside `HumanWaits::answer` (and defense-in-depth before `/respond`) whenever local evidence is missing, truncated, mismatched, or unverifiable, while keeping rejection choices available; waiting until post-`/respond` local grant checks would let Brain advance on an invalid approval.
- Ordered `for_each` target history must bind to a length-prefixed SHA-256 digest of the ordered targets (checked before empty/max bounds) so reordered, replaced, emptied, or oversized lists fail closed with `plan_changed` instead of targeting the wrong items.

## Keep doing
- Validate Engine 7/11 wire invariants (like `validate_outbound_items`) inside `RemoteWorkflowBrain::next_step` before network I/O and preflight `for_each` calls before target 0 so non-provider or triage/sync steps never execute partial side effects.

## Stop doing
- Never infer undo semantics from stage names on `for_each` steps, and never let `for_each` alias lookups fall through to persisted provider-turn output.
