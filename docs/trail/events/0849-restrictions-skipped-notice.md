---
schema: 1
kind: pr
pr: 849
title: Notify person when chosen model is skipped for unenforced restrictions
date: 2026-12-17
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

Brain role turns (`planner`, `implementer`, `tester`, `reviewer`, `repairer`) pass hard `allowed_tools` and `max_turns` restrictions, and `CodexDriver` cannot enforce either (`codex app-server` and `exec` expose no tool allowlist or step budget). `ProviderHub` correctly excluded Codex with `restrictions_unenforced` and fell back to another account, but failover notices were only sent for quota limits, so the switch was silent. It now emits `PROVIDER_FAILOVER.RESTRICTIONS.SKIPPED` (carrying the from and to account and model, the role and the reason) and posts a deduplicated Orchestrator chat message saying which chosen account and model was skipped, why, and which fallback runs. Desktop shows it in the thread and in the Provider Health "Recent switches" popover, in English and Arabic. 6 commits, 13 files.

## What we learned

- The event carries closed metadata only, with no free-form task text. Emit it when an existing workflow route switches off a candidate for `RestrictionsUnenforced` too, without a false error failover.
- Dedupe on the destination model as well as the account, and only against the consecutive destination, not a 30-minute window, so Opus to Sonnet to Opus always posts. Notices queued before a chat exists collapse to the latest destination per account instead of being dropped.
- Posting a skip or switch notice must not clear pending health issues, and every signal flushes all pending unposted health-issue accounts, so a pending sign-in warning is never starved by unrelated signals.
- A notifier thread that is not yet attached must block on `rx.recv` and reset its recheck clock. Otherwise it busy-spins once the 60-second recheck interval has passed.
