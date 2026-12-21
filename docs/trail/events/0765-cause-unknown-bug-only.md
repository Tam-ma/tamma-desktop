---
schema: 1
kind: pr
pr: 765
title: ASSESS reserves causeUnknown for bug-only investigations
date: 2026-12-20
session: adopt-765
agent: claude-code
---

## What happened
A request that asked for new features and also mentioned an intermittent bug was scored
with `"causeUnknown": true`. `route_for` in `devruns/driver.rs` then sends the whole run to
bug debugging, so the features were never built. #765 adds one sentence to the ASSESS
contract: never set `causeUnknown` when the request also asks for new features or
capabilities alongside a bug.

Adopted after its session ended. Main's ASSESS text had changed (#764: brevity limits and
the "do not manufacture cross-feature restrictions" rule), so the merge conflicted. The
resolution keeps main's text and inserts the sentence after main's own `causeUnknown`
sentence; both stage tests are kept.

## What we learned
- The routing is decided once, from ASSESS output: a prompt flag that is right for a pure
  bug report misroutes a mixed request in full, not in part.
