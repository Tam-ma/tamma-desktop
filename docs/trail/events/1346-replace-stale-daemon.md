---
schema: 1
kind: pr
pr: 1346
title: Check background service version before attaching on start
date: 2026-12-28
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Updated `DaemonLink::connect_attempt` (`apps/desktop/src-tauri/src/daemon_link.rs`) to compare the running `tammad` version against `APP_VERSION` on every unverified attach. When the versions differ, Desktop never attaches silently: it queries `daemon.activity`, shuts down only that home's service cleanly via `daemon.shutdown` if idle (`0`) and waits for `daemon.lock` release before spawning its own `tammad`, returns `START.OLD_SERVICE_BUSY` if active or waiting runs exist (`> 0`), and returns `START.OLD_SERVICE_MANUAL` if `daemon.activity` is unsupported or clean shutdown does not release the lock. Added localized copy in `start-error.ts`, `catalog.en.ts`, and `catalog.ar.ts`, plus three unit tests in `daemon_stream_tests.rs`.

## What we learned
- Previously, `stale_service` returned `None` for any standalone or unrecorded older `tammad` (such as a leftover `v0.1.26` daemon after a `.dmg` install), causing Desktop to silently attach to the old daemon.
- Always checking `daemon.activity` before calling `daemon.shutdown` prevents silently cancelling waiting or active runs on an older daemon.

## Keep doing
- Never kill background services by process name; always use the home's own `daemon.shutdown` RPC and check `daemon.activity` first.
