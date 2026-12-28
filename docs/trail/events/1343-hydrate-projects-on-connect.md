---
schema: 1
kind: pr
pr: 1343
title: Bootstrap projects and open workflows on connect past HYDRATE_CAP
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
When the event store exceeded `HYDRATE_CAP` (5,000 events), initial hydration started at `head - 5,000` and skipped earlier `PROJECT.REGISTRATION.RECORDED` and `WORKFLOW.RUN.*` events, causing projects to disappear from the desktop sidebar after a restart. Added `Store::bootstrap_snapshot` (reading active rows from the `projects` table and unfinished rows from the `workflows` table), exposed it via read-only `events.bootstrap` in `tammad`, and updated `daemon_link::hydrate` to fetch `events.bootstrap` whenever `head > HYDRATE_CAP` and prepend synthetic `seq: "0"` projection events to page 1 (`reset: true`). Also added `DaemonClient::close()` so `forward()` actively closes the socket if `hydrate()` or `subscribe()` fails instead of leaving an open socket while the UI shows disconnected.

## What we learned
Bounding replay at the tail is safe only when materialized long-lived state (projects, unfinished runs) is bootstrapped from SQLite projection tables before replaying the tail window.
