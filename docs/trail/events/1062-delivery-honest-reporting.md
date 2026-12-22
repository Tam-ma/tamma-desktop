---
schema: 1
kind: pr
pr: 1062
title: Report honest local-merge delivery and return Denied on refused push/PR/merge gates
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Aligned Lite and Full delivery reporting for projects without a bound GitHub remote and for person refusals:
1. Added `"git_action.merged_locally_no_pr"` to `tamma_brain_client::protocol::receipt_reason`.
2. Extended `CloudDelivered` (`engine.rs`) with `DeliveredNoRemote`, `DeliveredLocalMerge`, and `Denied`:
   - `Step::Rejected` on any delivery effect gate (`effect:git.push`, `effect:forge.pr.create`, `effect:forge.pr.merge`) immediately returns `CloudDelivered::Denied` (`ActionOutcome::Denied`, `"governance.denied"`) and never falls back to a local merge.
   - `CloudDelivery::Push` completing in `mode: "local"` (both Case A no remote and Case B unbound remote) returns `DeliveredNoRemote` (`ActionOutcome::Done`, `"git_action.no_remote"`), so Lite 2.0.0 runs (`push -> open_pull_request`) continue to `open_pull_request`.
   - `CloudDelivery::PullRequest` landing via `effect:forge.pr.merge` in `mode: "local"` still enforces the normal `effect:forge.pr.merge` approval gate, posts a deduplicated chat notice (`tamma_ai.delivered_local_merge`: `"Merged locally into <base>; no pull request was opened (no bound GitHub remote)."`), and returns `DeliveredLocalMerge` (`ActionOutcome::Done`, `"git_action.merged_locally_no_pr"`).
3. Fixed `brain_exec.rs`: removed early `Ok(false) => denied("git_action.no_remote")` on `push` (still failing on unreadable repos) and split `document-type:review` denial from `!delivery.verified || !delivery.approved` in `open_pull_request` so review refusal returns `ActionOutcome::Denied` (`"governance.denied"`) rather than `NeedsApproval`.

## What we learned
- `Step::Rejected` in `cloud_deliver_effects` previously fell through to `CloudDelivered::NotDelivered` (`git_action.failed`), causing Lite to retry and escalate instead of taking `on_denied` (`not_delivered`).
- In `open_pull_request`, combining `!delivery.verified || !delivery.approved || !self.allowed(..., "document-type:review", ...)` hid a person's review denial behind `git_action.requires_approval` (`NeedsApproval`).
