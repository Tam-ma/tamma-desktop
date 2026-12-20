---
schema: 1
kind: pr
pr: 859
title: Respect wait action_key level on Brain requirements approval
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Requirements approval on Brain waits ignored the automation level of the
action the wait named (`doc.accept.acceptance_criteria`, level 55) because the
check was limited to `engine == "local"`. The PR removes that limit and records
automatic approvals as answered by the orchestrator. Companion PRs landed in
the Brain and gateway repos.

## What we learned

Review turned one rule into many paths. Share one approval safety check
between automated approval, the orchestrator's `workflow.answer` and restart
reconciliation, or one path drifts. Skipping questions (`proceed`) is the
person's only; a message routed as an answer during a held approval must
count as unwritten so `approve` cannot pass an unchanged document. On
recovery take the stricter action level whichever side changed it. Scope the
respond idempotency key by run id, since back-to-back runs reused
`wait-approve-1`. Known limit: an older client that crashed before recording
a response, then retried with the new payload after upgrade, hits the
gateway's fingerprint check as a conflict.
