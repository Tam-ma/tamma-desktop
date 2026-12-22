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
1. Added `"git_action.merged_locally_no_pr"` and `"git_action.local_branch_ready"` to `tamma_brain_client::protocol::receipt_reason`.
2. Extended `CloudDelivered` (`engine.rs`) with `DeliveredNoRemote`, `DeliveredLocalMerge`, `DeliveredLocalReady`, and `Denied`:
   - `Step::Rejected` on any delivery effect gate (`effect:git.push`, `effect:forge.pr.create`, `effect:forge.pr.merge`) immediately returns `CloudDelivered::Denied` (`ActionOutcome::Denied`, `"governance.denied"`).
   - `CloudDelivery::Push` completing in `mode: "local"` (both Case A no remote and Case B unbound remote) returns `DeliveredNoRemote` (`ActionOutcome::Done`, `"git_action.no_remote"`), so Lite 2.0.0 runs (`push -> open_pull_request`) continue to `open_pull_request`.
   - `CloudDelivery::PullRequest` finishing `effect:forge.pr.merge` in `mode: "local"` enforces the normal `effect:forge.pr.merge` approval gate and distinguishes actual merge (`result["merged"] == true` -> `DeliveredLocalMerge`, `"git_action.merged_locally_no_pr"`, `"Merged locally into <base>; no pull request was opened (no bound GitHub remote)."`) from blocked automatic landing (`result["merged"] != true` -> `DeliveredLocalReady`, `"git_action.local_branch_ready"`, `"No pull request was opened (no bound GitHub remote). <message>"`).
3. Fixed `brain_exec.rs`:
   - Removed early `Ok(false) => denied("git_action.no_remote")` on `push` (still failing on unreadable repos).
   - Split `document-type:review` denial from `!delivery.verified || !delivery.approved` in `open_pull_request` so review refusals report `ActionOutcome::Denied` (`"governance.denied"`).
   - Invalidated delivery authorization (`delivery.approved = false`, `delivery.refused = true`) on ANY `ActionOutcome::Denied` refusal so a subsequent fallback `merge` stage in the same review cycle is refused (`governance.denied`) and can never merge locally.

## What we learned
- `Step::Rejected` in `cloud_deliver_effects` previously fell through to `CloudDelivered::NotDelivered` (`git_action.failed`), causing Lite to retry and escalate instead of taking `on_denied` (`not_delivered`).
- Preserving `delivery.approved` after `ActionOutcome::Denied` allowed a server's `merge_local` fallback stage to land a change after the person refused push/PR; setting `delivery.refused = true` blocks that fallback end-to-end.
- Local landing can succeed at the forge effect layer with `merged: false, ready_to_merge: true` (e.g. dirty root checkout on `main`); reporting `git_action.merged_locally_no_pr` unconditionally would misreport an unmerged branch as merged.
