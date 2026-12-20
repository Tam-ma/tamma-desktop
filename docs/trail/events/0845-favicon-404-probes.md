---
schema: 1
kind: pr
pr: 845
title: Drop favicon 404 probes and warn on unknown-URL console 404s
date: 2026-12-17
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

Stacked on #842 and merged after it. In a benchmark run, the app's own Node server returned 200 for every route except `GET /favicon.ico`, and that automatic browser probe still became a blocking visual_verify finding. The change resolves each console entry's URL from `entry.url`, `networkRequestId` or the stack trace before checking for a favicon, drops automatic `/favicon.ico` 404 probes in both the headless backend and `collect_console_errors`, and reports a console 404 whose URL cannot be found as a non-blocking warning marked "URL unknown". Known-URL 404s and non-404 errors such as 500s and script exceptions still block. 21 commits, 8 files, about 5,800 lines added, most of it review hardening and tests.

## What we learned

Review kept finding ways a favicon suppression could hide a real failure, so each rule was narrowed:
- Match `/favicon.ico` on the requested path only, case-sensitively, not inside a query string, and use the real HTTP status from `Network.responseReceived` instead of looking for "404" in text (`/favicon.ico?v=4041` returning 500 must still block).
- Keep the CDP `networkRequestId` across console entries, network entries and collections, so a probe resolves whether its response arrives before, with or after the console message. Never fall back to matching an older response by URL, because an earlier favicon 404 could hide a later 500.
- Suppress only a browser-initiated GET without query or fragment whose console text is exactly Chromium's single 404 message, compared against the recorded `statusText`. Never suppress a favicon the document declares with `link[rel~=icon]`.
- Read the declared icons in a CDP isolated world with native DOM methods only. An injected main-world observer is open to DOM clobbering and page tampering.
- Defer finding deduplication until reconciliation finishes, and give findings unique incrementing ids so removing one never collides with another.
