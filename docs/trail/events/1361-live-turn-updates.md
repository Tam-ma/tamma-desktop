---
schema: 1
kind: pr
pr: 1361
title: Apply live account, autonomy-level, and host updates to active turns
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Tracked active turn controls inside `ProviderHub::Inner::live_controls` under the hub lock (covering all callers including direct workflow turns and failed sign-out cleanup) so disabling, removing, or signing out an account cancels active turns immediately with a shared `RevocationReasonSlot` that records `work_state: "unknown"`. Added live `AtomicU8` autonomy-level propagation (`apply_dial_change` + `cancel_turns_below_dial`, stopping write turns only when lowering below their work level) and live host-list refresh for running turns.

## What we learned
Cancelling the shared `TurnControl` before recording the revocation reason causes downstream turn-registry cleanup to skip setting `revocation_reason`; writing the shared reason slot before signaling cancellation guarantees `finish()` always emits the marker.
