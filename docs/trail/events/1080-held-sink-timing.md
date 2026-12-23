---
schema: 1
kind: pr
pr: 1080
title: The blocked-sink approval test bounds the caller by the sink's block, not a round-trip budget
date: 2026-12-22
session: 4f6796bc-2ac4-483f-9fdc-0b1992b54eb5
agent: claude
---

## What happened
`held_tool_call_blocked_outbox_sink_returns_committed_decision_before_event_delivery` failed on a Windows shard (#1079): it asserted the approval call returned within 300 ms, which also timed the accepter's 5 ms inbox polling and a durable write. The bound is now half the time the sink stays blocked (10 s): a caller that waited on the sink takes at least that long, so the test still catches it, and machine speed no longer matters.

## What we learned
- A "returns promptly" assert should be bounded by the thing it must not wait on, not by a guess at how fast the rest runs.

## Keep doing
- Fix a timing flake by making its bound causal; a rerun only unblocks.
