---
schema: 1
kind: pr
pr: 1009
title: The roles_append fixture waits for registration refreshes before racing the Roles page
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
`an_account_disabled_while_the_roles_page_checks…` offered `claude-2` on #980 although the test
disabled it in the window. `ProviderHub::register` starts a background catalog refresh that
offers a signed-in account; the fixture did not wait for it, and on a slow runner it ran after the
test's Roles page found `claude-2` signed in. Scratch run 50688956494: the fixed tests pass 30
rounds on Linux and Windows, and a twin that lets one refresh go in the window fails on both.

## What we learned
- Registering an account is not done when `register` returns: its catalog refresh, and the offer
  it makes, run on a background thread.
- The product re-checks admission under the lock at offer time, so this was a test race only.

## Keep doing
A hub fixture that registers accounts calls `wait_for_background` before the test races anything.
