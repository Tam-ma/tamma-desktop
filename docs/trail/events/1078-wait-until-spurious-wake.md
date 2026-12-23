---
schema: 1
kind: pr
pr: 1078
title: A test agent's wait goes back to waiting on a wake with no activity
date: 2026-12-22
session: 4f6796bc-2ac4-483f-9fdc-0b1992b54eb5
agent: claude
---

## What happened
`a_wait_never_woken_fails_at_the_backstop_though_its_change_came` failed on Windows (#1077): `ScriptedDevAgent::wait_until` looked at its condition again after any wake, so a spurious condition-variable wake (Windows has them) made it see a change that never woke it. The red test wakes the waiter with nothing changed; the fix loops on the activity count and checks the condition again only after it moves.

## What we learned
- A condition-variable wait must loop on its own state, never trust the wake itself.
- A scoped thread may not borrow an mpsc `Receiver` (it is not `Sync`): move it in, and borrow the rest by reference.

## Keep doing
- Prove a timing fix with a test that forces the rare event (here, wakes without activity) instead of rerunning until it passes.
