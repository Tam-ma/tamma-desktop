---
schema: 1
kind: pr
pr: 1316
title: Enforce computer-only approval for package installs and changed commands (#1312)
date: 2026-12-26
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Enforced in `tamma-workflows` (`deps::check_human_answer`, `tasks::task_respond_from`, and `done_gates`) that paired remote devices (`device:`) cannot approve (`accept`) package install cards (`deps_install`) or changed command cards (`not_done` with `needs_confirmation`), returning `APPROVAL.COMPUTER_ONLY` with a plain message directing approval to Tamma Desktop on the computer. Decline (`reject`), stop run, and ask for a change (`request_revision`) remain available from paired phones. Updated the Android and iOS companion apps to label both kinds, skip them in bulk approve, hide Approve, and offer Decline/Stop and Ask for a change, and documented the behavior in `docs/guides/MOBILE-COMPANION.md`.

## What we learned
`done_gates::answers` and `done_gates::resume` also treat `confirms_commands(note)` on a `request_revision` reply as command confirmation. Guarding both paths with `!is_paired_device_principal(...)` prevents a paired phone's revision feedback from confirming changed commands.

## Keep doing
Check both direct `accept` handling and `request_revision` feedback parsers whenever restricting an approval kind to local computer principals.
