---
schema: 1
kind: pr
pr: 1351
title: Report denied on local-only delivery, block mismatched repo choice, and show honest late-confirm notice
date: 2026-12-28
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Fixed three edge cases on the pre-start repository confirmation flow (#1350):
1. "Work only on this computer" in `deliver_cloud_change` now returns `CloudDelivered::Denied` (never `DeliveredLocalReady`) for push, pull request, and local merge, with a local-only branch notice so the run ends `not_delivered` with zero remote calls, zero local merge, and no false PR claim.
2. "Choose another" compares the entered repository against `origin`'s push address before confirming or starting; on mismatch it leaves git config untouched, starts nothing (`POST /v1/workflows/start` count 0), and tells the person both repository names.
3. Added an in-memory `live_repo_confirm_waiters` guard on `WorkflowState` so confirming a card after a restart or after the 24-hour deferred waiter ends returns `resumed: false` and `"Repository confirmed. Please start the run again."` (shown on `DecisionCard`).

## What we learned
- Returning `CloudDelivered::DeliveredLocalReady` on `effect:git.push` maps to `done` on the cloud protocol, which causes the server's cycle policy to treat push/PR as succeeded and mark the run `delivered_via_pr` when the subsequent merge is denied. Returning `CloudDelivered::Denied` on both push and merge produces the true `not_delivered` outcome.
