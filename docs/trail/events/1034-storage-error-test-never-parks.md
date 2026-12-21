---
schema: 1
kind: pr
pr: 1034
title: The storage-error test never lets its failed record be parked
date: 2026-12-21
session: 570c631a-5c42-4347-b40c-a4c686237ee6
agent: claude-code
---

## What happened
`held_tool_call_storage_error_stops_automatic_approvals_until_a_write_succeeds` kept only the
`after-recovery` row on a Windows runner (#1033). The issue guessed that the retried record
was read too early. It was never written: the held-record writer parks a record after 20 failed
tries, 250 ms apart. The test keeps writes failing through two asks of the person and another
run's ask, which took longer than 5 s on that runner. One try showed the failure at once. The
test now allows unlimited tries; parking keeps its own tests.

## What we learned
- Before waiting longer for a row, check whether anything will still write it: a retry with an
  attempt limit turns "slow" into "never" once the limit is reached.
- A test whose phase length depends on the runner must not cross a count-of-tries limit. Pin
  the limit in the test, not the clock.

## Keep doing
Reproduce a flake by forcing the state the slow runner reached (here, one try), then remove the
dependence on runner speed.
