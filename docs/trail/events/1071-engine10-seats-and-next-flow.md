---
schema: 1
kind: pr
pr: 1071
title: Implement Engine 10 multi-seat review panels and next_flow offers
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Implemented Engine 10 (`seats` and `complete.body.next_flow`) across `tamma-brain-client`, `tamma-providers`, and `tammad`. Multi-seat review panels execute 1–6 distinct canonical review seats under `majority` or `all` pass rules, report validated `votes {approved, rejected, undecided}` alongside `result`, and enforce cross-provider author exclusion using immutable captured author vendor identities. Review-state persistence errors fail closed (clearing approval and preserving refusal), `seats` is advertised in start capabilities, and validated `complete.body.next_flow` suggestions are persisted without ever auto-starting. Blessed `docs/spec/act-sites.v1.json` for `execute_seat_review` and `store.rs migrate`.

## What we learned
Resolving an author's vendor lazily from the live provider registry allows account ID reuse (e.g., removing a Claude account and reusing its ID for Codex) to bypass cross-provider reviewer exclusion; capturing the immutable vendor identity at turn completion guarded by hub generation/nonce checks closes that gap. Outbound vote validation must reject impossible panel tallies inconsistent with every supported pass rule.

## Keep doing
- Capture immutable vendor identity when authoring work rather than looking up account IDs later in the mutable registry.
- Fail closed on review-state persistence failures before granting delivery approval.
